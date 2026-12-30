//! Xikan ("息看") integrated screen-off + tray daemon, rewritten in Rust.
//!
//! Port of the previous native screen-off daemon into the viewer binary so
//! a single process owns: virtual-display screen-off, physical input wake,
//! tray icon (blue XK), Ctrl+Alt+Q, independent virtual-display topology switch, shadow-session
//! cleanup, and the named CLI events.

use std::collections::HashSet;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU16, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config;

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
    QueryDisplayConfig, SetDisplayConfig, QUERY_DISPLAY_CONFIG_FLAGS, SET_DISPLAY_CONFIG_FLAGS,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, NOTIFY_ICON_DATA_FLAGS, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::HICON;

type Handle = isize;
type WndProcFn = unsafe extern "system" fn(isize, u32, usize, isize) -> isize;

const QDC_ALL_PATHS: u32 = 1;
const QDC_ONLY_ACTIVE_PATHS: u32 = 2;
const SDC_APPLY: u32 = 0x80;
const SDC_USE_SUPPLIED: u32 = 0x20;
const SDC_ALLOW_CHANGES: u32 = 0x400;
const SDC_TOPOLOGY_INTERNAL: u32 = 0x1;
const SDC_TOPOLOGY_EXTEND: u32 = 0x4;
const APPLY_FLAGS: u32 = SDC_APPLY | SDC_USE_SUPPLIED | SDC_ALLOW_CHANGES;

/// 独立虚拟显示器的适配器名（第三方已签名 IDD 驱动，常驻存在，不需要插拔）。
const VIRTUAL_ADAPTER_NAME: &str = "Virtual Display Driver";

const WM_HOTKEY: u32 = 0x0312;
const WM_INPUT: u32 = 0x00FF;
const WM_COMMAND: u32 = 0x0111;
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_TRAY: u32 = 0x8065;
const WM_HOTKEY_ID: u32 = 0x4F51;
const RIDEV_INPUTSINK: u32 = 0x100;
const RID_INPUT: u32 = 0x10000003;
const RIDI_DEVICE_NAME: u32 = 0x20000007;
const MOD_CONTROL: u32 = 0x0002;
const MOD_ALT: u32 = 0x0001;
const MOD_SHIFT: u32 = 0x0004;
const MOD_WIN: u32 = 0x0008;
/// 设置窗口保存后通知托盘线程重新注册热键
const WM_APP_RELOAD_HOTKEY: u32 = 0x8001;
/// 再次双击图标时，通知已在运行的实例打开设置窗口
const WM_APP_OPEN_SETTINGS: u32 = 0x8002;
const MF_STRING: u32 = 0x0000;
const MF_SEPARATOR: u32 = 0x0800;
const MF_GRAYED: u32 = 0x0001;
const TPM_RIGHTBUTTON: u32 = 0x0002;
const TPM_BOTTOMALIGN: u32 = 0x0020;
const NIF_ALL: NOTIFY_ICON_DATA_FLAGS = NOTIFY_ICON_DATA_FLAGS(7);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
}

#[repr(C)]
struct WndClassW {
    style: u32,
    lpfn_wnd_proc: Option<WndProcFn>,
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
struct SecurityAttributes {
    n_length: u32,
    lp_security_descriptor: *mut c_void,
    b_inherit_handle: i32,
}

#[repr(C)]
struct DisplayDeviceW {
    cb: u32,
    device_name: [u16; 32],
    device_string: [u16; 128],
    state_flags: u32,
    device_id: [u16; 128],
    device_key: [u16; 128],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawInputDevice {
    usage_page: u16,
    usage: u16,
    flags: u32,
    hwnd_target: isize,
}

#[repr(C)]
struct RawInputHeader {
    dw_type: u32,
    dw_size: u32,
    h_device: isize,
    w_param: usize,
}

/// 系统最后一次输入时间（鼠标、键盘、触摸板都会刷新）
#[repr(C)]
struct LastInputInfo {
    cb_size: u32,
    dw_time: u32,
}

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[repr(C)]
struct ModuleEntry32W {
    dw_size: u32,
    th32_module_id: u32,
    th32_process_id: u32,
    glblcnt_usage: u32,
    proccnt_usage: u32,
    mod_base_addr: *mut c_void,
    mod_base_size: u32,
    h_module: isize,
    sz_module: [u16; 256],
    sz_exe_path: [u16; 260],
}

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    lp_reserved: *mut u16,
    lp_desktop: *mut u16,
    lp_title: *mut u16,
    dw_x: u32,
    dw_y: u32,
    dw_x_size: u32,
    dw_y_size: u32,
    dw_x_count_chars: u32,
    dw_y_count_chars: u32,
    dw_fill_attribute: u32,
    dw_flags: u32,
    w_show_window: u16,
    cb_reserved2: u16,
    lp_reserved2: *mut u8,
    h_std_input: isize,
    h_std_output: isize,
    h_std_error: isize,
}

#[repr(C)]
struct ProcessInformation {
    h_process: isize,
    h_thread: isize,
    dw_process_id: u32,
    dw_thread_id: u32,
}

#[repr(C)]
struct Luid {
    low: u32,
    high: i32,
}

#[repr(C)]
struct TokenPrivileges {
    count: u32,
    luid: Luid,
    attrs: u32,
}

#[repr(C)]
struct TokenElevation {
    elevated: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(
        exstyle: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: isize,
        menu: isize,
        instance: isize,
        param: *mut c_void,
    ) -> isize;
    fn RegisterClassW(wc: *const WndClassW) -> u16;
    fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn PostQuitMessage(code: i32);
    fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
    fn DestroyWindow(hwnd: isize) -> i32;
    fn FindWindowW(class: *const u16, title: *const u16) -> isize;
    fn EnumWindows(cb: Option<unsafe extern "system" fn(isize, isize) -> i32>, lparam: isize) -> i32;
    fn GetClassNameW(hwnd: isize, buf: *mut u16, n: i32) -> i32;
    fn LockWorkStation() -> i32;
    fn RegisterHotKey(hwnd: isize, id: i32, mods: u32, vk: u32) -> i32;
    fn UnregisterHotKey(hwnd: isize, id: i32) -> i32;
    fn GetRawInputData(
        raw: isize,
        command: u32,
        data: *mut c_void,
        size: *mut u32,
        header_size: u32,
    ) -> u32;
    fn GetRawInputDeviceInfoW(
        device: isize,
        command: u32,
        data: *mut c_void,
        size: *mut u32,
    ) -> u32;
    fn RegisterRawInputDevices(devs: *const RawInputDevice, count: u32, size: u32) -> i32;
    fn GetLastInputInfo(info: *mut LastInputInfo) -> i32;
    fn LoadImageW(
        instance: isize,
        name: *const u16,
        image_type: u32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> isize;
    fn LoadIconW(instance: isize, name: *const u16) -> isize;
    fn CreatePopupMenu() -> isize;
    fn AppendMenuW(menu: isize, flags: u32, id: usize, text: *const u16) -> i32;
    fn TrackPopupMenu(
        menu: isize,
        flags: u32,
        x: i32,
        y: i32,
        reserved: i32,
        hwnd: isize,
        rect: *const c_void,
    ) -> i32;
    fn DestroyMenu(menu: isize) -> i32;
    fn SetForegroundWindow(hwnd: isize) -> i32;
    fn GetCursorPos(pt: *mut Point) -> i32;
    fn GetModuleHandleW(name: *const u16) -> isize;
    fn EnumDisplayDevicesW(
        device: *const u16,
        num: u32,
        dd: *mut DisplayDeviceW,
        flags: u32,
    ) -> i32;
    fn EnumDisplaySettingsW(device: *const u16, mode: i32, dm: *mut DevModeW) -> i32;
    fn ChangeDisplaySettingsExW(
        device: *const u16,
        dm: *mut DevModeW,
        hwnd: isize,
        flags: u32,
        param: *const c_void,
    ) -> i32;
    fn RegisterWindowMessageW(name: *const u16) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateEventW(
        attrs: *const SecurityAttributes,
        manual: i32,
        initial: i32,
        name: *const u16,
    ) -> isize;
    fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> isize;
    fn SetEvent(event: isize) -> i32;
    fn WaitForMultipleObjects(count: u32, handles: *const Handle, wait_all: i32, ms: u32) -> u32;
    fn WaitForSingleObject(handle: isize, ms: u32) -> u32;
    fn CreateMutexW(attrs: *const SecurityAttributes, owner: i32, name: *const u16) -> isize;
    fn CloseHandle(handle: isize) -> i32;
    fn GetLastError() -> u32;
    fn Sleep(ms: u32);
    fn GetTickCount64() -> u64;
    fn GetModuleFileNameW(module: isize, buf: *mut u16, size: u32) -> u32;
    fn CreateProcessW(
        app: *const u16,
        cmd: *mut u16,
        pa: *const c_void,
        ta: *const c_void,
        inherit: i32,
        flags: u32,
        env: *const c_void,
        cwd: *const u16,
        si: *const StartupInfoW,
        pi: *mut ProcessInformation,
    ) -> i32;
    fn QueryPerformanceCounter(val: *mut i64) -> i32;
    fn GetCurrentProcess() -> isize;
    fn SetProcessWorkingSetSize(process: isize, min: usize, max: usize) -> i32;
    fn ProcessIdToSessionId(pid: u32, sid: *mut u32) -> i32;
    fn WTSGetActiveConsoleSessionId() -> u32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn TerminateProcess(process: isize, code: u32) -> i32;
    fn VirtualAllocEx(
        process: isize,
        addr: *mut c_void,
        size: usize,
        alloc_type: u32,
        protect: u32,
    ) -> *mut c_void;
    fn VirtualFreeEx(process: isize, addr: *mut c_void, size: usize, free_type: u32) -> i32;
    fn VirtualProtectEx(
        process: isize,
        addr: *mut c_void,
        size: usize,
        new_protect: u32,
        old_protect: *mut u32,
    ) -> i32;
    fn ReadProcessMemory(
        process: isize,
        base: *const c_void,
        buf: *mut c_void,
        size: usize,
        read: *mut usize,
    ) -> i32;
    fn WriteProcessMemory(
        process: isize,
        base: *mut c_void,
        buf: *const c_void,
        size: usize,
        written: *mut usize,
    ) -> i32;
    fn LoadLibraryW(name: *const u16) -> isize;
    fn FreeLibrary(module: isize) -> i32;
    fn GetProcAddress(module: isize, name: *const u8) -> *const c_void;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
    fn Process32FirstW(snap: isize, pe: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snap: isize, pe: *mut ProcessEntry32W) -> i32;
    fn Module32FirstW(snap: isize, me: *mut ModuleEntry32W) -> i32;
    fn Module32NextW(snap: isize, me: *mut ModuleEntry32W) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl: *const u16,
        rev: u32,
        sd: *mut *mut c_void,
        size: *mut u32,
    ) -> i32;
    fn LocalFree(ptr: *mut c_void) -> *mut c_void;
    fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
    fn GetTokenInformation(
        token: isize,
        class: u32,
        info: *mut c_void,
        len: u32,
        needed: *mut u32,
    ) -> i32;
    fn LookupPrivilegeValueW(system: *const u16, name: *const u16, luid: *mut Luid) -> i32;
    fn AdjustTokenPrivileges(
        token: isize,
        disable_all: i32,
        new_state: *const TokenPrivileges,
        len: u32,
        prev: *mut c_void,
        needed: *mut u32,
    ) -> i32;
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

#[link(name = "gdi32")]
unsafe extern "system" {
    fn DestroyIcon(icon: isize) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

fn log_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir());
    let dir = base.join("Xikan");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("xikan.log")
}

pub fn logf(msg: &str) {
    let path = log_path();
    if let Ok(m) = std::fs::metadata(&path) {
        if m.len() > 1024 * 1024 {
            let _ = std::fs::remove_file(&path);
        }
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let line = format!("{}.{:03} {}\r\n", now.as_secs(), now.subsec_millis(), msg);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        use std::io::Write;
        let _ = f.write_all(line.as_bytes());
    }
    eprintln!("[xikan] {msg}");
}

fn is_admin() -> bool {
    unsafe {
        let mut tok: isize = 0;
        if OpenProcessToken(GetCurrentProcess(), 8, &mut tok) == 0 {
            return false;
        }
        let mut te = TokenElevation { elevated: 0 };
        let mut needed = 0u32;
        let ok = GetTokenInformation(
            tok,
            20, // TokenElevation
            &mut te as *mut _ as *mut c_void,
            std::mem::size_of::<TokenElevation>() as u32,
            &mut needed,
        );
        CloseHandle(tok);
        ok != 0 && te.elevated != 0
    }
}

fn enable_debug_privilege() {
    unsafe {
        let mut tok: isize = 0;
        if OpenProcessToken(GetCurrentProcess(), 0x20 | 8, &mut tok) == 0 {
            return;
        }
        let mut luid = Luid { low: 0, high: 0 };
        let name = wide("SeDebugPrivilege");
        if LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut luid) != 0 {
            let tp = TokenPrivileges {
                count: 1,
                luid,
                attrs: 2, // SE_PRIVILEGE_ENABLED
            };
            AdjustTokenPrivileges(
                tok,
                0,
                &tp,
                std::mem::size_of::<TokenPrivileges>() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
        }
        CloseHandle(tok);
    }
}

fn trim_working_set() {
    unsafe {
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

// ---------------- Display config ----------------

#[derive(Clone, Default)]
struct Topology {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

// 分辨率自适应相关：DEVMODEW 与 ChangeDisplaySettingsEx
#[repr(C)]
#[derive(Clone, Copy)]
struct DevModeW {
    dm_device_name: [u16; 32],
    dm_spec_version: u16,
    dm_driver_version: u16,
    dm_size: u16,
    dm_driver_extra: u16,
    dm_fields: u32,
    dm_position_x: i32,
    dm_position_y: i32,
    dm_display_orientation: u32,
    dm_display_fixed_output: u32,
    dm_color: i16,
    dm_duplex: i16,
    dm_y_resolution: i16,
    dm_tto_option: i16,
    dm_collate: i16,
    dm_form_name: [u16; 32],
    dm_log_pixels: u16,
    dm_bits_per_pel: u32,
    dm_pels_width: u32,
    dm_pels_height: u32,
    dm_display_flags: u32,
    dm_display_frequency: u32,
    dm_icm_method: u32,
    dm_icm_intent: u32,
    dm_media_type: u32,
    dm_dither_type: u32,
    dm_reserved1: u32,
    dm_reserved2: u32,
    dm_panning_width: u32,
    dm_panning_height: u32,
}

const ENUM_CURRENT_SETTINGS: i32 = -1;
const CDS_UPDATEREGISTRY: u32 = 0x0000_0001;
const DM_BITSPERPEL: u32 = 0x0004_0000;
const DM_PELSWIDTH: u32 = 0x0008_0000;
const DM_PELSHEIGHT: u32 = 0x0010_0000;
const DM_DISPLAYFREQUENCY: u32 = 0x0040_0000;

fn new_devmode() -> DevModeW {
    let mut dm: DevModeW = unsafe { std::mem::zeroed() };
    dm.dm_size = std::mem::size_of::<DevModeW>() as u16;
    dm
}

/// 枚举某显示设备的全部 32 位模式
fn display_modes(gdi: &str) -> Vec<(u32, u32, u32)> {
    let w = wide(gdi);
    let mut out: Vec<(u32, u32, u32)> = Vec::new();
    let mut i: i32 = 0;
    loop {
        let mut dm = new_devmode();
        let ok = unsafe { EnumDisplaySettingsW(w.as_ptr(), i, &mut dm) };
        if ok == 0 {
            break;
        }
        if dm.dm_bits_per_pel == 32 {
            let t = (dm.dm_pels_width, dm.dm_pels_height, dm.dm_display_frequency);
            if !out.contains(&t) {
                out.push(t);
            }
        }
        i += 1;
        if i > 800 {
            break;
        }
    }
    out
}

fn current_display_mode(gdi: &str) -> Option<(u32, u32, u32)> {
    let w = wide(gdi);
    let mut dm = new_devmode();
    let ok = unsafe { EnumDisplaySettingsW(w.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) };
    if ok == 0 {
        return None;
    }
    Some((dm.dm_pels_width, dm.dm_pels_height, dm.dm_display_frequency))
}

/// 让 Windows 自己算 timing，切换单块屏的分辨率
fn apply_display_mode(gdi: &str, width: u32, height: u32, hz: u32) -> i32 {
    let w = wide(gdi);
    let mut dm = new_devmode();
    if unsafe { EnumDisplaySettingsW(w.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) } == 0 {
        return -999;
    }
    dm.dm_pels_width = width;
    dm.dm_pels_height = height;
    dm.dm_display_frequency = hz;
    dm.dm_bits_per_pel = 32;
    dm.dm_fields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_BITSPERPEL;
    unsafe { ChangeDisplaySettingsExW(w.as_ptr(), &mut dm, 0, CDS_UPDATEREGISTRY, std::ptr::null()) }
}

/// 取物理屏（排除虚拟屏）里面积最大的那块的分辨率，作为虚拟屏的适配目标
fn physical_source_size(t: &Topology, vdd: &[String]) -> Option<(u32, u32)> {
    let mut best: Option<(u32, u32)> = None;
    for p in &t.paths {
        if vdd.iter().any(|n| n == &source_gdi_name(p)) {
            continue;
        }
        for m in &t.modes {
            unsafe {
                if m.infoType.0 == 1
                    && m.id == p.sourceInfo.id
                    && m.adapterId.LowPart == p.sourceInfo.adapterId.LowPart
                    && m.adapterId.HighPart == p.sourceInfo.adapterId.HighPart
                {
                    let w = m.Anonymous.sourceMode.width;
                    let h = m.Anonymous.sourceMode.height;
                    if w > 0 && h > 0 {
                        let area = w as u64 * h as u64;
                        let better = match best {
                            Some((bw, bh)) => area > bw as u64 * bh as u64,
                            None => true,
                        };
                        if better {
                            best = Some((w, h));
                        }
                    }
                }
            }
        }
    }
    best
}

unsafe fn qdc_flags(flags: u32) -> QUERY_DISPLAY_CONFIG_FLAGS {
    QUERY_DISPLAY_CONFIG_FLAGS(flags)
}

unsafe fn sdc_flags(flags: u32) -> SET_DISPLAY_CONFIG_FLAGS {
    SET_DISPLAY_CONFIG_FLAGS(flags)
}

fn query_topology(flags: u32) -> Option<Topology> {
    unsafe {
        let mut last_err: i32 = 0;
        for _ in 0..6 {
            let mut pc: u32 = 0;
            let mut mc: u32 = 0;
            let err = GetDisplayConfigBufferSizes(qdc_flags(flags), &mut pc, &mut mc);
            if err.0 == 0 {
                let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); pc as usize];
                let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mc as usize];
                let mut pc2 = pc;
                let mut mc2 = mc;
                let err2 = QueryDisplayConfig(
                    qdc_flags(flags),
                    &mut pc2,
                    paths.as_mut_ptr(),
                    &mut mc2,
                    modes.as_mut_ptr(),
                    None,
                );
                if err2.0 == 0 {
                    paths.truncate(pc2 as usize);
                    modes.truncate(mc2 as usize);
                    return Some(Topology { paths, modes });
                }
                last_err = err2.0 as i32;
            } else {
                last_err = err.0 as i32;
            }
            thread::sleep(Duration::from_millis(200));
        }
        logf(&format!("QUERY_TOPOLOGY_ERR err={last_err}"));
        None
    }
}

fn source_gdi_name(p: &DISPLAYCONFIG_PATH_INFO) -> String {
    unsafe {
        let mut n = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        n.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        n.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        n.header.adapterId = p.sourceInfo.adapterId;
        n.header.id = p.sourceInfo.id;
        if DisplayConfigGetDeviceInfo(&mut n.header) == 0 {
            from_wide(&n.viewGdiDeviceName)
        } else {
            String::new()
        }
    }
}

fn target_friendly_name(p: &DISPLAYCONFIG_PATH_INFO) -> String {
    unsafe {
        let mut n = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        n.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        n.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        n.header.adapterId = p.targetInfo.adapterId;
        n.header.id = p.targetInfo.id;
        if DisplayConfigGetDeviceInfo(&mut n.header) == 0 {
            from_wide(&n.monitorFriendlyDeviceName)
        } else {
            String::new()
        }
    }
}

fn enum_adapter_names(match_text: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let needle = match_text.map(|s| s.to_lowercase());
    for i in 0..64u32 {
        unsafe {
            let mut dd: DisplayDeviceW = std::mem::zeroed();
            dd.cb = std::mem::size_of::<DisplayDeviceW>() as u32;
            if EnumDisplayDevicesW(std::ptr::null(), i, &mut dd, 0) == 0 {
                break;
            }
            let ds = from_wide(&dd.device_string);
            let ok = match needle.as_ref() {
                None => true,
                Some(n) => ds.to_lowercase().contains(n),
            };
            if ok {
                let dn = from_wide(&dd.device_name);
                if !out.iter().any(|x| x == &dn) {
                    out.push(dn);
                }
            }
        }
    }
    out
}

fn describe_displays() -> String {
    let mut s = String::new();
    for i in 0..64u32 {
        unsafe {
            let mut dd: DisplayDeviceW = std::mem::zeroed();
            dd.cb = std::mem::size_of::<DisplayDeviceW>() as u32;
            if EnumDisplayDevicesW(std::ptr::null(), i, &mut dd, 0) == 0 {
                break;
            }
            let ds = from_wide(&dd.device_string);
            if (dd.state_flags & 1) != 0 || ds.to_lowercase().contains("virtual display driver") {
                s.push_str(&format!(
                    "{} [{}] flags=0x{:X}; ",
                    from_wide(&dd.device_name),
                    ds,
                    dd.state_flags
                ));
            }
        }
    }
    s
}

fn describe_topology(t: &Topology) -> String {
    let mut s = format!("paths={} modes={}", t.paths.len(), t.modes.len());
    for (i, p) in t.paths.iter().enumerate() {
        let gdi = source_gdi_name(p);
        let fr = target_friendly_name(p);
        let mut res = String::new();
        for m in &t.modes {
            unsafe {
                if m.infoType.0 == 1
                    && m.id == p.sourceInfo.id
                    && m.adapterId.LowPart == p.sourceInfo.adapterId.LowPart
                    && m.adapterId.HighPart == p.sourceInfo.adapterId.HighPart
                {
                    res = format!("{}x{}", m.Anonymous.sourceMode.width, m.Anonymous.sourceMode.height);
                }
            }
        }
        s.push_str(&format!(
            " | #{} src={} '{}' tgt={} '{}' flags=0x{:X} res={}",
            i, p.sourceInfo.id, gdi, p.targetInfo.id, fr, p.targetInfo.statusFlags, res
        ));
    }
    s
}

fn active_virtual_paths(t: &Topology, gv_names: &[String]) -> Vec<DISPLAYCONFIG_PATH_INFO> {
    t.paths
        .iter()
        .filter(|p| gv_names.iter().any(|n| n == &source_gdi_name(p)))
        .cloned()
        .collect()
}

fn active_virtual_names(gv_names: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = query_topology(QDC_ONLY_ACTIVE_PATHS) {
        for p in &t.paths {
            let gdi = source_gdi_name(p);
            if gv_names.iter().any(|n| n == &gdi) {
                out.push(gdi);
            }
        }
    }
    out
}


// ---------------- Shadow session guard ----------------


pub fn do_logoff_helper(sid: u32) {
    unsafe {
        let dll = wide("wtsapi32.dll");
        let wts = LoadLibraryW(dll.as_ptr());
        if wts != 0 {
            let proc = GetProcAddress(wts, b"WTSLogoffSession\0".as_ptr());
            if !proc.is_null() {
                let f: unsafe extern "system" fn(isize, u32, i32) -> i32 = std::mem::transmute(proc);
                let ok = f(0, sid, 0);
                logf(&format!("SHADOW_SESSION_LOGOFF sid={sid} ok={} err={}", if ok != 0 { 1 } else { 0 }, GetLastError()));
            }
            FreeLibrary(wts);
        }
    }
}

fn spawn_logoff_helper(sid: u32) {
    unsafe {
        let mut exe = vec![0u16; 520];
        let n = GetModuleFileNameW(0, exe.as_mut_ptr(), exe.len() as u32) as usize;
        if n == 0 || n >= exe.len() {
            return;
        }
        let exe_str = String::from_utf16_lossy(&exe[..n]);
        let cmd_str = format!("\"{}\" --logoff {}", exe_str, sid);
        let mut cmd = wide(&cmd_str);
        let mut si: StartupInfoW = std::mem::zeroed();
        si.cb = std::mem::size_of::<StartupInfoW>() as u32;
        let mut pi = ProcessInformation {
            h_process: 0,
            h_thread: 0,
            dw_process_id: 0,
            dw_thread_id: 0,
        };
        if CreateProcessW(
            std::ptr::null(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0x08000000, // CREATE_NO_WINDOW
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        ) != 0
        {
            CloseHandle(pi.h_thread);
            CloseHandle(pi.h_process);
        }
    }
}

fn session_guard_state() -> &'static Mutex<(u32, u64)> {
    static S: OnceLock<Mutex<(u32, u64)>> = OnceLock::new();
    S.get_or_init(|| Mutex::new((0, 0)))
}

fn session_guard_logoff() {
    unsafe {
        let console = WTSGetActiveConsoleSessionId();
        let snap = CreateToolhelp32Snapshot(2, 0);
        if snap == -1 {
            return;
        }
        let mut shadow_sid = 0u32;
        let mut pe: ProcessEntry32W = std::mem::zeroed();
        pe.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        if Process32FirstW(snap, &mut pe) != 0 {
            loop {
                let mut sid = 0u32;
                if ProcessIdToSessionId(pe.th32_process_id, &mut sid) != 0
                    && sid > 0
                    && sid != console
                {
                    shadow_sid = sid;
                    break;
                }
                pe.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
                if Process32NextW(snap, &mut pe) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        if shadow_sid == 0 {
            return;
        }
        let now = GetTickCount64();
        let should = if let Ok(mut st) = session_guard_state().lock() {
            if st.0 == shadow_sid && now.saturating_sub(st.1) < 3000 {
                false
            } else {
                st.0 = shadow_sid;
                st.1 = now;
                true
            }
        } else {
            false
        };
        if should {
            logf(&format!("SHADOW_SESSION_DETECTED sid={shadow_sid}"));
            spawn_logoff_helper(shadow_sid);
        }
    }
}

// ---------------- Engine plumbing ----------------

static IS_OFF: AtomicBool = AtomicBool::new(false);
/// 息屏完成时刻（毫秒）。热键自身的松键、鼠标残留会落在这段窗口内，
/// 不设冷却就会出现"按一下热键，屏幕刚熄又被自己的松键点亮"，看着像没熄屏。
static OFF_DONE_MS: AtomicU64 = AtomicU64::new(0);
const OFF_GRACE_MS: u64 = 2500;
static ENABLED: AtomicBool = AtomicBool::new(false);
static PORT: AtomicU16 = AtomicU16::new(9000);
static WORKER_SIGNAL: AtomicIsize = AtomicIsize::new(0);
static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static TRAY_ICON: AtomicIsize = AtomicIsize::new(0);
static ICON_PATH: OnceLock<Mutex<String>> = OnceLock::new();

#[derive(Default)]
struct ReqState {
    off: bool,
    wake: bool,
    toggle: bool,
    reason: String,
}

fn req_state() -> &'static Mutex<ReqState> {
    static R: OnceLock<Mutex<ReqState>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(ReqState::default()))
}

struct EventHandles {
    worker: isize,
    off: isize,
    wake: isize,
    toggle: isize,
    legacy_off: isize,
    legacy_wake: isize,
}

fn events() -> &'static OnceLock<EventHandles> {
    static E: OnceLock<EventHandles> = OnceLock::new();
    &E
}

fn create_permissive_event(name: &str) -> isize {
    unsafe {
        let mut sd: *mut c_void = std::ptr::null_mut();
        let mut sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: std::ptr::null_mut(),
            b_inherit_handle: 0,
        };
        let sddl = wide("D:(A;;GA;;;AU)(A;;GA;;;SY)(A;;GA;;;BA)");
        let mut have_sd = false;
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut sd, std::ptr::null_mut()) != 0 {
            sa.lp_security_descriptor = sd;
            have_sd = true;
        }
        let wn = wide(name);
        let h = CreateEventW(if have_sd { &sa } else { std::ptr::null() }, 0, 0, wn.as_ptr());
        if !sd.is_null() {
            LocalFree(sd);
        }
        h
    }
}

fn event_fire(name: &str) -> i32 {
    unsafe {
        let wn = wide(name);
        let h = OpenEventW(0x0002, 0, wn.as_ptr());
        if h == 0 {
            return 1;
        }
        let ok = SetEvent(h);
        CloseHandle(h);
        if ok != 0 { 0 } else { 2 }
    }
}

pub fn request_off() {
    if let Ok(mut r) = req_state().lock() {
        r.off = true;
    }
    let h = WORKER_SIGNAL.load(Ordering::Relaxed);
    if h != 0 {
        unsafe { SetEvent(h) };
    }
}

pub fn request_wake(reason: &str) {
    if let Ok(mut r) = req_state().lock() {
        r.wake = true;
        r.reason = reason.chars().take(200).collect();
    }
    let h = WORKER_SIGNAL.load(Ordering::Relaxed);
    if h != 0 {
        unsafe { SetEvent(h) };
    }
}

pub fn request_toggle() {
    if let Ok(mut r) = req_state().lock() {
        r.toggle = true;
    }
    let h = WORKER_SIGNAL.load(Ordering::Relaxed);
    if h != 0 {
        unsafe { SetEvent(h) };
    }
}

fn request_exit() {
    EXIT_REQUESTED.store(true, Ordering::Relaxed);
    logf("EXIT_REQUEST tray");
    if IS_OFF.load(Ordering::Relaxed) {
        request_wake("tray-exit");
        thread::sleep(Duration::from_millis(800));
    }
    let h = TRAY_HWND.load(Ordering::Relaxed);
    if h != 0 {
        tray_notify_delete(h);
        unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
    }
    logf("EXIT_DONE");
    thread::sleep(Duration::from_millis(150));
    std::process::exit(0);
}

pub fn is_off() -> bool {
    IS_OFF.load(Ordering::Relaxed)
}

pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn set_enabled(v: bool) {
    ENABLED.store(v, Ordering::Relaxed);
}

pub fn is_running() -> bool {
    unsafe {
        let wn = wide("XikanTurnOffEvent");
        let h = OpenEventW(0x0002, 0, wn.as_ptr());
        if h == 0 {
            return false;
        }
        CloseHandle(h);
        true
    }
}

pub fn open_browser() {
    let port = PORT.load(Ordering::Relaxed);
    let url = format!("http://127.0.0.1:{port}/");
    unsafe {
        let op = wide("open");
        let file = wide(&url);
        ShellExecuteW(0, op.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), 1);
    }
}

pub fn handle_cli(args: &[String]) -> Option<i32> {
    for (i, a) in args.iter().enumerate() {
        if a == "--logoff" {
            if let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u32>().ok()) {
                do_logoff_helper(v);
            }
            return Some(0);
        }
        if a == "--off" {
            return Some(event_fire("XikanTurnOffEvent"));
        }
        if a == "--wake" {
            return Some(event_fire("XikanWakeEvent"));
        }
        if a == "--toggle" {
            return Some(event_fire("XikanToggleEvent"));
        }
    }
    None
}

struct Engine {
    saved_original: Topology,
    has_saved_original: bool,
    last_off_topology: Topology,
    watchdog_tick: u32,
    last_session_check: u64,
}

impl Engine {
    fn new() -> Self {
        Self {
            saved_original: Topology::default(),
            has_saved_original: false,
            last_off_topology: Topology::default(),
            watchdog_tick: 0,
            last_session_check: 0,
        }
    }

    fn switch_to_paths(&self, paths: &[DISPLAYCONFIG_PATH_INFO], current: &Topology) -> i32 {
        unsafe {
            let mut kept: Vec<DISPLAYCONFIG_PATH_INFO> = paths.to_vec();
            let mut new_modes: Vec<DISPLAYCONFIG_MODE_INFO> = Vec::new();
            for i in 0..kept.len() {
                let mut p = kept[i];
                let mut src_mode: Option<usize> = None;
                let mut tgt_mode: Option<usize> = None;
                for (m, mm) in current.modes.iter().enumerate() {
                    if mm.infoType.0 == 1
                        && mm.id == p.sourceInfo.id
                        && mm.adapterId.LowPart == p.sourceInfo.adapterId.LowPart
                        && mm.adapterId.HighPart == p.sourceInfo.adapterId.HighPart
                    {
                        src_mode = Some(m);
                    }
                    if mm.infoType.0 == 2
                        && mm.id == p.targetInfo.id
                        && mm.adapterId.LowPart == p.targetInfo.adapterId.LowPart
                        && mm.adapterId.HighPart == p.targetInfo.adapterId.HighPart
                    {
                        tgt_mode = Some(m);
                    }
                }
                if let Some(si) = src_mode {
                    p.sourceInfo.Anonymous.modeInfoIdx = new_modes.len() as u32;
                    let mut sm = current.modes[si];
                    let px = sm.Anonymous.sourceMode.position.x;
                    let py = sm.Anonymous.sourceMode.position.y;
                    if px != 0 || py != 0 {
                        logf(&format!("NORMALIZE_PRIMARY_POS from={px},{py} to=0,0"));
                        sm.Anonymous.sourceMode.position.x = 0;
                        sm.Anonymous.sourceMode.position.y = 0;
                    }
                    new_modes.push(sm);
                }
                if let Some(ti) = tgt_mode {
                    p.targetInfo.Anonymous.modeInfoIdx = new_modes.len() as u32;
                    new_modes.push(current.modes[ti]);
                }
                kept[i] = p;
            }
            if !new_modes.is_empty() {
                let e = SetDisplayConfig(Some(&kept), Some(&new_modes), sdc_flags(APPLY_FLAGS));
                logf(&format!("SET_COMPACT_MODES paths={} modes={} err={e}", kept.len(), new_modes.len()));
                if e == 0 {
                    return 0;
                }
            }
            let err = SetDisplayConfig(Some(paths), None, sdc_flags(APPLY_FLAGS));
            if err == 0 {
                return 0;
            }
            let mut p2 = paths.to_vec();
            for p in &mut p2 {
                p.sourceInfo.Anonymous.modeInfoIdx = 0xFFFF_FFFF;
                p.targetInfo.Anonymous.modeInfoIdx = 0xFFFF;
            }
            let err2 = SetDisplayConfig(Some(&p2), None, sdc_flags(APPLY_FLAGS));
            if err2 == 0 {
                return 0;
            }
            let err3 = SetDisplayConfig(Some(paths), if current.modes.is_empty() { None } else { Some(&current.modes) }, sdc_flags(APPLY_FLAGS));
            if err3 == 0 {
                return 0;
            }
            logf(&format!("SET_DISPLAY_CONFIG attempts err={err},{err2},{err3}"));
            err3
        }
    }

    fn restore_saved(&self) -> i32 {
        unsafe {
            let mut err = 255i32;
            if self.has_saved_original && !self.saved_original.paths.is_empty() {
                let e = SetDisplayConfig(
                    Some(&self.saved_original.paths),
                    if self.saved_original.modes.is_empty() { None } else { Some(&self.saved_original.modes) },
                    sdc_flags(APPLY_FLAGS),
                );
                err = e;
                if e != 0 {
                    let e2 = SetDisplayConfig(Some(&self.saved_original.paths), None, sdc_flags(APPLY_FLAGS));
                    logf(&format!("RESTORE_SAVED err={e} retryErr={e2}"));
                    if e2 == 0 {
                        err = 0;
                    }
                }
            }
            if err != 0 {
                let e3 = SetDisplayConfig(None, None, sdc_flags(SDC_APPLY | SDC_TOPOLOGY_INTERNAL));
                logf(&format!("RESTORE_INTERNAL_TOPOLOGY err={e3}"));
                if e3 == 0 {
                    err = 0;
                }
            }
            err
        }
    }

    fn restore_only(&self, why: &str) {
        if self.has_saved_original {
            let rerr = self.restore_saved();
            logf(&format!("CLEANUP_RESTORE err={rerr} why={why}"));
        }
    }

    fn enter_off(&mut self) {
        logf(&format!("ENTER_OFF begin admin={}", if is_admin() { "True" } else { "False" }));
        let Some(mut saved) = query_topology(QDC_ONLY_ACTIVE_PATHS) else {
            logf("ERR saved original query failed");
            return;
        };
        // 恢复目标里剔除虚拟屏，唤醒后只回到物理屏，不留幽灵屏
        let vdd_pre = enum_adapter_names(Some(VIRTUAL_ADAPTER_NAME));
        let before_n = saved.paths.len();
        saved.paths.retain(|p| !vdd_pre.iter().any(|n| n == &source_gdi_name(p)));
        if saved.paths.len() != before_n {
            logf(&format!("SAVED_STRIP_VDD {} -> {}", before_n, saved.paths.len()));
        }
        if saved.paths.is_empty() {
            logf("ERR saved original has 0 physical paths");
            return;
        }
        self.saved_original = saved;
        self.has_saved_original = true;
        logf(&format!("SAVED_ORIGINAL {}", describe_topology(&self.saved_original)));

        // 一、确认独立虚拟显示器在位（常驻设备，不需要插拔）
        let vdd = enum_adapter_names(Some(VIRTUAL_ADAPTER_NAME));
        if vdd.is_empty() {
            logf(&format!(
                "ERR virtual adapter '{}' not found; displays={}",
                VIRTUAL_ADAPTER_NAME,
                describe_displays()
            ));
            return;
        }
        logf(&format!("VDD_ADAPTERS {vdd:?}"));

        // 二、从全量路径里挑出虚拟屏自己的显示路径
        let mut source_topo = self.saved_original.clone();
        let mut vpaths: Vec<DISPLAYCONFIG_PATH_INFO> = Vec::new();
        if let Some(all) = query_topology(QDC_ALL_PATHS) {
            source_topo = all.clone();
            for p in &all.paths {
                if vdd.iter().any(|n| n == &source_gdi_name(p)) {
                    vpaths.push(*p);
                }
            }
        }
        logf(&format!("VDD_PATHS count={}", vpaths.len()));

        // 三、虚拟屏还没进桌面时，用扩展模式拉起来一次
        if active_virtual_paths(&self.saved_original, &vdd).is_empty() {
            let ext = unsafe { SetDisplayConfig(None, None, sdc_flags(SDC_APPLY | SDC_TOPOLOGY_EXTEND)) };
            logf(&format!("VDD_FORCE_EXTEND err={ext}"));
            let mut got = false;
            for _ in 0..25 {
                thread::sleep(Duration::from_millis(200));
                if let Some(t) = query_topology(QDC_ONLY_ACTIVE_PATHS) {
                    if !active_virtual_paths(&t, &vdd).is_empty() {
                        got = true;
                        break;
                    }
                }
            }
            logf(&format!("VDD_EXTEND_READY got={got}"));
        }

        // 三、五：虚拟屏分辨率自适应主屏（任何机器、任何显示器都不写死尺寸）
        if let Some((pw, ph)) = physical_source_size(&self.saved_original, &vdd) {
            if let Some(vgdi) = vdd.first() {
                let cur = current_display_mode(vgdi);
                let need = match cur {
                    Some((cw, ch, _)) => cw != pw || ch != ph,
                    None => true,
                };
                logf(&format!("VDD_MODE_ADAPT target={pw}x{ph} current={cur:?} need={need}"));
                if need {
                    let modes = display_modes(vgdi);
                    let exact = modes.iter().find(|(w, h, _)| *w == pw && *h == ph).copied();
                    let chosen = exact
                        .or_else(|| {
                            modes
                                .iter()
                                .filter(|(w, h, _)| *w <= pw && *h <= ph)
                                .max_by_key(|(w, h, _)| *w as u64 * *h as u64)
                                .copied()
                        })
                        .or_else(|| modes.iter().max_by_key(|(w, h, _)| *w as u64 * *h as u64).copied());
                    match chosen {
                        Some((w, h, hz)) => {
                            let e = apply_display_mode(vgdi, w, h, hz);
                            logf(&format!(
                                "VDD_MODE_APPLY {w}x{h}@{hz} err={e} exact={}",
                                w == pw && h == ph
                            ));
                            thread::sleep(Duration::from_millis(800));
                        }
                        None => logf("VDD_MODE_APPLY skipped no modes"),
                    }
                }
            }
        }

        // 三、六：统一重取路径与模式（前面任何拓扑变动都会让旧 modeInfoIdx 失效 → err=87）
        let mut final_ok = false;
        if let Some(act1) = query_topology(QDC_ONLY_ACTIVE_PATHS) {
            let av = active_virtual_paths(&act1, &vdd);
            if !av.is_empty() {
                vpaths = av;
                source_topo = act1.clone();
                final_ok = true;
                logf(&format!("VDD_PATHS_FINAL src=active count={}", vpaths.len()));
            }
        }
        if !final_ok {
            if let Some(all2) = query_topology(QDC_ALL_PATHS) {
                source_topo = all2.clone();
                vpaths.clear();
                for p in &all2.paths {
                    if vdd.iter().any(|n| n == &source_gdi_name(p)) {
                        vpaths.push(*p);
                    }
                }
                logf(&format!("VDD_PATHS_FINAL src=all count={}", vpaths.len()));
            }
        }

        if vpaths.is_empty() {
            logf(&format!("ERR no virtual path available; displays={}", describe_displays()));
            self.restore_only("no virtual path");
            return;
        }

        // 四、只留虚拟屏，物理屏断开
        let serr = self.switch_to_paths(&vpaths, &source_topo);
        logf(&format!("SET_VIRTUAL_ONLY err={serr} count={}", vpaths.len()));
        thread::sleep(Duration::from_millis(700));

        let Some(off_active) = query_topology(QDC_ONLY_ACTIVE_PATHS) else {
            logf("ERR query off active failed");
            self.restore_only("query off active failed");
            return;
        };
        logf(&format!("OFF_VERIFY {} displays={}", describe_topology(&off_active), describe_displays()));
        let only_virtual = !off_active.paths.is_empty()
            && active_virtual_paths(&off_active, &vdd).len() == off_active.paths.len();
        if !only_virtual {
            logf("ERR virtual-only switch not effective; restoring");
            self.restore_saved();
            return;
        }

        IS_OFF.store(true, Ordering::Relaxed);
        self.last_off_topology = off_active;
        self.watchdog_tick = 0;
        OFF_DONE_MS.store(now_ms(), Ordering::Relaxed);
        logf("OFF_OK");
        trim_working_set();
        spawn_physical_wake_poll();
    }

    fn watchdog(&mut self) {
        self.watchdog_tick += 1;
        let Some(active) = query_topology(QDC_ONLY_ACTIVE_PATHS) else {
            return;
        };
        let gv = enum_adapter_names(Some(VIRTUAL_ADAPTER_NAME));
        let mut has_physical = false;
        let mut virtual_count = 0usize;
        for p in &active.paths {
            if gv.iter().any(|n| n == &source_gdi_name(p)) {
                virtual_count += 1;
            } else {
                has_physical = true;
            }
        }
        if has_physical || virtual_count == 0 {
            logf(&format!("EXTERNAL_TOPOLOGY_RESTORED_REAPPLY {}", describe_topology(&active)));
            let mut fast = false;
            if !self.last_off_topology.paths.is_empty() {
                let ferr = unsafe {
                    SetDisplayConfig(
                        Some(&self.last_off_topology.paths),
                        if self.last_off_topology.modes.is_empty() { None } else { Some(&self.last_off_topology.modes) },
                        sdc_flags(APPLY_FLAGS),
                    )
                };
                logf(&format!("FAST_REAPPLY_OFF_TOPOLOGY err={ferr}"));
                if ferr == 0 {
                    thread::sleep(Duration::from_millis(150));
                    if let Some(chk) = query_topology(QDC_ONLY_ACTIVE_PATHS) {
                        let gv2 = enum_adapter_names(Some(VIRTUAL_ADAPTER_NAME));
                        fast = !chk.paths.is_empty()
                            && active_virtual_paths(&chk, &gv2).len() == chk.paths.len();
                    }
                }
            }
            if !fast {
                self.enter_off();
            }
        }
    }

    fn wake_now(&mut self) {
        let err = self.restore_saved();
        logf(&format!("WAKE_RESTORE err={err}"));
        if err == 0 {
            thread::sleep(Duration::from_millis(300));
            let Some(active) = query_topology(QDC_ONLY_ACTIVE_PATHS) else {
                return;
            };
            let vdd = enum_adapter_names(Some(VIRTUAL_ADAPTER_NAME));
            let has_physical = active
                .paths
                .iter()
                .any(|p| !vdd.iter().any(|n| n == &source_gdi_name(p)));
            if has_physical {
                logf(&format!("WAKE_OK {} displays={}", describe_topology(&active), describe_displays()));
                IS_OFF.store(false, Ordering::Relaxed);
                // 显示器拓扑恢复后校正设置窗口几何：息屏期间虚拟显示器把主屏 DPI 拉回 96，
                // 系统会按比例把设置窗口缩小，不纠正就会出现勾选框、保存按钮跑到窗口外
                crate::settings::renormalize();
                if config::get().require_login_on_wake {
                    let ok = unsafe { LockWorkStation() };
                    logf(&format!(
                        "WAKE_LOCK on=True ok={}",
                        if ok != 0 { "True" } else { "False" }
                    ));
                } else {
                    logf("WAKE_LOCK on=False direct-to-desktop");
                }
                trim_working_set();
            } else {
                logf(&format!("ERR wake physical not active; keeping virtual: {}", describe_topology(&active)));
            }
        } else {
            logf(&format!("ERR wake restore failed err={err}"));
        }
    }
}

/// 系统最后一次输入的时间戳（毫秒，开机计时），失败返回 0
fn last_input_tick() -> u32 {
    unsafe {
        let mut lii = LastInputInfo {
            cb_size: std::mem::size_of::<LastInputInfo>() as u32,
            dw_time: 0,
        };
        if GetLastInputInfo(&mut lii) != 0 {
            lii.dw_time
        } else {
            0
        }
    }
}

/// 最近一次"程序自己注入"的输入时间（毫秒）。远程网页发来的键鼠走 SendInput 注入，
/// 也会刷新 GetLastInputInfo，如果不排除掉，手机上一滑就把屏幕点亮了。
static SYNTHETIC_AT_MS: AtomicU64 = AtomicU64::new(0);

const SYNTHETIC_GRACE_MS: u64 = 1800;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 远程/程序注入键鼠前调用：告诉物理唤醒轮询"这段输入不是人动的"。
pub fn note_synthetic_input() {
    SYNTHETIC_AT_MS.store(now_ms(), Ordering::Relaxed);
}

fn synthetic_recent() -> bool {
    let at = SYNTHETIC_AT_MS.load(Ordering::Relaxed);
    at != 0 && now_ms().saturating_sub(at) < SYNTHETIC_GRACE_MS
}

/// 勾选"允许鼠标、电源键、开盖等方式唤醒"后，息屏期间轮询系统最后输入时间。
/// 鼠标移动、触摸板、任意按键都会刷新这个时间戳，比 RAW INPUT 更可靠
/// （RAW INPUT 对注入输入与部分 HID 设备不上报，实测笔记本电脑上收不到鼠标消息）。
fn spawn_physical_wake_poll() {
    if !config::get().allow_physical_wake {
        return;
    }
    thread::spawn(|| {
        // 息屏瞬间按键/鼠标残留不算唤醒，与 RAW INPUT 的冷却窗口保持一致
        thread::sleep(Duration::from_millis(OFF_GRACE_MS));
        if !IS_OFF.load(Ordering::Relaxed) {
            return;
        }
        let mut last = last_input_tick();
        logf(&format!("PHYS_WAKE_POLL start tick={last}"));
        while IS_OFF.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
            let t = last_input_tick();
            // 远程网页注入的键鼠不算物理唤醒：同步基准后继续，不点亮屏幕
            if synthetic_recent() {
                last = if t == 0 { last } else { t };
                continue;
            }
            if t != 0 && t != last {
                logf(&format!("PHYS_WAKE_POLL hit tick {last}->{t}"));
                request_wake("physical-input-poll");
                return;
            }
            last = if t == 0 { last } else { t };
        }
    });
}

fn worker_thread() {
    let Some(ev) = events().get() else {
        return;
    };
    let handles: [Handle; 6] = [ev.worker, ev.off, ev.wake, ev.toggle, ev.legacy_off, ev.legacy_wake];
    let mut eng = Engine::new();
    if let Some(active) = query_topology(QDC_ONLY_ACTIVE_PATHS) {
        let gv = enum_adapter_names(Some(VIRTUAL_ADAPTER_NAME));
        let mut has_physical = false;
        let mut has_virtual = false;
        for p in &active.paths {
            if gv.iter().any(|n| n == &source_gdi_name(p)) {
                has_virtual = true;
            } else {
                has_physical = true;
            }
        }
        if has_virtual && !has_physical {
            IS_OFF.store(true, Ordering::Relaxed);
            eng.last_off_topology = active.clone();
        } else if has_virtual && has_physical {
            // 启动时把虚拟屏从桌面摘掉，避免平时多出一块幽灵屏
            let vdd = enum_adapter_names(Some(VIRTUAL_ADAPTER_NAME));
            let phys: Vec<DISPLAYCONFIG_PATH_INFO> = active
                .paths
                .iter()
                .filter(|p| !vdd.iter().any(|n| n == &source_gdi_name(p)))
                .cloned()
                .collect();
            if !phys.is_empty() && phys.len() < active.paths.len() {
                let e = eng.switch_to_paths(&phys, &active);
                logf(&format!("STARTUP_STRIP_VDD err={e}"));
            }
        }
        logf(&format!(
            "STARTUP active: {} initialOff={}",
            describe_topology(&active),
            if IS_OFF.load(Ordering::Relaxed) { "True" } else { "False" }
        ));
    }
    loop {
        let ms = if IS_OFF.load(Ordering::Relaxed) { 200 } else { 500 };
        let wr = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, ms) };
        let (mut do_off, mut do_wake, reason) = {
            let mut r = match req_state().lock() {
                Ok(g) => g,
                Err(_) => continue,
            };
            if wr == 1 {
                logf("OFF_SIGNAL received");
                r.off = true;
            } else if wr == 2 {
                logf("WAKE_SIGNAL received");
                r.wake = true;
                r.reason = "wake-event".to_string();
            } else if wr == 3 {
                logf("TOGGLE_SIGNAL received");
                r.toggle = true;
            } else if wr == 4 {
                logf("LEGACY_OFF_SIGNAL received");
                r.off = true;
            } else if wr == 5 {
                logf("LEGACY_WAKE_SIGNAL received");
                r.wake = true;
                r.reason = "wake-event".to_string();
            }
            if r.toggle {
                r.toggle = false;
                if IS_OFF.load(Ordering::Relaxed) {
                    r.wake = true;
                    r.reason = "toggle".to_string();
                } else {
                    r.off = true;
                }
            }
            let mut do_wake = false;
            let mut do_off = false;
            let mut reason = String::new();
            if r.wake {
                r.wake = false;
                reason = if r.reason.is_empty() { "wake".to_string() } else { r.reason.clone() };
                if IS_OFF.load(Ordering::Relaxed) {
                    do_wake = true;
                }
            }
            if r.off {
                r.off = false;
                if !IS_OFF.load(Ordering::Relaxed) {
                    do_off = true;
                }
            }
            (do_off, do_wake, reason)
        };
        if do_wake {
            logf(&format!("WAKE_REQUEST {reason}"));
            if IS_OFF.load(Ordering::Relaxed) {
                eng.wake_now();
            }
            if EXIT_REQUESTED.load(Ordering::Relaxed) {
                let h = TRAY_HWND.load(Ordering::Relaxed);
                if h != 0 {
                    unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
                }
            }
            continue;
        }
        if do_off {
            logf("OFF_REQUEST");
            if !IS_OFF.load(Ordering::Relaxed) {
                eng.enter_off();
            }
            continue;
        }
        let now = unsafe { GetTickCount64() };
        if now.saturating_sub(eng.last_session_check) >= 500 {
            eng.last_session_check = now;
            if config::get().shadow_logoff {
                session_guard_logoff();
            }
        }
        if IS_OFF.load(Ordering::Relaxed) && wr == 258 {
            eng.watchdog();
        }
        if EXIT_REQUESTED.load(Ordering::Relaxed) && !IS_OFF.load(Ordering::Relaxed) {
            let h = TRAY_HWND.load(Ordering::Relaxed);
            if h != 0 {
                unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
            }
        }
    }
}

// ---------------- Tray window ----------------

fn is_blocked_device(name: &str) -> bool {
    if name.is_empty() {
        return true;
    }
    let n = name.to_lowercase();
    ["ROOT#HIDCLASS", "HID#HIDCLASS", "TERMINPUT", "GAMEVIEWER", "UUYC", "VIGEM", "RDP", "VIRTUAL", "VHF", "VID_0000&PID_3825"]
        .iter()
        .any(|b| n.contains(&b.to_lowercase()))
}

fn raw_input_device_name(h_device: isize) -> String {
    unsafe {
        let mut chars: u32 = 0;
        GetRawInputDeviceInfoW(h_device, RIDI_DEVICE_NAME, std::ptr::null_mut(), &mut chars);
        if chars == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; chars as usize + 1];
        let mut chars2 = chars;
        let got = GetRawInputDeviceInfoW(h_device, RIDI_DEVICE_NAME, buf.as_mut_ptr() as *mut c_void, &mut chars2);
        if got == u32::MAX {
            return String::new();
        }
        from_wide(&buf)
    }
}

fn tray_icon_path() -> Option<String> {
    if let Some(g) = ICON_PATH.get() {
        if let Ok(s) = g.lock() {
            if !s.is_empty() && std::path::Path::new(&*s).exists() {
                return Some(s.clone());
            }
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("xikan.ico"));
            candidates.push(dir.join("assets").join("xikan.ico"));
            candidates.push(dir.join("..").join("assets").join("xikan.ico"));
            candidates.push(dir.join("..").join("..").join("assets").join("xikan.ico"));
            candidates.push(dir.join("息看.ico"));
        }
    }
    for c in candidates {
        if c.exists() {
            let s = c.to_string_lossy().to_string();
            if let Some(g) = ICON_PATH.get() {
                if let Ok(mut w) = g.lock() {
                    *w = s.clone();
                }
            } else {
                let _ = ICON_PATH.set(Mutex::new(s.clone()));
            }
            return Some(s);
        }
    }
    None
}

fn load_tray_icon() -> isize {
    unsafe {
        if let Some(p) = tray_icon_path() {
            let wp = wide(&p);
            let h = LoadImageW(0, wp.as_ptr(), 1, 16, 16, 0x10);
            if h != 0 {
                return h;
            }
        }
        LoadIconW(0, 32512usize as *const u16)
    }
}

/// 应用图标（窗口标题栏/任务栏/Alt-Tab 用）；找不到图标文件时返回 0，由系统兜底
pub fn app_icon(px: i32) -> isize {
    unsafe {
        if let Some(p) = tray_icon_path() {
            let wp = wide(&p);
            let h = LoadImageW(0, wp.as_ptr(), 1, px, px, 0x10);
            if h != 0 {
                return h;
            }
        }
        0
    }
}

fn tray_notify_add(hwnd: isize) {
    unsafe {
        let icon = load_tray_icon();
        if icon != 0 {
            TRAY_ICON.store(icon, Ordering::Relaxed);
        } else {
            TRAY_ICON.store(0, Ordering::Relaxed);
        }
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = HWND(hwnd as *mut c_void);
        nid.uID = 1;
        nid.uFlags = NIF_ALL;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = HICON(TRAY_ICON.load(Ordering::Relaxed) as *mut c_void);
        let tip = wide("息看 · 看屏/息屏（左键息屏或唤醒，右键菜单）");
        for (i, c) in tip.iter().take(127).enumerate() {
            nid.szTip[i] = *c;
        }
        let ok = Shell_NotifyIconW(NIM_ADD, &nid);
        logf(&format!("TRAY_ADD ok={} icon=0x{:X}", ok.as_bool(), TRAY_ICON.load(Ordering::Relaxed)));
    }
}

fn tray_notify_delete(hwnd: isize) {
    unsafe {
        let mut nid = NOTIFYICONDATAW::default();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = HWND(hwnd as *mut c_void);
        nid.uID = 1;
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        let icon = TRAY_ICON.swap(0, Ordering::Relaxed);
        if icon != 0 {
            DestroyIcon(icon);
        }
    }
}

fn hotkey_mods(h: &config::Hotkey) -> u32 {
    let mut m = 0u32;
    if h.ctrl {
        m |= MOD_CONTROL;
    }
    if h.alt {
        m |= MOD_ALT;
    }
    if h.shift {
        m |= MOD_SHIFT;
    }
    if h.win {
        m |= MOD_WIN;
    }
    m
}

fn hotkey_vk(h: &config::Hotkey) -> u32 {
    let ch = h.key.trim().chars().next().unwrap_or('Q');
    ch.to_ascii_uppercase() as u32
}

fn register_hotkey(hwnd: isize) -> bool {
    unsafe {
        UnregisterHotKey(hwnd, WM_HOTKEY_ID as i32);
    }
    let cfg = config::get();
    let ok = unsafe { RegisterHotKey(hwnd, WM_HOTKEY_ID as i32, hotkey_mods(&cfg.hotkey), hotkey_vk(&cfg.hotkey)) };
    logf(&format!(
        "HOTKEY_REGISTER ok={} combo={}",
        if ok != 0 { "True" } else { "False" },
        cfg.hotkey.label()
    ));
    ok != 0
}

/// 设置保存后由设置窗口调用：让托盘线程立刻按新快捷键重新注册
pub fn reload_hotkey() {
    let h = TRAY_HWND.load(Ordering::Relaxed);
    if h != 0 {
        unsafe { PostMessageW(h, WM_APP_RELOAD_HOTKEY, 0, 0) };
    }
}

/// 已在运行时再双击图标：让正在运行的实例把自己的设置窗口调到前台
pub fn request_open_settings() -> bool {
    unsafe {
        let cls = wide("XikanTrayWindowClass");
        let mut h = FindWindowW(cls.as_ptr(), std::ptr::null());
        if h == 0 {
            // FindWindow 对标题匹配很挑，兜底按类名遍历顶层窗口
            let mut found: isize = 0;
            EnumWindows(Some(find_tray_cb), &mut found as *mut isize as isize);
            h = found;
        }
        if h == 0 {
            logf("OPEN_SETTINGS tray-window-not-found");
            return false;
        }
        PostMessageW(h, WM_APP_OPEN_SETTINGS, 0, 0) != 0
    }
}

unsafe extern "system" fn find_tray_cb(hwnd: isize, lparam: isize) -> i32 {
    let mut buf = [0u16; 96];
    let n = GetClassNameW(hwnd, buf.as_mut_ptr(), 96);
    if n > 0 {
        let name = String::from_utf16_lossy(&buf[..n as usize]);
        if name == "XikanTrayWindowClass" {
            *(lparam as *mut isize) = hwnd;
            return 0;
        }
    }
    1
}

fn show_tray_menu(hwnd: isize) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu == 0 {
            return;
        }
        let off = IS_OFF.load(Ordering::Relaxed);
        let s1 = wide(&format!("息屏 ({})", config::get().hotkey.label()));
        let s2 = wide("恢复屏幕");
        let s3 = wide("打开看屏页面");
        let s4 = wide("退出息看");
        let s5 = wide("设置…");
        AppendMenuW(menu, MF_STRING | if off { MF_GRAYED } else { 0 }, 1, s1.as_ptr());
        AppendMenuW(menu, MF_STRING | if off { 0 } else { MF_GRAYED }, 2, s2.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, 5, s5.as_ptr());
        AppendMenuW(menu, MF_STRING, 3, s3.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, 4, s4.as_ptr());
        let mut pt = Point::default();
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        PostMessageW(hwnd, 0, 0, 0);
        DestroyMenu(menu);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize {
    unsafe {
        if msg == WM_INPUT {
            let mut buf = [0u8; 2048];
            let mut size = buf.len() as u32;
            let got = GetRawInputData(
                lparam,
                RID_INPUT,
                buf.as_mut_ptr() as *mut c_void,
                &mut size,
                std::mem::size_of::<RawInputHeader>() as u32,
            );
            if got != u32::MAX && got >= std::mem::size_of::<RawInputHeader>() as u32 {
                let hdr = &*(buf.as_ptr() as *const RawInputHeader);
                let name = raw_input_device_name(hdr.h_device);
                let blocked = is_blocked_device(&name);
                if !name.is_empty() {
                    let seen = raw_seen_devices();
                    if let Ok(mut s) = seen.lock() {
                        if s.len() < 64 && !s.contains(&name) {
                            s.insert(name.clone());
                            logf(&format!("RAW_INPUT_DEVICE blocked={} '{}'", if blocked { "True" } else { "False" }, name));
                        }
                    }
                }
                if IS_OFF.load(Ordering::Relaxed) && !blocked {
                    // 息屏瞬间的残留输入（热键松键、鼠标微动）不算唤醒，否则屏幕刚熄就亮回来
                    let since_off = now_ms().saturating_sub(OFF_DONE_MS.load(Ordering::Relaxed));
                    if since_off < OFF_GRACE_MS {
                        logf(&format!(
                            "RAW_WAKE_COOLDOWN '{}' type={} since_off={}ms",
                            name, hdr.dw_type, since_off
                        ));
                        return DefWindowProcW(hwnd, msg, wparam, lparam);
                    }
                    // dw_type: 1=键盘 2=鼠标；键盘始终可唤醒，鼠标与其他输入需勾选"允许物理键鼠唤醒"
                    let is_keyboard = hdr.dw_type == 1;
                    let allowed = is_keyboard || config::get().allow_physical_wake;
                    if allowed {
                        logf(&format!(
                            "RAW_WAKE_INPUT '{}' type={} keyboard={}",
                            name, hdr.dw_type, is_keyboard
                        ));
                        request_wake(&format!("physical-raw-input '{}'", name));
                    } else {
                        logf(&format!(
                            "RAW_WAKE_IGNORED '{}' type={}（未允许鼠标唤醒）",
                            name, hdr.dw_type
                        ));
                    }
                }
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_HOTKEY {
            logf(&format!("HOTKEY_PRESSED {}", config::get().hotkey.label()));
            request_off();
            return 0;
        }
        if msg == WM_APP_RELOAD_HOTKEY {
            register_hotkey(hwnd);
            return 0;
        }
        if msg == WM_APP_OPEN_SETTINGS {
            logf("OPEN_SETTINGS request");
            crate::settings::open();
            return 0;
        }
        if msg == WM_TRAY {
            let ev = (lparam & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                // 托盘左键直接打开设置窗口；息屏走热键或右键菜单
                logf("TRAY_LEFT_CLICK open-settings");
                crate::settings::open();
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(hwnd);
            }
            return 0;
        }
        if msg == WM_COMMAND {
            match wparam & 0xFFFF {
                1 => request_off(),
                2 => request_wake("tray-menu"),
                3 => open_browser(),
                4 => request_exit(),
                5 => crate::settings::open(),
                _ => {}
            }
            return 0;
        }
        let taskbar_created = taskbar_created_msg();
        if taskbar_created != 0 && msg == taskbar_created {
            tray_notify_add(hwnd);
            return 0;
        }
        if msg == WM_CLOSE {
            DestroyWindow(hwnd);
            return 0;
        }
        if msg == WM_DESTROY {
            tray_notify_delete(hwnd);
            PostQuitMessage(0);
            return 0;
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

fn raw_seen_devices() -> &'static Mutex<HashSet<String>> {
    static S: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashSet::new()))
}

fn taskbar_created_msg() -> u32 {
    static M: OnceLock<u32> = OnceLock::new();
    *M.get_or_init(|| unsafe {
        let name = wide("TaskbarCreated");
        RegisterWindowMessageW(name.as_ptr())
    })
}

fn tray_thread() {
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class_name = wide("XikanTrayWindowClass");
        let wc = WndClassW {
            style: 0,
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: load_tray_icon(),
            h_cursor: 0,
            h_br_background: 0,
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
        };
        RegisterClassW(&wc);
        let title = wide("息看");
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            0x80000000, // WS_POPUP
            0,
            0,
            0,
            0,
            0,
            0,
            hinst,
            std::ptr::null_mut(),
        );
        if hwnd == 0 {
            logf(&format!("ERR tray CreateWindow failed err={}", GetLastError()));
            return;
        }
        TRAY_HWND.store(hwnd, Ordering::Relaxed);
        let devs = [
            RawInputDevice {
                usage_page: 1,
                usage: 6,
                flags: 0,
                hwnd_target: hwnd,
            },
            RawInputDevice {
                usage_page: 1,
                usage: 2,
                flags: 0,
                hwnd_target: hwnd,
            },
        ];
        let mut devs2 = devs;
        devs2[0].flags = RIDEV_INPUTSINK;
        devs2[1].flags = RIDEV_INPUTSINK;
        let raw_ok = RegisterRawInputDevices(
            devs2.as_ptr(),
            2,
            std::mem::size_of::<RawInputDevice>() as u32,
        );
        logf(&format!("DAEMON rawInputRegister={} err={}", if raw_ok != 0 { "True" } else { "False" }, GetLastError()));
        let hok = register_hotkey(hwnd);
        let _ = hok;
        tray_notify_add(hwnd);
        let mut msg: Msg = std::mem::zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        UnregisterHotKey(hwnd, WM_HOTKEY_ID as i32);
    }
}

pub fn start(port: u16) {
    if ENABLED.swap(true, Ordering::Relaxed) {
        return;
    }
    PORT.store(port, Ordering::Relaxed);
    enable_debug_privilege();
    let ev = events();
    let _ = ev.set(EventHandles {
        worker: unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) },
        off: create_permissive_event("XikanTurnOffEvent"),
        wake: create_permissive_event("XikanWakeEvent"),
        toggle: create_permissive_event("XikanToggleEvent"),
        legacy_off: create_permissive_event("ScreenOffTurnOffEvent"),
        legacy_wake: create_permissive_event("ScreenOffWakeEvent"),
    });
    if let Some(e) = ev.get() {
        WORKER_SIGNAL.store(e.worker, Ordering::Relaxed);
    }
    thread::spawn(worker_thread);
    thread::spawn(tray_thread);
    logf("XIKAN_START integrated screen-off + viewer");
}

