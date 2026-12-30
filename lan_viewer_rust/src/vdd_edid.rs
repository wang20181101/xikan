//! 虚拟屏 EDID 自适应（v4.6.3）
//!
//! 背景：Windows 按「分辨率 ÷ EDID 物理尺寸」给每台显示器推荐缩放。
//! VDD 虚拟屏出厂 EDID 报 50×31cm（推 100%），主屏报 30×19cm 但实际缩放是 125%，
//! 于是切到虚拟屏时整桌面被 1.25 倍缩放，自绘窗口跟着变形。
//!
//! 做法：读取主屏当前分辨率与实际 DPI，反推「让虚拟屏推荐值等于主屏 DPI」的物理尺寸，
//! 把这份尺寸写进 VDD 的自定义 EDID（C:\VirtualDisplayDriver\user_edid.bin），
//! 并在 vdd_settings.xml 里打开 CustomEdid。改完需要重载一次虚拟显示设备才生效
//! （管理员权限，普通权限下自动提权自身 --vdd-apply）。

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_SUCCESS, POINT};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY,
    MONITORINFOEXW, MonitorFromPoint,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_BINARY, RegCloseKey, RegEnumKeyExW,
    RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::config;
use crate::screen_off;

const VDD_DIR: &str = r"C:\VirtualDisplayDriver";
const ENUM_DISPLAY: &str = r"SYSTEM\CurrentControlSet\Enum\DISPLAY";
const ENUM_ROOT_VDD: &str = r"SYSTEM\CurrentControlSet\Enum\ROOT\VIRTUAL_DISPLAY_DRIVER";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const THROTTLE_SECS: u64 = 24 * 3600;

/// VDD 出厂 EDID 的默认形状（MTT1337，256 字节），仅作为注册表读不到时的兜底模板。
const DEFAULT_EDID: [u8; 256] = [
    0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x36, 0x94, 0x37, 0x13, 0xE7, 0x1E, 0xE7, 0x1E,
    0x1C, 0x22, 0x01, 0x03, 0x80, 0x29, 0x19, 0x78, 0x07, 0xEE, 0x95, 0xA3, 0x54, 0x4C, 0x99, 0x26,
    0x0F, 0x50, 0x54, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0xE9, 0x3D, 0x80, 0xC8, 0x70, 0xB0, 0x2E, 0x40, 0x30, 0x20,
    0x36, 0x00, 0x9A, 0xFA, 0x10, 0x00, 0x00, 0x1A, 0x00, 0x00, 0x00, 0xFD, 0x00, 0x17, 0xF0, 0x0F,
    0xFF, 0x37, 0x00, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFC,
    0x00, 0x56, 0x44, 0x44, 0x20, 0x62, 0x79, 0x20, 0x4D, 0x54, 0x54, 0x0A, 0x20, 0x20, 0x01, 0x85,
    0x02, 0x03, 0x20, 0x40, 0xE6, 0x06, 0x0D, 0x01, 0xA2, 0xA2, 0x10, 0xE3, 0x05, 0xD8, 0x00, 0x67,
    0xD8, 0x5D, 0xC4, 0x01, 0x6E, 0x80, 0x00, 0x68, 0x03, 0x0C, 0x00, 0x00, 0x00, 0x30, 0x00, 0x0B,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x8C,
];

fn log(msg: &str) {
    screen_off::logf(&format!("VDD_EDID {msg}"));
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pcw(v: &[u16]) -> PCWSTR {
    PCWSTR(v.as_ptr())
}

/// 主显示器：分辨率 + 实际 DPI（96 = 100%，120 = 125%）。
#[derive(Clone, Copy, Debug)]
pub struct Primary {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
}

pub fn primary() -> Option<Primary> {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if hmon.is_invalid() {
            return None;
        }
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut _).as_bool() {
            return None;
        }
        let mut dm = DEVMODEW::default();
        dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if !EnumDisplaySettingsW(pcw(&mi.szDevice), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            return None;
        }
        let mut dx = 0u32;
        let mut dy = 0u32;
        let dpi = match GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) {
            Ok(()) if dx > 0 => dx,
            _ => 96,
        };
        Some(Primary {
            width: dm.dmPelsWidth,
            height: dm.dmPelsHeight,
            dpi,
        })
    }
}

/// 让虚拟屏推荐值等于主屏 DPI 所需的物理尺寸（毫米）。
/// 例：1920×1200 @120dpi → 406×254mm。
pub fn target_mm(p: Primary) -> (u16, u16) {
    let dpi = p.dpi.max(48) as f64;
    let w = (25.4 * p.width as f64 / dpi).round();
    let h = (25.4 * p.height as f64 / dpi).round();
    (w.clamp(100.0, 2000.0) as u16, h.clamp(60.0, 2000.0) as u16)
}

fn reg_key_names(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let sub = wide(path);
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, pcw(&sub), None, KEY_READ, &mut hkey) != ERROR_SUCCESS
        {
            return out;
        }
        let mut idx = 0u32;
        loop {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            let rc = RegEnumKeyExW(
                hkey,
                idx,
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            );
            if rc != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
            idx += 1;
        }
        let _ = RegCloseKey(hkey);
    }
    out
}

fn reg_edid(path: &str) -> Option<Vec<u8>> {
    let sub = wide(path);
    let val = wide("EDID");
    let mut len = 0u32;
    unsafe {
        let rc = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            pcw(&sub),
            pcw(&val),
            RRF_RT_REG_BINARY,
            None,
            None,
            Some(&mut len),
        );
        if rc != ERROR_SUCCESS || len < 128 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let rc = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            pcw(&sub),
            pcw(&val),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr() as *mut std::ffi::c_void),
            Some(&mut len),
        );
        if rc != ERROR_SUCCESS {
            return None;
        }
        buf.truncate(len as usize);
        Some(buf)
    }
}

fn mfg_id(edid: &[u8]) -> String {
    if edid.len() < 10 {
        return String::new();
    }
    let a = (edid[8] >> 2) & 0x1F;
    let b = ((edid[8] & 0x03) << 3) | ((edid[9] >> 5) & 0x07);
    let c = edid[9] & 0x1F;
    [a, b, c]
        .iter()
        .map(|v| char::from(b'A' + v.wrapping_sub(1)))
        .collect()
}

fn find_vdd_key() -> Option<String> {
    for mfg in reg_key_names(ENUM_DISPLAY) {
        let mfg_path = format!(r"{ENUM_DISPLAY}\{mfg}");
        for inst in reg_key_names(&mfg_path) {
            let path = format!(r"{mfg_path}\{inst}\Device Parameters");
            if let Some(edid) = reg_edid(&path) {
                if edid.len() >= 128 {
                    let m = mfg_id(&edid);
                    let name = String::from_utf8_lossy(&edid[8..10]).to_string();
                    let _ = name;
                    if m == "MTT" || edid.windows(6).any(|w| w == b"VDD by") {
                        return Some(path);
                    }
                }
            }
        }
    }
    None
}

/// EDID 里记录的物理尺寸：(宽 cm, 高 cm, 详细时序宽 mm, 详细时序高 mm)
fn edid_size(edid: &[u8]) -> Option<(u8, u8, u16, u16)> {
    if edid.len() < 128 {
        return None;
    }
    let cm_w = edid[21];
    let cm_h = edid[22];
    let o = 54usize;
    let pc = edid[o] as u16 | ((edid[o + 1] as u16) << 8);
    if pc == 0 || edid.len() < o + 18 {
        return Some((cm_w, cm_h, 0, 0));
    }
    let mm_w = edid[o + 12] as u16 | (((edid[o + 14] as u16) >> 4) << 8);
    let mm_h = edid[o + 13] as u16 | (((edid[o + 14] as u16) & 0x0F) << 8);
    Some((cm_w, cm_h, mm_w, mm_h))
}

/// 以模板为基础，写入目标物理尺寸并重算校验和。
pub fn build_edid(template: &[u8], mm_w: u16, mm_h: u16) -> Vec<u8> {
    let mut bin = template.to_vec();
    if bin.len() < 128 {
        bin = DEFAULT_EDID.to_vec();
    }
    bin[21] = ((mm_w as f32 / 10.0).round() as u16).min(255) as u8;
    bin[22] = ((mm_h as f32 / 10.0).round() as u16).min(255) as u8;
    let o = 54usize;
    let pc = bin[o] as u16 | ((bin[o + 1] as u16) << 8);
    if pc != 0 && bin.len() >= o + 18 {
        bin[o + 12] = (mm_w & 0xFF) as u8;
        bin[o + 13] = (mm_h & 0xFF) as u8;
        bin[o + 14] = ((((mm_w >> 8) & 0x0F) << 4) | ((mm_h >> 8) & 0x0F)) as u8;
    }
    // 基础块校验和
    let mut sum: u32 = 0;
    for i in 0..127 {
        sum += bin[i] as u32;
    }
    bin[127] = ((256 - (sum % 256)) % 256) as u8;
    // 扩展块校验和（如果有）
    if bin.len() >= 256 && bin[126] > 0 {
        let mut s2: u32 = 0;
        for i in 128..255 {
            s2 += bin[i] as u32;
        }
        bin[255] = ((256 - (s2 % 256)) % 256) as u8;
    }
    bin
}

fn vdd_settings_path() -> PathBuf {
    Path::new(VDD_DIR).join("vdd_settings.xml")
}

fn user_edid_path() -> PathBuf {
    Path::new(VDD_DIR).join("user_edid.bin")
}

fn set_custom_edid_enabled() -> Result<(), String> {
    let path = vdd_settings_path();
    let raw = std::fs::read_to_string(&path).map_err(|e| format!("读取 vdd_settings.xml 失败: {e}"))?;
    if raw.contains("<CustomEdid>true</CustomEdid>") {
        return Ok(());
    }
    if !raw.contains("<CustomEdid>false</CustomEdid>") {
        return Err("vdd_settings.xml 里没有 CustomEdid 配置项".into());
    }
    let patched = raw.replace("<CustomEdid>false</CustomEdid>", "<CustomEdid>true</CustomEdid>");
    std::fs::write(&path, patched).map_err(|e| format!("写入 vdd_settings.xml 失败: {e}"))
}

fn is_admin() -> bool {
    unsafe { IsUserAnAdmin().as_bool() }
}

fn find_vdd_instance() -> Option<String> {
    for inst in reg_key_names(ENUM_ROOT_VDD) {
        return Some(format!(r"ROOT\VIRTUAL_DISPLAY_DRIVER\{inst}"));
    }
    None
}

fn reload_device() -> Result<(), String> {
    let inst = find_vdd_instance().ok_or("找不到虚拟显示驱动设备实例")?;
    let mut last = String::new();
    for args in [
        vec!["/disable-device".to_string(), inst.clone()],
        vec!["/enable-device".to_string(), inst.clone()],
    ] {
        let out = std::process::Command::new("pnputil.exe")
            .args(&args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("调用 pnputil 失败: {e}"))?;
        if !out.status.success() {
            last = String::from_utf8_lossy(&out.stdout).to_string();
        }
        std::thread::sleep(std::time::Duration::from_millis(1800));
    }
    if last.is_empty() {
        Ok(())
    } else {
        Err(format!("pnputil 返回失败: {}", last.trim()))
    }
}

fn throttle_path() -> PathBuf {
    config::data_dir().join(".vdd-align-try")
}

fn throttled() -> bool {
    let p = throttle_path();
    let Ok(txt) = std::fs::read_to_string(&p) else {
        return false;
    };
    let Ok(ts) = txt.trim().parse::<u64>() else {
        return false;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    now.saturating_sub(ts) < THROTTLE_SECS
}

fn mark_throttle() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = std::fs::write(throttle_path(), now.to_string());
}

fn elevate_self(arg: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_w = wide(&exe.to_string_lossy());
    let op_w = wide("runas");
    let arg_w = wide(arg);
    let h = unsafe {
        ShellExecuteW(
            None,
            pcw(&op_w),
            pcw(&exe_w),
            pcw(&arg_w),
            PCWSTR::null(),
            SW_HIDE,
        )
    };
    h.0 as isize > 32
}

/// 只做写盘：生成对齐 EDID 并打开 CustomEdid。返回是否发生了改动。
pub fn write_aligned_edid(p: Primary) -> Result<(u16, u16, bool), String> {
    if !Path::new(VDD_DIR).exists() {
        return Err("未安装虚拟显示驱动（C:\\VirtualDisplayDriver 不存在）".into());
    }
    let (mm_w, mm_h) = target_mm(p);
    let template = find_vdd_key()
        .as_deref()
        .and_then(reg_edid)
        .unwrap_or_else(|| DEFAULT_EDID.to_vec());
    let bin = build_edid(&template, mm_w, mm_h);

    let cur_size = reg_edid(&find_vdd_key().unwrap_or_default()).and_then(|e| edid_size(&e));
    let already = matches!(cur_size, Some((cw, ch, mw, mh))
        if (cw as i32 - (mm_w as i32 / 10)).abs() <= 1
            && (ch as i32 - (mm_h as i32 / 10)).abs() <= 1
            && (mw as i32 - mm_w as i32).abs() <= 12
            && (mh as i32 - mm_h as i32).abs() <= 12);

    let path = user_edid_path();
    let need_file = match std::fs::read(&path) {
        Ok(old) => old.len() != bin.len() || old[21] != bin[21] || old[22] != bin[22] || old[66..70] != bin[66..70],
        Err(_) => true,
    };
    let mut changed = false;
    if need_file {
        std::fs::write(&path, &bin).map_err(|e| format!("写入 user_edid.bin 失败: {e}"))?;
        changed = true;
    }
    if set_custom_edid_enabled().is_ok() {
        // 已开启时无副作用
    }
    Ok((mm_w, mm_h, changed || !already))
}

/// 写盘 + 重载设备（需要管理员；普通权限下自动提权）。
pub fn ensure_aligned(auto: bool) -> Result<String, String> {
    let p = primary().ok_or("读取主显示器分辨率/DPI 失败")?;
    let (mm_w, mm_h) = target_mm(p);
    let cur = find_vdd_key().and_then(|k| reg_edid(&k));
    if let Some(edid) = cur.as_ref() {
        if let Some((cw, ch, mw, mh)) = edid_size(edid) {
            let aligned = (cw as i32 - (mm_w as i32 / 10)).abs() <= 1
                && (ch as i32 - (mm_h as i32 / 10)).abs() <= 1
                && (mw as i32 - mm_w as i32).abs() <= 12
                && (mh as i32 - mm_h as i32).abs() <= 12;
            if aligned {
                log(&format!(
                    "OK already primary={}x{}@{}dpi target={}x{}mm edid={}x{}cm/{0}x{1}",
                    p.width, p.height, p.dpi, mm_w, mm_h, cw, ch
                ));
                return Ok(format!("已对齐（虚拟屏 {cw}×{ch}cm，主屏 {mm_w}×{mm_h}mm 等效）"));
            }
        }
    }

    let (mm_w2, mm_h2, changed) = write_aligned_edid(p)?;
    log(&format!(
        "WRITE primary={}x{}@{}dpi target={}x{}mm changed={}",
        p.width, p.height, p.dpi, mm_w2, mm_h2, changed
    ));
    if !changed {
        return Ok("虚拟屏 EDID 已是目标尺寸".into());
    }

    if is_admin() {
        reload_device()?;
        log("RELOAD ok (admin)");
        return Ok(format!("已对齐并重载：{mm_w2}×{mm_h2}mm"));
    }

    if auto {
        if throttled() {
            log("ELEVATE skipped (24h throttle)");
            return Ok("已写入，等待下次重载生效".into());
        }
        mark_throttle();
        if elevate_self("--vdd-apply") {
            log("ELEVATE requested");
            return Ok("已写入，正在以管理员身份应用".into());
        }
        log("ELEVATE failed (uac)");
        return Err("需要管理员权限重载虚拟显示设备".into());
    }
    Err("需要管理员权限重载虚拟显示设备".into())
}

/// `--vdd-apply`：管理员进程入口，写盘并重载。
pub fn apply_and_reload() -> Result<String, String> {
    let p = primary().ok_or("读取主显示器分辨率/DPI 失败")?;
    let (mm_w, mm_h, changed) = write_aligned_edid(p)?;
    reload_device()?;
    log(&format!("APPLY admin=true target={mm_w}x{mm_h}mm changed={changed}"));
    Ok(format!("{mm_w}×{mm_h}mm"))
}
