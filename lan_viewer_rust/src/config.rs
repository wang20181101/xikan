//! 息看配置文件：%LOCALAPPDATA%\Xikan\config.json
//!
//! 所有界面可改的行为都集中在这里，设置窗口读写同一份文件；
//! 读取失败或字段缺失一律回落到默认值，避免旧版本配置把程序卡住。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// 单字符主键，例如 "Q"
    pub key: String,
}

impl Default for Hotkey {
    fn default() -> Self {
        Hotkey {
            ctrl: true,
            alt: true,
            shift: false,
            win: false,
            key: "Q".to_string(),
        }
    }
}

impl Hotkey {
    pub fn label(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.win {
            parts.push("Win");
        }
        let key = self.key.trim();
        let key = if key.is_empty() { "Q" } else { key };
        if parts.is_empty() {
            return key.to_string();
        }
        format!("{}+{}", parts.join("+"), key)
    }

    pub fn is_valid(&self) -> bool {
        (self.ctrl || self.alt || self.shift || self.win) && !self.key.trim().is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 开机自动启动（写入 HKCU Run）
    pub autostart: bool,
    /// 双击启动时直接弹出设置界面
    pub open_settings_on_launch: bool,
    /// 看屏服务端口
    pub port: u16,
    /// 画质档位：0 流畅 / 1 标准 / 2 高清
    pub quality: u8,
    /// 允许局域网其他设备控制这台电脑的键鼠
    pub allow_remote_input: bool,
    /// 息屏快捷键
    pub hotkey: Hotkey,
    /// 息屏后允许鼠标等物理输入唤醒（默认关：只允许键盘唤醒）
    pub allow_physical_wake: bool,
    /// 点亮屏幕后需要登录（默认否：直接回到桌面）
    pub require_login_on_wake: bool,
    /// 检测到影子会话（远程接管）时自动登出
    pub shadow_logoff: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            autostart: false,
            open_settings_on_launch: true,
            port: 9000,
            quality: 1,
            // 默认放开：网页端可自由开启/关闭键鼠控制，选择自动落盘
            allow_remote_input: true,
            hotkey: Hotkey::default(),
            // 默认关：息屏后只有键盘能唤醒；勾选后才允许鼠标、电源键、开盖等方式唤醒
            allow_physical_wake: false,
            require_login_on_wake: false,
            shadow_logoff: true,
        }
    }
}

impl Config {
    pub fn sanitize(&mut self) {
        if self.port < 1024 {
            self.port = 9000;
        }
        if self.quality > 2 {
            self.quality = 1;
        }
        if !self.hotkey.is_valid() {
            self.hotkey = Hotkey::default();
        }
        let k = self.hotkey.key.trim().to_uppercase();
        self.hotkey.key = if k.chars().count() == 1 {
            k
        } else {
            k.chars().next().map(|c| c.to_string()).unwrap_or_else(|| "Q".to_string())
        };
    }
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("Xikan");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

fn store() -> &'static Mutex<Config> {
    static S: OnceLock<Mutex<Config>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(load_from_disk()))
}

fn load_from_disk() -> Config {
    let path = config_path();
    let mut cfg = match std::fs::read_to_string(&path) {
        // 安装程序写出的文件可能带 UTF-8 BOM，先去掉再解析
        Ok(text) => serde_json::from_str::<Config>(text.trim_start_matches('\u{feff}'))
            .unwrap_or_default(),
        Err(_) => Config::default(),
    };
    cfg.sanitize();
    cfg
}

/// 进程内共享的一份配置快照
pub fn get() -> Config {
    match store().lock() {
        Ok(g) => g.clone(),
        Err(p) => p.into_inner().clone(),
    }
}

/// 覆盖写入并落盘；返回 false 表示写文件失败（内存值仍已更新）
pub fn set(cfg: Config) -> bool {
    let mut c = cfg;
    c.sanitize();
    if let Ok(mut g) = store().lock() {
        *g = c.clone();
    }
    let text = match serde_json::to_string_pretty(&c) {
        Ok(t) => t,
        Err(_) => return false,
    };
    std::fs::write(config_path(), text).is_ok()
}

/// 首次运行写一份默认配置，方便用户直接改文件
pub fn ensure_file() {
    if !config_path().exists() {
        let _ = set(Config::default());
    }
}

/// 网页端手动开启/关闭键鼠控制时，把结果持久化到配置，重启后保留。
/// 返回 false 表示写文件失败（内存开关仍已生效）。
pub fn set_remote_input(on: bool) -> bool {
    let mut cfg = get();
    if cfg.allow_remote_input == on {
        return true;
    }
    cfg.allow_remote_input = on;
    set(cfg)
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Xikan";

#[cfg(windows)]
pub fn set_autostart(enable: bool) -> bool {
    use std::ffi::c_void;
    type Hkey = isize;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegCreateKeyExW(
            hkey: Hkey,
            sub: *const u16,
            reserved: u32,
            class: *const u16,
            options: u32,
            sam: u32,
            sa: *mut c_void,
            out: *mut Hkey,
            disp: *mut u32,
        ) -> i32;
        fn RegSetValueExW(hkey: Hkey, name: *const u16, reserved: u32, ty: u32, data: *const u8, len: u32) -> i32;
        fn RegDeleteValueW(hkey: Hkey, name: *const u16) -> i32;
        fn RegCloseKey(hkey: Hkey) -> i32;
    }
    const HKCU: Hkey = 0x8000_0001u32 as isize;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_SZ: u32 = 1;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe {
        let sub = wide(RUN_KEY);
        let mut key: Hkey = 0;
        let mut disp: u32 = 0;
        if RegCreateKeyExW(HKCU, sub.as_ptr(), 0, std::ptr::null(), 0, KEY_SET_VALUE, std::ptr::null_mut(), &mut key, &mut disp) != 0 {
            return false;
        }
        let name = wide(RUN_VALUE);
        let ok = if enable {
            let exe = std::env::current_exe()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            if exe.is_empty() {
                false
            } else {
                let cmd = format!("\"{}\"", exe);
                let data = wide(&cmd);
                let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
                RegSetValueExW(key, name.as_ptr(), 0, REG_SZ, bytes.as_ptr(), bytes.len() as u32) == 0
            }
        } else {
            let _ = RegDeleteValueW(key, name.as_ptr());
            true
        };
        RegCloseKey(key);
        ok
    }
}

#[cfg(not(windows))]
pub fn set_autostart(_enable: bool) -> bool {
    false
}
