//! FFmpeg VA-API encoder fed with VA surfaces produced by our own VPP blit.

use std::ffi::{CString, c_int};
use std::ptr;

use anyhow::{Context, Result, anyhow, bail};
use ffmpeg_sys_next as ff;
use streetlight_proto::control::{Codec, ColorSpace};

use crate::gpu::va::{self, OutputColor};

#[cfg(test)]
mod hdr_test;

#[allow(non_upper_case_globals,non_camel_case_types,non_snake_case,dead_code,clippy::all)]
mod hdr_ffi { include!(concat!(env!("OUT_DIR"),"/hdr.rs")); }

#[derive(Debug, Clone)]
pub struct EncoderConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub ten_bit: bool,
    pub hdr_metadata: Option<crate::hdr::Metadata>,
    pub color: ColorSpace,
    pub render_node: String,
    /// "CBR" | "VBR" | "QVBR"
    pub rc_mode: String,
}

pub struct Encoder {
    cfg: EncoderConfig,
    device: *mut ff::AVBufferRef,
    frames: *mut ff::AVBufferRef,
    ctx: *mut ff::AVCodecContext,
    pkt: *mut ff::AVPacket,
    last_image: *mut ff::AVFrame,
    pub va: va::Display,
    vpp: std::mem::ManuallyDrop<va::Vpp>,
    pts: i64,
}

fn averr(code: c_int) -> String {
    let mut buf = [0i8; 256];
    unsafe { ff::av_strerror(code, buf.as_mut_ptr(), buf.len()) };
    unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}

pub(crate) fn ck(code: c_int, what: &str) -> Result<c_int> {
    if code < 0 { bail!("{what}: {}", averr(code)) } else { Ok(code) }
}

pub(crate) fn opt(dict: &mut *mut ff::AVDictionary, k: &str, v: &str) {
    let (k, v) = (CString::new(k).unwrap(), CString::new(v).unwrap());
    unsafe { ff::av_dict_set(dict, k.as_ptr(), v.as_ptr(), 0) };
}

/// The GPU in a VA driver's description, as in "Mesa Gallium driver 26.1 for AMD Radeon RX 9070 XT
/// (radeonsi, navi48, …)" or "Intel iHD driver for Intel(R) Gen Graphics - 26.2".
fn gpu_name(vendor: &str) -> String {
    let name = vendor.split_once(" for ").map_or(vendor, |(_, name)| name);
    name.split_once(" (").map_or(name, |(name, _)| name).split(" - ").next().unwrap_or(name).trim().to_owned()
}

#[cfg(test)]
#[test]
fn a_drivers_description_has_the_gpus_name() {
    assert_eq!(gpu_name("Mesa Gallium driver 26.1.2 for AMD Radeon RX 9070 XT (radeonsi, navi48, LLVM 21.1.0, DRM 3.64)"), "AMD Radeon RX 9070 XT");
    assert_eq!(gpu_name("Intel iHD driver for Intel(R) Gen Graphics - 26.2.0 ()"), "Intel(R) Gen Graphics");
    assert_eq!(gpu_name("Some driver"), "Some driver");
}

impl Encoder {
    pub fn new(cfg: EncoderConfig) -> Result<Self> {
        if cfg.color == ColorSpace::Hdr10 {
            anyhow::ensure!(cfg.ten_bit && matches!(cfg.codec, Codec::Hevc | Codec::Av1), "HDR10 requires a 10-bit HEVC or AV1 encoder");
            cfg.hdr_metadata.as_ref().context("HDR10 requires mastering metadata")?.validate()?;
        }
        unsafe {
            let mut device = ptr::null_mut();
            let node = CString::new(cfg.render_node.clone())?;
            ck(
                ff::av_hwdevice_ctx_create(&mut device, ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, node.as_ptr(), ptr::null_mut(), 0),
                "av_hwdevice_ctx_create(vaapi)",
            )?;
            let hwdev = (*device).data as *mut ff::AVHWDeviceContext;
            let vactx = (*hwdev).hwctx as *mut ff::AVVAAPIDeviceContext;
            let va = va::Display((*vactx).display as va::ffi::VADisplay);

            let frames = ff::av_hwframe_ctx_alloc(device);
            let fc = (*frames).data as *mut ff::AVHWFramesContext;
            (*fc).format = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
            (*fc).sw_format = if cfg.ten_bit { ff::AVPixelFormat::AV_PIX_FMT_P010LE } else { ff::AVPixelFormat::AV_PIX_FMT_NV12 };
            (*fc).width = cfg.width as c_int;
            (*fc).height = cfg.height as c_int;
            (*fc).initial_pool_size = 0;
            ck(ff::av_hwframe_ctx_init(frames), "av_hwframe_ctx_init")?;

            let ctx = match Self::open_codec(&cfg,frames,device) {
                Ok(ctx)=>ctx,
                Err(e)=>{let mut frames=frames;ff::av_buffer_unref(&mut frames);ff::av_buffer_unref(&mut device);return Err(e);}
            };

            let vpp=match va::Vpp::new(va) {
                Ok(vpp)=>std::mem::ManuallyDrop::new(vpp),
                Err(e)=>{let mut ctx=ctx;let mut frames=frames;ff::avcodec_free_context(&mut ctx);ff::av_buffer_unref(&mut frames);ff::av_buffer_unref(&mut device);return Err(e);}
            };
            Ok(Self { cfg, device, frames, ctx, pkt: ff::av_packet_alloc(), va, vpp, last_image: ptr::null_mut(), pts: 0 })
        }
    }

    unsafe fn open_codec(cfg: &EncoderConfig, frames: *mut ff::AVBufferRef, device: *mut ff::AVBufferRef) -> Result<*mut ff::AVCodecContext> {
        unsafe {
            let name = match cfg.codec {
                Codec::Hevc => "hevc_vaapi",
                Codec::Av1 => "av1_vaapi",
                Codec::H264 => "h264_vaapi",
                Codec::H264444 => bail!("the VA-API pipeline cannot encode H.264 4:4:4"),
                Codec::Auto => bail!("Auto must be negotiated before opening the encoder"),
            };
            let cname = CString::new(name)?;
            let codec = ff::avcodec_find_encoder_by_name(cname.as_ptr());
            if codec.is_null() {
                bail!("encoder {name} not found");
            }
            let ctx = ff::avcodec_alloc_context3(codec);
            let result = (|| -> Result<()> {
            let c = &mut *ctx;
            c.width = cfg.width as c_int;
            c.height = cfg.height as c_int;
            c.time_base = ff::AVRational { num: 1, den: cfg.fps as c_int };
            c.framerate = ff::AVRational { num: cfg.fps as c_int, den: 1 };
            c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
            c.sw_pix_fmt = (*( (*frames).data as *mut ff::AVHWFramesContext)).sw_format;
            c.hw_frames_ctx = ff::av_buffer_ref(frames);
            c.hw_device_ctx = ff::av_buffer_ref(device);
            let bps = cfg.bitrate_kbps as i64 * 1000;
            c.bit_rate = bps;
            c.rc_max_rate = bps;
            // ~1 frame of VBV: bounds per-frame size so frames arrive in one frame interval.
            c.rc_buffer_size = (bps / cfg.fps as i64) as c_int;
            c.gop_size = i16::MAX as c_int;
            c.keyint_min = i16::MAX as c_int;
            c.max_b_frames = 0;
            c.refs = 1;
            c.flags |= ff::AV_CODEC_FLAG_LOW_DELAY as c_int | ff::AV_CODEC_FLAG_CLOSED_GOP as c_int;
            if cfg.color == ColorSpace::Hdr10 {
                c.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT2020;
                c.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_SMPTE2084;
                c.colorspace = ff::AVColorSpace::AVCOL_SPC_BT2020_NCL;
            } else if cfg.color == ColorSpace::Sdr601Full {
                c.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
                c.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_IEC61966_2_1;
                c.colorspace = ff::AVColorSpace::AVCOL_SPC_BT470BG;
            } else {
                c.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
                c.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
                c.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            }
            c.color_range = if cfg.color == ColorSpace::Sdr601Full { ff::AVColorRange::AVCOL_RANGE_JPEG } else { ff::AVColorRange::AVCOL_RANGE_MPEG };
            c.chroma_sample_location = ff::AVChromaLocation::AVCHROMA_LOC_LEFT;
            match cfg.codec {
                Codec::Hevc => c.profile = if cfg.ten_bit { 2 } else { 1 }, // Main10 / Main
                Codec::H264 => c.profile = 100,                             // High
                Codec::Av1 => c.profile = 0,
                Codec::Auto | Codec::H264444 => unreachable!(),
            }

            let mut dict: *mut ff::AVDictionary = ptr::null_mut();
            opt(&mut dict, "async_depth", "1");
            opt(&mut dict, "rc_mode", &cfg.rc_mode);
            opt(&mut dict, "b_depth", "1");
            if cfg.codec == Codec::Hevc {
                opt(&mut dict, "tier", "main");
                if cfg.color == ColorSpace::Hdr10 { opt(&mut dict,"sei","hdr"); }
            }
            if cfg.codec != Codec::Av1 {
                opt(&mut dict, "aud", "0");
            }
            let r = ff::avcodec_open2(ctx, codec, &mut dict);
            ff::av_dict_free(&mut dict);
            ck(r, &format!("avcodec_open2({name})"))?;

            Ok(())
            })();
            if let Err(e) = result { let mut ctx = ctx; ff::avcodec_free_context(&mut ctx); return Err(e); }
            Ok(ctx)
        }
    }

    /// FFmpeg VA-API initializes rate-control state at codec open. Reopen only
    /// that context; keep capture, VA display, VPP, pools and imported DMA-BUFs.
    pub fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        if kbps == self.cfg.bitrate_kbps { return Ok(()); }
        let mut cfg = self.cfg.clone(); cfg.bitrate_kbps = kbps;
        let ctx = unsafe { Self::open_codec(&cfg, self.frames, self.device)? };
        unsafe { ff::avcodec_free_context(&mut self.ctx); }
        self.ctx = ctx; self.cfg = cfg;
        Ok(())
    }

    pub fn supported_codecs(render_node: &str, ten_bit: bool) -> Result<Vec<Codec>> {
        Ok(Self::probe(render_node, ten_bit)?.1)
    }

    /// The GPU as its driver calls it, and what it encodes.
    pub fn describe(render_node: &str) -> Result<(String, Vec<Codec>)> { Self::probe(render_node, false) }

    fn probe(render_node: &str, ten_bit: bool) -> Result<(String, Vec<Codec>)> {
        unsafe {
            let mut device = ptr::null_mut();
            let node = CString::new(render_node)?;
            ck(ff::av_hwdevice_ctx_create(&mut device, ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                node.as_ptr(), ptr::null_mut(), 0), "probe VA encoder")?;
            let hw = (*device).data as *mut ff::AVHWDeviceContext;
            let va = (*hw).hwctx as *mut ff::AVVAAPIDeviceContext;
            let display = (*va).display as va::ffi::VADisplay;
            let mut result = Vec::new();
            for (codec, profile) in [(Codec::Av1, 32), (Codec::Hevc, if ten_bit { 18 } else { 17 }), (Codec::H264, 7)] {
                if ten_bit && codec != Codec::Hevc { continue; }
                let name=match codec {Codec::Av1=>c"av1_vaapi",Codec::Hevc=>c"hevc_vaapi",Codec::H264=>c"h264_vaapi",Codec::Auto | Codec::H264444=>unreachable!()};
                if ff::avcodec_find_encoder_by_name(name.as_ptr()).is_null(){continue;}
                let mut entries = vec![0; va::ffi::vaMaxNumEntrypoints(display).max(0) as usize];
                let mut count = 0;
                if va::ffi::vaQueryConfigEntrypoints(display, profile, entries.as_mut_ptr(), &mut count) == 0
                    && entries.iter().take(count.max(0) as usize).any(|&e| e == 6 || e == 8) { result.push(codec); }
            }
            let vendor = va::ffi::vaQueryVendorString(display);
            let name = if vendor.is_null() { String::new() } else { gpu_name(&std::ffi::CStr::from_ptr(vendor).to_string_lossy()) };
            ff::av_buffer_unref(&mut device);
            Ok((name, result))
        }
    }

    pub fn config(&self) -> &EncoderConfig {
        &self.cfg
    }

    /// Colour-convert `src` into a fresh encoder surface and encode it.
    /// Returns after the VPP read of `src` has completed (so its buffer may be released),
    /// then delivers the encoded access unit(s) to `sink`.
    pub fn encode_surface(
        &mut self,
        src: va::ffi::VASurfaceID,
        src_size: (u32, u32),
        force_idr: bool,
        release_src: impl FnOnce(),
        retain: bool,
        sink: impl FnMut(&[u8], bool),
    ) -> Result<()> {
        unsafe {
            let mut frame = ff::av_frame_alloc();
            anyhow::ensure!(!frame.is_null(), "allocate encoder surface frame");
            let r = (|| -> Result<()> {
                ck(ff::av_hwframe_get_buffer(self.frames, frame, 0), "av_hwframe_get_buffer")?;
                let dst = (*frame).data[3] as usize as va::ffi::VASurfaceID;
                let color = if self.cfg.color == ColorSpace::Hdr10 { OutputColor::Bt2020Limited } else if self.cfg.color == ColorSpace::Sdr601Full { OutputColor::Bt601Full } else { OutputColor::Bt709Limited };
                // No vaSyncSurface here: the encoder orders after the VPP job on the same
                // display, and the PipeWire buffer is only requeued after encode completes.
                self.vpp.blit(src, src_size, dst, (self.cfg.width, self.cfg.height), color)?;
                Ok(())
            })();
            release_src();
            if let Err(e) = r {
                ff::av_frame_free(&mut frame);
                return Err(e);
            }
            if retain {
                self.clear_last_image();
                self.last_image = ff::av_frame_clone(frame);
            }
            self.encode_frame(frame, force_idr, sink)
        }
    }

    pub fn clear_last_image(&mut self) {
        unsafe { ff::av_frame_free(&mut self.last_image); }
    }

    pub fn repeat_frame(&mut self, force_idr: bool, sink: impl FnMut(&[u8], bool)) -> Result<()> {
        if self.last_image.is_null() { return Ok(()); }
        let frame = unsafe { ff::av_frame_clone(self.last_image) };
        anyhow::ensure!(!frame.is_null(), "retain static display frame");
        self.encode_frame(frame, force_idr, sink)
    }

    fn encode_frame(&mut self, mut frame: *mut ff::AVFrame, force_idr: bool,
                    mut sink: impl FnMut(&[u8], bool)) -> Result<()> {
        unsafe {
            if let Some(metadata)=self.cfg.hdr_metadata.as_ref().filter(|_| self.cfg.color == ColorSpace::Hdr10) {
                let md=hdr_ffi::av_mastering_display_metadata_create_side_data(frame.cast());
                let cl=hdr_ffi::av_content_light_metadata_create_side_data(frame.cast());
                if md.is_null()||cl.is_null(){ff::av_frame_free(&mut frame);bail!("allocate HDR side data");}
                let rational=|n:u32,d:i32|hdr_ffi::AVRational{num:n as i32,den:d};
                for i in 0..3 {for j in 0..2 {(*md).display_primaries[i][j]=rational(metadata.primaries[i][j],50000);}}
                for j in 0..2 {(*md).white_point[j]=rational(metadata.white_point[j],50000);}
                (*md).min_luminance=rational(metadata.min_luminance,10000);
                (*md).max_luminance=rational(metadata.max_luminance,10000);
                (*md).has_primaries=1;(*md).has_luminance=1;
                (*cl).MaxCLL=metadata.max_cll;(*cl).MaxFALL=metadata.max_fall;
            }
            (*frame).pts = self.pts;
            self.pts += 1;
            if force_idr {
                (*frame).pict_type = ff::AVPictureType::AV_PICTURE_TYPE_I;
            }
            let r = ff::avcodec_send_frame(self.ctx, frame);
            ff::av_frame_free(&mut frame);
            ck(r, "avcodec_send_frame")?;
            self.drain(&mut sink)
        }
    }

    fn drain(&mut self, sink: &mut impl FnMut(&[u8], bool)) -> Result<()> {
        unsafe {
            loop {
                let r = ff::avcodec_receive_packet(self.ctx, self.pkt);
                if r == ff::AVERROR(libc::EAGAIN) || r == ff::AVERROR_EOF {
                    return Ok(());
                }
                ck(r, "avcodec_receive_packet")?;
                let p = &*self.pkt;
                let data = std::slice::from_raw_parts(p.data, p.size as usize);
                if self.cfg.codec==Codec::Av1 && data.first().is_some_and(|b| (b>>3)&15!=2) {
                    // Raw low-overhead AV1 needs a temporal delimiter per access unit.
                    let mut obu=Vec::with_capacity(data.len()+2);obu.extend_from_slice(&[0x12,0]);obu.extend_from_slice(data);
                    sink(&obu,p.flags & ff::AV_PKT_FLAG_KEY != 0);
                } else { sink(data, p.flags & ff::AV_PKT_FLAG_KEY != 0); }
                ff::av_packet_unref(self.pkt);
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.clear_last_image();
        unsafe {
            std::mem::ManuallyDrop::drop(&mut self.vpp);
            ff::av_packet_free(&mut self.pkt);
            ff::avcodec_free_context(&mut self.ctx);
            ff::av_buffer_unref(&mut self.frames);
            ff::av_buffer_unref(&mut self.device);
        }
    }
}

#[allow(dead_code)]
fn _assert_send() -> Result<()> {
    Err(anyhow!("unused"))
}
