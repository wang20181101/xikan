use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::win;

#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(hwnd: isize, hdc: isize, flags: u32) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: isize) -> isize;
    fn CreateDIBSection(
        hdc: isize,
        bmi: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: isize,
        offset: u32,
    ) -> isize;
    fn SelectObject(hdc: isize, obj: isize) -> isize;
    fn DeleteObject(obj: isize) -> i32;
    fn DeleteDC(hdc: isize) -> i32;
    fn GdiFlush() -> i32;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 3],
}

struct RestoredEntry {
    original_iconic: bool,
    last_used: Instant,
}

fn restored_map() -> &'static Mutex<HashMap<isize, RestoredEntry>> {
    static MAP: OnceLock<Mutex<HashMap<isize, RestoredEntry>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn start_cleanup() {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    thread::spawn(|| loop {
        thread::sleep(Duration::from_millis(350));
        let now = Instant::now();
        let mut to_minimize: Vec<isize> = Vec::new();
        if let Ok(mut map) = restored_map().lock() {
            let stale: Vec<isize> = map
                .iter()
                .filter(|(_, e)| now.duration_since(e.last_used) > Duration::from_millis(2400))
                .map(|(h, _)| *h)
                .collect();
            for hwnd in stale {
                if let Some(e) = map.remove(&hwnd) {
                    if e.original_iconic {
                        to_minimize.push(hwnd);
                    }
                }
            }
        }
        for hwnd in to_minimize {
            if win::find_window_by_handle(hwnd).is_some() && !win::is_iconic(hwnd) {
                win::minimize_noactivate(hwnd);
            }
        }
    });
}

/// Keep only the selected window as the capture target. If it was minimized,
/// restore it without activating (screen may be virtually off) and remember
/// to minimize it again once the viewer switches away.
pub fn prepare_window(hwnd: isize) {
    start_cleanup();
    let now = Instant::now();
    let mut newly_restored = false;
    if let Ok(mut map) = restored_map().lock() {
        if let Some(e) = map.get_mut(&hwnd) {
            e.last_used = now;
            return;
        }
        let original_iconic = win::is_iconic(hwnd);
        map.insert(
            hwnd,
            RestoredEntry {
                original_iconic,
                last_used: now,
            },
        );
        if original_iconic {
            win::show_noactivate(hwnd);
            newly_restored = true;
        }
    }
    if newly_restored {
        thread::sleep(Duration::from_millis(480));
    }
}

fn print_window_bgra(hwnd: isize, w: usize, h: usize) -> Option<Vec<u8>> {
    if w < 2 || h < 2 || w > 8192 || h > 8192 {
        return None;
    }
    unsafe {
        let mem_dc = CreateCompatibleDC(0);
        if mem_dc == 0 {
            return None;
        }
        let mut bi = BitmapInfo::default();
        bi.header.size = std::mem::size_of::<BitmapInfoHeader>() as u32;
        bi.header.width = w as i32;
        bi.header.height = -(h as i32); // top-down BGRA DIB
        bi.header.planes = 1;
        bi.header.bit_count = 32;
        bi.header.compression = 0; // BI_RGB
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(mem_dc, &bi, 0, &mut bits, 0, 0);
        if dib == 0 || bits.is_null() {
            DeleteDC(mem_dc);
            return None;
        }
        let old = SelectObject(mem_dc, dib);
        let ok = PrintWindow(hwnd, mem_dc, 2); // PW_RENDERFULLCONTENT
        GdiFlush();
        let out = if ok != 0 {
            let src = std::slice::from_raw_parts(bits as *const u8, w * h * 4);
            Some(src.to_vec())
        } else {
            None
        };
        if old != 0 {
            SelectObject(mem_dc, old);
        }
        DeleteObject(dib);
        DeleteDC(mem_dc);
        out
    }
}

pub fn capture_window_bgra(hwnd: isize) -> Option<(Vec<u8>, usize, usize)> {
    if win::is_protected_hwnd(hwnd) {
        return None;
    }
    prepare_window(hwnd);
    let wi = win::find_window_by_handle(hwnd)?;
    if wi.w < 2 || wi.h < 2 {
        return None;
    }
    let pixels = print_window_bgra(hwnd, wi.w as usize, wi.h as usize)?;
    Some((pixels, wi.w as usize, wi.h as usize))
}