//! Cross-platform OS integration: login autostart and one-click MITM CA certificate trust.

use std::path::Path;

use anyhow::Result;

#[cfg(target_os = "macos")]
const MACOS_LAUNCH_AGENT_LABEL: &str = "dev.arloor.rust-http-proxy.mitm-desktop";

#[cfg(target_os = "macos")]
fn macos_plist_path() -> Result<std::path::PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("无法定位用户主目录"))?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{MACOS_LAUNCH_AGENT_LABEL}.plist")))
}

pub fn is_autostart_enabled() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_plist_path().map(|p| p.exists()).unwrap_or(false)
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("reg")
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "query",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "RustHttpProxyMitmDesktop",
            ])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

pub fn set_autostart(enabled: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let plist = macos_plist_path()?;
        if !enabled {
            if plist.exists() {
                std::fs::remove_file(&plist)?;
            }
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|e| anyhow::anyhow!("无法获取当前程序路径: {e}"))?;
        write_macos_plist(&plist, &exe)
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        const VALUE_NAME: &str = "RustHttpProxyMitmDesktop";
        if !enabled {
            let _ = std::process::Command::new("reg")
                .creation_flags(CREATE_NO_WINDOW)
                .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
                .output();
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|e| anyhow::anyhow!("无法获取当前程序路径: {e}"))?;
        let cmd_val = format!("\"{}\" --background", exe.display());
        let out = std::process::Command::new("reg")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["add", RUN_KEY, "/v", VALUE_NAME, "/t", "REG_SZ", "/d", &cmd_val, "/f"])
            .output()?;
        if !out.status.success() {
            return Err(anyhow::anyhow!("写入开机自启注册表失败: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = enabled;
        Err(anyhow::anyhow!("当前平台暂不支持自动设置登录自启"))
    }
}

/// If login autostart is already enabled, verify that its recorded executable path matches
/// the running binary and update it automatically if the app was moved (e.g. from `dist/`
/// into `/Applications/`). Returns `Ok(true)` when an update was written.
pub fn sync_autostart_path_if_enabled() -> Result<bool> {
    if cfg!(debug_assertions) {
        return Ok(false);
    }

    let exe = std::env::current_exe().map_err(|e| anyhow::anyhow!("无法获取当前程序路径: {e}"))?;
    if should_skip_autostart_sync(&exe) {
        return Ok(false);
    }

    #[cfg(target_os = "macos")]
    {
        let plist = macos_plist_path()?;
        sync_macos_plist_at(&plist, &exe)
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        const VALUE_NAME: &str = "RustHttpProxyMitmDesktop";
        let out = std::process::Command::new("reg")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["query", RUN_KEY, "/v", VALUE_NAME])
            .output()?;
        if !out.status.success() {
            return Ok(false);
        }
        let expected = format!("\"{}\" --background", exe.display());
        let stdout = String::from_utf8_lossy(&out.stdout);
        if stdout.contains(&expected) {
            return Ok(false);
        }
        set_autostart(true)?;
        Ok(true)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Ok(false)
    }
}

fn should_skip_autostart_sync(exe: &Path) -> bool {
    let raw = exe.to_string_lossy();
    raw.contains("AppTranslocation") || raw.contains("/target/debug/") || raw.contains("\\target\\debug\\")
}

#[cfg(target_os = "macos")]
fn render_macos_plist(exe: &Path) -> String {
    let exe_escaped = escape_xml(&exe.display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{MACOS_LAUNCH_AGENT_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe_escaped}</string>
    <string>--background</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <false/>
</dict>
</plist>
"#
    )
}

#[cfg(target_os = "macos")]
fn write_macos_plist(plist: &Path, exe: &Path) -> Result<()> {
    if let Some(parent) = plist.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(plist, render_macos_plist(exe))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn extract_plist_program_path(content: &str) -> Option<String> {
    let after_key = content.split("<key>ProgramArguments</key>").nth(1)?;
    let array_start = after_key.find("<array>")?;
    let array_body = &after_key[array_start + "<array>".len()..];
    let array_end = array_body.find("</array>")?;
    let array_slice = &array_body[..array_end];
    let str_start = array_slice.find("<string>")?;
    let after_str = &array_slice[str_start + "<string>".len()..];
    let str_end = after_str.find("</string>")?;
    Some(unescape_xml(after_str[..str_end].trim()))
}

#[cfg(target_os = "macos")]
fn sync_macos_plist_at(plist: &Path, exe: &Path) -> Result<bool> {
    if !plist.exists() {
        return Ok(false);
    }
    let current = std::fs::read_to_string(plist)?;
    let desired = exe.display().to_string();
    let recorded = extract_plist_program_path(&current);
    let paths_match = recorded.as_deref().is_some_and(|rec| {
        if rec == desired {
            return true;
        }
        match (std::fs::canonicalize(rec), std::fs::canonicalize(exe)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    });
    if paths_match {
        return Ok(false);
    }
    write_macos_plist(plist, exe)?;
    Ok(true)
}

/// Install and trust the given MITM CA PEM certificate in the current user's OS trust store.
pub fn trust_ca_certificate(cert_path: &Path) -> Result<String> {
    if !cert_path.exists() {
        return Err(anyhow::anyhow!(
            "CA 证书文件不存在：{}（请先点击「生成本地 CA」或启动内置代理）",
            cert_path.display()
        ));
    }

    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("无法定位用户主目录"))?;
        let keychain = home.join("Library").join("Keychains").join("login.keychain-db");
        let output = std::process::Command::new("security")
            .args([
                "add-trusted-cert",
                "-r",
                "trustRoot",
                "-k",
                &keychain.display().to_string(),
                &cert_path.display().to_string(),
            ])
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(anyhow::anyhow!(
                "安装信任 CA 未完成（可能已取消授权）: {}",
                if stderr.is_empty() {
                    output.status.to_string()
                } else {
                    stderr
                }
            ));
        }
        Ok("已将 MITM CA 安装并设为登录钥匙串「始终信任」".to_owned())
    }

    #[cfg(target_os = "windows")]
    {
        let output = std::process::Command::new("certutil")
            .args(["-user", "-addstore", "Root", &cert_path.display().to_string()])
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(anyhow::anyhow!(
                "安装信任 CA 未完成: {}",
                if stderr.is_empty() {
                    output.status.to_string()
                } else {
                    stderr
                }
            ));
        }
        Ok("已将 MITM CA 安装至当前用户的「受信任的根证书颁发机构」".to_owned())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Err(anyhow::anyhow!("请手动信任证书文件：{}", cert_path.display()))
    }
}

#[cfg(target_os = "macos")]
fn escape_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(target_os = "macos")]
fn unescape_xml(input: &str) -> String {
    input
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn skips_ephemeral_dev_and_translocation_paths() {
        assert!(super::should_skip_autostart_sync(Path::new("/Users/me/repo/mitm-desktop/target/debug/mitm-desktop")));
        assert!(super::should_skip_autostart_sync(Path::new(
            "/private/var/folders/ab/AppTranslocation/1234/d/MITM Desktop.app/Contents/MacOS/mitm-desktop"
        )));
        assert!(!super::should_skip_autostart_sync(Path::new(
            "/Applications/MITM Desktop.app/Contents/MacOS/mitm-desktop"
        )));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn escapes_plist_xml_entities() {
        let escaped = super::escape_xml(r#"/Applications/A&B <1>"#);
        assert_eq!(escaped, "/Applications/A&amp;B &lt;1&gt;");
        assert_eq!(super::unescape_xml(&escaped), r#"/Applications/A&B <1>"#);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn syncs_macos_plist_only_when_enabled_and_path_changed() {
        let dir = std::env::temp_dir().join(format!("mitm-desktop-plist-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let plist = dir.join("test.plist");

        let old_exe =
            Path::new("/Users/me/rust_http_proxy/mitm-desktop/dist/MITM Desktop.app/Contents/MacOS/mitm-desktop");
        let new_exe = Path::new("/Applications/MITM & Desktop.app/Contents/MacOS/mitm-desktop");

        // Disabled (no plist): never creates one.
        assert!(!super::sync_macos_plist_at(&plist, new_exe).expect("sync when absent"));
        assert!(!plist.exists());

        // Enabled with old path: updates to new path.
        super::write_macos_plist(&plist, old_exe).expect("write old plist");
        assert_eq!(
            super::extract_plist_program_path(&std::fs::read_to_string(&plist).expect("read old")),
            Some(old_exe.display().to_string())
        );
        assert!(super::sync_macos_plist_at(&plist, new_exe).expect("sync stale path"));
        assert_eq!(
            super::extract_plist_program_path(&std::fs::read_to_string(&plist).expect("read new")),
            Some(new_exe.display().to_string())
        );

        // Already matching: no-op.
        assert!(!super::sync_macos_plist_at(&plist, new_exe).expect("sync matching path"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
