use std::time::Instant;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_WAIT_TIMEOUT, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1,
    IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

/// GPU screen capture through DXGI Desktop Duplication.
///
/// The desktop is composited into a D3D11 texture on the GPU, copied on the GPU
/// into a reusable staging texture and only then mapped to CPU memory for JPEG
/// encoding. `AcquireNextFrame` also acts as a change notification: when it
/// times out, the desktop has not changed and the previous pixels are reused.
pub struct DxgiCapture {
    _device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    width: usize,
    height: usize,
    pixels: Vec<u8>,
    last_capture_us: u64,
}

// The COM interfaces used here are free-threaded D3D11/DXGI objects owned by a
// single capture thread; release happens in Drop on that same thread.
unsafe impl Send for DxgiCapture {}


impl DxgiCapture {
    pub fn new(target_x: i32, target_y: i32, target_w: i32, target_h: i32) -> Result<Self, String> {
        if target_w < 2 || target_h < 2 {
            return Err(format!("invalid capture size {target_w}x{target_h}"));
        }
        unsafe {
            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
            let mut chosen: Option<(IDXGIAdapter1, IDXGIOutput)> = None;
            let mut fallback: Option<(IDXGIAdapter1, IDXGIOutput)> = None;
            'adapters: for ai in 0..16u32 {
                let adapter: IDXGIAdapter1 = match factory.EnumAdapters1(ai) {
                    Ok(a) => a,
                    Err(_) => break,
                };
                for oi in 0..8u32 {
                    let output = match adapter.EnumOutputs(oi) {
                        Ok(o) => o,
                        Err(_) => break,
                    };
                    let Ok(desc) = output.GetDesc() else {
                        continue;
                    };
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let r = desc.DesktopCoordinates;
                    let matches = r.left == target_x
                        && r.top == target_y
                        && r.right - r.left == target_w
                        && r.bottom - r.top == target_h;
                    if matches {
                        chosen = Some((adapter, output));
                        break 'adapters;
                    }
                    if fallback.is_none() {
                        fallback = Some((adapter.clone(), output));
                    }
                }
            }
            let (adapter, output) = chosen
                .or(fallback)
                .ok_or_else(|| "no attached DXGI output found".to_string())?;
            let adapter0: IDXGIAdapter = adapter
                .cast()
                .map_err(|e| format!("IDXGIAdapter cast: {e}"))?;
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                Some(&adapter0),
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
            let device = device.ok_or_else(|| "D3D11 device is null".to_string())?;
            let context = context.ok_or_else(|| "D3D11 context is null".to_string())?;
            let out1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| format!("IDXGIOutput1 cast: {e}"))?;
            let duplication = out1
                .DuplicateOutput(&device)
                .map_err(|e| format!("DuplicateOutput: {e}"))?;
            let ddesc = duplication.GetDesc();
            let width = ddesc.ModeDesc.Width as usize;
            let height = ddesc.ModeDesc.Height as usize;
            if width < 2 || height < 2 {
                return Err(format!("invalid duplicated output size {width}x{height}"));
            }
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: width as u32,
                Height: height as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging_opt: Option<ID3D11Texture2D> = None;
            device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging_opt))
                .map_err(|e| format!("CreateTexture2D staging: {e}"))?;
            let staging = staging_opt.ok_or_else(|| "staging texture is null".to_string())?;
            let mut cap = Self {
                _device: device,
                context,
                duplication,
                staging,
                width,
                height,
                pixels: vec![0u8; width * height * 4],
                last_capture_us: 0,
            };
            // Prime the first frame so `pixels()` is valid even if the desktop
            // is completely static when the first viewer connects.
            let mut got = false;
            for _ in 0..4 {
                match cap.acquire(80) {
                    Ok(true) => {
                        got = true;
                        break;
                    }
                    Ok(false) => continue,
                    Err(e) => return Err(e),
                }
            }
            if !got {
                return Err("no initial frame from DuplicateOutput".to_string());
            }
            cap.last_capture_us = 0;
            Ok(cap)
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn last_capture_us(&self) -> u64 {
        self.last_capture_us
    }

    /// Returns Ok(true) when a new desktop frame was copied to CPU memory,
    /// Ok(false) when DXGI reported no change within the timeout.
    pub fn capture(&mut self, timeout_ms: u32) -> Result<bool, String> {
        self.acquire(timeout_ms)
    }

    fn acquire(&mut self, timeout_ms: u32) -> Result<bool, String> {
        unsafe {
            let mut info = windows::Win32::Graphics::Dxgi::DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            match self
                .duplication
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
            {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    return Ok(false);
                }
                Err(e) => return Err(format!("AcquireNextFrame: {e}")),
            }
            let work_start = Instant::now();
            let Some(resource) = resource else {
                let _ = self.duplication.ReleaseFrame();
                return Ok(false);
            };
            let tex: ID3D11Texture2D = match resource.cast() {
                Ok(t) => t,
                Err(e) => {
                    let _ = self.duplication.ReleaseFrame();
                    return Err(format!("ID3D11Texture2D cast: {e}"));
                }
            };
            self.context.CopyResource(&self.staging, &tex);
            let _ = self.duplication.ReleaseFrame();
            let mut mapped = windows::Win32::Graphics::Direct3D11::D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(
                    &self.staging,
                    0,
                    D3D11_MAP_READ,
                    0,
                    Some(&mut mapped),
                )
                .map_err(|e| format!("Map staging: {e}"))?;
            let row_bytes = self.width * 4;
            let pitch = mapped.RowPitch as usize;
            if mapped.pData.is_null() {
                self.context.Unmap(&self.staging, 0);
                return Err("mapped staging pointer is null".to_string());
            }
            let src = mapped.pData as *const u8;
            let dst = self.pixels.as_mut_ptr();
            for y in 0..self.height {
                std::ptr::copy_nonoverlapping(
                    src.add(y * pitch),
                    dst.add(y * row_bytes),
                    row_bytes,
                );
            }
            self.context.Unmap(&self.staging, 0);
            self.last_capture_us = work_start.elapsed().as_micros() as u64;
            Ok(true)
        }
    }
}