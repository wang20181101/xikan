use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::thread;
use std::time::Duration;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, SendInput,
    VIRTUAL_KEY,
};

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[derive(Clone, Debug)]
pub struct WinInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub proc: String,
    pub title: String,
    pub class: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub minimized: bool,
}

impl WinInfo {
    pub fn rect_string(&self) -> String {
        format!("{},{} {}x{}", self.x, self.y, self.w, self.h)
    }
    pub fn hwnd_hex(&self) -> String {
        format!("0x{:X}", self.hwnd as usize)
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(cb: unsafe extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
    fn IsWindowVisible(hwnd: isize) -> i32;
    fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
    fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    fn GetWindowTextW(hwnd: isize, buf: *mut u16, max: i32) -> i32;
    fn GetClassNameW(hwnd: isize, buf: *mut u16, max: i32) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn SetCursorPos(x: i32, y: i32) -> i32;
    fn mouse_event(flags: u32, dx: u32, dy: u32, data: u32, extra: usize);
    fn keybd_event(vk: u8, scan: u8, flags: u32, extra: usize);
    fn MapVirtualKeyW(code: u32, mtype: u32) -> u32;
    fn GetForegroundWindow() -> isize;
    fn SetForegroundWindow(hwnd: isize) -> i32;
    fn WindowFromPoint(pt: Point) -> isize;
    fn GetAncestor(hwnd: isize, flags: u32) -> isize;
    fn IsIconic(hwnd: isize) -> i32;
    fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    fn GetWindowPlacement(hwnd: isize, placement: *mut WindowPlacement) -> i32;
    fn AttachThreadInput(attach: u32, attach_to: u32, on: i32) -> i32;
    fn BringWindowToTop(hwnd: isize) -> i32;
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WindowPlacement {
    length: u32,
    flags: u32,
    show_cmd: u32,
    pt_min: Point,
    pt_max: Point,
    normal: Rect,
}

fn window_metrics(hwnd: isize) -> Option<(Rect, bool)> {
    unsafe {
        let iconic = IsIconic(hwnd) != 0;
        if iconic {
            let mut wp = WindowPlacement::default();
            wp.length = std::mem::size_of::<WindowPlacement>() as u32;
            if GetWindowPlacement(hwnd, &mut wp) == 0 {
                return None;
            }
            Some((wp.normal, true))
        } else {
            let mut rect = Rect::default();
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return None;
            }
            Some((rect, false))
        }
    }
}

pub fn is_iconic(hwnd: isize) -> bool {
    unsafe { IsIconic(hwnd) != 0 }
}

pub fn show_noactivate(hwnd: isize) -> bool {
    unsafe { ShowWindow(hwnd, 4) != 0 }
}

pub fn minimize_noactivate(hwnd: isize) -> bool {
    unsafe { ShowWindow(hwnd, 6) != 0 }
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(hwnd: isize, attr: u32, pv: *mut c_void, size: u32) -> i32;
}

fn is_window_cloaked(hwnd: isize) -> bool {
    let mut cloaked: u32 = 0;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            14,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        ) == 0
            && cloaked != 0
    }
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn QueryFullProcessImageNameW(
        process: isize,
        flags: u32,
        buf: *mut u16,
        size: *mut u32,
    ) -> i32;
    fn CloseHandle(handle: isize) -> i32;
}

fn wide_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

pub fn proc_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let h = OpenProcess(0x1000, 0, pid);
        if h == 0 {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(h);
        if ok == 0 {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        Path::new(&full)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or(full)
    }
}

pub fn is_protected_proc(proc: &str) -> bool {
    if proc.is_empty() {
        return false;
    }
    let p = proc.to_lowercase();
    p.contains("screenoff")
        || p.contains("xikan")
        || p.contains("息看")
        || p.contains("screen_off")
        || p.contains("blackout")
        || p.contains("monitoroff")
        || p.contains("息屏")
}

pub fn is_protected_hwnd(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if is_protected_proc(&proc_name(pid)) {
            return true;
        }
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        let title = if n > 0 {
            String::from_utf16_lossy(&buf[..n as usize]).to_lowercase()
        } else {
            String::new()
        };
        title.contains("息屏") || title.contains("screen off") || title.contains("screenoff")
    }
}

pub fn is_protected_at_point(x: i32, y: i32) -> bool {
    unsafe {
        let h = WindowFromPoint(Point { x, y });
        if h == 0 {
            return false;
        }
        if is_protected_hwnd(h) {
            return true;
        }
        let root = GetAncestor(h, 2);
        root != 0 && is_protected_hwnd(root)
    }
}

/// 本程序（xikan.exe）自己的窗口：设置窗口、托盘窗口都算。
/// 网页端开启远控后，点在自家窗口上不能当成“别人的息屏遮挡”挡掉。
fn is_own_hwnd(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid != 0 && pid == std::process::id()
}

/// 远控输入用的保护判断：只拦第三方息屏/遮挡工具，放行自己进程的窗口
fn is_protected_for_input(hwnd: isize) -> bool {
    if hwnd == 0 || is_own_hwnd(hwnd) {
        return false;
    }
    is_protected_hwnd(hwnd)
}

fn is_protected_at_point_for_input(x: i32, y: i32) -> bool {
    unsafe {
        let h = WindowFromPoint(Point { x, y });
        if h == 0 {
            return false;
        }
        if is_protected_for_input(h) {
            return true;
        }
        let root = GetAncestor(h, 2);
        root != 0 && is_protected_for_input(root)
    }
}

unsafe extern "system" fn enum_proc(hwnd: isize, lparam: isize) -> i32 {
    let out = unsafe { &mut *(lparam as *mut Vec<WinInfo>) };
    unsafe {
        if IsWindowVisible(hwnd) == 0 || is_window_cloaked(hwnd) {
            return 1;
        }
        let Some((rect, minimized)) = window_metrics(hwnd) else {
            return 1;
        };
        let w = rect.width();
        let h = rect.height();
        if w < 2 || h < 2 {
            return 1;
        }
        let mut tbuf = [0u16; 512];
        let tn = GetWindowTextW(hwnd, tbuf.as_mut_ptr(), tbuf.len() as i32);
        let title = if tn > 0 {
            String::from_utf16_lossy(&tbuf[..tn as usize])
        } else {
            String::new()
        };
        let mut cbuf = [0u16; 256];
        let cn = GetClassNameW(hwnd, cbuf.as_mut_ptr(), cbuf.len() as i32);
        let class = if cn > 0 {
            String::from_utf16_lossy(&cbuf[..cn as usize])
        } else {
            String::new()
        };
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let proc = proc_name(pid);
        if is_protected_proc(&proc) || proc.eq_ignore_ascii_case("TextInputHost") {
            return 1;
        }
        if class == "ApplicationFrameWindow" && title.is_empty() {
            return 1;
        }
        if minimized && title.is_empty() {
            return 1;
        }
        if matches!(
            class.as_str(),
            "Progman" | "Shell_TrayWnd" | "WorkerW" | "Windows.InputPane"
        ) {
            return 1;
        }
        out.push(WinInfo {
            hwnd,
            pid,
            proc,
            title,
            class,
            x: rect.left,
            y: rect.top,
            w,
            h,
            minimized,
        });
    }
    1
}

pub fn list_windows(include_all: bool) -> Vec<WinInfo> {
    let mut out: Vec<WinInfo> = Vec::new();
    unsafe {
        EnumWindows(enum_proc, &mut out as *mut Vec<WinInfo> as isize);
    }
    if !include_all {
        unsafe {
            let vx = GetSystemMetrics(76);
            let vy = GetSystemMetrics(77);
            let vw = GetSystemMetrics(78);
            let vh = GetSystemMetrics(79);
            out.retain(|wi| {
                let onscreen = if wi.minimized || !(vw >= 2 && vh >= 2) {
                    true
                } else {
                    wi.x < vx + vw && wi.x + wi.w > vx && wi.y < vy + vh && wi.y + wi.h > vy
                };
                onscreen
                    && wi.w >= 40
                    && wi.h >= 40
                    && !(wi.w * wi.h < 20000 && wi.title.is_empty())
            });
        }
    }
    out.sort_by(|a, b| (b.w * b.h).cmp(&(a.w * a.h)));
    out
}

pub fn find_doubao_window() -> Option<WinInfo> {
    let all = list_windows(true);
    let mut best: Option<(i64, WinInfo)> = None;
    for wi in all {
        if wi.w < 300 || wi.h < 200 {
            continue;
        }
        let is_doubao = wi.proc.eq_ignore_ascii_case("Doubao")
            || wi.title.contains("豆包")
            || wi.title.contains("主对话");
        if !is_doubao {
            continue;
        }
        let mut score = (wi.w as i64) * (wi.h as i64);
        if wi.class == "Chrome_WidgetWin_1" {
            score += 100_000_000;
        }
        if !wi.title.is_empty() {
            score += 5_000_000;
        }
        if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
            best = Some((score, wi));
        }
    }
    best.map(|(_, wi)| wi)
}

pub fn find_window_by_handle(hwnd: isize) -> Option<WinInfo> {
    if hwnd == 0 {
        return None;
    }
    unsafe {
        if IsWindowVisible(hwnd) == 0 || is_window_cloaked(hwnd) {
            return None;
        }
        let (rect, minimized) = window_metrics(hwnd)?;
        let mut tbuf = [0u16; 512];
        let tn = GetWindowTextW(hwnd, tbuf.as_mut_ptr(), tbuf.len() as i32);
        let title = if tn > 0 {
            String::from_utf16_lossy(&tbuf[..tn as usize])
        } else {
            String::new()
        };
        let mut cbuf = [0u16; 256];
        let cn = GetClassNameW(hwnd, cbuf.as_mut_ptr(), cbuf.len() as i32);
        let class = if cn > 0 {
            String::from_utf16_lossy(&cbuf[..cn as usize])
        } else {
            String::new()
        };
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        let proc = proc_name(pid);
        Some(WinInfo {
            hwnd,
            pid,
            proc,
            title,
            class,
            x: rect.left,
            y: rect.top,
            w: rect.width(),
            h: rect.height(),
            minimized,
        })
    }
}

fn virtual_screen_rect() -> Rect {
    unsafe {
        let x = GetSystemMetrics(76);
        let y = GetSystemMetrics(77);
        let w = GetSystemMetrics(78);
        let h = GetSystemMetrics(79);
        if w >= 2 && h >= 2 {
            return Rect {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            };
        }
        let sw = GetSystemMetrics(0);
        let sh = GetSystemMetrics(1);
        Rect {
            left: 0,
            top: 0,
            right: sw,
            bottom: sh,
        }
    }
}

fn parse_handle(s: &str) -> Option<isize> {
    let hs = s.trim().strip_prefix("0x").or_else(|| s.trim().strip_prefix("0X")).unwrap_or(s.trim());
    if hs.is_empty() {
        return None;
    }
    usize::from_str_radix(hs, 16).ok().filter(|&v| v != 0).map(|v| v as isize)
}

fn force_foreground(hwnd: isize) {
    if hwnd == 0 || is_protected_hwnd(hwnd) {
        return;
    }
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, 9);
        }
        if GetForegroundWindow() == hwnd {
            return;
        }
        let fg = GetForegroundWindow();
        let mut fpid = 0u32;
        let fthread = if fg != 0 {
            GetWindowThreadProcessId(fg, &mut fpid)
        } else {
            0
        };
        let cur = GetCurrentThreadId();
        let attached = fthread != 0 && fthread != cur && AttachThreadInput(cur, fthread, 1) != 0;
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
        if attached {
            AttachThreadInput(cur, fthread, 0);
        }
        thread::sleep(Duration::from_millis(80));
    }
}

fn send_vk(vk: u16, up: bool, ext: bool) {
    unsafe {
        let flags = (if up { 2u32 } else { 0 }) | (if ext { 1u32 } else { 0 });
        let scan = MapVirtualKeyW(vk as u32, 0) as u8;
        keybd_event(vk as u8, scan, flags, 0);
    }
}

fn send_unicode_char(c: u16) {
    let mut a = [INPUT::default(); 2];
    a[0].r#type = INPUT_KEYBOARD;
    a[0].Anonymous = INPUT_0 {
        ki: KEYBDINPUT {
            wVk: VIRTUAL_KEY(0),
            wScan: c,
            dwFlags: KEYEVENTF_UNICODE,
            time: 0,
            dwExtraInfo: 0,
        },
    };
    a[1].r#type = INPUT_KEYBOARD;
    a[1].Anonymous = INPUT_0 {
        ki: KEYBDINPUT {
            wVk: VIRTUAL_KEY(0),
            wScan: c,
            dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
            time: 0,
            dwExtraInfo: 0,
        },
    };
    unsafe {
        SendInput(&a, std::mem::size_of::<INPUT>() as i32);
    }
}

fn key_vk(k: &str) -> u16 {
    match k.to_lowercase().as_str() {
        "enter" => 0x0D,
        "backspace" => 0x08,
        "tab" => 0x09,
        "esc" => 0x1B,
        "space" => 0x20,
        "delete" => 0x2E,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" => 0x21,
        "pagedown" => 0x22,
        s if s.len() == 1 => {
            let c = s.chars().next().unwrap().to_ascii_uppercase();
            if c.is_ascii_alphanumeric() {
                c as u16
            } else {
                0
            }
        }
        _ => 0,
    }
}

fn is_ext_key(k: &str) -> bool {
    matches!(
        k.to_lowercase().as_str(),
        "delete" | "left" | "up" | "right" | "down" | "home" | "end" | "pageup" | "pagedown"
    )
}

fn get<'a>(q: &'a HashMap<String, String>, key: &str) -> &'a str {
    q.get(key).map(|s| s.as_str()).unwrap_or("")
}

pub fn do_input(query: &HashMap<String, String>) -> Result<(), String> {
    // 远程网页注入的键鼠不能算物理唤醒，先打个标记，息屏期间的点亮轮询会跳过
    crate::screen_off::note_synthetic_input();
    let op = get(query, "op");
    let mut target = get(query, "target").to_string();
    if target.is_empty() {
        target = "screen".to_string();
    }
    let mut hstr = get(query, "h").to_string();
    if hstr == "screen" || hstr == "doubao" {
        target = hstr.clone();
        hstr.clear();
    }
    let mut hwnd: isize = 0;
    let rect: Rect;
    if !hstr.is_empty() {
        hwnd = parse_handle(&hstr).ok_or_else(|| "protected or invalid window".to_string())?;
        unsafe {
            if IsWindowVisible(hwnd) == 0 || is_protected_hwnd(hwnd) {
                return Err("protected or invalid window".to_string());
            }
            let mut r = Rect::default();
            if GetWindowRect(hwnd, &mut r) == 0 {
                return Err("window rect failed".to_string());
            }
            rect = r;
        }
    } else if target == "doubao" {
        let wi = find_doubao_window().ok_or_else(|| "doubao not found".to_string())?;
        if is_protected_hwnd(wi.hwnd) {
            return Err("protected or invalid window".to_string());
        }
        hwnd = wi.hwnd;
        rect = Rect {
            left: wi.x,
            top: wi.y,
            right: wi.x + wi.w,
            bottom: wi.y + wi.h,
        };
    } else {
        rect = virtual_screen_rect();
    }
    let rw = rect.width().max(1);
    let rh = rect.height().max(1);

    if matches!(op, "click" | "move" | "wheel") {
        let nx = get(query, "nx").parse::<f64>().unwrap_or(0.5).clamp(0.0, 1.0);
        let ny = get(query, "ny").parse::<f64>().unwrap_or(0.5).clamp(0.0, 1.0);
        let sx = rect.left + (nx * (rw - 1) as f64).round() as i32;
        let sy = rect.top + (ny * (rh - 1) as f64).round() as i32;
        if is_protected_at_point_for_input(sx, sy) {
            return Err("protected screen-off area".to_string());
        }
        if hwnd != 0 {
            force_foreground(hwnd);
        }
        unsafe {
            SetCursorPos(sx, sy);
            if op == "move" {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(25));
            if op == "wheel" {
                let mut delta: i32 = get(query, "delta").parse().unwrap_or(120);
                delta = delta.clamp(-1200, 1200);
                mouse_event(0x0800, 0, 0, delta as u32, 0);
                return Ok(());
            }
            let btn = get(query, "btn");
            let right = btn == "r" || btn == "right";
            mouse_event(if right { 0x0008 } else { 0x0002 }, 0, 0, 0, 0);
            thread::sleep(Duration::from_millis(35));
            mouse_event(if right { 0x0010 } else { 0x0004 }, 0, 0, 0, 0);
        }
        return Ok(());
    }

    if op == "text" {
        if hwnd != 0 {
            force_foreground(hwnd);
        } else if is_protected_for_input(unsafe { GetForegroundWindow() }) {
            return Err("protected foreground window".to_string());
        }
        let txt = get(query, "text");
        if txt.is_empty() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(40));
        for c in txt.chars().take(1500) {
            if c == '\r' {
                continue;
            }
            if c == '\n' {
                send_vk(0x0D, false, false);
                send_vk(0x0D, true, false);
            } else {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    send_unicode_char(*u);
                }
            }
            thread::sleep(Duration::from_millis(8));
        }
        return Ok(());
    }

    if op == "key" {
        if hwnd != 0 {
            force_foreground(hwnd);
        } else if is_protected_for_input(unsafe { GetForegroundWindow() }) {
            return Err("protected foreground window".to_string());
        }
        let key = get(query, "key");
        let vk = key_vk(key);
        if vk == 0 {
            return Err("unknown key".to_string());
        }
        let mods = get(query, "mods").to_lowercase();
        let ctrl = mods.contains("ctrl");
        let shift = mods.contains("shift");
        let alt = mods.contains("alt");
        if ctrl {
            send_vk(0x11, false, false);
        }
        if shift {
            send_vk(0x10, false, false);
        }
        if alt {
            send_vk(0x12, false, false);
        }
        let ext = is_ext_key(key);
        send_vk(vk, false, ext);
        thread::sleep(Duration::from_millis(25));
        send_vk(vk, true, ext);
        if alt {
            send_vk(0x12, true, false);
        }
        if shift {
            send_vk(0x10, true, false);
        }
        if ctrl {
            send_vk(0x11, true, false);
        }
        return Ok(());
    }

    Err("unknown op".to_string())
}

// Keep c_void import used on all toolchains (FFI callbacks use raw pointers).
#[allow(dead_code)]
fn _type_check(_: *mut c_void) {}

#[allow(dead_code)]
fn _unused_wide(s: &[u16]) -> String {
    wide_string(s)
}

