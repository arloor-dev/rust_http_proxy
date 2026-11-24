//! Cross-platform OS system proxy controller (macOS `networksetup`, Windows registry + WinINet).
//! Always snapshots existing proxy settings before enabling and restores them on disable/exit
//! so stopping the proxy never leaves the OS with broken network settings.

use std::sync::{Mutex, OnceLock};

use anyhow::Result;

#[derive(Clone, Debug)]
struct ActiveProxyState {
    target_addr: String,
    #[cfg(target_os = "macos")]
    macos_snapshots: Vec<macos::ServiceProxySnapshot>,
    #[cfg(target_os = "windows")]
    win_snapshot: windows::WinProxySnapshot,
}

static ACTIVE_STATE: OnceLock<Mutex<Option<ActiveProxyState>>> = OnceLock::new();

fn slot() -> &'static Mutex<Option<ActiveProxyState>> {
    ACTIVE_STATE.get_or_init(|| Mutex::new(None))
}

pub fn is_enabled() -> bool {
    slot().lock().map(|guard| guard.is_some()).unwrap_or(false)
}

pub fn active_target() -> Option<String> {
    slot()
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|s| s.target_addr.clone()))
}

pub fn enable(host: &str, port: u16) -> Result<()> {
    let connect_host = match host.trim() {
        "" | "0.0.0.0" | "::" => "127.0.0.1",
        other => other,
    };
    if is_enabled() {
        let _ = disable();
    }

    #[cfg(target_os = "macos")]
    {
        let snapshots = macos::enable_proxy(connect_host, port)?;
        if let Ok(mut guard) = slot().lock() {
            *guard = Some(ActiveProxyState {
                target_addr: format!("{connect_host}:{port}"),
                macos_snapshots: snapshots,
            });
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        let snapshot = windows::enable_proxy(connect_host, port)?;
        if let Ok(mut guard) = slot().lock() {
            *guard = Some(ActiveProxyState {
                target_addr: format!("{connect_host}:{port}"),
                win_snapshot: snapshot,
            });
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (connect_host, port);
        Err(anyhow::anyhow!("当前平台暂不支持自动切换系统代理，请手动设置 HTTP_PROXY/HTTPS_PROXY"))
    }
}

pub fn disable() -> Result<()> {
    let prev = slot().lock().ok().and_then(|mut guard| guard.take());
    let Some(state) = prev else {
        return Ok(());
    };

    #[cfg(target_os = "macos")]
    {
        macos::restore_proxies(&state.macos_snapshots)
    }

    #[cfg(target_os = "windows")]
    {
        windows::restore_proxy(&state.win_snapshot)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = state;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::process::Command;

    use anyhow::{Context, Result, anyhow};

    #[derive(Clone, Debug)]
    struct ProxyEntry {
        enabled: bool,
        server: String,
        port: u16,
    }

    #[derive(Clone, Debug)]
    pub struct ServiceProxySnapshot {
        service: String,
        http: ProxyEntry,
        https: ProxyEntry,
    }

    fn run_networksetup(args: &[&str]) -> Result<String> {
        let output = Command::new("networksetup")
            .args(args)
            .output()
            .context("调用 macOS networksetup 失败")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(anyhow!(
                "networksetup {} 失败: {}",
                args.join(" "),
                if stderr.is_empty() {
                    output.status.to_string()
                } else {
                    stderr
                }
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn parse_proxy_entry(output: &str) -> ProxyEntry {
        let mut enabled = false;
        let mut server = String::new();
        let mut port = 0u16;
        for line in output.lines() {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim();
                let val = v.trim();
                match key {
                    "Enabled" => enabled = val.eq_ignore_ascii_case("yes"),
                    "Server" => server = val.to_owned(),
                    "Port" => port = val.parse().unwrap_or(0),
                    _ => {}
                }
            }
        }
        ProxyEntry { enabled, server, port }
    }

    fn list_target_services() -> Result<Vec<String>> {
        let out = run_networksetup(&["-listallnetworkservices"])?;
        let mut all_enabled = Vec::new();
        for line in out.lines().skip(1) {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('*') {
                continue;
            }
            all_enabled.push(trimmed.to_owned());
        }
        // Prefer network services that currently have an IPv4/IPv6 address assigned.
        let mut active = Vec::new();
        for svc in &all_enabled {
            if let Ok(info) = run_networksetup(&["-getinfo", svc]) {
                let has_ip = info.lines().any(|line| {
                    line.starts_with("IP address:")
                        && !line.trim_end().ends_with("none")
                        && !line.trim_end().ends_with(':')
                });
                if has_ip {
                    active.push(svc.clone());
                }
            }
        }
        if !active.is_empty() {
            return Ok(active);
        }
        // Fallback to Wi-Fi / Ethernet services if none had an IPv4 line.
        let fallback: Vec<String> = all_enabled
            .into_iter()
            .filter(|s| {
                let lower = s.to_ascii_lowercase();
                lower.contains("wi-fi") || lower.contains("ethernet") || lower.contains("lan")
            })
            .collect();
        if fallback.is_empty() {
            return Err(anyhow!("未检测到可用的 macOS 网络服务（Wi-Fi / 以太网）"));
        }
        Ok(fallback)
    }

    pub fn enable_proxy(host: &str, port: u16) -> Result<Vec<ServiceProxySnapshot>> {
        let services = list_target_services()?;
        let port_str = port.to_string();
        let mut snapshots = Vec::with_capacity(services.len());
        for svc in services {
            let http = parse_proxy_entry(&run_networksetup(&["-getwebproxy", &svc])?);
            let https = parse_proxy_entry(&run_networksetup(&["-getsecurewebproxy", &svc])?);
            snapshots.push(ServiceProxySnapshot {
                service: svc.clone(),
                http,
                https,
            });
            run_networksetup(&["-setwebproxy", &svc, host, &port_str])?;
            run_networksetup(&["-setsecurewebproxy", &svc, host, &port_str])?;
            run_networksetup(&["-setwebproxystate", &svc, "on"])?;
            run_networksetup(&["-setsecurewebproxystate", &svc, "on"])?;
        }
        Ok(snapshots)
    }

    pub fn restore_proxies(snapshots: &[ServiceProxySnapshot]) -> Result<()> {
        let mut first_err = None;
        for snap in snapshots {
            let res: Result<()> = (|| {
                if snap.http.enabled && !snap.http.server.is_empty() && snap.http.port > 0 {
                    let p = snap.http.port.to_string();
                    run_networksetup(&["-setwebproxy", &snap.service, &snap.http.server, &p])?;
                    run_networksetup(&["-setwebproxystate", &snap.service, "on"])?;
                } else {
                    run_networksetup(&["-setwebproxystate", &snap.service, "off"])?;
                }
                if snap.https.enabled && !snap.https.server.is_empty() && snap.https.port > 0 {
                    let p = snap.https.port.to_string();
                    run_networksetup(&["-setsecurewebproxy", &snap.service, &snap.https.server, &p])?;
                    run_networksetup(&["-setsecurewebproxystate", &snap.service, "on"])?;
                } else {
                    run_networksetup(&["-setsecurewebproxystate", &snap.service, "off"])?;
                }
                Ok(())
            })();
            if let Err(err) = res
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use std::ffi::c_void;
    use std::os::windows::process::CommandExt as _;
    use std::process::Command;

    use anyhow::{Context, Result, anyhow};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const REG_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    const INTERNET_OPTION_REFRESH: u32 = 37;
    const INTERNET_OPTION_SETTINGS_CHANGED: u32 = 39;

    #[link(name = "wininet")]
    unsafe extern "system" {
        fn InternetSetOptionW(
            h_internet: *mut c_void, dw_option: u32, lp_buffer: *mut c_void, dw_buffer_length: u32,
        ) -> i32;
    }

    #[derive(Clone, Debug)]
    pub struct WinProxySnapshot {
        enabled: bool,
        server: Option<String>,
    }

    fn reg_query(value: &str) -> Option<String> {
        let out = Command::new("reg")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["query", REG_KEY, "/v", value])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        for line in stdout.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with(value) {
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() >= 3 {
                    return Some(parts[2..].join(" "));
                }
            }
        }
        None
    }

    fn reg_set(value: &str, kind: &str, data: &str) -> Result<()> {
        let out = Command::new("reg")
            .creation_flags(CREATE_NO_WINDOW)
            .args(["add", REG_KEY, "/v", value, "/t", kind, "/d", data, "/f"])
            .output()
            .context("调用 Windows reg.exe 失败")?;
        if !out.status.success() {
            return Err(anyhow!("设置系统代理注册表项 {value} 失败: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        Ok(())
    }

    fn notify_wininet() {
        unsafe {
            let _ = InternetSetOptionW(std::ptr::null_mut(), INTERNET_OPTION_SETTINGS_CHANGED, std::ptr::null_mut(), 0);
            let _ = InternetSetOptionW(std::ptr::null_mut(), INTERNET_OPTION_REFRESH, std::ptr::null_mut(), 0);
        }
    }

    pub fn enable_proxy(host: &str, port: u16) -> Result<WinProxySnapshot> {
        let prev_enabled = reg_query("ProxyEnable")
            .map(|v| v == "0x1" || v == "1")
            .unwrap_or(false);
        let prev_server = reg_query("ProxyServer");

        reg_set("ProxyServer", "REG_SZ", &format!("{host}:{port}"))?;
        reg_set("ProxyEnable", "REG_DWORD", "1")?;
        notify_wininet();

        Ok(WinProxySnapshot {
            enabled: prev_enabled,
            server: prev_server,
        })
    }

    pub fn restore_proxy(snap: &WinProxySnapshot) -> Result<()> {
        if let Some(server) = &snap.server {
            let _ = reg_set("ProxyServer", "REG_SZ", server);
        }
        reg_set("ProxyEnable", "REG_DWORD", if snap.enabled { "1" } else { "0" })?;
        notify_wininet();
        Ok(())
    }
}
