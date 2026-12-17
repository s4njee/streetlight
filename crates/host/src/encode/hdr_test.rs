use std::ffi::{c_int, c_void};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Command, Stdio};
use std::ptr;

use super::*;
use crate::gpu::va::{DmabufDesc, DmabufPlane, drm_fourcc};

const GBM_BO_USE_RENDERING: u32 = 1 << 2;
const GBM_BO_USE_LINEAR: u32 = 1 << 4;
const GBM_BO_TRANSFER_WRITE: u32 = 1 << 1;

unsafe extern "C" {
    fn gbm_create_device(fd: c_int) -> *mut c_void;
    fn gbm_device_destroy(device: *mut c_void);
    fn gbm_bo_create(
        device: *mut c_void,
        width: u32,
        height: u32,
        format: u32,
        flags: u32,
    ) -> *mut c_void;
    fn gbm_bo_destroy(bo: *mut c_void);
    fn gbm_bo_get_fd(bo: *mut c_void) -> c_int;
    fn gbm_bo_get_offset(bo: *mut c_void, plane: c_int) -> u32;
    fn gbm_bo_get_stride(bo: *mut c_void) -> u32;
    fn gbm_bo_get_modifier(bo: *mut c_void) -> u64;
    fn gbm_bo_map(
        bo: *mut c_void,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        flags: u32,
        stride: *mut u32,
        map: *mut *mut c_void,
    ) -> *mut c_void;
    fn gbm_bo_unmap(bo: *mut c_void, map: *mut c_void);
}

#[test]
#[ignore = "requires a GBM/VA-API render node with HEVC Main10 encoding, ffmpeg and ffprobe"]
fn hdr10_pattern_preserves_pq_and_mastering_metadata() -> Result<()> {
    let render_node =
        std::env::var("SL_HDR10_RENDER_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into());
    let (width, height) = (640, 256);
    let hdr_metadata = crate::hdr::Metadata {
        primaries: [[35400, 14600], [8500, 39850], [6550, 2300]],
        white_point: [15635, 16450],
        min_luminance: 50,
        max_luminance: 10_000_000,
        max_cll: 1000,
        max_fall: 400,
    };
    let mut encoder = Encoder::new(EncoderConfig {
        codec: Codec::Hevc,
        width,
        height,
        fps: 30,
        bitrate_kbps: 5000,
        ten_bit: true,
        hdr_metadata: Some(hdr_metadata),
        color: ColorSpace::Hdr10,
        render_node: render_node.clone(),
        rc_mode: "VBR".into(),
    })?;
    let drm = OpenOptions::new()
        .read(true)
        .write(true)
        .open(render_node)?;
    let mut access_units = Vec::new();
    unsafe {
        let device = gbm_create_device(drm.as_raw_fd());
        assert!(!device.is_null(), "create GBM device");
        let drm_format = drm_fourcc::XRGB2101010;
        let bo = gbm_bo_create(
            device,
            width,
            height,
            drm_format,
            GBM_BO_USE_RENDERING | GBM_BO_USE_LINEAR,
        );
        assert!(!bo.is_null(), "allocate a 10-bit RGB DMA-BUF");
        let mut stride = 0;
        let mut map = ptr::null_mut();
        let pixels = gbm_bo_map(
            bo,
            0,
            0,
            width,
            height,
            GBM_BO_TRANSFER_WRITE,
            &mut stride,
            &mut map,
        );
        assert!(!pixels.is_null(), "map the test pattern");
        // Full-range ST 2084 codes for roughly 0, 100, 400 and 1000 cd/m².
        let steps = [0, 520, 668, 769];
        for y in 0..height as usize {
            let row = pixels.cast::<u8>().add(y * stride as usize).cast::<u32>();
            for x in 0..width as usize {
                let code = steps[x * steps.len() / width as usize];
                row.add(x).write(code << 20 | code << 10 | code);
            }
        }
        gbm_bo_unmap(bo, map);
        let fd = gbm_bo_get_fd(bo);
        assert!(fd >= 0, "export the test pattern");
        let fd = OwnedFd::from_raw_fd(fd);
        let surface = encoder.va.import(&DmabufDesc {
            width,
            height,
            drm_format,
            modifier: gbm_bo_get_modifier(bo),
            planes: vec![DmabufPlane {
                fd: fd.as_raw_fd(),
                offset: gbm_bo_get_offset(bo, 0),
                stride: gbm_bo_get_stride(bo),
            }],
        });
        gbm_bo_destroy(bo);
        gbm_device_destroy(device);
        let surface = surface?;
        let result = encoder.encode_surface(
            surface,
            (width, height),
            true,
            || {},
            false,
            |packet, _| access_units.extend_from_slice(packet),
        );
        encoder.va.destroy_surface(surface);
        result?;
        ck(
            ff::avcodec_send_frame(encoder.ctx, ptr::null()),
            "flush encoder",
        )?;
        encoder.drain(&mut |packet, _| access_units.extend_from_slice(packet))?;
    }
    if let Some(path) = std::env::var_os("SL_HDR10_TEST_OUTPUT") {
        std::fs::write(path, &access_units)?;
    }
    let json = read_pattern(
        "ffprobe",
        &["-show_streams", "-show_frames", "-of", "json", "pipe:0"],
        &access_units,
    )?;
    let json: serde_json::Value = serde_json::from_slice(&json)?;
    let stream = &json["streams"][0];
    assert_eq!(stream["profile"], "Main 10");
    assert_eq!(stream["pix_fmt"], "yuv420p10le");
    assert_eq!(stream["color_range"], "tv");
    assert_eq!(stream["color_space"], "bt2020nc");
    assert_eq!(stream["color_primaries"], "bt2020");
    assert_eq!(stream["color_transfer"], "smpte2084");
    let side_data = json["frames"][0]["side_data_list"]
        .as_array()
        .context("HDR10 frame side data")?;
    let mastering = side_data
        .iter()
        .find(|data| data["side_data_type"] == "Mastering display metadata")
        .context("mastering display metadata")?;
    for (channel, x, y) in [
        ("red", 35400, 14600),
        ("green", 8500, 39850),
        ("blue", 6550, 2300),
        ("white_point", 15635, 16450),
    ] {
        assert_eq!(mastering[format!("{channel}_x")], format!("{x}/50000"));
        assert_eq!(mastering[format!("{channel}_y")], format!("{y}/50000"));
    }
    assert_eq!(mastering["min_luminance"], "50/10000");
    assert_eq!(mastering["max_luminance"], "10000000/10000");
    let light = side_data
        .iter()
        .find(|data| data["side_data_type"] == "Content light level metadata")
        .context("content light level metadata")?;
    assert_eq!(light["max_content"], 1000);
    assert_eq!(light["max_average"], 400);

    let pixels = read_pattern(
        "ffmpeg",
        &[
            "-i",
            "pipe:0",
            "-frames:v",
            "1",
            "-pix_fmt",
            "yuv420p10le",
            "-f",
            "rawvideo",
            "pipe:1",
        ],
        &access_units,
    )?;
    assert_eq!(pixels.len(), (width * height * 3) as usize);
    for (index, expected) in [64, 509, 636, 723].iter().enumerate() {
        let x = (2 * index + 1) * width as usize / 8;
        let offset = 2 * (width as usize * height as usize / 2 + x);
        let actual = u16::from_le_bytes([pixels[offset], pixels[offset + 1]]);
        assert!(
            actual.abs_diff(*expected) <= 2,
            "PQ step {index}: {actual}, expected {expected}"
        );
    }
    Ok(())
}

fn read_pattern(tool: &str, args: &[&str], access_units: &[u8]) -> Result<Vec<u8>> {
    let mut child = Command::new(tool)
        .args(["-v", "error", "-f", "hevc"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().unwrap().write_all(access_units)?;
    let output = child.wait_with_output()?;
    anyhow::ensure!(
        output.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}
