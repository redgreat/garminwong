//! 开机启动：把当前可执行文件登记到系统的自启位置。
//!
//! - macOS：`~/Library/LaunchAgents/com.wangcw.garminwong.plist` + `launchctl`
//! - Windows：`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下的 `GarminWong` 值
//! - Linux：`~/.config/autostart/garminwong.desktop`
//!
//! 不依赖额外 crate，全部用标准库 + 系统命令。

use std::path::PathBuf;
use std::process::Command;

pub const LABEL: &str = "com.wangcw.garminwong";

/// 登记结果：写到了哪里、以及有没有立刻在 launchd 里生效。
pub struct Report {
    pub path: PathBuf,
    /// macOS 上 launchctl 加载成功才算 true；false 时下次登录仍会生效
    ///（`~/Library/LaunchAgents` 里的 plist 由 launchd 在登录时自动加载）。
    pub active_now: bool,
}

/// 自启项是否存在（只看落盘状态，不去问 launchd）。
pub fn is_enabled() -> bool {
    if cfg!(target_os = "windows") {
        return registry_has_entry();
    }
    entry_path().map(|p| p.exists()).unwrap_or(false)
}

/// 写入自启项；成功返回登记位置。
pub fn enable() -> Result<Report, String> {
    let exe = current_exe()?;
    if cfg!(target_os = "windows") {
        write_registry(&exe)?;
        return Ok(Report {
            path: PathBuf::from(REG_KEY_DISPLAY),
            active_now: true,
        });
    }
    let path = entry_path().ok_or_else(|| "无法确定自启项位置（拿不到用户目录）".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建 {} 失败: {e}", parent.display()))?;
    }
    std::fs::write(&path, render(&exe))
        .map_err(|e| format!("写入 {} 失败: {e}", path.display()))?;
    let active_now = activate(&path);
    Ok(Report { path, active_now })
}

/// 删除自启项。
pub fn disable() -> Result<(), String> {
    if cfg!(target_os = "windows") {
        remove_registry();
        return Ok(());
    }
    let path = entry_path().ok_or_else(|| "无法确定自启项位置（拿不到用户目录）".to_string())?;
    deactivate(&path);
    if path.exists() {
        std::fs::remove_file(&path).map_err(|e| format!("删除 {} 失败: {e}", path.display()))?;
    }
    Ok(())
}

fn current_exe() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("拿不到当前可执行文件路径: {e}"))?;
    // macOS 上 current_exe 可能解析到 /private/var 之类的真实路径，自启项用规范化后的路径。
    Ok(exe.canonicalize().unwrap_or(exe))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| directories::UserDirs::new().map(|d| d.home_dir().to_path_buf()))
}

fn entry_path() -> Option<PathBuf> {
    let home = home()?;
    if cfg!(target_os = "macos") {
        Some(home.join(format!("Library/LaunchAgents/{LABEL}.plist")))
    } else {
        Some(home.join(".config/autostart/garminwong.desktop"))
    }
}

/// Windows 自启用的注册表位置（仅用于显示 / 诊断）。
const REG_KEY_DISPLAY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run\GarminWong";

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// 自启时真正要执行的命令行。
///
/// 装在 `.app` 里（`/Applications/GarminWong.app/Contents/MacOS/garminwong`）时
/// 用 `open -a <bundle>` 拉起，走 LaunchServices，Dock 图标 / 应用名 / 单实例才正常；
/// 直接跑可执行文件虽然也能起来，但会绕过 LaunchServices。
fn program_args(exe: &PathBuf) -> Vec<String> {
    let exe_str = exe.display().to_string();
    if cfg!(target_os = "macos") {
        if let Some(idx) = exe_str.find(".app/Contents/MacOS/") {
            let bundle = &exe_str[..idx + 4];
            return vec![
                "/usr/bin/open".to_string(),
                "-a".to_string(),
                bundle.to_string(),
            ];
        }
    }
    vec![exe_str]
}

fn render(exe: &PathBuf) -> String {
    if cfg!(target_os = "macos") {
        let args: Vec<String> = program_args(exe)
            .iter()
            .map(|a| format!("<string>{}</string>", xml_escape(a)))
            .collect();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>{}</array>
  <key>RunAtLoad</key><true/>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardOutPath</key><string>/tmp/garminwong-autostart.log</string>
  <key>StandardErrorPath</key><string>/tmp/garminwong-autostart.log</string>
</dict>
</plist>
"#,
            args.join("")
        )
    } else {
        format!(
            r#"[Desktop Entry]
Type=Application
Name=GarminWong
Comment=Garmin FIT → MQTT
Exec={exe}
X-GNOME-Autostart-enabled=true
Terminal=false
"#,
            exe = exe.display()
        )
    }
}

/// 让 launchd 立刻加载这个 plist，返回是否成功。
///
/// 先试新版 API（`bootstrap gui/<uid> <plist>`），再退回老 API（`load -w`）；
/// 两条路都不通也不当失败——文件已经落在 `~/Library/LaunchAgents`，下次登录必然生效。
fn activate(plist: &PathBuf) -> bool {
    if !cfg!(target_os = "macos") {
        return true;
    }
    let path = plist.display().to_string();
    if let Some(uid) = current_uid() {
        // 同名 job 已存在时 bootstrap 会报 already loaded，先 bootout 掉。
        let _ = Command::new("launchctl")
            .args(["bootout", &format!("gui/{uid}/{LABEL}")])
            .output();
        if let Ok(out) = Command::new("launchctl")
            .args(["bootstrap", &format!("gui/{uid}"), &path])
            .output()
        {
            if out.status.success() {
                return true;
            }
        }
    }
    let _ = Command::new("launchctl").args(["unload", &path]).output();
    Command::new("launchctl")
        .args(["load", "-w", &path])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn current_uid() -> Option<u32> {
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
}

fn deactivate(plist: &PathBuf) {
    if cfg!(target_os = "macos") {
        let _ = Command::new("launchctl")
            .args(["unload", &plist.display().to_string()])
            .output();
    }
}

fn write_registry(exe: &PathBuf) -> Result<(), String> {
    let cmd = format!("\"{}\"", exe.display());
    let out = Command::new("reg")
        .args([
            "add",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "GarminWong",
            "/t",
            "REG_SZ",
            "/d",
            &cmd,
            "/f",
        ])
        .output()
        .map_err(|e| format!("调用 reg 失败: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "写入注册表失败: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

fn remove_registry() {
    let _ = Command::new("reg")
        .args([
            "delete",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "GarminWong",
            "/f",
        ])
        .output();
}

fn registry_has_entry() -> bool {
    Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "GarminWong",
        ])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// 平台说明，设置页里显示给用户看。
pub fn platform_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "写入 ~/Library/LaunchAgents，登录后自动启动（需要时可在「系统设置 → 通用 → 登录项」里改）"
    } else if cfg!(target_os = "windows") {
        "写入当前用户的注册表 Run 键，登录后自动启动（可在「任务管理器 → 启动」里改）"
    } else {
        "写入 ~/.config/autostart，登录后自动启动"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_escape_escapes_specials() {
        assert_eq!(xml_escape("a&b<c>\"d\""), "a&amp;b&lt;c&gt;&quot;d&quot;");
    }

    #[test]
    fn entry_path_points_under_home() {
        if let Some(p) = entry_path() {
            assert!(p.to_string_lossy().contains("GarminWong") || p.to_string_lossy().contains("garminwong"));
        }
    }

    #[test]
    fn bundle_exe_launches_via_open() {
        let p = PathBuf::from("/Applications/GarminWong.app/Contents/MacOS/garminwong");
        let args = program_args(&p);
        if cfg!(target_os = "macos") {
            assert_eq!(args, vec!["/usr/bin/open", "-a", "/Applications/GarminWong.app"]);
        } else {
            assert_eq!(args, vec![p.display().to_string()]);
        }
    }

    #[test]
    fn plain_exe_runs_directly() {
        let p = PathBuf::from("/usr/local/bin/garminwong");
        assert_eq!(program_args(&p), vec!["/usr/local/bin/garminwong"]);
    }
}
