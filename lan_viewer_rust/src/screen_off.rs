//! Xikan ("息看") integrated screen-off + tray daemon, rewritten in Rust.
//!
//! Port of the previous native screen-off daemon into the viewer binary so
//! a single process owns: virtual-display screen-off, physical input wake,
//! tray icon (blue XK), Ctrl+Alt+Q, UU display-API guard, shadow-session
//! cleanup, and the named CLI events.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU16, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
    QueryDisplayConfig, SetDisplayConfig, QUERY_DISPLAY_CONFIG_FLAGS, SET_DISPLAY_CONFIG_FLAGS,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, NOTIFY_ICON_DATA_FLAGS,
    Shell_NotifyIconW,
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

const IDD_INDEX: u32 = 0;
const VIRTUAL_WIDTH: u32 = 1920;
const VIRTUAL_HEIGHT: u32 = 1200;
const VIRTUAL_SYNC: u32 = 60;
const IOCTL_PLUG_IN: u32 = 0x30C004;
const IOCTL_PLUG_OUT: u32 = 0x30C008;
const IOCTL_UPDATE_MODES: u32 = 0x30C00C;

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
            if (dd.state_flags & 1) != 0 || ds.to_lowercase().contains("gameviewer") {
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

// ---------------- IDD driver ----------------

unsafe fn open_idd() -> (isize, i32) {
    let path = wide("\\\\?\\ROOT#DISPLAY#0000#{c5710012-f569-4079-8414-564ab6328347}");
    let h = CreateFileW(
        path.as_ptr(),
        0x80000000 | 0x40000000,
        1 | 2,
        std::ptr::null(),
        3, // OPEN_EXISTING
        0,
        0,
    );
    let err = GetLastError() as i32;
    (h, err)
}

fn idd_plug_in(index: i32, g: Guid) -> i32 {
    unsafe {
        let (h, err) = open_idd();
        if h == -1 || h == 0 {
            return if err == 0 { 5 } else { err };
        }
        let mut buf = [0u8; 24];
        buf[0..4].copy_from_slice(&index.to_le_bytes());
        let gb: [u8; 16] = std::slice::from_raw_parts(&g as *const Guid as *const u8, 16)
            .try_into()
            .unwrap_or([0; 16]);
        buf[8..24].copy_from_slice(&gb);
        let mut ret: u32 = 0;
        let ok = device_io_control(h, IOCTL_PLUG_IN, buf.as_ptr() as *const c_void, 24, std::ptr::null_mut(), 0, &mut ret, std::ptr::null_mut());
        let rc = if ok != 0 { 0 } else { GetLastError() as i32 };
        CloseHandle(h);
        rc
    }
}

fn idd_plug_out(index: u32) -> i32 {
    unsafe {
        let (h, err) = open_idd();
        if h == -1 || h == 0 {
            return if err == 0 { 5 } else { err };
        }
        let buf = index;
        let mut ret: u32 = 0;
        let ok = device_io_control(h, IOCTL_PLUG_OUT, &buf as *const u32 as *const c_void, 4, std::ptr::null_mut(), 0, &mut ret, std::ptr::null_mut());
        let rc = if ok != 0 { 0 } else { GetLastError() as i32 };
        CloseHandle(h);
        rc
    }
}

fn idd_update_modes(index: u32, width: u32, height: u32, sync: u32) -> i32 {
    unsafe {
        let (h, err) = open_idd();
        if h == -1 || h == 0 {
            return if err == 0 { 5 } else { err };
        }
        let buf: [u32; 5] = [index, 1, width, height, sync];
        let mut ret: u32 = 0;
        let ok = device_io_control(h, IOCTL_UPDATE_MODES, buf.as_ptr() as *const c_void, 20, std::ptr::null_mut(), 0, &mut ret, std::ptr::null_mut());
        let rc = if ok != 0 { 0 } else { GetLastError() as i32 };
        CloseHandle(h);
        rc
    }
}

fn new_guid() -> Guid {
    static CTR: AtomicU64 = AtomicU64::new(1);
    let seed = unsafe {
        let mut q: i64 = 0;
        QueryPerformanceCounter(&mut q);
        (q as u64) ^ GetTickCount64().rotate_left(17) ^ CTR.fetch_add(1, Ordering::Relaxed)
    };
    let mut g = Guid {
        data1: seed as u32,
        data2: (seed >> 32) as u16,
        data3: ((seed >> 48) as u16 & 0x0FFF) | 0x4000,
        data4: [0; 8],
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
    g.data4 = now.to_le_bytes();
    g.data4[0] = (g.data4[0] & 0x3F) | 0x80;
    g
}

// ---------------- UU display API guard ----------------

struct PatchInfo {
    handle: isize,
    stub: usize,
    slots: Vec<(usize, usize)>,
}

fn guard_patches() -> &'static Mutex<HashMap<u32, PatchInfo>> {
    static P: OnceLock<Mutex<HashMap<u32, PatchInfo>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read_remote(h: isize, addr: usize, out: &mut [u8]) -> bool {
    unsafe {
        let mut n = 0usize;
        ReadProcessMemory(h, addr as *const c_void, out.as_mut_ptr() as *mut c_void, out.len(), &mut n) != 0 && n == out.len()
    }
}

fn write_remote(h: isize, addr: usize, data: &[u8]) -> bool {
    unsafe {
        let mut n = 0usize;
        WriteProcessMemory(h, addr as *mut c_void, data.as_ptr() as *const c_void, data.len(), &mut n) != 0 && n == data.len()
    }
}

fn write_slot_remote(h: isize, addr: usize, data: &[u8]) -> bool {
    unsafe {
        let page = addr & !0xFFFusize;
        let mut old_prot: u32 = 0;
        if VirtualProtectEx(h, page as *mut c_void, 0x1000, 0x04, &mut old_prot) == 0 {
            logf(&format!("UU_GUARD_WRITE_ERR vprotect err={}", GetLastError()));
            return false;
        }
        let ok = write_remote(h, addr, data);
        if !ok {
            logf(&format!("UU_GUARD_WRITE_ERR write err={}", GetLastError()));
        }
        let mut dummy = 0u32;
        VirtualProtectEx(h, page as *mut c_void, 0x1000, old_prot, &mut dummy);
        ok
    }
}

fn read_remote_ansi(h: isize, addr: usize, max_len: usize) -> String {
    let mut buf = vec![0u8; max_len];
    if read_remote(h, addr, &mut buf) {
        let z = buf.iter().position(|&b| b == 0).unwrap_or(max_len);
        String::from_utf8_lossy(&buf[..z]).to_string()
    } else {
        String::new()
    }
}

fn remote_module_base(pid: u32) -> usize {
    remote_module_base_named(pid, "GameViewerServer.exe")
}

fn remote_module_base_named(pid: u32, name: &str) -> usize {
    unsafe {
        let snap = CreateToolhelp32Snapshot(0x8 | 0x10, pid);
        if snap == -1 {
            return 0;
        }
        let mut me: ModuleEntry32W = std::mem::zeroed();
        me.dw_size = std::mem::size_of::<ModuleEntry32W>() as u32;
        let mut base = 0usize;
        if Module32FirstW(snap, &mut me) != 0 {
            loop {
                if from_wide(&me.sz_module).eq_ignore_ascii_case(name) {
                    base = me.mod_base_addr as usize;
                    break;
                }
                me.dw_size = std::mem::size_of::<ModuleEntry32W>() as u32;
                if Module32NextW(snap, &mut me) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        base
    }
}

fn resolve_remote_export(h: isize, pid: u32, dll: &str, fn_name: &str) -> Option<usize> {
    unsafe {
        let base = remote_module_base_named(pid, dll);
        if base == 0 {
            return None;
        }
        let mut hdr = [0u8; 0x400];
        if !read_remote(h, base, &mut hdr) {
            return None;
        }
        let pe = u32::from_le_bytes(hdr[0x3C..0x40].try_into().unwrap()) as usize;
        if pe == 0 || pe + 0x180 >= hdr.len() {
            return None;
        }
        let magic = u16::from_le_bytes(hdr[pe + 24..pe + 26].try_into().unwrap());
        let dd = pe + 24 + if magic == 0x20B { 112 } else { 96 };
        let exp_rva = u32::from_le_bytes(hdr[dd..dd + 4].try_into().unwrap()) as usize;
        if exp_rva == 0 {
            return None;
        }
        let mut exp = [0u8; 40];
        if !read_remote(h, base + exp_rva, &mut exp) {
            return None;
        }
        let n_funcs = u32::from_le_bytes(exp[0x14..0x18].try_into().unwrap()) as usize;
        let n_names = u32::from_le_bytes(exp[0x18..0x1C].try_into().unwrap()) as usize;
        let af = u32::from_le_bytes(exp[0x1C..0x20].try_into().unwrap()) as usize;
        let an = u32::from_le_bytes(exp[0x20..0x24].try_into().unwrap()) as usize;
        let ao = u32::from_le_bytes(exp[0x24..0x28].try_into().unwrap()) as usize;
        for i in 0..n_names.min(8192) {
            let mut nb = [0u8; 4];
            if !read_remote(h, base + an + i * 4, &mut nb) {
                break;
            }
            let nrva = u32::from_le_bytes(nb) as usize;
            let nm = read_remote_ansi(h, base + nrva, 64);
            if nm == fn_name {
                let mut ob = [0u8; 2];
                if !read_remote(h, base + ao + i * 2, &mut ob) {
                    return None;
                }
                let ord = u16::from_le_bytes(ob) as usize;
                if ord >= n_funcs {
                    return None;
                }
                let mut fb = [0u8; 4];
                if !read_remote(h, base + af + ord * 4, &mut fb) {
                    return None;
                }
                let frva = u32::from_le_bytes(fb) as usize;
                if frva != 0 {
                    return Some(base + frva);
                }
            }
        }
        None
    }
}

fn patch_process(pid: u32) -> bool {
    let targets = ["SetDisplayConfig", "ChangeDisplaySettingsExW", "DisplayConfigSetDeviceInfo"];
    unsafe {
        let h = OpenProcess(0x0008 | 0x0010 | 0x0020 | 0x0400, 0, pid);
        if h == 0 {
            logf(&format!("UU_GUARD_PATCH_ERR pid={pid} OpenProcess err={}", GetLastError()));
            return false;
        }
        let base = remote_module_base(pid);
        if base == 0 {
            logf(&format!("UU_GUARD_MODULE_ERR pid={pid} err={}", GetLastError()));
            CloseHandle(h);
            return false;
        }
        let mut hdr = [0u8; 0x600];
        if !read_remote(h, base, &mut hdr) {
            logf(&format!("UU_GUARD_READHDR_ERR pid={pid} err={}", GetLastError()));
            CloseHandle(h);
            return false;
        }
        let pe = u32::from_le_bytes(hdr[0x3C..0x40].try_into().unwrap()) as usize;
        if pe == 0 || pe + 0x200 >= hdr.len() {
            logf(&format!("UU_GUARD_PE_ERR pid={pid} pe=0x{pe:X}"));
            CloseHandle(h);
            return false;
        }
        let magic = u16::from_le_bytes(hdr[pe + 24..pe + 26].try_into().unwrap());
        let dd = pe + 24 + if magic == 0x20B { 112 } else { 96 };
        if dd + 12 > hdr.len() {
            CloseHandle(h);
            return false;
        }
        let import_rva = u32::from_le_bytes(hdr[dd + 8..dd + 12].try_into().unwrap()) as usize;
        if import_rva == 0 {
            logf(&format!("UU_GUARD_NOIMPORT pid={pid} magic=0x{magic:X}"));
            CloseHandle(h);
            return false;
        }
        let mut stub: usize = 0;
        let mut slots: Vec<(usize, usize)> = Vec::new();
        for di in 0..4096usize {
            let mut desc = [0u8; 20];
            if !read_remote(h, base + import_rva + di * 20, &mut desc) {
                break;
            }
            if desc.iter().all(|&b| b == 0) {
                break;
            }
            let orig_thunk = u32::from_le_bytes(desc[0..4].try_into().unwrap()) as usize;
            let name_rva = u32::from_le_bytes(desc[12..16].try_into().unwrap()) as usize;
            let first_thunk = u32::from_le_bytes(desc[16..20].try_into().unwrap()) as usize;
            if name_rva == 0 || first_thunk == 0 {
                continue;
            }
            let dll = read_remote_ansi(h, base + name_rva, 80).to_lowercase();
            if !dll.contains("user32.dll") {
                continue;
            }
            let thunk_rva = if orig_thunk != 0 { orig_thunk } else { first_thunk };
            for ti in 0..4096usize {
                let mut vb = [0u8; 8];
                if !read_remote(h, base + thunk_rva + ti * 8, &mut vb) {
                    break;
                }
                let val = u64::from_le_bytes(vb);
                if val == 0 {
                    break;
                }
                if (val & 0x8000_0000_0000_0000) != 0 {
                    continue;
                }
                let fnname = read_remote_ansi(h, base + val as usize + 2, 64);
                if !targets.iter().any(|t| fnname.eq_ignore_ascii_case(t)) {
                    continue;
                }
                if stub == 0 {
                    let p = VirtualAllocEx(h, std::ptr::null_mut(), 16, 0x3000, 0x40);
                    if p.is_null() {
                        logf(&format!("UU_GUARD_PATCH_ERR pid={pid} VirtualAllocEx err={}", GetLastError()));
                        CloseHandle(h);
                        return false;
                    }
                    stub = p as usize;
                    let code = [0x31u8, 0xC0, 0xC3]; // xor eax,eax; ret
                    if !write_remote(h, stub, &code) {
                        VirtualFreeEx(h, p, 0, 0x8000);
                        CloseHandle(h);
                        return false;
                    }
                }
                let slot_addr = base + first_thunk + ti * 8;
                let mut ob = [0u8; 8];
                if !read_remote(h, slot_addr, &mut ob) {
                    continue;
                }
                let orig_ptr = u64::from_le_bytes(ob) as usize;
                let orig_ptr = resolve_remote_export(h, pid, "user32.dll", &fnname).unwrap_or(orig_ptr);
                let stub_bytes = (stub as u64).to_le_bytes();
                if !write_slot_remote(h, slot_addr, &stub_bytes) {
                    continue;
                }
                slots.push((slot_addr, orig_ptr));
            }
        }
        if slots.is_empty() {
            logf(&format!("UU_GUARD_NOSLOTS pid={pid} base={base:X} importRva=0x{import_rva:X}"));
            if stub != 0 {
                VirtualFreeEx(h, stub as *mut c_void, 0, 0x8000);
            }
            CloseHandle(h);
            return false;
        }
        if let Ok(mut g) = guard_patches().lock() {
            let count = slots.len();
            g.insert(
                pid,
                PatchInfo {
                    handle: h,
                    stub,
                    slots,
                },
            );
            logf(&format!("UU_GUARD_PATCHED pid={pid} slots={count} stub=0x{stub:X}"));
        }
        true
    }
}

fn guard_apply() {
    let mut dead: Vec<u32> = Vec::new();
    {
        if let Ok(mut g) = guard_patches().lock() {
            let keys: Vec<u32> = g.keys().cloned().collect();
            for pid in keys {
                if let Some(pi) = g.get(&pid) {
                    if unsafe { WaitForSingleObject(pi.handle, 0) } == 0 {
                        unsafe { CloseHandle(pi.handle) };
                        dead.push(pid);
                    }
                }
            }
            for pid in dead {
                g.remove(&pid);
            }
        }
    }
    unsafe {
        let snap = CreateToolhelp32Snapshot(2, 0);
        if snap == -1 {
            return;
        }
        let mut pe: ProcessEntry32W = std::mem::zeroed();
        pe.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        if Process32FirstW(snap, &mut pe) != 0 {
            loop {
                if from_wide(&pe.sz_exe_file).eq_ignore_ascii_case("GameViewerServer.exe") {
                    let pid = pe.th32_process_id;
                    let exists = guard_patches().lock().map(|g| g.contains_key(&pid)).unwrap_or(true);
                    if !exists {
                        patch_process(pid);
                    }
                }
                pe.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
                if Process32NextW(snap, &mut pe) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
}

fn guard_restore() {
    let mut restored = 0;
    if let Ok(mut g) = guard_patches().lock() {
        for (_, pi) in g.drain() {
            let mut ok = true;
            for (slot, orig) in &pi.slots {
                let bytes = (*orig as u64).to_le_bytes();
                if !write_slot_remote(pi.handle, *slot, &bytes) {
                    ok = false;
                    break;
                }
            }
            if ok {
                restored += 1;
            }
            unsafe {
                if pi.stub != 0 {
                    VirtualFreeEx(pi.handle, pi.stub as *mut c_void, 0, 0x8000);
                }
                if pi.handle != 0 {
                    CloseHandle(pi.handle);
                }
            }
        }
    }
    if restored > 0 {
        logf(&format!("UU_GUARD_RESTORED count={restored}"));
    }
}

// ---------------- Shadow session guard ----------------

fn kill_uu_server_in_shadow(console_sid: u32) {
    unsafe {
        let snap = CreateToolhelp32Snapshot(2, 0);
        if snap == -1 {
            return;
        }
        let mut pe: ProcessEntry32W = std::mem::zeroed();
        pe.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        if Process32FirstW(snap, &mut pe) != 0 {
            loop {
                if from_wide(&pe.sz_exe_file).eq_ignore_ascii_case("GameViewerServer.exe") {
                    let mut sid = 0u32;
                    if ProcessIdToSessionId(pe.th32_process_id, &mut sid) != 0 && sid != console_sid {
                        let h = OpenProcess(1, 0, pe.th32_process_id);
                        if h != 0 {
                            TerminateProcess(h, 1);
                            CloseHandle(h);
                            logf(&format!("KILLED_UU_SERVER_IN_SHADOW pid={} sid={sid}", pe.th32_process_id));
                        }
                    }
                }
                pe.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
                if Process32NextW(snap, &mut pe) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
}

pub fn do_logoff_helper(sid: u32) {
    unsafe {
        let console_sid = WTSGetActiveConsoleSessionId();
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
        kill_uu_server_in_shadow(console_sid);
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
    if IS_OFF.load(Ordering::Relaxed) {
        request_wake("tray-exit");
    } else {
        let h = TRAY_HWND.load(Ordering::Relaxed);
        if h != 0 {
            unsafe { PostMessageW(h, WM_CLOSE, 0, 0) };
        }
    }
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

    fn plug_out_and_restore(&self, why: &str) {
        let perr = idd_plug_out(IDD_INDEX);
        logf(&format!("CLEANUP_PLUG_OUT err={perr} why={why}"));
        if self.has_saved_original {
            let rerr = self.restore_saved();
            logf(&format!("CLEANUP_RESTORE err={rerr}"));
        }
    }

    fn enter_off(&mut self) {
        logf(&format!("ENTER_OFF begin admin={}", if is_admin() { "True" } else { "False" }));
        let Some(saved) = query_topology(QDC_ONLY_ACTIVE_PATHS) else {
            logf("ERR saved original query failed");
            return;
        };
        self.saved_original = saved;
        self.has_saved_original = true;
        logf(&format!("SAVED_ORIGINAL {}", describe_topology(&self.saved_original)));
        if self.saved_original.paths.is_empty() {
            logf("ERR saved original has 0 paths");
            return;
        }
        let gv_before = enum_adapter_names(Some("GameViewer"));
        if active_virtual_names(&gv_before).is_empty() {
            let mut g = new_guid();
            let mut err = idd_plug_in(IDD_INDEX as i32, g);
            logf(&format!("IDD_PLUG_IN idx={} err={err}", IDD_INDEX));
            if err != 0 {
                let perr = idd_plug_out(IDD_INDEX);
                thread::sleep(Duration::from_millis(400));
                g = new_guid();
                err = idd_plug_in(IDD_INDEX as i32, g);
                logf(&format!("IDD_REPLUG plugOutErr={perr} plugInErr={err}"));
            }
        }
        let mut merr = -1;
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(200));
            merr = idd_update_modes(IDD_INDEX, VIRTUAL_WIDTH, VIRTUAL_HEIGHT, VIRTUAL_SYNC);
            if merr == 0 {
                break;
            }
        }
        logf(&format!("IDD_UPDATE_MODES {VIRTUAL_WIDTH}x{VIRTUAL_HEIGHT}@{VIRTUAL_SYNC} err={merr}"));
        let mut appeared = false;
        for _ in 0..4 {
            thread::sleep(Duration::from_millis(250));
            if let Some(cur) = query_topology(QDC_ONLY_ACTIVE_PATHS) {
                if !active_virtual_paths(&cur, &gv_before).is_empty() {
                    appeared = true;
                    break;
                }
            }
        }
        if !appeared {
            let ext_err = unsafe { SetDisplayConfig(None, None, sdc_flags(SDC_APPLY | SDC_TOPOLOGY_EXTEND)) };
            logf(&format!("FORCE_EXTEND_TOPOLOGY err={ext_err}"));
            if ext_err == 0 {
                for _ in 0..25 {
                    thread::sleep(Duration::from_millis(300));
                    if let Some(cur) = query_topology(QDC_ONLY_ACTIVE_PATHS) {
                        if !active_virtual_paths(&cur, &gv_before).is_empty() {
                            appeared = true;
                            break;
                        }
                    }
                }
            }
        }
        logf(&format!("IDD_APPEARED={} displays={}", if appeared { "True" } else { "False" }, describe_displays()));
        thread::sleep(Duration::from_millis(300));
        let Some(mut active_after_plug) = query_topology(QDC_ONLY_ACTIVE_PATHS) else {
            self.plug_out_and_restore("query active failed");
            return;
        };
        logf(&format!("AFTER_PLUG_ACTIVE {}", describe_topology(&active_after_plug)));
        let mut gv_now = enum_adapter_names(Some("GameViewer"));
        if active_virtual_paths(&active_after_plug, &gv_now).is_empty() {
            let fext = unsafe { SetDisplayConfig(None, None, sdc_flags(SDC_APPLY | SDC_TOPOLOGY_EXTEND)) };
            logf(&format!("FORCE_EXTEND_AFTER_PLUG err={fext}"));
            if fext == 0 {
                for _ in 0..25 {
                    thread::sleep(Duration::from_millis(300));
                    if let Some(cur) = query_topology(QDC_ONLY_ACTIVE_PATHS) {
                        active_after_plug = cur;
                        gv_now = enum_adapter_names(Some("GameViewer"));
                        if !active_virtual_paths(&active_after_plug, &gv_now).is_empty() {
                            break;
                        }
                    }
                }
                logf(&format!("AFTER_FORCE_EXTEND_ACTIVE {}", describe_topology(&active_after_plug)));
            }
        }
        let mut vpaths = active_virtual_paths(&active_after_plug, &gv_now);
        let mut source_topo = active_after_plug.clone();
        if vpaths.is_empty() {
            if let Some(all) = query_topology(QDC_ALL_PATHS) {
                logf(&format!("ALL_PATHS_AFTER_PLUG {}", describe_topology(&all)));
                let mut first_gv: Option<String> = None;
                let mut best_num = i32::MAX;
                for n in &gv_now {
                    if let Some(idx) = n.rfind("DISPLAY") {
                        if let Ok(num) = n[idx + 7..].parse::<i32>() {
                            if num > 0 && num < best_num {
                                best_num = num;
                                first_gv = Some(n.clone());
                            }
                        }
                    }
                }
                if let Some(fgv) = first_gv {
                    let mut chosen: Option<DISPLAYCONFIG_PATH_INFO> = None;
                    for p in &all.paths {
                        if source_gdi_name(p) == fgv && p.targetInfo.id == 256 {
                            chosen = Some(*p);
                            break;
                        }
                    }
                    if chosen.is_none() {
                        for p in &all.paths {
                            if source_gdi_name(p) == fgv {
                                chosen = Some(*p);
                                break;
                            }
                        }
                    }
                    if let Some(c) = chosen {
                        vpaths.push(c);
                    }
                }
                source_topo = all;
            }
        }
        if vpaths.is_empty() {
            logf(&format!("ERR no virtual path available after plug; displays={}", describe_displays()));
            self.plug_out_and_restore("no virtual path");
            return;
        }
        let serr = self.switch_to_paths(&vpaths, &source_topo);
        logf(&format!("SET_VIRTUAL_ONLY err={serr} count={}", vpaths.len()));
        thread::sleep(Duration::from_millis(700));
        let Some(off_active) = query_topology(QDC_ONLY_ACTIVE_PATHS) else {
            self.plug_out_and_restore("query off active failed");
            return;
        };
        logf(&format!("OFF_VERIFY {} displays={}", describe_topology(&off_active), describe_displays()));
        let only_virtual = !off_active.paths.is_empty()
            && active_virtual_paths(&off_active, &gv_now).len() == off_active.paths.len();
        if !only_virtual {
            logf("ERR virtual-only switch not effective; restoring");
            self.restore_saved();
            return;
        }
        IS_OFF.store(true, Ordering::Relaxed);
        self.last_off_topology = off_active;
        self.watchdog_tick = 0;
        guard_apply();
        logf("OFF_OK");
        trim_working_set();
    }

    fn watchdog(&mut self) {
        self.watchdog_tick += 1;
        if self.watchdog_tick == 1 || self.watchdog_tick % 5 == 0 {
            guard_apply();
        }
        let Some(active) = query_topology(QDC_ONLY_ACTIVE_PATHS) else {
            return;
        };
        let gv = enum_adapter_names(Some("GameViewer"));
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
                        let gv2 = enum_adapter_names(Some("GameViewer"));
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
            let gv = enum_adapter_names(Some("GameViewer"));
            let has_physical = active
                .paths
                .iter()
                .any(|p| !gv.iter().any(|n| n == &source_gdi_name(p)));
            if has_physical {
                let perr = idd_plug_out(IDD_INDEX);
                logf(&format!("WAKE_PLUG_OUT err={perr}"));
                thread::sleep(Duration::from_millis(250));
                let final_active = query_topology(QDC_ONLY_ACTIVE_PATHS).unwrap_or_default();
                logf(&format!("WAKE_OK {} displays={}", describe_topology(&final_active), describe_displays()));
                IS_OFF.store(false, Ordering::Relaxed);
                guard_restore();
                trim_working_set();
            } else {
                logf(&format!("ERR wake physical not active; keeping virtual: {}", describe_topology(&active)));
            }
        } else {
            logf(&format!("ERR wake restore failed err={err}"));
        }
    }
}

fn worker_thread() {
    let Some(ev) = events().get() else {
        return;
    };
    let handles: [Handle; 6] = [ev.worker, ev.off, ev.wake, ev.toggle, ev.legacy_off, ev.legacy_wake];
    let mut eng = Engine::new();
    if let Some(active) = query_topology(QDC_ONLY_ACTIVE_PATHS) {
        let gv = enum_adapter_names(Some("GameViewer"));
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
            guard_apply();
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
            session_guard_logoff();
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

fn show_tray_menu(hwnd: isize) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu == 0 {
            return;
        }
        let off = IS_OFF.load(Ordering::Relaxed);
        let s1 = wide("息屏 (Ctrl+Alt+Q)");
        let s2 = wide("恢复屏幕");
        let s3 = wide("打开看屏页面");
        let s4 = wide("退出息看");
        AppendMenuW(menu, MF_STRING | if off { MF_GRAYED } else { 0 }, 1, s1.as_ptr());
        AppendMenuW(menu, MF_STRING | if off { 0 } else { MF_GRAYED }, 2, s2.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, 3, s3.as_ptr());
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
                    logf(&format!("RAW_WAKE_INPUT '{}'", name));
                    request_wake(&format!("physical-raw-input '{}'", name));
                }
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        if msg == WM_HOTKEY {
            logf("HOTKEY_CTRL_ALT_Q");
            request_off();
            return 0;
        }
        if msg == WM_TRAY {
            let ev = (lparam & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP {
                request_toggle();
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
        let hok = RegisterHotKey(hwnd, WM_HOTKEY_ID as i32, MOD_CONTROL | MOD_ALT, 'Q' as u32);
        logf(&format!("HOTKEY_REGISTER ok={}", if hok != 0 { "True" } else { "False" }));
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

// Raw DeviceIoControl declaration kept near IDD code.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn DeviceIoControl(
        device: isize,
        code: u32,
        in_buf: *const c_void,
        in_size: u32,
        out_buf: *mut c_void,
        out_size: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        sa: *const c_void,
        creation: u32,
        flags: u32,
        template: isize,
    ) -> isize;
}

unsafe fn device_io_control(
    h: isize,
    code: u32,
    in_buf: *const c_void,
    in_size: u32,
    out_buf: *mut c_void,
    out_size: u32,
    returned: *mut u32,
    overlapped: *mut c_void,
) -> i32 {
    unsafe { DeviceIoControl(h, code, in_buf, in_size, out_buf, out_size, returned, overlapped) }
}
