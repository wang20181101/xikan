use std::ffi::c_void;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetWindowDC, HBITMAP, HDC, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow;

/// Persistent GDI screen capture.
///
/// Compared with allocating a compatible bitmap and a zeroed RGBA buffer on
/// every frame, this keeps one memory DC and one top-down 32-bit DIB section
/// alive. Pixels stay in BGRA order and are copied into a reusable Vec only
/// once per frame, avoiding the per-frame GDI object creation and channel swap.
pub struct FastCapture {
    desktop: HWND,
    screen_dc: HDC,
    mem_dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u8,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl FastCapture {
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Result<Self, String> {
        if width < 2 || height < 2 {
            return Err(format!("invalid capture size {width}x{height}"));
        }
        unsafe {
            let desktop = GetDesktopWindow();
            let screen_dc = GetWindowDC(Some(desktop));
            if screen_dc.is_invalid() {
                return Err("GetWindowDC failed".to_string());
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(Some(desktop), screen_dc);
                return Err("CreateCompatibleDC failed".to_string());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: 0,
                    biSizeImage: (width as u32).saturating_mul(height as u32).saturating_mul(4),
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(Some(desktop), screen_dc);
                    return Err(format!("CreateDIBSection failed: {e}"));
                }
            };
            if bits.is_null() {
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(mem_dc);
                ReleaseDC(Some(desktop), screen_dc);
                return Err("CreateDIBSection returned null bits".to_string());
            }
            SelectObject(mem_dc, bitmap.into());
            Ok(Self {
                desktop,
                screen_dc,
                mem_dc,
                bitmap,
                bits: bits as *mut u8,
                x,
                y,
                width,
                height,
            })
        }
    }

    /// Borrow the persistent DIB bytes (last captured frame).
    pub fn pixels(&self) -> &[u8] {
        let len = (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4);
        unsafe { std::slice::from_raw_parts(self.bits, len) }
    }

    /// BitBlt the configured desktop region into the persistent DIB and borrow
    /// it as BGRA bytes. Valid until the next `capture` call.
    pub fn capture(&self) -> Result<&[u8], String> {
        unsafe {
            BitBlt(
                self.mem_dc,
                0,
                0,
                self.width,
                self.height,
                Some(self.screen_dc),
                self.x,
                self.y,
                SRCCOPY,
            )
            .map_err(|e| format!("BitBlt failed: {e}"))?;
            Ok(self.pixels())
        }
    }
}

impl Drop for FastCapture {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.mem_dc);
            ReleaseDC(Some(self.desktop), self.screen_dc);
        }
    }
}
