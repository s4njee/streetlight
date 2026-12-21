//! Full-chroma desktop capture via shared RGB buffers and H.264 High 4:4:4.

use std::ffi::c_int;
use std::ptr;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use ffmpeg_sys_next as ff;
use streetlight_proto::media::FrameOrigin;

use super::*;
use crate::encode::{ck, opt};
use crate::gpu::va::drm_fourcc;

// libswscale exposes these flags as macros before FFmpeg 9 and an enum in FFmpeg 9.
const SWS_BILINEAR: c_int = 2;
const SWS_FULL_CHR_H_INP: c_int = 0x4000;

pub(super) fn available() -> bool {
    !unsafe { ff::avcodec_find_encoder_by_name(c"libx264".as_ptr()) }.is_null()
}

pub(super) fn start(
    cfg: VideoConfig,
    capture_size: (u32, u32),
    screencast: virtual_output::ScreencastHandle,
    mut sink: impl FnMut(EncodedFrame) + Send + 'static,
) -> Result<VideoPipeline> {
    let force_idr = cfg.force_idr;
    force_idr.store(true, Ordering::Relaxed);
    let idr = force_idr.clone();
    let bitrate = Arc::new(AtomicU32::new(cfg.encoder.bitrate_kbps));
    let desired_bitrate = Arc::new(AtomicU32::new(cfg.encoder.bitrate_kbps));
    let fps_limit = Arc::new(AtomicU32::new(cfg.encoder.fps));
    let fps = fps_limit.clone();
    let (applied, desired) = (bitrate.clone(), desired_bitrate.clone());
    let cursor = Arc::new(Mutex::new(Default::default()));
    let cursor_update = cursor.clone();
    let alive = Arc::new(AtomicBool::new(true));
    let rate = Arc::new(AtomicU32::new(0));
    let source_rate = rate.clone();
    let running = alive.clone();
    let (stop_tx, stop_rx) = pw::channel::channel();
    let abort = stop_tx.clone();
    let (ready_tx, ready_rx) = mpsc::channel();
    let node = screencast.node_id;
    let thread = thread::Builder::new()
        .name("video-444".into())
        .spawn(move || {
            let result = (|| {
                let mut ready = Some(ready_tx);
                let mut encoder = match SoftwareEncoder::new(&cfg.encoder) {
                    Ok(encoder) => encoder,
                    Err(err) => {
                        let _ = ready.take().unwrap().send(Err(format!("{err:#}")));
                        return Err(err);
                    }
                };
                let mut source_size = capture_size;
                let mut has_image = false;
                let mut last_encoded = Instant::now();
                let mut pacer = streetlight_host_core::adaptive::FramePacer::default();
                pwcap::run_shared(node, capture_size, cfg.encoder.fps, stop_rx, move |event| {
                    let now = streetlight_proto::now_us();
                    let (capture_us, origin) = match event {
                        pwcap::Event::Frame(frame) => {
                            if !pacer.allow(Instant::now(), fps.load(Ordering::Relaxed), cfg.encoder.fps) {
                                return;
                            }
                            let Some((pixels, stride)) = frame.shm else {
                                return;
                            };
                            if let Err(err) = encoder.load(frame.desc, pixels, stride) {
                                report_error(&mut ready, err, &abort);
                                return;
                            }
                            has_image = true;
                            let pts = if frame.pts_ns > 0 {
                                frame.pts_ns as u64 / 1000
                            } else {
                                now
                            };
                            (pts, FrameOrigin::Capture)
                        }
                        pwcap::Event::Idle
                            if has_image
                                && (last_encoded.elapsed() >= Duration::from_millis(200)
                                    || idr.load(Ordering::Relaxed)) =>
                        {
                            if !pacer.allow(Instant::now(), fps.load(Ordering::Relaxed), cfg.encoder.fps) {
                                return;
                            }
                            (now, FrameOrigin::Refresh)
                        }
                        pwcap::Event::FormatChanged { width, height, max_fps, .. } => {
                            source_rate.store((max_fps * 1000.0).round() as u32, Ordering::Relaxed);
                            source_size = (width, height);
                            has_image = false;
                            idr.store(true, Ordering::Relaxed);
                            return;
                        }
                        pwcap::Event::Cursor(update) => {
                            update_cursor(&mut cursor_update.lock().unwrap(), update, source_size);
                            return;
                        }
                        _ => return,
                    };
                    let kbps = desired.load(Ordering::Relaxed);
                    let mut produced = false;
                    let result = encoder.encode(
                        kbps,
                        idr.swap(false, Ordering::Relaxed),
                        |data, keyframe| {
                            let encoded_us = streetlight_proto::now_us();
                            sink(EncodedFrame {
                                data: data.to_vec(),
                                keyframe,
                                origin,
                                encoded_us,
                                capture_us,
                                encode_us: (encoded_us - now) as u32,
                            });
                            produced = true;
                        },
                    );
                    match result {
                        Ok(()) if produced => {
                            last_encoded = Instant::now();
                            applied.store(kbps, Ordering::Relaxed);
                            if let Some(ready) = ready.take() {
                                let _ = ready.send(Ok(()));
                            }
                        }
                        Ok(()) => {}
                        Err(err) => report_error(&mut ready, err, &abort),
                    }
                })
            })();
            running.store(false, Ordering::Release);
            result
        })?;
    let ready = ready_rx
        .recv_timeout(Duration::from_secs(5))
        .context("KDE shared-memory capture did not produce a 4:4:4 frame")
        .and_then(|r| r.map_err(anyhow::Error::msg));
    let pipeline = VideoPipeline {
        force_idr,
        desired_bitrate,
        fps_limit,
        bitrate,
        cursor,
        alive,
        source_rate: rate,
        stop: Some(stop_tx),
        thread: Some(thread),
        _screencast: Some(screencast),
    };
    ready?;
    Ok(pipeline)
}

fn report_error(
    ready: &mut Option<mpsc::Sender<std::result::Result<(), String>>>,
    err: anyhow::Error,
    stop: &pw::channel::Sender<pwcap::Control>,
) {
    if let Some(ready) = ready.take() {
        let _ = ready.send(Err(format!("{err:#}")));
    }
    tracing::error!(error = %err, "encoding H.264 4:4:4");
    let _ = stop.send(pwcap::Control::Stop);
}

struct SoftwareEncoder {
    context: *mut ff::AVCodecContext,
    frame: *mut ff::AVFrame,
    packet: *mut ff::AVPacket,
    scale: *mut ff::SwsContext,
    source: Option<(c_int, c_int, ff::AVPixelFormat)>,
    source_pixels: Vec<u8>,
    pts: i64,
}

impl SoftwareEncoder {
    fn new(cfg: &EncoderConfig) -> Result<Self> {
        ensure!(
            !cfg.ten_bit && cfg.color == streetlight_proto::control::ColorSpace::Sdr709,
            "4:4:4 encoding requires 8-bit BT.709 SDR"
        );
        unsafe {
            let codec = ff::avcodec_find_encoder_by_name(c"libx264".as_ptr());
            ensure!(!codec.is_null(), "FFmpeg does not provide libx264");
            let mut encoder = Self {
                context: ff::avcodec_alloc_context3(codec),
                frame: ff::av_frame_alloc(),
                packet: ff::av_packet_alloc(),
                scale: ptr::null_mut(),
                source: None,
                source_pixels: Vec::new(),
                pts: 0,
            };
            ensure!(
                !encoder.context.is_null() && !encoder.frame.is_null() && !encoder.packet.is_null(),
                "allocating the 4:4:4 encoder"
            );
            encoder.set_bitrate(cfg.bitrate_kbps);
            let context = &mut *encoder.context;
            context.width = cfg.width.try_into()?;
            context.height = cfg.height.try_into()?;
            let fps: i32 = cfg.fps.try_into()?;
            context.time_base = ff::AVRational { num: 1, den: fps };
            context.framerate = ff::AVRational { num: fps, den: 1 };
            context.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_YUV444P;
            context.profile = 244; // High 4:4:4 Predictive.
            context.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            context.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            context.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            context.color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
            context.gop_size = fps * 2;
            context.max_b_frames = 0;
            context.thread_count =
                std::thread::available_parallelism().map_or(2, |n| n.get().min(4) as c_int);
            let mut opts = ptr::null_mut();
            opt(&mut opts, "preset", "ultrafast");
            opt(&mut opts, "tune", "zerolatency");
            opt(&mut opts, "forced-idr", "1");
            opt(&mut opts, "x264-params", "repeat-headers=1:annexb=1");
            let open = ff::avcodec_open2(encoder.context, codec, &mut opts);
            ff::av_dict_free(&mut opts);
            ck(open, "opening libx264 for H.264 4:4:4")?;
            let frame = &mut *encoder.frame;
            (frame.width, frame.height, frame.format) = (
                cfg.width as c_int,
                cfg.height as c_int,
                ff::AVPixelFormat::AV_PIX_FMT_YUV444P as c_int,
            );
            ck(
                ff::av_frame_get_buffer(encoder.frame, 32),
                "allocating 4:4:4 planes",
            )?;
            Ok(encoder)
        }
    }

    fn set_bitrate(&mut self, kbps: u32) {
        unsafe {
            let context = &mut *self.context;
            let bps = i64::from(kbps) * 1000;
            context.bit_rate = bps;
            context.rc_max_rate = bps;
            context.rc_buffer_size = (bps / 4).min(i32::MAX as i64) as c_int;
        }
    }

    fn load(&mut self, desc: &va::DmabufDesc, pixels: &[u8], stride: usize) -> Result<()> {
        use ff::AVPixelFormat as Pixel;
        let format = match desc.drm_format {
            drm_fourcc::XRGB8888 => Pixel::AV_PIX_FMT_BGR0,
            drm_fourcc::ARGB8888 => Pixel::AV_PIX_FMT_BGRA,
            drm_fourcc::XBGR8888 => Pixel::AV_PIX_FMT_RGB0,
            drm_fourcc::ABGR8888 => Pixel::AV_PIX_FMT_RGBA,
            _ => bail!("KDE returned an unsupported RGB format"),
        };
        let (width, height) = (desc.width.try_into()?, desc.height.try_into()?);
        // SIMD conversion may read beyond the last source pixel into padding.
        self.source_pixels.clear();
        self.source_pixels.extend_from_slice(pixels);
        self.source_pixels
            .resize(pixels.len() + ff::AV_INPUT_BUFFER_PADDING_SIZE as usize, 0);
        unsafe {
            ck(
                ff::av_frame_make_writable(self.frame),
                "making the 4:4:4 planes writable",
            )?;
            let frame = &mut *self.frame;
            if self.source != Some((width, height, format)) {
                self.scale = ff::sws_getCachedContext(
                    self.scale,
                    width,
                    height,
                    format,
                    frame.width,
                    frame.height,
                    Pixel::AV_PIX_FMT_YUV444P,
                    SWS_BILINEAR | SWS_FULL_CHR_H_INP,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                );
                ensure!(
                    !self.scale.is_null(),
                    "could not prepare RGB to 4:4:4 conversion"
                );
                let coefficients = ff::sws_getCoefficients(ff::SWS_CS_ITU709 as c_int);
                ck(
                    ff::sws_setColorspaceDetails(
                        self.scale,
                        coefficients,
                        1,
                        coefficients,
                        0,
                        0,
                        1 << 16,
                        1 << 16,
                    ),
                    "setting the BT.709 matrix",
                )?;
                self.source = Some((width, height, format));
            }
            let planes = [
                self.source_pixels.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
            ];
            let strides = [stride.try_into()?, 0, 0, 0];
            let rows = ff::sws_scale(
                self.scale,
                planes.as_ptr(),
                strides.as_ptr(),
                0,
                height,
                frame.data.as_ptr(),
                frame.linesize.as_ptr(),
            );
            ensure!(
                rows == frame.height,
                "did not convert the whole RGB capture"
            );
        }
        Ok(())
    }

    fn encode(&mut self, kbps: u32, key: bool, mut sink: impl FnMut(&[u8], bool)) -> Result<()> {
        self.set_bitrate(kbps);
        unsafe {
            let frame = &mut *self.frame;
            frame.pts = self.pts;
            self.pts += 1;
            frame.pict_type = if key {
                ff::AVPictureType::AV_PICTURE_TYPE_I
            } else {
                ff::AVPictureType::AV_PICTURE_TYPE_NONE
            };
            ck(
                ff::avcodec_send_frame(self.context, self.frame),
                "sending a frame to libx264",
            )?;
            loop {
                let status = ff::avcodec_receive_packet(self.context, self.packet);
                if status == ff::AVERROR(libc::EAGAIN) || status == ff::AVERROR_EOF {
                    return Ok(());
                }
                ck(status, "receiving a packet from libx264")?;
                let packet = &*self.packet;
                if packet.size > 0 {
                    let data = std::slice::from_raw_parts(packet.data, packet.size as usize);
                    sink(data, packet.flags & ff::AV_PKT_FLAG_KEY as c_int != 0);
                }
                ff::av_packet_unref(self.packet);
            }
        }
    }
}

impl Drop for SoftwareEncoder {
    fn drop(&mut self) {
        unsafe {
            ff::sws_freeContext(self.scale);
            ff::av_packet_free(&mut self.packet);
            ff::av_frame_free(&mut self.frame);
            ff::avcodec_free_context(&mut self.context);
        }
    }
}
