//! FFmpeg's hardware encoders, fed with textures that never leave the GPU.
use std::collections::VecDeque;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use ffmpeg_sys_next as ff;
use streetlight_proto::control::Codec;
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, ID3D11Texture2D};
use windows::core::Interface;

use crate::capture::Gpu;

/// `AVD3D11VADeviceContext` of FFmpeg 9 (libavutil/hwcontext_d3d11va.h), which the bindings leave out.
#[repr(C)]
struct DeviceContext {
    device: *mut c_void,
    device_context: *mut c_void,
    video_device: *mut c_void,
    video_context: *mut c_void,
    lock: *mut c_void,
    unlock: *mut c_void,
    lock_ctx: *mut c_void,
    bind_flags: u32,
    misc_flags: u32,
}

/// `AVD3D11VAFramesContext`, likewise.
#[repr(C)]
struct FramesContext {
    texture: *mut c_void,
    bind_flags: u32,
    misc_flags: u32,
    texture_infos: *mut c_void,
}

type Options = &'static [(&'static CStr, &'static CStr)];

/// AMD's and NVIDIA's encoders take Direct3D textures as they are.
fn candidates(codec: Codec) -> &'static [(&'static CStr, Options)] {
    const AMF: Options = &[(c"usage", c"ultralowlatency"), (c"rc", c"cbr"), (c"quality", c"speed"), (c"preanalysis", c"0"), (c"forced_idr", c"1")];
    const AMF_HEVC: Options = &[(c"usage", c"ultralowlatency"), (c"rc", c"cbr"), (c"quality", c"speed"), (c"preanalysis", c"0"),
        (c"forced_idr", c"1"), (c"header_insertion_mode", c"idr")];
    const NVENC: Options = &[(c"preset", c"p3"), (c"tune", c"ull"), (c"rc", c"cbr"), (c"delay", c"0"), (c"zerolatency", c"1"), (c"forced-idr", c"1")];
    match codec {
        Codec::H264 => &[(c"h264_amf", AMF), (c"h264_nvenc", NVENC)],
        Codec::Hevc => &[(c"hevc_amf", AMF_HEVC), (c"hevc_nvenc", NVENC)],
        _ => &[],
    }
}

pub struct Format { pub codec: Codec, pub width: u32, pub height: u32, pub fps: u32, pub kbps: u32 }

/// The codecs this GPU encodes, found by opening each encoder, and the encoders' names.
pub fn probe(gpu: &Gpu) -> Vec<(Codec, &'static str)> {
    [Codec::Hevc, Codec::H264].into_iter().filter_map(|codec| {
        match Encoder::open(gpu, &Format { codec, width: 1920, height: 1080, fps: 60, kbps: 20_000 }) {
            Ok(encoder) => Some((codec, encoder.name)),
            Err(error) => { tracing::debug!("no {codec:?} encoder: {error:#}"); None }
        }
    }).collect()
}

pub struct Packet { pub data: Vec<u8>, pub keyframe: bool, pub capture_us: u32 }

pub struct Encoder {
    pub name: &'static str,
    codec: *mut ff::AVCodecContext,
    device: *mut ff::AVBufferRef,
    frames: *mut ff::AVBufferRef,
    packet: *mut ff::AVPacket,
    kind: Codec,
    pts: i64,
    waiting: VecDeque<(i64, u32)>,
}

impl Encoder {
    pub fn open(gpu: &Gpu, format: &Format) -> Result<Self> {
        let mut errors = Vec::new();
        for &(name, options) in candidates(format.codec) {
            match Self::open_one(gpu, format, name, options) {
                Ok(encoder) => return Ok(encoder),
                Err(error) => errors.push(format!("{}: {error:#}", name.to_string_lossy())),
            }
        }
        bail!("no hardware encoder for {:?} ({})", format.codec, errors.join("; "))
    }

    fn open_one(gpu: &Gpu, format: &Format, name: &'static CStr, options: Options) -> Result<Self> {
        unsafe {
            let engine = ff::avcodec_find_encoder_by_name(name.as_ptr());
            ensure!(!engine.is_null(), "not in this FFmpeg");
            // Dropping it frees whatever was made when a step fails.
            let mut this = Self { name: name.to_str()?, codec: ff::avcodec_alloc_context3(engine), device: ptr::null_mut(),
                frames: ptr::null_mut(), packet: ff::av_packet_alloc(), kind: format.codec, pts: 0, waiting: VecDeque::new() };
            ensure!(!this.codec.is_null() && !this.packet.is_null(), "out of memory");

            this.device = ff::av_hwdevice_ctx_alloc(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA);
            ensure!(!this.device.is_null(), "this FFmpeg has no Direct3D 11");
            let device = &mut *(*this.device).data.cast::<ff::AVHWDeviceContext>();
            // FFmpeg releases this reference with the context.
            (*device.hwctx.cast::<DeviceContext>()).device = gpu.device.clone().into_raw();
            check(ff::av_hwdevice_ctx_init(this.device), "sharing the GPU")?;

            this.frames = ff::av_hwframe_ctx_alloc(this.device);
            ensure!(!this.frames.is_null(), "out of memory");
            let frames = &mut *(*this.frames).data.cast::<ff::AVHWFramesContext>();
            frames.format = ff::AVPixelFormat::AV_PIX_FMT_D3D11;
            frames.sw_format = ff::AVPixelFormat::AV_PIX_FMT_NV12;
            frames.width = format.width as i32;
            frames.height = format.height as i32;
            (*frames.hwctx.cast::<FramesContext>()).bind_flags = D3D11_BIND_RENDER_TARGET.0 as u32;
            check(ff::av_hwframe_ctx_init(this.frames), "making the encoder's pictures")?;

            let fps = format.fps.max(1) as i32;
            let ctx = &mut *this.codec;
            ctx.width = format.width as i32;
            ctx.height = format.height as i32;
            ctx.time_base = ff::AVRational { num: 1, den: fps };
            ctx.framerate = ff::AVRational { num: fps, den: 1 };
            ctx.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_D3D11;
            ctx.hw_frames_ctx = ff::av_buffer_ref(this.frames);
            ctx.hw_device_ctx = ff::av_buffer_ref(this.device);
            ctx.profile = if format.codec == Codec::H264 { ff::AV_PROFILE_H264_HIGH } else { ff::AV_PROFILE_HEVC_MAIN };
            ctx.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            ctx.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            ctx.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            ctx.color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
            ctx.bit_rate = i64::from(format.kbps) * 1000;
            ctx.rc_max_rate = ctx.bit_rate;
            // A few frames' worth, so that no frame takes long to send.
            ctx.rc_buffer_size = (ctx.bit_rate * 4 / i64::from(fps)).min(i64::from(i32::MAX)) as i32;
            ctx.max_b_frames = 0;
            ctx.refs = 1;
            // Viewers ask for a keyframe when they need one.
            ctx.gop_size = fps * 60;
            ctx.flags |= ff::AV_CODEC_FLAG_LOW_DELAY as i32;
            for (key, value) in options {
                check(ff::av_opt_set(ctx.priv_data, key.as_ptr(), value.as_ptr(), 0), &key.to_string_lossy())?;
            }
            check(ff::avcodec_open2(this.codec, engine, ptr::null_mut()), "opening the encoder")?;
            Ok(this)
        }
    }

    /// Encodes the picture that `draw` puts in the texture it gets (and its array index), and waits
    /// up to `wait` for it to come out: a hardware encoder otherwise hands it over a frame late.
    pub fn encode(&mut self, keyframe: bool, capture_us: u32, wait: Duration, draw: impl FnOnce(&ID3D11Texture2D, u32) -> Result<()>,
        mut out: impl FnMut(Packet)) -> Result<()> {
        unsafe {
            let mut frame = ff::av_frame_alloc();
            ensure!(!frame.is_null(), "out of memory");
            let sent = (|| {
                check(ff::av_hwframe_get_buffer(self.frames, frame, 0), "getting a picture to draw in")?;
                let f = &mut *frame;
                let raw = f.data[0].cast::<c_void>();
                let texture = ID3D11Texture2D::from_raw_borrowed(&raw).context("no texture")?;
                draw(texture, f.data[1] as usize as u32)?;
                f.pts = self.pts;
                f.color_primaries = (*self.codec).color_primaries;
                f.color_trc = (*self.codec).color_trc;
                f.colorspace = (*self.codec).colorspace;
                f.color_range = (*self.codec).color_range;
                f.pict_type = if keyframe || self.pts == 0 { ff::AVPictureType::AV_PICTURE_TYPE_I } else { ff::AVPictureType::AV_PICTURE_TYPE_NONE };
                check(ff::avcodec_send_frame(self.codec, frame), "encoding")
            })();
            ff::av_frame_free(&mut frame);
            sent?;
        }
        self.waiting.push_back((self.pts, capture_us));
        self.pts += 1;
        let until = Instant::now() + wait;
        loop {
            while let Some(packet) = self.receive()? { out(packet); }
            if self.waiting.is_empty() || Instant::now() >= until { break; }
            std::thread::sleep(Duration::from_micros(300));
        }
        ensure!(self.waiting.len() < 30, "the encoder stopped answering");
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<Packet>> {
        unsafe {
            let code = ff::avcodec_receive_packet(self.codec, self.packet);
            if code == ff::AVERROR(ff::EAGAIN) || code == ff::AVERROR_EOF { return Ok(None); }
            check(code, "reading from the encoder")?;
            let packet = &*self.packet;
            let mut data = std::slice::from_raw_parts(packet.data, packet.size as usize).to_vec();
            let keyframe = packet.flags & ff::AV_PKT_FLAG_KEY as i32 != 0;
            let pts = packet.pts;
            ff::av_packet_unref(self.packet);
            let mut capture_us = streetlight_proto::now_us() as u32;
            while self.waiting.front().is_some_and(|&(p, _)| p <= pts) { capture_us = self.waiting.pop_front().unwrap().1; }
            let ctx = &*self.codec;
            // A viewer can start at any keyframe, so each has the parameter sets.
            if keyframe && !has_parameters(self.kind, &data) && !ctx.extradata.is_null() {
                let mut whole = std::slice::from_raw_parts(ctx.extradata, ctx.extradata_size as usize).to_vec();
                whole.append(&mut data);
                data = whole;
            }
            Ok(Some(Packet { data, keyframe, capture_us }))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            ff::avcodec_free_context(&mut self.codec);
            ff::av_packet_free(&mut self.packet);
            ff::av_buffer_unref(&mut self.frames);
            ff::av_buffer_unref(&mut self.device);
        }
    }
}

/// Whether an Annex B access unit has a sequence parameter set.
fn has_parameters(codec: Codec, data: &[u8]) -> bool {
    data.windows(4).any(|w| w[..3] == [0, 0, 1] && if codec == Codec::H264 { w[3] & 0x1f == 7 } else { (w[3] >> 1) & 0x3f == 33 })
}

fn check(code: i32, what: &str) -> Result<()> {
    if code >= 0 { return Ok(()); }
    let mut text = [0 as std::ffi::c_char; 128];
    unsafe { ff::av_strerror(code, text.as_mut_ptr(), text.len()) };
    bail!("{what}: {}", unsafe { CStr::from_ptr(text.as_ptr()) }.to_string_lossy())
}

#[cfg(test)]
#[test]
fn parameter_sets_are_found_in_annex_b() {
    assert!(has_parameters(Codec::H264, &[0, 0, 0, 1, 0x67, 1, 2]));
    assert!(!has_parameters(Codec::H264, &[0, 0, 0, 1, 0x65, 1, 2]));
    assert!(has_parameters(Codec::Hevc, &[0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1]));
    assert!(!has_parameters(Codec::Hevc, &[0, 0, 0, 1, 0x26, 1]));
}
