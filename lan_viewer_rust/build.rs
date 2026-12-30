// 把 assets\xikan.ico 编进 exe 资源，任务栏/资源管理器/Alt-Tab 才显示息看图标
use std::path::PathBuf;
use std::process::Command;

fn find_rc() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("RC_EXE") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return Some(pb);
        }
    }
    let mut best: Option<(Vec<u32>, PathBuf)> = None;
    for root in [
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ] {
        let rd = match std::fs::read_dir(root) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let ver: Vec<u32> = name
                .split('.')
                .filter_map(|s| s.parse::<u32>().ok())
                .collect();
            if ver.is_empty() {
                continue;
            }
            for arch in ["x64", "x86"] {
                let p = e.path().join(arch).join("rc.exe");
                if p.exists() {
                    let better = match &best {
                        None => true,
                        Some((v, _)) => ver > *v,
                    };
                    if better {
                        best = Some((ver.clone(), p));
                    }
                    break;
                }
            }
        }
    }
    best.map(|(_, p)| p)
}

fn main() {
    println!("cargo:rerun-if-changed=assets/xikan.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() != "windows" {
        return;
    }
    let ico = match std::fs::canonicalize("assets/xikan.ico") {
        Ok(p) => p,
        Err(_) => {
            println!("cargo:warning=assets/xikan.ico 不存在，跳过图标资源");
            return;
        }
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc_file = out.join("xikan_icon.rc");
    let rc_src = format!("1 ICON \"{}\"\n", ico.to_string_lossy().replace('\\', "\\\\"));
    if std::fs::write(&rc_file, rc_src).is_err() {
        println!("cargo:warning=写 .rc 失败，跳过图标资源");
        return;
    }
    let res = out.join("xikan_icon.res");
    let rc = match find_rc() {
        Some(p) => p,
        None => {
            println!("cargo:warning=未找到 rc.exe，跳过图标资源");
            return;
        }
    };
    match Command::new(&rc)
        .arg("/nologo")
        .arg(format!("/fo{}", res.display()))
        .arg(&rc_file)
        .output()
    {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            println!(
                "cargo:warning=rc.exe 编译图标失败: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            return;
        }
        Err(e) => {
            println!("cargo:warning=rc.exe 调用失败: {}", e);
            return;
        }
    }
    println!("cargo:rustc-link-arg-bins={}", res.display());
}
