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

struct Band {
    scale: *mut ff::SwsContext,
    first: c_int,
    rows: c_int,
}

/// One band's conversion, run on its own thread.
struct Conversion {
    scale: *mut ff::SwsContext,
    source: *const u8,
    stride: c_int,
    rows: c_int,
    planes: [*mut u8; 3],
    linesizes: [c_int; 3],
    expect: c_int,
}

// Each band has its own context, reads its own rows and writes its own rows.
unsafe impl Send for Conversion {}
unsafe impl Sync for Conversion {}

impl Conversion {
    fn run(&self) -> bool {
        let source = [self.source, ptr::null(), ptr::null(), ptr::null()];
        let strides = [self.stride, 0, 0, 0];
        let planes = [self.planes[0], self.planes[1], self.planes[2], ptr::null_mut()];
        let linesizes = [self.linesizes[0], self.linesizes[1], self.linesizes[2], 0];
        let rows = unsafe {
            ff::sws_scale(self.scale, source.as_ptr(), strides.as_ptr(), 0, self.rows, planes.as_ptr(), linesizes.as_ptr())
        };
        rows == self.expect
    }
}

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
                let mut still = streetlight_host_core::adaptive::Still::default();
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
                                && (still.due(Instant::now())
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
                            still.sent(Instant::now(), origin == FrameOrigin::Capture);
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
    /// RGB to 4:4:4, one context for each band of rows converted side by side
    bands: Vec<Band>,
    threads: usize,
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
                bands: Vec::new(),
                threads: std::thread::available_parallelism().map_or(2, |n| n.get().div_ceil(2).clamp(2, 8)),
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
            // Half the machine, up to 8, as slices of each picture: zerolatency keeps no frame
            // back. x264 takes 12 ms of CPU for a 1080p frame (DESK-5).
            context.thread_count = encoder.threads as c_int;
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
        let (width, height): (c_int, c_int) = (desc.width.try_into()?, desc.height.try_into()?);
        ensure!(
            pixels.len() >= stride * (height as usize - 1) + width as usize * 4,
            "the RGB capture is smaller than its size"
        );
        unsafe {
            ck(
                ff::av_frame_make_writable(self.frame),
                "making the 4:4:4 planes writable",
            )?;
            let frame = &mut *self.frame;
            if self.source != Some((width, height, format)) {
                self.free_bands();
                // At the stream's size, bands of rows convert side by side: nothing is scaled, so
                // each reads only its own rows. During a resize the capture is scaled whole.
                let same = (width, height) == (frame.width, frame.height);
                let count = if same { (self.threads as c_int).min(height / 64).max(1) } else { 1 };
                for band in 0..count {
                    let first = height * band / count;
                    let rows = height * (band + 1) / count - first;
                    let (out_w, out_h) = if same { (width, rows) } else { (frame.width, frame.height) };
                    let scale = ff::sws_getContext(
                        width,
                        rows,
                        format,
                        out_w,
                        out_h,
                        Pixel::AV_PIX_FMT_YUV444P,
                        SWS_BILINEAR | SWS_FULL_CHR_H_INP,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null(),
                    );
                    ensure!(!scale.is_null(), "could not prepare RGB to 4:4:4 conversion");
                    self.bands.push(Band { scale, first, rows });
                    let coefficients = ff::sws_getCoefficients(ff::SWS_CS_ITU709 as c_int);
                    ck(
                        ff::sws_setColorspaceDetails(
                            scale,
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
                }
                self.source = Some((width, height, format));
            }
            // SIMD conversion may read past the last source pixel, so the last band reads from a
            // padded copy; the others read KDE's buffer in place.
            let last = self.bands.last().expect("a band");
            let tail = &pixels[last.first as usize * stride..];
            self.source_pixels.clear();
            self.source_pixels.extend_from_slice(tail);
            self.source_pixels
                .resize(tail.len() + ff::AV_INPUT_BUFFER_PADDING_SIZE as usize, 0);
            let same = self.bands.len() > 1 || (width, height) == (frame.width, frame.height);
            let jobs: Vec<Conversion> = self
                .bands
                .iter()
                .enumerate()
                .map(|(index, band)| {
                    let source = if index + 1 == self.bands.len() {
                        self.source_pixels.as_ptr()
                    } else {
                        pixels.as_ptr().add(band.first as usize * stride)
                    };
                    let row = if same { band.first as isize } else { 0 };
                    let planes = [0, 1, 2].map(|p| frame.data[p].offset(row * frame.linesize[p] as isize));
                    Conversion {
                        scale: band.scale,
                        source,
                        stride: stride as c_int,
                        rows: band.rows,
                        planes,
                        linesizes: [frame.linesize[0], frame.linesize[1], frame.linesize[2]],
                        expect: if same { band.rows } else { frame.height },
                    }
                })
                .collect();
            let converted = std::thread::scope(|scope| {
                let (here, others) = jobs.split_last().expect("a band");
                let others: Vec<_> = others.iter().map(|job| scope.spawn(move || job.run())).collect();
                let mut all = here.run();
                for other in others {
                    all &= other.join().unwrap_or(false);
                }
                all
            });
            ensure!(converted, "did not convert the whole RGB capture");
        }
        Ok(())
    }

    fn free_bands(&mut self) {
        for band in self.bands.drain(..) {
            unsafe { ff::sws_freeContext(band.scale) };
        }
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
            self.free_bands();
            ff::av_packet_free(&mut self.packet);
            ff::av_frame_free(&mut self.frame);
            ff::avcodec_free_context(&mut self.context);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(width: u32, height: u32) -> EncoderConfig {
        EncoderConfig {
            codec: streetlight_proto::control::Codec::H264444,
            width,
            height,
            fps: 60,
            bitrate_kbps: 20_000,
            ten_bit: false,
            hdr_metadata: None,
            color: streetlight_proto::control::ColorSpace::Sdr709,
            render_node: String::new(),
            rc_mode: "CBR".into(),
        }
    }

    fn planes(encoder: &SoftwareEncoder) -> Vec<u8> {
        let frame = unsafe { &*encoder.frame };
        let mut out = Vec::new();
        for plane in 0..3 {
            for row in 0..frame.height as usize {
                let line = unsafe { frame.data[plane].add(row * frame.linesize[plane] as usize) };
                out.extend_from_slice(unsafe { std::slice::from_raw_parts(line, frame.width as usize) });
            }
        }
        out
    }

    /// Sharp text (DESK-5): bands of rows converted side by side give exactly the picture one
    /// conversion of the whole gives, edges included, and a capture of another size still scales.
    #[test]
    fn rgb_converts_to_444_in_bands_as_it_does_whole() {
        if !available() {
            return eprintln!("no libx264: skipped");
        }
        let (width, height, stride) = (333u32, 517u32, 333 * 4 + 52);
        let pixels: Vec<u8> = (0..stride * height as usize)
            .map(|i| {
                let (x, y) = ((i % stride) / 4, i / stride);
                (x * 7 + y * 13 + (i % 4) * 61 + (x ^ y)) as u8
            })
            .collect();
        let desc = |width, height| va::DmabufDesc {
            width,
            height,
            drm_format: drm_fourcc::XRGB8888,
            modifier: 0,
            planes: Vec::new(),
        };
        let mut banded = SoftwareEncoder::new(&config(width, height)).unwrap();
        banded.threads = 8;
        banded.load(&desc(width, height), &pixels, stride).unwrap();
        assert_eq!(banded.bands.len(), 8);
        let mut whole = SoftwareEncoder::new(&config(width, height)).unwrap();
        whole.threads = 1;
        whole.load(&desc(width, height), &pixels, stride).unwrap();
        assert_eq!(whole.bands.len(), 1);
        assert!(planes(&banded) == planes(&whole), "the bands differ from the whole");
        // A capture still at its old size while the stream changes: one band that scales.
        let mut scaled = SoftwareEncoder::new(&config(320, 240)).unwrap();
        scaled.load(&desc(width, height), &pixels, stride).unwrap();
        assert_eq!(scaled.bands.len(), 1);
        let mut produced = false;
        scaled.encode(20_000, true, |data, key| produced = !data.is_empty() && key).unwrap();
        assert!(produced, "no keyframe from the scaled capture");
    }
}
