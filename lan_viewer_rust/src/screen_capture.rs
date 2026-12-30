use std::time::Instant;

use crate::dxgi_capture::DxgiCapture;
use crate::fast_capture::FastCapture;

/// Capture backend wrapper: GPU DXGI Desktop Duplication first, per-frame GDI
/// DIB BitBlt as a fallback if duplication cannot be initialized or is lost.
pub struct ScreenCapture {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    dxgi: Option<DxgiCapture>,
    gdi: Option<FastCapture>,
    last_capture_us: u64,
}

impl ScreenCapture {
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Result<Self, String> {
        let force_gdi = std::env::var("XIKAN_FORCE_GDI")
            .map(|v| v == "1")
            .unwrap_or(false);
        let mut dxgi = None;
        if force_gdi {
            eprintln!("[capture] XIKAN_FORCE_GDI=1, skip DXGI");
        }
        match if force_gdi {
            Err("forced GDI".to_string())
        } else {
            DxgiCapture::new(x, y, width, height)
        } {
            Ok(d) => {
                if d.width() == width as usize && d.height() == height as usize {
                    eprintln!(
                        "[capture] backend: DXGI Desktop Duplication (GPU) {}x{} at ({},{})",
                        width, height, x, y
                    );
                    dxgi = Some(d);
                } else {
                    eprintln!(
                        "[capture] DXGI size {}x{} != monitor {}x{}, fallback to GDI",
                        d.width(),
                        d.height(),
                        width,
                        height
                    );
                }
            }
            Err(e) => {
                eprintln!("[capture] DXGI unavailable ({e}), fallback to GDI BitBlt");
            }
        }
        let gdi = if dxgi.is_none() {
            Some(FastCapture::new(x, y, width, height)?)
        } else {
            None
        };
        Ok(Self {
            x,
            y,
            width,
            height,
            dxgi,
            gdi,
            last_capture_us: 0,
        })
    }

    /// Returns Ok(true) if `pixels()` holds a new frame, Ok(false) if the
    /// desktop is unchanged since the previous call (DXGI timeout path).
    pub fn capture(&mut self, timeout_ms: u32) -> Result<bool, String> {
        if let Some(dx) = self.dxgi.as_mut() {
            match dx.capture(timeout_ms) {
                Ok(fresh) => {
                    self.last_capture_us = dx.last_capture_us();
                    return Ok(fresh);
                }
                Err(e) => {
                    eprintln!("[capture] DXGI lost ({e}), fallback to GDI BitBlt");
                    self.dxgi = None;
                }
            }
        }
        if self.gdi.is_none() {
            self.gdi = Some(FastCapture::new(self.x, self.y, self.width, self.height)?);
        }
        let start = Instant::now();
        let gdi = self.gdi.as_ref().ok_or_else(|| "no capture backend".to_string())?;
        gdi.capture()?;
        self.last_capture_us = start.elapsed().as_micros() as u64;
        Ok(true)
    }

    pub fn pixels(&self) -> &[u8] {
        if let Some(dx) = self.dxgi.as_ref() {
            dx.pixels()
        } else if let Some(g) = self.gdi.as_ref() {
            g.pixels()
        } else {
            &[]
        }
    }

    pub fn last_capture_us(&self) -> u64 {
        self.last_capture_us
    }
}