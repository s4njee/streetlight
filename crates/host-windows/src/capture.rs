//! One monitor through DXGI Desktop Duplication, kept in GPU memory, and its pointer.
use anyhow::{Context, Result, bail, ensure};
use streetlight_proto::control::DisplayInfo;
use streetlight_proto::cursor::Bitmap;
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, GetCursorInfo};
use windows::core::Interface;

/// The Direct3D device of the GPU that draws the monitor. Capture, conversion and encoding share it.
#[derive(Clone)]
pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
}

impl Gpu {
    fn new(adapter: &IDXGIAdapter1) -> Result<Self> {
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, None, D3D11_SDK_VERSION,
                Some(&mut device), None, Some(&mut context)).context("opening the GPU")?;
        }
        let (device, context) = (device.context("no Direct3D device")?, context.context("no Direct3D context")?);
        // The encoder's own threads use the same device.
        let _ = unsafe { context.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true) };
        Ok(Self { device, context })
    }

    pub fn texture(&self, width: u32, height: u32, format: DXGI_FORMAT, bind: D3D11_BIND_FLAG) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC { Width: width, Height: height, MipLevels: 1, ArraySize: 1, Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: bind.0 as u32,
            CPUAccessFlags: 0, MiscFlags: 0 };
        let mut texture = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        texture.context("no texture")
    }
}

pub struct Monitor {
    pub info: DisplayInfo,
    pub gpu_name: String,
    adapter: IDXGIAdapter1,
    output: IDXGIOutput,
}

impl Monitor {
    pub fn gpu(&self) -> Result<Gpu> { Gpu::new(&self.adapter) }
}

/// The monitors that show the desktop, the main one first.
pub fn monitors() -> Result<Vec<Monitor>> {
    let mut found = Vec::new();
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        for a in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(a) else { break };
            let gpu_name = wide(&adapter.GetDesc1()?.Description);
            for o in 0.. {
                let Ok(output) = adapter.EnumOutputs(o) else { break };
                let desc = output.GetDesc()?;
                let r = desc.DesktopCoordinates;
                if !desc.AttachedToDesktop.as_bool() || r.right <= r.left || r.bottom <= r.top { continue; }
                let (width, height) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
                let rotation = match desc.Rotation {
                    DXGI_MODE_ROTATION_ROTATE90 => 90,
                    DXGI_MODE_ROTATION_ROTATE180 => 180,
                    DXGI_MODE_ROTATION_ROTATE270 => 270,
                    _ => 0,
                };
                let id = wide(&desc.DeviceName);
                let name = id.trim_start_matches(r"\\.\").to_string();
                found.push(Monitor { info: DisplayInfo { id, name, x: r.left, y: r.top, width, height, pixel_width: width,
                    pixel_height: height, rotation }, gpu_name: gpu_name.clone(), adapter: adapter.clone(), output });
            }
        }
    }
    // Windows puts the main monitor at the origin.
    found.sort_by_key(|m| (m.info.x != 0 || m.info.y != 0, m.info.y, m.info.x));
    Ok(found)
}

/// The monitor with this id, or the main one.
pub fn monitor(id: Option<&str>) -> Result<Monitor> {
    monitors()?.into_iter().find(|m| id.is_none_or(|id| m.info.id == id)).context("that monitor is not connected")
}

pub fn wide(text: &[u16]) -> String {
    String::from_utf16_lossy(&text[..text.iter().position(|&c| c == 0).unwrap_or(text.len())])
}

pub struct Capture {
    pub gpu: Gpu,
    pub info: DisplayInfo,
    /// The monitor's own frames a second
    pub refresh: Option<u32>,
    /// The newest picture
    pub picture: ID3D11Texture2D,
    pub has_picture: bool,
    duplication: IDXGIOutputDuplication,
    shape: Vec<u8>,
    /// The pointer's new image, until it is taken
    pub new_pointer: Option<Bitmap>,
}

impl Capture {
    pub fn open(id: Option<&str>) -> Result<Self> {
        let monitor = monitor(id)?;
        ensure!(monitor.info.rotation == 0, "a rotated monitor can't be shared yet");
        let gpu = monitor.gpu()?;
        let duplication = unsafe {
            // Asks for 8-bit colour, which Windows converts to when a game or HDR uses more.
            monitor.output.cast::<IDXGIOutput5>()
                .and_then(|output| output.DuplicateOutput1(&gpu.device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]))
                .or_else(|_| monitor.output.cast::<IDXGIOutput1>().and_then(|output| output.DuplicateOutput(&gpu.device)))
                .context("Windows refused to share the monitor")?
        };
        let desc = unsafe { duplication.GetDesc() };
        let rate = desc.ModeDesc.RefreshRate;
        let refresh = (rate.Denominator > 0).then(|| (f64::from(rate.Numerator) / f64::from(rate.Denominator)).round() as u32).filter(|&r| r > 0);
        let picture = gpu.texture(monitor.info.width, monitor.info.height, DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE)?;
        Ok(Self { gpu, info: monitor.info, refresh, picture, has_picture: false, duplication, shape: Vec::new(), new_pointer: None })
    }

    /// Waits up to `ms` for a change on the monitor. True for a new picture, which is copied within
    /// the GPU; false when only the pointer changed, or nothing did.
    pub fn next(&mut self, ms: u32) -> Result<bool, windows::core::Error> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        unsafe {
            match self.duplication.AcquireNextFrame(ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                Err(e) => return Err(e),
            }
            let result = (|| {
                if info.PointerShapeBufferSize > 0 { self.read_pointer(info.PointerShapeBufferSize)?; }
                if info.LastPresentTime == 0 && self.has_picture { return Ok(false); }
                let Some(resource) = resource else { return Ok(false) };
                self.gpu.context.CopyResource(&self.picture, &resource.cast::<ID3D11Texture2D>()?);
                self.has_picture = true;
                Ok(true)
            })();
            let _ = self.duplication.ReleaseFrame();
            result
        }
    }

    fn read_pointer(&mut self, size: u32) -> Result<(), windows::core::Error> {
        self.shape.resize(size as usize, 0);
        let (mut needed, mut info) = (0, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
        unsafe { self.duplication.GetFramePointerShape(size, self.shape.as_mut_ptr().cast(), &mut needed, &mut info)? };
        self.new_pointer = pointer_image(&self.shape, &info).or(self.new_pointer.take());
        Ok(())
    }
}

/// The pointer's image as the protocol has it: premultiplied RGBA.
fn pointer_image(data: &[u8], info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO) -> Option<Bitmap> {
    let (width, pitch) = (info.Width as usize, info.Pitch as usize);
    let mono = info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32;
    let height = if mono { info.Height as usize / 2 } else { info.Height as usize };
    if width == 0 || height == 0 || width > 256 || height > 256 || data.len() < pitch * info.Height as usize
        || pitch < if mono { width.div_ceil(8) } else { width * 4 } { return None; }
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            rgba.extend_from_slice(&if mono {
                let bit = |row: usize| data[row * pitch + x / 8] & (0x80 >> (x % 8)) != 0;
                match (bit(y), bit(y + height)) {
                    (false, false) => [0, 0, 0, 255],
                    (false, true) => [255; 4],
                    (true, false) => [0; 4],
                    // Inverts what is below, as the text pointer does. A viewer can't, so grey shows on both.
                    (true, true) => [128, 128, 128, 255],
                }
            } else {
                let at = y * pitch + x * 4;
                let [b, g, r, a] = [data[at], data[at + 1], data[at + 2], data[at + 3]];
                if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
                    if a == 0 { [r, g, b, 255] } else if (r, g, b) == (0, 0, 0) { [0; 4] } else { [128, 128, 128, 255] }
                } else {
                    let by = |c: u8| (u16::from(c) * u16::from(a) / 255) as u8;
                    [by(r), by(g), by(b), a]
                }
            });
        }
    }
    let image = Bitmap { epoch: 0, id: 0, width: width as u32, height: height as u32,
        hotspot_x: info.HotSpot.x.clamp(0, width as i32 - 1), hotspot_y: info.HotSpot.y.clamp(0, height as i32 - 1), rgba };
    image.valid().then_some(image)
}

/// Where the pointer is on the whole desktop, and whether a program shows it.
pub fn pointer() -> Option<(POINT, bool)> {
    let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    unsafe { GetCursorInfo(&mut info) }.ok()?;
    Some((info.ptScreenPos, info.flags.0 & CURSOR_SHOWING.0 != 0 && !info.hCursor.is_invalid()))
}

/// Scales a picture to the stream's size as NV12, on the GPU's video hardware.
pub struct Converter {
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    list: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

impl Converter {
    pub fn new(gpu: &Gpu, from: (u32, u32), to: (u32, u32), fps: u32) -> Result<Self> {
        let video: ID3D11VideoDevice = gpu.device.cast()?;
        let context: ID3D11VideoContext1 = gpu.context.cast()?;
        let rate = DXGI_RATIONAL { Numerator: fps.max(1), Denominator: 1 };
        let sizes = D3D11_VIDEO_PROCESSOR_CONTENT_DESC { InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, InputFrameRate: rate,
            InputWidth: from.0, InputHeight: from.1, OutputFrameRate: rate, OutputWidth: to.0, OutputHeight: to.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED };
        unsafe {
            let list = video.CreateVideoProcessorEnumerator(&sizes)?;
            let processor = video.CreateVideoProcessor(&list, 0)?;
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            context.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            context.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            let whole = |(w, h): (u32, u32)| windows::Win32::Foundation::RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&whole(from)));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&fitted(from, to)));
            context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&whole(to)));
            Ok(Self { video, context, list, processor })
        }
    }

    pub fn convert(&self, picture: &ID3D11Texture2D, target: &ID3D11Texture2D, slice: u32) -> Result<()> {
        unsafe {
            let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC { FourCC: 0, ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } } };
            let mut input = None;
            self.video.CreateVideoProcessorInputView(picture, &self.list, &desc, Some(&mut input))?;
            let desc = if slice == 0 {
                D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } } }
            } else {
                D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2DARRAY,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2DArray: D3D11_TEX2D_ARRAY_VPOV { MipSlice: 0, FirstArraySlice: slice, ArraySize: 1 } } }
            };
            let mut output = None;
            self.video.CreateVideoProcessorOutputView(target, &self.list, &desc, Some(&mut output))?;
            let Some(output) = output else { bail!("no view of the encoder's picture") };
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: std::mem::ManuallyDrop::new(input), ..Default::default() };
            let done = self.context.VideoProcessorBlt(&self.processor, &output, 0, std::slice::from_ref(&stream));
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            done.context("converting the picture")
        }
    }
}

/// `from` inside `to` at its own shape, for a game that changes the monitor's mode mid-stream.
fn fitted(from: (u32, u32), to: (u32, u32)) -> windows::Win32::Foundation::RECT {
    let [fw, fh, tw, th] = [from.0, from.1, to.0, to.1].map(u64::from);
    let (w, h) = if fw * th > fh * tw { (tw, (fh * tw / fw) & !1) } else { ((fw * th / fh) & !1, th) };
    // A stream's size is even, so its shape can be a pixel off the monitor's.
    let (w, h) = (if tw - w <= 2 { tw } else { w }, if th - h <= 2 { th } else { h });
    let (x, y) = (((tw - w) / 2) as i32, ((th - h) / 2) as i32);
    windows::Win32::Foundation::RECT { left: x, top: y, right: x + w as i32, bottom: y + h as i32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_keep_their_shape() {
        let rect = |from, to| { let r = fitted(from, to); (r.left, r.top, r.right, r.bottom) };
        assert_eq!(rect((3840, 2160), (1920, 1080)), (0, 0, 1920, 1080));
        assert_eq!(rect((1366, 768), (1366, 768)), (0, 0, 1366, 768));
        assert_eq!(rect((1024, 768), (1920, 1080)), (240, 0, 1680, 1080));
        assert_eq!(rect((2560, 1080), (1920, 1080)), (0, 135, 1920, 945));
    }

    #[test]
    fn pointer_images_become_premultiplied_rgba() {
        let info = |kind: DXGI_OUTDUPL_POINTER_SHAPE_TYPE, width, height, pitch| DXGI_OUTDUPL_POINTER_SHAPE_INFO { Type: kind.0 as u32,
            Width: width, Height: height, Pitch: pitch, HotSpot: POINT { x: 0, y: 0 } };
        let mono = pointer_image(&[0b0011_0000, 0b0101_0000], &info(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, 4, 2, 1)).unwrap();
        assert_eq!((mono.width, mono.height), (4, 1));
        assert_eq!(mono.rgba, [0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 128, 128, 128, 255]);
        let color = pointer_image(&[10, 20, 200, 127], &info(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, 1, 1, 4)).unwrap();
        assert_eq!(color.rgba, [99, 9, 4, 127]);
        assert!(pointer_image(&[0; 3], &info(DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, 1, 1, 4)).is_none());
    }
}
