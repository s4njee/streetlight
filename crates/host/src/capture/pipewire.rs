//! PipeWire consumer for the KWin screencast node, negotiating DMA-BUF with explicit
//! modifiers. Every frame is handed to `on_frame` as a `DmabufDesc` while the
//! PipeWire buffer is still dequeued; the callback must call `release` once the GPU
//! has finished reading it.

use std::cell::RefCell;
use std::rc::Rc;

use anyhow::{Context, Result};
use pipewire as pw;
use pw::spa;
use pw::spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::VideoFormat;

use crate::gpu::va::{DmabufDesc, DmabufPlane, drm_fourcc};

/// `SPA_VIDEO_TRANSFER_SMPTE2084`, which Debian 13's PipeWire headers don't have yet
const TRANSFER_SMPTE2084: spa::sys::spa_video_transfer_function = 14;

pub struct Frame<'a> {
    pub desc: &'a DmabufDesc,
    /// Stable identity of the underlying PipeWire buffer (for import caching).
    pub buffer_key: usize,
    pub pts_ns: i64,
    pub shm: Option<(&'a [u8], usize)>,
}

pub enum Event<'a> {
    Frame(Frame<'a>),
    Idle,
    Cursor(super::cursor::Update),
    /// Buffer is going away; drop any cached import keyed by it.
    BufferRemoved(usize),
    /// Negotiated format changed (size etc.); drop all cached imports.
    /// `max_fps` is the most frames a second the source says it sends, 0 if it doesn't say.
    FormatChanged { width: u32, height: u32, drm_format: u32, modifier: u64, hdr: bool, max_fps: f32 },
}

pub enum Control {
    Stop,
}

fn spa_to_drm(f: VideoFormat) -> Option<u32> {
    Some(match f {
        VideoFormat::BGRx => drm_fourcc::XRGB8888,
        VideoFormat::BGRA => drm_fourcc::ARGB8888,
        VideoFormat::RGBx => drm_fourcc::XBGR8888,
        VideoFormat::RGBA => drm_fourcc::ABGR8888,
        VideoFormat::xRGB_210LE => drm_fourcc::XRGB2101010,
        VideoFormat::xBGR_210LE => drm_fourcc::XBGR2101010,
        _ => return None,
    })
}

fn serialize(obj: Object) -> Vec<u8> {
    pw::spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .expect("pod")
        .0
        .into_inner()
}

fn enum_format(fmt: VideoFormat, modifiers: &[u64], size: (u32, u32), max_fps: u32, hdr: bool) -> Vec<u8> {
    let mods: Vec<i64> = modifiers.iter().map(|&m| m as i64).collect();
    let mut object=Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: vec![
            Property::new(FormatProperties::MediaType.as_raw(), Value::Id(Id(MediaType::Video.as_raw()))),
            Property::new(FormatProperties::MediaSubtype.as_raw(), Value::Id(Id(MediaSubtype::Raw.as_raw()))),
            Property::new(FormatProperties::VideoFormat.as_raw(), Value::Id(Id(fmt.as_raw()))),
            Property {
                key: FormatProperties::VideoModifier.as_raw(),
                flags: PropertyFlags::MANDATORY | PropertyFlags::DONT_FIXATE,
                value: Value::Choice(ChoiceValue::Long(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Enum { default: mods.first().copied().unwrap_or(0), alternatives: mods.clone() },
                ))),
            },
            Property::new(
                FormatProperties::VideoSize.as_raw(),
                Value::Choice(ChoiceValue::Rectangle(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: Rectangle { width: size.0, height: size.1 },
                        min: Rectangle { width: 1, height: 1 },
                        max: Rectangle { width: 16384, height: 16384 },
                    },
                ))),
            ),
            Property::new(FormatProperties::VideoFramerate.as_raw(), Value::Fraction(Fraction { num: 0, denom: 1 })),
            Property::new(
                FormatProperties::VideoMaxFramerate.as_raw(),
                Value::Choice(ChoiceValue::Fraction(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range {
                        default: Fraction { num: max_fps, denom: 1 },
                        min: Fraction { num: 1, denom: 1 },
                        max: Fraction { num: max_fps, denom: 1 },
                    },
                ))),
            ),
        ],
    };
    if modifiers.is_empty() { object.properties.retain(|p| p.key != FormatProperties::VideoModifier.as_raw()); }
    if hdr {
        object.properties.extend([
            Property::new(FormatProperties::VideoColorRange.as_raw(),Value::Id(Id(spa::sys::SPA_VIDEO_COLOR_RANGE_0_255))),
            Property::new(FormatProperties::VideoColorMatrix.as_raw(),Value::Id(Id(spa::sys::SPA_VIDEO_COLOR_MATRIX_RGB))),
            Property::new(FormatProperties::VideoTransferFunction.as_raw(),Value::Id(Id(TRANSFER_SMPTE2084))),
            Property::new(FormatProperties::VideoColorPrimaries.as_raw(),Value::Id(Id(spa::sys::SPA_VIDEO_COLOR_PRIMARIES_BT2020))),
        ]);
    }
    serialize(object)
}

fn buffers_param(shm: bool) -> Vec<u8> {
    serialize(Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: spa::param::ParamType::Buffers.as_raw(),
        properties: vec![
            Property::new(
                spa::sys::SPA_PARAM_BUFFERS_buffers,
                Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Range { default: 4, min: 2, max: 16 }))),
            ),
            Property::new(spa::sys::SPA_PARAM_BUFFERS_dataType, Value::Int(if shm { (1 << spa::sys::SPA_DATA_MemFd) | (1 << spa::sys::SPA_DATA_MemPtr) } else { 1 << spa::sys::SPA_DATA_DmaBuf })),
        ],
    })
}

fn cursor_param() -> Vec<u8> {
    serialize(Object { type_: SpaTypes::ObjectParamMeta.as_raw(), id: spa::param::ParamType::Meta.as_raw(), properties: vec![
        Property::new(spa::sys::SPA_PARAM_META_type, Value::Id(Id(spa::sys::SPA_META_Cursor))),
        Property::new(spa::sys::SPA_PARAM_META_size,Value::Int(28+20+256*256*4)),
    ] })
}

fn header_param() -> Vec<u8> {
    serialize(Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: spa::param::ParamType::Meta.as_raw(),
        properties: vec![
            Property::new(spa::sys::SPA_PARAM_META_type, Value::Id(Id(spa::sys::SPA_META_Header))),
            Property::new(spa::sys::SPA_PARAM_META_size, Value::Int(std::mem::size_of::<spa::sys::spa_meta_header>() as i32)),
        ],
    })
}

struct UserData<F> {
    on_event: F,
    desc: DmabufDesc,
    warned_shm: bool,
    logged_timestamp: Option<bool>,
}

/// Runs the PipeWire loop on the current thread until `Control::Stop` is received
/// or the stream errors out.
pub fn run<F>(
    node_id: u32,
    remote: Option<std::os::fd::OwnedFd>,
    formats: &[(u32, Vec<u64>)],
    size: (u32, u32),
    repeat_static: bool,
    max_fps: u32,
    ten_bit: bool,
    hdr: bool,
    ctl: pw::channel::Receiver<Control>,
    on_event: F,
) -> Result<()>
where
    F: for<'a> FnMut(Event<'a>) + 'static,
{
    let shm = remote.is_some();
    run_with_memory(node_id, remote, formats, shm, size, repeat_static, max_fps, ten_bit, hdr, ctl, on_event)
}

pub(crate) fn run_shared<F>(node_id: u32, size: (u32, u32), fps: u32, ctl: pw::channel::Receiver<Control>, on_event: F) -> Result<()>
where
    F: for<'a> FnMut(Event<'a>) + 'static,
{
    run_with_memory(node_id, None, &[], true, size, true, fps, false, false, ctl, on_event)
}

#[allow(clippy::too_many_arguments)]
fn run_with_memory<F>(node_id: u32, remote: Option<std::os::fd::OwnedFd>, formats: &[(u32, Vec<u64>)], shm: bool,
    size: (u32, u32), repeat_static: bool, max_fps: u32, ten_bit: bool, hdr: bool, ctl: pw::channel::Receiver<Control>, on_event: F) -> Result<()>
where
    F: for<'a> FnMut(Event<'a>) + 'static,
{
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = match remote { Some(fd) => context.connect_fd_rc(fd, None), None => context.connect_rc(None) }
        .context("connect to PipeWire")?;
    let on_event = Rc::new(RefCell::new(on_event));
    let callback = on_event.clone();
    let _timer = if repeat_static {
        let timer = mainloop.loop_().add_timer(move |_| (callback.borrow_mut())(Event::Idle));
        let interval = Some(std::time::Duration::from_millis(250));
        timer.update_timer(interval, interval).into_result()?;
        Some(timer)
    } else { None };

    let stream = pw::stream::StreamRc::new(
        core,
        "streetlight-capture",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let ml = mainloop.clone();
    let _ctl = ctl.attach(mainloop.loop_(), move |c| match c {
        Control::Stop => ml.quit(),
    });

    let data = UserData {
        on_event: move |ev: Event<'_>| (on_event.borrow_mut())(ev),
        desc: DmabufDesc { width: size.0, height: size.1, drm_format: 0, modifier: 0, planes: vec![] },
        warned_shm: false,
        logged_timestamp: None,
    };
    let ml_err = mainloop.clone();
    let _listener = stream
        .add_local_listener_with_user_data(data)
        .state_changed(move |_, _, old, new| {
            tracing::debug!("pipewire stream {old:?} -> {new:?}");
            if let pw::stream::StreamState::Error(e) = new {
                tracing::error!("pipewire stream error: {e}");
                ml_err.quit();
            }
        })
        .param_changed(move |stream, ud, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let mut info = spa::param::video::VideoInfoRaw::default();
            if info.parse(param).is_err() {
                return;
            }
            let Some(drm) = spa_to_drm(info.format()) else {
                tracing::error!("unsupported negotiated format {:?}", info.format());
                return;
            };
            ud.desc.width = info.size().width;
            ud.desc.height = info.size().height;
            ud.desc.drm_format = drm;
            ud.desc.modifier = info.modifier();
            tracing::info!(
                "negotiated {:?} {}x{} modifier {:#x} max {}/{} fps",
                info.format(),
                info.size().width,
                info.size().height,
                info.modifier(),
                info.max_framerate().num,
                info.max_framerate().denom
            );
            let rate = info.max_framerate();
            (ud.on_event)(Event::FormatChanged {
                max_fps: if rate.denom == 0 { 0.0 } else { rate.num as f32 / rate.denom as f32 },
                width: ud.desc.width,
                height: ud.desc.height,
                drm_format: drm,
                modifier: ud.desc.modifier,
                hdr: matches!(info.format(),VideoFormat::xRGB_210LE|VideoFormat::xBGR_210LE)
                    && info.transfer_function()==TRANSFER_SMPTE2084
                    && info.color_primaries()==spa::sys::SPA_VIDEO_COLOR_PRIMARIES_BT2020,
            });
            let b = buffers_param(shm);
            let h = header_param();
            let cursor = cursor_param();
            let mut params = [Pod::from_bytes(&b).unwrap(), Pod::from_bytes(&h).unwrap(), Pod::from_bytes(&cursor).unwrap()];
            if let Err(e) = stream.update_params(&mut params) {
                tracing::error!("update_params: {e}");
            }
        })
        .remove_buffer(|_, ud, buf| {
            (ud.on_event)(Event::BufferRemoved(unsafe { (*buf).buffer } as usize));
        })
        .process(move |stream, ud| unsafe {
            // Drain to the newest buffer; return stale ones immediately.
            let mut newest: *mut pw::sys::pw_buffer = std::ptr::null_mut();
            loop {
                let b = stream.dequeue_raw_buffer();
                if b.is_null() {
                    break;
                }
                if !newest.is_null() {
                    stream.queue_raw_buffer(newest);
                }
                newest = b;
            }
            if newest.is_null() {
                return;
            }
            let sbuf = (*newest).buffer;
            let metas = if (*sbuf).metas.is_null() { &[][..] }
                else { std::slice::from_raw_parts((*sbuf).metas, (*sbuf).n_metas as usize) };
            for meta in metas {
                if meta.type_==spa::sys::SPA_META_Cursor && !meta.data.is_null() {
                    let bytes=std::slice::from_raw_parts(meta.data as *const u8,meta.size as usize);
                    if let Some(cursor)=super::cursor::parse(bytes,VideoFormat::BGRA.as_raw(),VideoFormat::RGBA.as_raw()) {
                        (ud.on_event)(Event::Cursor(cursor));
                    }
                }
            }
            let n = (*sbuf).n_datas as usize;
            let datas = if n > 0 && !(*sbuf).datas.is_null() { std::slice::from_raw_parts((*sbuf).datas, n) } else { &[] };
            let Some(first) = datas.first().filter(|d| !d.chunk.is_null()) else {
                stream.queue_raw_buffer(newest); return;
            };
            let chunk = &*first.chunk;
            if chunk.flags & spa::sys::SPA_CHUNK_FLAG_CORRUPTED as i32 != 0 || chunk.size == 0 {
                stream.queue_raw_buffer(newest);
                return;
            }
            ud.desc.planes.clear();
            let mapped = if shm {
                if !matches!(first.type_, spa::sys::SPA_DATA_MemFd | spa::sys::SPA_DATA_MemPtr)
                    || first.data.is_null() || chunk.stride <= 0 || first.maxsize > 256 * 1024 * 1024 {
                    stream.queue_raw_buffer(newest); return;
                }
                let start = chunk.offset as usize;
                let length = chunk.size as usize;
                let stride = chunk.stride as usize;
                let width = ud.desc.width as usize * 4;
                let needed = (ud.desc.height as usize).saturating_sub(1).saturating_mul(stride).saturating_add(width);
                if stride < width || needed > length || start.saturating_add(length) > first.maxsize as usize {
                    stream.queue_raw_buffer(newest); return;
                }
                Some((std::slice::from_raw_parts((first.data as *const u8).add(start), needed), stride))
            } else {
                if datas.len() > 4 || datas.iter().any(|d| d.type_ != spa::sys::SPA_DATA_DmaBuf || d.chunk.is_null()) {
                    if !ud.warned_shm {
                        tracing::warn!("received unsupported DMA-BUF layout; skipping");
                        ud.warned_shm = true;
                    }
                    stream.queue_raw_buffer(newest); return;
                }
                for d in datas {
                    let c = &*d.chunk;
                    ud.desc.planes.push(DmabufPlane { fd: d.fd as i32, offset: c.offset, stride: c.stride as u32 });
                }
                None
            };
            let mut pts_ns = 0;
            let metas = if (*sbuf).metas.is_null() { &[][..] }
                else { std::slice::from_raw_parts((*sbuf).metas, (*sbuf).n_metas as usize) };
            for meta in metas {
                if meta.type_ == spa::sys::SPA_META_Header && !meta.data.is_null()
                    && meta.size as usize >= std::mem::size_of::<spa::sys::spa_meta_header>() {
                    let header = &*(meta.data as *const spa::sys::spa_meta_header);
                    if header.pts > 0 { pts_ns = header.pts; }
                }
            }
            let from_header = pts_ns > 0;
            // pw_stream_get_time().now can stay at the graph's old driver tick for
            // video sources. It is not the timestamp of the dequeued buffer.
            if !from_header { pts_ns = streetlight_proto::now_us() as i64 * 1000; }
            if ud.logged_timestamp != Some(from_header) {
                tracing::info!("capture timestamp: {}", if from_header { "spa_meta_header.pts" } else { "receive time approximation (source supplied no header)" });
                ud.logged_timestamp = Some(from_header);
            }
            (ud.on_event)(Event::Frame(Frame { desc: &ud.desc, buffer_key: sbuf as usize, pts_ns, shm: mapped }));
            stream.queue_raw_buffer(newest);
        })
        .register()?;

    let preferred = if ten_bit {vec![VideoFormat::xRGB_210LE,VideoFormat::xBGR_210LE]}
        else {vec![VideoFormat::BGRx,VideoFormat::BGRA,VideoFormat::RGBx,VideoFormat::RGBA]};
    let pods: Vec<Vec<u8>> = preferred.into_iter()
        .filter_map(|f| {
            let drm = spa_to_drm(f)?;
            let mods: &[u64] = if shm { &[] } else { &formats.iter().find(|(d, _)| *d == drm)?.1 };
            Some(enum_format(f, mods, size, max_fps, hdr))
        })
        .collect();
    let mut params: Vec<&Pod> = pods.iter().map(|p| Pod::from_bytes(p).unwrap()).collect();
    stream.connect(
        spa::utils::Direction::Input,
        Some(node_id),
        pw::stream::StreamFlags::AUTOCONNECT | if shm { pw::stream::StreamFlags::MAP_BUFFERS } else { pw::stream::StreamFlags::empty() },
        &mut params,
    )?;
    mainloop.run();
    let _ = stream.disconnect();
    Ok(())
}

#[allow(dead_code)]
fn _keep(_: Rc<RefCell<()>>) {}
