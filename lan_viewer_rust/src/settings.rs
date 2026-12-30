//! 息看设置窗口（原生 Win32，不用网页）
//!
//! 左侧自绘分类导航，右侧配置项，底部保存/取消。
//! 只读写 config.rs 的同一份配置；保存后热键与唤醒行为立即生效，端口与画质提示重启。

use crate::config;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;

const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_PAINT: u32 = 0x000F;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_COMMAND: u32 = 0x0111;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_CTLCOLORSTATIC: u32 = 0x0138;
const WM_CTLCOLORBTN: u32 = 0x0135;
const WM_CTLCOLOREDIT: u32 = 0x0133;
const WM_CTLCOLORLISTBOX: u32 = 0x0134;
const WM_SETFONT: u32 = 0x0030;
const WM_DRAWITEM: u32 = 0x002B;
const WM_SIZE: u32 = 0x0005;
const WM_DPICHANGED: u32 = 0x02E0;
/// 显示器恢复后由 screen_off 投递，请求按当前 DPI 重排窗口（防系统把窗口缩掉）
pub const WM_APP_RENORMALIZE: u32 = 0x8000 + 21;

const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;

const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_CLIPCHILDREN: u32 = 0x0200_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_POPUP: u32 = 0x8000_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const WS_MINIMIZEBOX: u32 = 0x0002_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const ES_AUTOHSCROLL: u32 = 0x0080;
const ES_NUMBER: u32 = 0x2000;
const WS_BORDER: u32 = 0x0080_0000;
const EM_SETMARGINS: u32 = 0x00D3;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_OWNERDRAW: u32 = 0x000B;
const CBS_DROPDOWNLIST: u32 = 0x0003;
const SS_LEFT: u32 = 0x0000;

const SW_HIDE: i32 = 0;
const SW_SHOW: i32 = 5;
const SW_SHOWNORMAL: i32 = 1;

const TRANSPARENT: i32 = 1;
const DT_CENTER: u32 = 0x0001;
const DT_VCENTER: u32 = 0x0004;
const DT_SINGLELINE: u32 = 0x0020;
const DT_NOPREFIX: u32 = 0x0800;

const ID_SAVE: usize = 1;
const ID_CANCEL: usize = 2;
const ID_OPEN_DIR: usize = 10;
const ID_OPEN_LOG: usize = 11;

const CLR_BG: u32 = 0x00F7F8FA;
const CLR_NAV: u32 = 0x00F5F6F8;
const CLR_WHITE: u32 = 0x00FF_FFFF;
const CLR_TEXT: u32 = 0x001F2329;
const CLR_TEXT2: u32 = 0x008A9099;
const CLR_GREEN: u32 = 0x005A8E1E;
const CLR_GREEN_TXT: u32 = 0x00436B0F;
const CLR_MINT: u32 = 0x00EFF6E8;
const CLR_LINE: u32 = 0x00E8EAED;

const WIN_W: i32 = 940;
const WIN_H: i32 = 640;
const TOP: i32 = 60;
const NAV_W: i32 = 200;
const BOTTOM: i32 = 72;
const ROW_H: i32 = 82;
const PAD: i32 = 32;
const PAGE_BOTTOM: usize = 9; // 常显（底部按钮与状态行）

const NAV_ITEMS: [&str; 5] = ["常规", "息屏", "看屏", "安全", "关于"];

/// 全局 DPI 缩放（千分比）：125% 屏幕下为 1250，布局与字体统一按它放大，
/// 避免客户区比绘制范围大、右侧露黑边，也避免字太小。
static SCALE: AtomicI32 = AtomicI32::new(1000);
/// 正在按新 DPI 重排，避免 WM_SIZE 校验递归
static REORDERING: AtomicBool = AtomicBool::new(false);

/// 控件创建时的逻辑布局，DPI 变化或窗口被系统改动后按它重排
#[derive(Clone, Copy)]
struct CtlLay {
    hwnd: isize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    font: isize,
}

fn layout() -> &'static Mutex<Vec<CtlLay>> {
    static S: OnceLock<Mutex<Vec<CtlLay>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

/// 已创建字体的 (句柄, 逻辑字号, 字重)，DPI 变化时按同一份规格重建
fn font_map() -> &'static Mutex<Vec<(isize, i32, i32)>> {
    static S: OnceLock<Mutex<Vec<(isize, i32, i32)>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

fn sc(v: i32) -> i32 {
    let s = SCALE.load(Ordering::Relaxed);
    ((v as i64 * s as i64) / 1000) as i32
}

fn R(l: i32, t: i32, r: i32, b: i32) -> Rect {
    Rect {
        left: sc(l),
        top: sc(t),
        right: sc(r),
        bottom: sc(b),
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: [i32; 2],
}

#[repr(C)]
struct PaintStruct {
    hdc: isize,
    erase: i32,
    rc_paint: Rect,
    restore: i32,
    inc_update: i32,
    reserved: [u8; 32],
}

#[repr(C)]
struct WndClassW {
    style: u32,
    lpfn_wnd_proc: Option<unsafe extern "system" fn(isize, u32, usize, isize) -> isize>,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: isize,
    h_icon: isize,
    h_cursor: isize,
    h_br_background: isize,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
}

#[repr(C)]
struct DrawItemStruct {
    ctl_type: u32,
    ctl_id: u32,
    item_id: u32,
    item_action: u32,
    item_state: u32,
    hwnd_item: isize,
    hdc: isize,
    rc_item: Rect,
    item_data: usize,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassW(wc: *const WndClassW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class: *const u16,
        name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: isize,
        menu: isize,
        inst: isize,
        param: *mut c_void,
    ) -> isize;
    fn DefWindowProcW(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
    fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    fn UpdateWindow(hwnd: isize);
    fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn PostQuitMessage(code: i32);
    fn DestroyWindow(hwnd: isize) -> i32;
    fn SendMessageW(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
    fn GetWindowTextW(hwnd: isize, buf: *mut u16, max: i32) -> i32;
    fn InvalidateRect(hwnd: isize, rect: *const Rect, erase: i32) -> i32;
    fn BeginPaint(hwnd: isize, ps: *mut PaintStruct) -> isize;
    fn EndPaint(hwnd: isize, ps: *const PaintStruct) -> i32;
    fn FillRect(hdc: isize, rect: *const Rect, brush: isize) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn SetForegroundWindow(hwnd: isize) -> i32;
    fn IsWindow(hwnd: isize) -> i32;
    fn SetWindowTextW(hwnd: isize, text: *const u16) -> i32;
    fn SetProcessDPIAware() -> i32;
    fn AdjustWindowRectEx(rect: *mut Rect, style: u32, menu: i32, ex_style: u32) -> i32;
    fn LoadCursorW(inst: isize, name: *const u16) -> isize;
    fn SetCursor(cur: isize) -> isize;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateSolidBrush(color: u32) -> isize;
    fn CreatePen(style: u32, width: i32, color: u32) -> isize;
    fn CreateFontW(
        h: i32,
        w: i32,
        esc: i32,
        orient: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strike: u32,
        charset: u32,
        out_prec: u32,
        clip_prec: u32,
        quality: u32,
        pitch: u32,
        face: *const u16,
    ) -> isize;
    fn SelectObject(hdc: isize, obj: isize) -> isize;
    fn DeleteObject(obj: isize) -> i32;
    fn SetBkMode(hdc: isize, mode: i32) -> i32;
    fn SetBkColor(hdc: isize, color: u32) -> u32;
    fn SetTextColor(hdc: isize, color: u32) -> u32;
    fn TextOutW(hdc: isize, x: i32, y: i32, text: *const u16, len: i32) -> i32;
    fn DrawTextW(hdc: isize, text: *const u16, len: i32, rect: *mut Rect, flags: u32) -> i32;
    fn RoundRect(hdc: isize, l: i32, t: i32, r: i32, b: i32, ew: i32, eh: i32) -> i32;
    fn GetStockObject(index: i32) -> isize;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> isize;
    fn GetLastError() -> u32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDC(hwnd: isize) -> isize;
    fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
    fn ReleaseCapture() -> i32;
    fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    fn PostMessageW(hwnd: isize, msg: u32, wp: usize, lp: isize) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn GetDeviceCaps(hdc: isize, index: i32) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> isize;
    fn GetProcAddress(h: isize, name: *const u8) -> isize;
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        hwnd: isize,
        op: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
    ) -> isize;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct Ui {
    page: usize,
    ctl: Vec<(isize, usize)>,
    font_title: isize,
    font_body: isize,
    font_hint: isize,
    font_nav: isize,
    font_nav_sel: isize,
    brush_white: isize,
    brush_bg: isize,
    brush_nav: isize,
    brush_mint: isize,
    brush_green: isize,
    pen_green: isize,
    pen_line: isize,
    brush_line: isize,
    chk_autostart: isize,
    chk_open_settings: isize,
    chk_ctrl: isize,
    chk_alt: isize,
    chk_shift: isize,
    chk_win: isize,
    ed_key: isize,
    chk_phys_wake: isize,
    chk_req_login: isize,
    cb_quality: isize,
    chk_remote_input: isize,
    ed_port: isize,
    chk_shadow: isize,
    status: isize,
}

fn ui() -> &'static Mutex<Option<Ui>> {
    static S: OnceLock<Mutex<Option<Ui>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(None))
}

fn hwnd_slot() -> &'static Mutex<isize> {
    static S: OnceLock<Mutex<isize>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(0))
}

fn current_hwnd() -> isize {
    *hwnd_slot().lock().unwrap_or_else(|p| p.into_inner())
}

unsafe fn mk_font(size: i32, weight: i32) -> isize {
    let face = wide("Microsoft YaHei UI");
    let h = unsafe {
        CreateFontW(-sc(size), 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr())
    };
    if h != 0 {
        if let Ok(mut m) = font_map().lock() {
            m.push((h, size, weight));
        }
    }
    h
}

/// 读取主屏当前 DPI（缩放百分比对应千分比）
unsafe fn current_scale() -> i32 {
    let dpi = unsafe {
        let dc = GetDC(0);
        let d = if dc != 0 { GetDeviceCaps(dc, 88) } else { 96 };
        if dc != 0 {
            ReleaseDC(0, dc);
        }
        if d <= 0 {
            96
        } else {
            d
        }
    };
    (((dpi as i64 * 1000) / 96) as i32).clamp(1000, 3000)
}

/// 按新缩放重设窗口尺寸、控件位置与字体。
/// 息屏期间虚拟显示器接管（DPI 96），点亮回来后系统会把窗口缩成未缩放尺寸，
/// 这里统一纠正，避免勾选框/保存按钮/标题栏按钮被挤出窗口。
pub fn relayout(new_scale: i32) {
    let new_scale = new_scale.clamp(1000, 3000);
    let old_scale = SCALE.load(Ordering::Relaxed);
    let hwnd = current_hwnd();
    if hwnd == 0 || unsafe { IsWindow(hwnd) } == 0 {
        SCALE.store(new_scale, Ordering::Relaxed);
        return;
    }
    SCALE.store(new_scale, Ordering::Relaxed);
    REORDERING.store(true, Ordering::Relaxed);
    unsafe {
        SetWindowPos(
            hwnd,
            0,
            0,
            0,
            sc(WIN_W),
            sc(WIN_H),
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    // 缩放变了才重建字体（同缩放只纠正尺寸，避免频繁删建 GDI 对象）
    let mut remap: Vec<(isize, isize)> = Vec::new();
    if new_scale != old_scale {
        let olds: Vec<(isize, i32, i32)> = {
            let m = font_map().lock().unwrap_or_else(|p| p.into_inner());
            m.clone()
        };
        for (hf, size, weight) in olds {
            let nf = unsafe { mk_font(size, weight) };
            if nf != 0 && nf != hf {
                remap.push((hf, nf));
            }
        }
        {
            let mut g = ui().lock().unwrap_or_else(|p| p.into_inner());
            if let Some(u) = g.as_mut() {
                let fix = |f: isize| -> isize {
                    remap.iter().find(|(o, _)| *o == f).map(|(_, n)| *n).unwrap_or(f)
                };
                u.font_title = fix(u.font_title);
                u.font_body = fix(u.font_body);
                u.font_hint = fix(u.font_hint);
                u.font_nav = fix(u.font_nav);
                u.font_nav_sel = fix(u.font_nav_sel);
            }
        }
    }
    let lays: Vec<CtlLay> = {
        let l = layout().lock().unwrap_or_else(|p| p.into_inner());
        l.clone()
    };
    for c in lays.iter() {
        let nf = remap
            .iter()
            .find(|(o, _)| *o == c.font)
            .map(|(_, n)| *n)
            .unwrap_or(c.font);
        unsafe {
            SetWindowPos(
                c.hwnd,
                0,
                sc(c.x),
                sc(c.y),
                sc(c.w),
                sc(c.h),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if nf != 0 && nf != c.font {
                SendMessageW(c.hwnd, WM_SETFONT, nf as usize, 1);
            }
        }
    }
    if !remap.is_empty() {
        for (of, _) in remap.iter() {
            unsafe { DeleteObject(*of) };
        }
        if let Ok(mut m) = font_map().lock() {
            m.retain(|(hf, _, _)| !remap.iter().any(|(o, _)| o == hf));
        }
        let mut l = layout().lock().unwrap_or_else(|p| p.into_inner());
        for c in l.iter_mut() {
            if let Some((_, n)) = remap.iter().find(|(o, _)| *o == c.font) {
                c.font = *n;
            }
        }
    }
    unsafe { InvalidateRect(hwnd, std::ptr::null(), 1) };
    REORDERING.store(false, Ordering::Relaxed);
    crate::screen_off::logf(&format!(
        "SETTINGS_RELAYOUT old={} new={} size={}x{} ctl={}",
        old_scale,
        new_scale,
        sc(WIN_W),
        sc(WIN_H),
        lays.len()
    ));
}

/// 显示器恢复后调用：按当前 DPI 重新对齐（跨线程走消息，不直接动窗口）
pub fn renormalize() {
    let h = current_hwnd();
    if h != 0 && unsafe { IsWindow(h) } != 0 {
        unsafe { PostMessageW(h, WM_APP_RENORMALIZE, 0, 0) };
    }
}

unsafe fn text(hdc: isize, font: isize, color: u32, x: i32, y: i32, s: &str) {
    unsafe {
        SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        let w = wide(s);
        TextOutW(hdc, sc(x), sc(y), w.as_ptr(), (w.len() - 1) as i32);
    }
}

unsafe fn text_center(hdc: isize, font: isize, color: u32, mut rc: Rect, s: &str) {
    unsafe {
        SelectObject(hdc, font);
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        let w = wide(s);
        DrawTextW(
            hdc,
            w.as_ptr(),
            (w.len() - 1) as i32,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }
}

unsafe fn fill(hdc: isize, rc: Rect, brush: isize) {
    unsafe {
        FillRect(hdc, &rc, brush);
    }
}

fn row_y(i: i32) -> i32 {
    TOP + 24 + i * ROW_H
}

struct Builder {
    hwnd: isize,
    inst: isize,
    ctl: Vec<(isize, usize)>,
}

impl Builder {
    unsafe fn raw(
        &mut self,
        class: &str,
        label: &str,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        id: usize,
        font: isize,
        page: usize,
    ) -> isize {
        let cls = wide(class);
        let txt = wide(label);
        let lay_h = h;
        let h = unsafe {
            CreateWindowExW(
                0,
                cls.as_ptr(),
                txt.as_ptr(),
                style,
                sc(x),
                sc(y),
                sc(w),
                sc(h),
                self.hwnd,
                id as isize,
                self.inst,
                std::ptr::null_mut(),
            )
        };
        if h != 0 && font != 0 {
            unsafe { SendMessageW(h, WM_SETFONT, font as usize, 1) };
        }
        if h != 0 {
            if let Ok(mut l) = layout().lock() {
                l.push(CtlLay {
                    hwnd: h,
                    x,
                    y,
                    w,
                    h: lay_h,
                    font,
                });
            }
        }
        self.ctl.push((h, page));
        h
    }

    unsafe fn label(&mut self, s: &str, x: i32, y: i32, w: i32, h: i32, font: isize, page: usize) -> isize {
        unsafe {
            self.raw("STATIC", s, WS_CHILD | WS_VISIBLE | SS_LEFT, x, y, w, h, 0, font, page)
        }
    }

    unsafe fn check(&mut self, s: &str, x: i32, y: i32, w: i32, font: isize, page: usize, on: bool) -> isize {
        let h = unsafe {
            self.raw(
                "BUTTON",
                s,
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_AUTOCHECKBOX,
                x,
                y,
                w,
                28,
                0,
                font,
                page,
            )
        };
        if on {
            unsafe { SendMessageW(h, BM_SETCHECK, BST_CHECKED, 0) };
        }
        h
    }

    unsafe fn edit(&mut self, x: i32, y: i32, w: i32, value: &str, numeric: bool, font: isize, page: usize) -> isize {
        let mut style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL | WS_BORDER;
        if numeric {
            style |= ES_NUMBER;
        }
        let h = unsafe { self.raw("EDIT", value, style, x, y, w, 28, 0, font, page) };
        // 左右留 8px 内边距，文字不贴边框
        unsafe { SendMessageW(h, EM_SETMARGINS, 0x0001 | 0x0002, 8 | (8 << 16)) };
        h
    }

    unsafe fn combo(&mut self, items: &[&str], x: i32, y: i32, w: i32, sel: usize, font: isize, page: usize) -> isize {
        let h = unsafe {
            self.raw(
                "COMBOBOX",
                "",
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | CBS_DROPDOWNLIST,
                x,
                y,
                w,
                220,
                0,
                font,
                page,
            )
        };
        for it in items {
            let s = wide(it);
            unsafe { SendMessageW(h, CB_ADDSTRING, 0, s.as_ptr() as isize) };
        }
        unsafe { SendMessageW(h, CB_SETCURSEL, sel, 0) };
        h
    }

    unsafe fn button(&mut self, s: &str, x: i32, y: i32, w: i32, h: i32, id: usize, font: isize, page: usize) -> isize {
        unsafe {
            self.raw(
                "BUTTON",
                s,
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW,
                x,
                y,
                w,
                h,
                id,
                font,
                page,
            )
        }
    }
}

fn apply_page(page: usize) {
    let ctl = {
        let g = ui().lock().unwrap_or_else(|p| p.into_inner());
        match g.as_ref() {
            Some(u) => u.ctl.clone(),
            None => return,
        }
    };
    for (h, p) in ctl {
        if h == 0 {
            continue;
        }
        let visible = p == page || p == PAGE_BOTTOM;
        unsafe { ShowWindow(h, if visible { SW_SHOW } else { SW_HIDE }) };
    }
}

unsafe fn build_ui(hwnd: isize, inst: isize) -> Ui {
    let cfg = config::get();
    let f_title = unsafe { mk_font(20, 700) };
    let f_body = unsafe { mk_font(14, 400) };
    let f_hint = unsafe { mk_font(12, 400) };
    let f_nav = unsafe { mk_font(14, 400) };
    let f_nav_sel = unsafe { mk_font(14, 700) };

    let cx = NAV_W + PAD;
    let cw = WIN_W - NAV_W - PAD * 2;
    let right = WIN_W - PAD;

    let mut b = Builder {
        hwnd,
        inst,
        ctl: Vec::new(),
    };

    // ---------------- 常规 (page 0) ----------------
    let y0 = row_y(0);
    unsafe {
        b.label("开机自动启动", cx, y0, cw - 160, 22, f_body, 0);
        b.label("登录 Windows 后自动在后台运行，只出托盘图标", cx, y0 + 26, cw - 160, 20, f_hint, 0);
    }
    let chk_autostart = unsafe { b.check("启用", right - 120, y0, 120, f_body, 0, cfg.autostart) };

    let y1 = row_y(1);
    unsafe {
        b.label("双击桌面图标时打开设置", cx, y1, cw - 160, 22, f_body, 0);
        b.label("不勾选（默认）：双击只启动服务并显示托盘图标", cx, y1 + 26, cw - 160, 20, f_hint, 0);
    }
    let chk_open_settings = unsafe { b.check("启用", right - 120, y1, 120, f_body, 0, cfg.open_settings_on_launch) };

    let y2 = row_y(2);
    unsafe {
        b.label("配置与日志目录", cx, y2, cw - 200, 22, f_body, 0);
        b.label("config.json 可直接编辑，改完重启息看生效", cx, y2 + 26, cw - 200, 20, f_hint, 0);
        b.button("打开目录", right - 120, y2 - 8, 120, 44, ID_OPEN_DIR, f_body, 0);
    }

    // ---------------- 息屏 (page 1) ----------------
    let y0 = row_y(0);
    unsafe {
        b.label("息屏快捷键", cx, y0, cw - 420, 22, f_body, 1);
        b.label(&format!("当前 {}", cfg.hotkey.label()), cx, y0 + 26, cw - 420, 20, f_hint, 1);
    }
    let bx = right - 344;
    let chk_ctrl = unsafe { b.check("Ctrl", bx, y0 + 2, 62, f_body, 1, cfg.hotkey.ctrl) };
    let chk_alt = unsafe { b.check("Alt", bx + 66, y0 + 2, 54, f_body, 1, cfg.hotkey.alt) };
    let chk_shift = unsafe { b.check("Shift", bx + 124, y0 + 2, 66, f_body, 1, cfg.hotkey.shift) };
    let chk_win = unsafe { b.check("Win", bx + 194, y0 + 2, 60, f_body, 1, cfg.hotkey.win) };
    let ed_key = unsafe { b.edit(bx + 258, y0 + 2, 56, &cfg.hotkey.key, false, f_body, 1) };

    let y1 = row_y(1);
    unsafe {
        b.label("允许鼠标、电源键、开盖等方式唤醒屏幕", cx, y1, cw - 160, 22, f_body, 1);
        b.label("不勾选（默认）时只有键盘能唤醒，动鼠标不会点亮屏幕；勾选后键鼠与其他物理唤醒都生效", cx, y1 + 26, cw - 160, 20, f_hint, 1);
    }
    let chk_phys_wake = unsafe { b.check("启用", right - 120, y1, 120, f_body, 1, cfg.allow_physical_wake) };

    let y2 = row_y(2);
    unsafe {
        b.label("点亮屏幕后需要登录", cx, y2, cw - 160, 22, f_body, 1);
        b.label("不勾选（默认）点亮后直接回到桌面；勾选则显示锁屏，需输入 Windows 密码", cx, y2 + 26, cw - 160, 20, f_hint, 1);
    }
    let chk_req_login = unsafe { b.check("启用", right - 120, y2, 120, f_body, 1, cfg.require_login_on_wake) };

    // 其余两行放在同一页下方，作为说明
    unsafe {
        b.label(
            "提示：息屏只关闭物理显示器，桌面与看屏服务继续运行；点亮时按配置决定是否锁屏。",
            cx,
            y2 + 62,
            cw,
            40,
            f_hint,
            1,
        );
    }

    // ---------------- 看屏 (page 2) ----------------
    let y0 = row_y(0);
    unsafe {
        b.label("画质档位", cx, y0, cw - 220, 22, f_body, 2);
        b.label("流畅 960 宽 · 标准 1440 宽 · 高清 1920 宽，改动重启后生效", cx, y0 + 26, cw - 220, 20, f_hint, 2);
    }
    let cb_quality = unsafe { b.combo(&["流畅", "标准", "高清"], right - 160, y0, 160, cfg.quality as usize, f_body, 2) };

    let y1 = row_y(1);
    unsafe {
        b.label("允许局域网控制键鼠", cx, y1, cw - 160, 22, f_body, 2);
        b.label("默认关闭，只能看看屏画面；开启后同网段设备可在看屏页面操作这台电脑", cx, y1 + 26, cw - 160, 20, f_hint, 2);
    }
    let chk_remote_input = unsafe { b.check("启用", right - 120, y1, 120, f_body, 2, cfg.allow_remote_input) };

    let y2 = row_y(2);
    unsafe {
        b.label("服务端口", cx, y2, cw - 220, 22, f_body, 2);
        b.label("默认 9000，被占用时改成 9001 等，改动重启后生效", cx, y2 + 26, cw - 220, 20, f_hint, 2);
    }
    let ed_port = unsafe { b.edit(right - 120, y2, 120, &cfg.port.to_string(), true, f_body, 2) };

    // ---------------- 安全 (page 3) ----------------
    let y0 = row_y(0);
    unsafe {
        b.label("影子会话自动登出", cx, y0, cw - 160, 22, f_body, 3);
        b.label("检测到远程桌面类工具接管这台电脑时，自动登出可疑会话", cx, y0 + 26, cw - 160, 20, f_hint, 3);
    }
    let chk_shadow = unsafe { b.check("启用", right - 120, y0, 120, f_body, 3, cfg.shadow_logoff) };

    let y1 = row_y(1);
    unsafe {
        b.label("运行日志", cx, y1, cw - 200, 22, f_body, 3);
        b.label("记录启动、热键、息屏与唤醒结果，排障时看这里", cx, y1 + 26, cw - 200, 20, f_hint, 3);
        b.button("打开日志", right - 120, y1 - 8, 120, 44, ID_OPEN_LOG, f_body, 3);
    }

    // ---------------- 关于 (page 4) ----------------
    let y = row_y(0) - 8;
    unsafe {
        b.label("息看 · 局域网看屏 + 一键息屏", cx, y, cw, 28, f_title, 4);
        b.label(&format!("版本 {}", crate::VERSION), cx, y + 36, cw, 22, f_body, 4);
        b.label(
            &format!("服务地址 http://127.0.0.1:{}/   仅局域网内可访问", cfg.port),
            cx,
            y + 64,
            cw,
            22,
            f_hint,
            4,
        );
        b.label(
            &format!("息屏快捷键 {}   托盘左键切换，右键出菜单", cfg.hotkey.label()),
            cx,
            y + 90,
            cw,
            22,
            f_hint,
            4,
        );
        b.label(
            "息屏原理：把物理显示器切到独立虚拟显示驱动，物理屏断电但桌面继续运行，看屏服务不受影响。",
            cx,
            y + 126,
            cw,
            44,
            f_hint,
            4,
        );
        b.label(
            "点亮屏幕默认直接回到桌面；需要锁屏时，在「息屏」页勾选「点亮屏幕后需要登录」。",
            cx,
            y + 178,
            cw,
            44,
            f_hint,
            4,
        );
    }

    // ---------------- 底部按钮（常显） ----------------
    let by = WIN_H - BOTTOM + (BOTTOM - 44) / 2;
    unsafe {
        b.button("保存", WIN_W - PAD - 120 - 12 - 104, by, 120, 44, ID_SAVE, f_body, PAGE_BOTTOM);
        b.button("取消", WIN_W - PAD - 104, by, 104, 44, ID_CANCEL, f_body, PAGE_BOTTOM);
    }
    // 底部状态行：保存结果与“需重启生效”提示写在这里，不弹模态框
    let status = unsafe {
        b.label("", PAD, WIN_H - BOTTOM + 28, WIN_W - PAD - 260 - PAD, 20, f_hint, PAGE_BOTTOM)
    };

    Ui {
        page: 0,
        ctl: b.ctl,
        font_title: f_title,
        font_body: f_body,
        font_hint: f_hint,
        font_nav: f_nav,
        font_nav_sel: f_nav_sel,
        brush_white: unsafe { CreateSolidBrush(CLR_WHITE) },
        brush_bg: unsafe { CreateSolidBrush(CLR_BG) },
        brush_nav: unsafe { CreateSolidBrush(CLR_NAV) },
        brush_mint: unsafe { CreateSolidBrush(CLR_MINT) },
        brush_green: unsafe { CreateSolidBrush(CLR_GREEN) },
        pen_green: unsafe { CreatePen(0, 1, CLR_GREEN) },
        pen_line: unsafe { CreatePen(0, 1, CLR_LINE) },
        brush_line: unsafe { CreateSolidBrush(CLR_LINE) },
        chk_autostart,
        chk_open_settings,
        chk_ctrl,
        chk_alt,
        chk_shift,
        chk_win,
        ed_key,
        chk_phys_wake,
        chk_req_login,
        cb_quality,
        chk_remote_input,
        ed_port,
            chk_shadow,
        status,
    }
}

unsafe fn paint_all(hdc: isize, u: &Ui) {
    unsafe {
        // 整窗底
        fill(hdc, R(0, 0, WIN_W, WIN_H), u.brush_bg);
        // 自绘标题条（无系统标题栏，故不显示任何程序图标）
        fill(hdc, R(0, 0, WIN_W, TOP), u.brush_white);
        text(hdc, u.font_title, CLR_TEXT, PAD, 16, "息看");
        text(hdc, u.font_hint, CLR_TEXT2, PAD + 62, 24, "局域网看屏 · 一键息屏");
        // 标题条右侧：最小化、关闭（44x44 热区，与正文同色系）
        text_center(hdc, u.font_body, CLR_TEXT2, R(WIN_W - 100, 8, WIN_W - 56, 52), "—");
        text_center(hdc, u.font_body, CLR_TEXT2, R(WIN_W - 52, 8, WIN_W - 8, 52), "×");
        fill(hdc, R(0, TOP, WIN_W, TOP + 1), u.brush_line);

        // 左侧导航
        fill(hdc, R(0, TOP, NAV_W, WIN_H - BOTTOM), u.brush_nav);
        for (i, name) in NAV_ITEMS.iter().enumerate() {
            let y = TOP + 16 + (i as i32) * 48;
            let item = Rect {
                left: 12,
                top: y,
                right: NAV_W - 12,
                bottom: y + 40,
            };
            if i == u.page {
                let ob = SelectObject(hdc, u.brush_white);
                let op = SelectObject(hdc, GetStockObject(8)); // NULL_PEN
                RoundRect(
                    hdc,
                    sc(item.left),
                    sc(item.top),
                    sc(item.right),
                    sc(item.bottom),
                    sc(10),
                    sc(10),
                );
                SelectObject(hdc, op);
                SelectObject(hdc, ob);
                fill(
                    hdc,
                    R(item.left + 8, item.top + 12, item.left + 11, item.bottom - 12),
                    u.brush_green,
                );
                text(hdc, u.font_nav_sel, CLR_TEXT, item.left + 22, item.top + 10, name);
            } else {
                text(hdc, u.font_nav, CLR_TEXT2, item.left + 22, item.top + 10, name);
            }
        }

        // 内容区白底（页标题由左侧导航选中态表达，不再重复）
        fill(hdc, R(NAV_W, TOP, WIN_W, WIN_H - BOTTOM), u.brush_white);

        // 底部操作条
        fill(hdc, R(0, WIN_H - BOTTOM, WIN_W, WIN_H), u.brush_white);
        fill(hdc, R(0, WIN_H - BOTTOM, WIN_W, WIN_H - BOTTOM + 1), u.brush_line);

        // 窗口外框 1px 细边（Win11 走 DWM 圆角，这里只补描边）
        fill(hdc, R(0, 0, WIN_W, 1), u.brush_line);
        fill(hdc, R(0, WIN_H - 1, WIN_W, WIN_H), u.brush_line);
        fill(hdc, R(0, 0, 1, WIN_H), u.brush_line);
        fill(hdc, R(WIN_W - 1, 0, WIN_W, WIN_H), u.brush_line);
    }
}

unsafe fn read_text(hwnd: isize) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

unsafe fn checked(hwnd: isize) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, 0, 0) as usize == BST_CHECKED }
}

struct Form {
    autostart: bool,
    open_settings: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    key: String,
    phys_wake: bool,
    req_login: bool,
    quality: usize,
    remote_input: bool,
    port: String,
    shadow: bool,
}

unsafe fn read_form() -> Option<Form> {
    let g = ui().lock().unwrap_or_else(|p| p.into_inner());
    let u = g.as_ref()?;
    unsafe {
        let key_txt = read_text(u.ed_key);
        let port_txt = read_text(u.ed_port);
        crate::screen_off::logf(&format!(
            "READ_FORM key_hwnd={} key='{}' port_hwnd={} port='{}'",
            u.ed_key, key_txt, u.ed_port, port_txt
        ));
        Some(Form {
            autostart: checked(u.chk_autostart),
            open_settings: checked(u.chk_open_settings),
            ctrl: checked(u.chk_ctrl),
            alt: checked(u.chk_alt),
            shift: checked(u.chk_shift),
            win: checked(u.chk_win),
            key: read_text(u.ed_key),
            phys_wake: checked(u.chk_phys_wake),
            req_login: checked(u.chk_req_login),
            quality: SendMessageW(u.cb_quality, CB_GETCURSEL, 0, 0).max(0) as usize,
            remote_input: checked(u.chk_remote_input),
            port: read_text(u.ed_port),
            shadow: checked(u.chk_shadow),
        })
    }
}

unsafe fn save_form() -> Result<String, String> {
    let Some(form) = (unsafe { read_form() }) else {
        return Err("表单读取失败".to_string());
    };
    let old = config::get();
    let mut cfg = old.clone();
    cfg.autostart = form.autostart;
    cfg.open_settings_on_launch = form.open_settings;
    cfg.hotkey.ctrl = form.ctrl;
    cfg.hotkey.alt = form.alt;
    cfg.hotkey.shift = form.shift;
    cfg.hotkey.win = form.win;
    cfg.hotkey.key = form.key.trim().to_uppercase();
    cfg.allow_physical_wake = form.phys_wake;
    cfg.require_login_on_wake = form.req_login;
    cfg.quality = form.quality.min(2) as u8;
    cfg.allow_remote_input = form.remote_input;
    cfg.shadow_logoff = form.shadow;
    if let Ok(p) = form.port.trim().parse::<u16>() {
        cfg.port = p;
    }
    cfg.sanitize();
    if !cfg.hotkey.is_valid() {
        return Err("快捷键至少要有一个修饰键（Ctrl/Alt/Shift/Win）加一个字母或数字".to_string());
    }
    let saved = config::set(cfg.clone());
    let auto_ok = config::set_autostart(cfg.autostart);
    crate::screen_off::reload_hotkey();

    let mut notes: Vec<String> = Vec::new();
    if cfg.port != old.port {
        notes.push(format!("服务端口 {} → {}，重启息看后生效", old.port, cfg.port));
    }
    if cfg.quality != old.quality {
        notes.push("画质档位已保存，重启息看后生效".to_string());
    }
    if cfg.allow_remote_input != old.allow_remote_input {
        notes.push("键鼠控制开关已保存，重启息看后生效".to_string());
    }
    if cfg.autostart != old.autostart && !auto_ok {
        notes.push("开机自启写入注册表失败，请用管理员身份运行后重试".to_string());
    }
    if !saved {
        notes.push("配置写入文件失败，改动只在本次运行内有效".to_string());
    }
    if notes.is_empty() {
        notes.push("设置已保存".to_string());
    }
    crate::screen_off::logf(&format!("SETTINGS_SAVED {}", notes.join(" | ")));
    Ok(notes.join("；"))
}

unsafe fn do_save() {
    match save_form() {
        Ok(msg) => set_status(&msg),
        Err(e) => set_status(&format!("{e}，未保存")),
    }
}

unsafe fn set_status(msg: &str) {
    let h = {
        let g = ui().lock().unwrap_or_else(|p| p.into_inner());
        match g.as_ref() {
            Some(u) => u.status,
            None => 0,
        }
    };
    if h != 0 {
        let w = wide(msg);
        unsafe { SetWindowTextW(h, w.as_ptr()) };
    }
}

unsafe extern "system" fn wnd_proc(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize {
    unsafe {
        match msg {
            WM_SIZE => {
                // 最小化时客户区为 0，不做纠正，否则无法最小化
                if wp == 1 {
                    return 0;
                }
                let cw = (lp & 0xFFFF) as i32;
                let ch = ((lp >> 16) & 0xFFFF) as i32;
                let tw = sc(WIN_W);
                let th = sc(WIN_H);
                if !REORDERING.load(Ordering::Relaxed) && (cw != tw || ch != th) {
                    crate::screen_off::logf(&format!(
                        "SETTINGS_SIZE_FIX got={}x{} want={}x{}",
                        cw, ch, tw, th
                    ));
                    REORDERING.store(true, Ordering::Relaxed);
                    SetWindowPos(hwnd, 0, 0, 0, tw, th, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
                    REORDERING.store(false, Ordering::Relaxed);
                }
                0
            }
            WM_DPICHANGED => {
                let dpi = (wp & 0xFFFF) as i32;
                let ns = (((dpi as i64 * 1000) / 96) as i32).clamp(1000, 3000);
                crate::screen_off::logf(&format!("SETTINGS_DPICHANGED dpi={dpi} scale={ns}"));
                relayout(ns);
                0
            }
            WM_APP_RENORMALIZE => {
                let ns = current_scale();
                relayout(ns);
                0
            }
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                let mut ps: PaintStruct = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                {
                    let g = ui().lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(u) = g.as_ref() {
                        paint_all(hdc, u);
                    }
                }
                EndPaint(hwnd, &ps);
                0
            }
            WM_LBUTTONDOWN => {
                let px = (lp & 0xFFFF) as i16 as i32;
                let py = ((lp >> 16) & 0xFFFF) as i16 as i32;
                let s = SCALE.load(Ordering::Relaxed).max(1);
                let x = ((px as i64 * 1000) / s as i64) as i32;
                let y = ((py as i64 * 1000) / s as i64) as i32;
                // 自绘标题条：右侧关闭/最小化，其余区域拖动窗口
                if y < TOP {
                    if x >= WIN_W - 52 {
                        DestroyWindow(hwnd);
                        return 0;
                    }
                    if x >= WIN_W - 100 {
                        ShowWindow(hwnd, 6); // SW_MINIMIZE
                        return 0;
                    }
                    ReleaseCapture();
                    SendMessageW(hwnd, 0x00A1, 2, 0); // WM_NCLBUTTONDOWN / HTCAPTION
                    return 0;
                }
                if x < NAV_W && y > TOP + 8 && y < WIN_H - BOTTOM {
                    let idx = ((y - TOP - 16) / 48) as usize;
                    if idx < NAV_ITEMS.len() {
                        {
                            let mut g = ui().lock().unwrap_or_else(|p| p.into_inner());
                            if let Some(u) = g.as_mut() {
                                u.page = idx;
                            }
                        }
                        apply_page(idx);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
                0
            }
            WM_DRAWITEM => {
                let dis = &*(lp as *const DrawItemStruct);
                {
                    let g = ui().lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(u) = g.as_ref() {
                        let id = dis.ctl_id as usize;
                        let primary = id == ID_SAVE;
                        let brush = if primary { u.brush_mint } else { u.brush_white };
                        let pen = if primary { u.pen_green } else { u.pen_line };
                        let pressed = (dis.item_state & 0x0001) != 0;
                        let ob = SelectObject(dis.hdc, brush);
                        let op = SelectObject(dis.hdc, pen);
                        let mut rc = dis.rc_item;
                        if pressed {
                            rc.top += 1;
                            rc.bottom += 1;
                        }
                        RoundRect(dis.hdc, rc.left, rc.top, rc.right, rc.bottom, 12, 12);
                        SelectObject(dis.hdc, op);
                        SelectObject(dis.hdc, ob);
                        let label = match id {
                            ID_SAVE => "保存",
                            ID_CANCEL => "取消",
                            ID_OPEN_DIR => "打开目录",
                            ID_OPEN_LOG => "打开日志",
                            _ => "",
                        };
                        let color = if primary { CLR_GREEN_TXT } else { CLR_TEXT };
                        text_center(dis.hdc, u.font_body, color, rc, label);
                    }
                }
                1
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let hdc = wp as isize;
                SetBkColor(hdc, CLR_WHITE);
                SetBkMode(hdc, TRANSPARENT);
                let g = ui().lock().unwrap_or_else(|p| p.into_inner());
                match g.as_ref() {
                    Some(u) => u.brush_white,
                    None => 0,
                }
            }
            WM_COMMAND => {
                let id = wp & 0xFFFF;
                let code = (wp >> 16) & 0xFFFF;
                // code != 0 表示控件通知（如下拉框 CBN_SELCHANGE=1），
                // 其低位会与按钮 ID 撞号，绝不能当成按钮点击处理
                if code != 0 {
                    return 0;
                }
                match id {
                    ID_SAVE => {
                        do_save();
                        return 0;
                    }
                    ID_CANCEL => {
                        DestroyWindow(hwnd);
                        return 0;
                    }
                    ID_OPEN_DIR => {
                        let dir = config::data_dir();
                        let op = wide("open");
                        let p = wide(&dir.to_string_lossy());
                        ShellExecuteW(hwnd, op.as_ptr(), p.as_ptr(), std::ptr::null(), std::ptr::null(), 1);
                        return 0;
                    }
                    ID_OPEN_LOG => {
                        let f = config::data_dir().join("xikan.log");
                        let op = wide("open");
                        let p = wide(&f.to_string_lossy());
                        ShellExecuteW(hwnd, op.as_ptr(), p.as_ptr(), std::ptr::null(), std::ptr::null(), 1);
                        return 0;
                    }
                    _ => {}
                }
                0
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                *hwnd_slot().lock().unwrap_or_else(|p| p.into_inner()) = 0;
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// 打开设置窗口；已打开时直接前置
pub fn open() {
    let existing = current_hwnd();
    if existing != 0 && unsafe { IsWindow(existing) } != 0 {
        unsafe {
            // 窗口可能被息屏切屏挪到了不存在的坐标上，先拉回当前主屏居中再显示，
            // 否则用户点了图标却看不到窗口，以为程序坏了
            let sw = GetSystemMetrics(0);
            let sh = GetSystemMetrics(1);
            let win_w = sc(WIN_W);
            let win_h = sc(WIN_H);
            let x = ((sw - win_w) / 2).max(0);
            let y = ((sh - win_h) / 2).max(0);
            SetWindowPos(existing, 0, x, y, 0, 0, 0x0001 | 0x0004); // SWP_NOSIZE | SWP_NOZORDER
            ShowWindow(existing, SW_SHOWNORMAL);
            SetForegroundWindow(existing);
            crate::screen_off::logf(&format!("SETTINGS_FOCUS hwnd={existing} pos={x},{y}"));
        }
        return;
    }
    thread::spawn(|| unsafe {
        SetProcessDPIAware();
        // 读主屏 DPI，布局与字体整体按比例放大，避免高 DPI 下露黑边、字太小
        let dpi = {
            let dc = GetDC(0);
            let d = if dc != 0 { GetDeviceCaps(dc, 88) } else { 96 };
            if dc != 0 {
                ReleaseDC(0, dc);
            }
            if d <= 0 {
                96
            } else {
                d
            }
        };
        let scale = ((dpi as i64 * 1000) / 96) as i32;
        SCALE.store(scale, Ordering::Relaxed);
        let inst = GetModuleHandleW(std::ptr::null());
        let class = wide("XikanSettingsWindow");
        let wc = WndClassW {
            style: 0x00020000, // CS_DROPSHADOW：窗口投影
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: inst,
            h_icon: crate::screen_off::app_icon(48),
            h_cursor: LoadCursorW(0, 32512 as *const u16),
            h_br_background: CreateSolidBrush(CLR_WHITE),
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: class.as_ptr(),
        };
        RegisterClassW(&wc);
        let title = wide("息看 设置");
        // 无系统标题栏：标题、最小化、关闭全部自绘，彻底不出现"未知程序"图标
        let style = WS_POPUP | WS_CLIPCHILDREN;
        let win_w = sc(WIN_W);
        let win_h = sc(WIN_H);
        let sw = GetSystemMetrics(0);
        let sh = GetSystemMetrics(1);
        let x = ((sw - win_w) / 2).max(0);
        let y = ((sh - win_h) / 2).max(0);
        crate::screen_off::logf(&format!(
            "SETTINGS_CREATE dpi={dpi} scale={scale} pos={x},{y} size={win_w}x{win_h}"
        ));
        let hwnd = CreateWindowExW(
            0x00040000, // WS_EX_APPWINDOW：无边框也进任务栏
            class.as_ptr(),
            title.as_ptr(),
            style,
            x,
            y,
            win_w,
            win_h,
            0,
            0,
            inst,
            std::ptr::null_mut(),
        );
        if hwnd == 0 {
            crate::screen_off::logf(&format!("ERR settings CreateWindow 0x{:X}", GetLastError()));
            return;
        }
        // 任务栏/Alt-Tab 用应用图标，不再显示未知程序图标
        {
            let big = crate::screen_off::app_icon(48);
            if big != 0 {
                unsafe { SendMessageW(hwnd, 0x0080, 1, big) }; // WM_SETICON / ICON_BIG
            }
            let small = crate::screen_off::app_icon(16);
            if small != 0 {
                unsafe { SendMessageW(hwnd, 0x0080, 0, small) }; // WM_SETICON / ICON_SMALL
            }
        }
        // Win11 圆角 + 浅色边框；Win7/10 无此接口时自动跳过，保持直角
        {
            let lib = LoadLibraryW(wide("dwmapi.dll").as_ptr());
            if lib != 0 {
                let fp = GetProcAddress(lib, b"DwmSetWindowAttribute\0".as_ptr());
                if fp != 0 {
                    let dwm: unsafe extern "system" fn(isize, u32, *const c_void, u32) -> i32 =
                        std::mem::transmute(fp);
                    let round: i32 = 2; // DWMWCP_ROUND
                    dwm(hwnd, 33, &round as *const i32 as *const c_void, 4);
                    let light: i32 = 0; // 非深色模式
                    dwm(hwnd, 20, &light as *const i32 as *const c_void, 4);
                    let border: u32 = 0x00E9E9E9; // COLORREF 浅灰
                    dwm(hwnd, 34, &border as *const u32 as *const c_void, 4);
                }
            }
        }
        *hwnd_slot().lock().unwrap_or_else(|p| p.into_inner()) = hwnd;
        {
            let mut l = layout().lock().unwrap_or_else(|p| p.into_inner());
            l.clear();
            let mut m = font_map().lock().unwrap_or_else(|p| p.into_inner());
            m.clear();
        }
        let built = build_ui(hwnd, inst);
        {
            let mut g = ui().lock().unwrap_or_else(|p| p.into_inner());
            *g = Some(built);
        }
        apply_page(0);
        let shown = ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        InvalidateRect(hwnd, std::ptr::null(), 1);
        UpdateWindow(hwnd);
        crate::screen_off::logf(&format!("SETTINGS_SHOWN prevVisible={shown}"));
        let mut msg: Msg = std::mem::zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        crate::screen_off::logf("SETTINGS_LOOP_EXIT");
        let taken = {
            let mut g = ui().lock().unwrap_or_else(|p| p.into_inner());
            g.take()
        };
        if let Some(u) = taken {
            DeleteObject(u.brush_white);
            DeleteObject(u.brush_bg);
            DeleteObject(u.brush_nav);
            DeleteObject(u.brush_mint);
            DeleteObject(u.brush_green);
            DeleteObject(u.pen_green);
            DeleteObject(u.pen_line);
            DeleteObject(u.brush_line);
            DeleteObject(u.font_title);
            DeleteObject(u.font_body);
            DeleteObject(u.font_hint);
            DeleteObject(u.font_nav);
            DeleteObject(u.font_nav_sel);
        }
    });
}
