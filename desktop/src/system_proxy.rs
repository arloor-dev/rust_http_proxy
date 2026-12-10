//! Cross-platform OS system proxy controller (macOS `networksetup`, Windows WinINet per-connection options).
//! Always snapshots existing proxy settings before enabling and restores them on disable/exit
//! so stopping the proxy never leaves the OS with broken network settings.

use std::sync::{Mutex, OnceLock};

use anyhow::Result;

/// Tri-state status of "接管系统代理", matching Surge's macOS menu bar semantics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SystemProxyState {
    /// Disabled by the user.
    #[default]
    Off,
    /// Enabled by the user, but not currently effective (e.g. built-in proxy is stopped or
    /// another app overwrote the OS system proxy). Rendered as `−` (`NSControlStateValueMixed`)
    /// in the macOS menu bar tray.
    Inactive,
    /// Enabled by the user and currently active in the OS proxy configuration (`✓`).
    Active,
}

#[derive(Clone, Debug)]
struct ActiveProxyState {
    host: String,
    port: u16,
    target_addr: String,
    os_matches: bool,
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

/// Whether we enabled the OS proxy AND it is still believed to point at our target.
pub fn is_effective() -> bool {
    slot()
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|s| s.os_matches))
        .unwrap_or(false)
}

pub fn active_target() -> Option<String> {
    slot()
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|s| s.target_addr.clone()))
}

/// Query the OS proxy settings to verify whether our takeover is still effective (or was
/// overwritten externally, e.g. by another proxy app or System Settings).
/// Returns `true` if the effective state changed.
pub fn refresh_os_effective() -> bool {
    let snapshot = slot().lock().ok().and_then(|guard| {
        guard
            .as_ref()
            .map(|s| (s.host.clone(), s.port, s.target_addr.clone(), s.os_matches))
    });
    let Some((host, port, target_addr, prev)) = snapshot else {
        return false;
    };

    #[cfg(target_os = "macos")]
    let current = macos::os_proxy_matches(&host, port).unwrap_or(prev);
    #[cfg(target_os = "windows")]
    let current = {
        let _ = (&host, port);
        windows::os_proxy_matches(&target_addr).unwrap_or(prev)
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let current = {
        let _ = (&host, port);
        prev
    };

    if let Ok(mut guard) = slot().lock()
        && let Some(state) = guard.as_mut()
        && state.target_addr == target_addr
    {
        let changed = state.os_matches != current;
        state.os_matches = current;
        return changed;
    }
    false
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
                host: connect_host.to_owned(),
                port,
                target_addr: format!("{connect_host}:{port}"),
                os_matches: true,
                macos_snapshots: snapshots,
            });
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        let target_addr = format!("{connect_host}:{port}");
        let snapshot = windows::enable_proxy(&target_addr)?;
        if let Err(err) = windows::persist_snapshot(&target_addr, &snapshot) {
            log::warn!("failed to persist system proxy snapshot: {err}");
        }
        if let Ok(mut guard) = slot().lock() {
            *guard = Some(ActiveProxyState {
                host: connect_host.to_owned(),
                port,
                target_addr,
                os_matches: true,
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
        // If another proxy app already took over the OS system proxy, do not clobber its settings.
        if macos::os_proxy_matches(&state.host, state.port) == Some(false) {
            return Ok(());
        }
        macos::restore_proxies(&state.macos_snapshots)
    }

    #[cfg(target_os = "windows")]
    {
        if windows::os_proxy_matches(&state.target_addr) == Some(false) {
            windows::clear_persisted_snapshot();
            return Ok(());
        }
        windows::restore_proxy(&state.win_snapshot)?;
        windows::clear_persisted_snapshot();
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = state;
        Ok(())
    }
}

/// Restore OS proxy settings left behind by a previous run that was killed before it could
/// clean up (e.g. ended from Task Manager), so the machine is not stuck on a dead proxy.
pub fn recover_stale_snapshot() -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        windows::recover_stale_snapshot()
    }

    #[cfg(not(target_os = "windows"))]
    {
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

    pub fn os_proxy_matches(host: &str, port: u16) -> Option<bool> {
        let output = Command::new("scutil").arg("--proxy").output().ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Some(parse_scutil_proxy_matches(&stdout, host, port))
    }

    fn parse_scutil_proxy_matches(output: &str, host: &str, port: u16) -> bool {
        let mut http_enabled = false;
        let mut http_host = "";
        let mut http_port = 0u16;
        let mut https_enabled = false;
        let mut https_host = "";
        let mut https_port = 0u16;
        for line in output.lines() {
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            match key {
                "HTTPEnable" => http_enabled = val == "1",
                "HTTPProxy" => http_host = val,
                "HTTPPort" => http_port = val.parse().unwrap_or(0),
                "HTTPSEnable" => https_enabled = val == "1",
                "HTTPSProxy" => https_host = val,
                "HTTPSPort" => https_port = val.parse().unwrap_or(0),
                _ => {}
            }
        }
        http_enabled
            && https_enabled
            && http_port == port
            && https_port == port
            && http_host.eq_ignore_ascii_case(host)
            && https_host.eq_ignore_ascii_case(host)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_scutil_proxy_match_and_mismatch() {
            let matching = r#"<dictionary> {
  HTTPEnable : 1
  HTTPPort : 7788
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7788
  HTTPSProxy : 127.0.0.1
}"#;
            assert!(parse_scutil_proxy_matches(matching, "127.0.0.1", 7788));
            assert!(!parse_scutil_proxy_matches(matching, "127.0.0.1", 6152));

            let surge = r#"<dictionary> {
  HTTPEnable : 1
  HTTPPort : 6152
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 6152
  HTTPSProxy : 127.0.0.1
}"#;
            assert!(!parse_scutil_proxy_matches(surge, "127.0.0.1", 7788));
        }
    }
}

/// Windows: per-connection WinINet options (the same API the "Proxy settings" page uses), so the
/// change is visible to WinINet/WinHTTP/Chromium immediately and PAC / auto-detect are handled.
#[cfg(target_os = "windows")]
mod windows {
    use std::path::PathBuf;

    use anyhow::{Context, Result, anyhow};
    use serde::{Deserialize, Serialize};
    use windows_sys::Win32::Foundation::{GetLastError, GlobalFree};
    use windows_sys::Win32::Networking::WinInet::{
        INTERNET_OPTION_PER_CONNECTION_OPTION, INTERNET_OPTION_PROXY_SETTINGS_CHANGED, INTERNET_OPTION_REFRESH,
        INTERNET_OPTION_SETTINGS_CHANGED, INTERNET_PER_CONN_AUTOCONFIG_URL, INTERNET_PER_CONN_FLAGS,
        INTERNET_PER_CONN_FLAGS_UI, INTERNET_PER_CONN_OPTION_LISTW, INTERNET_PER_CONN_OPTIONW,
        INTERNET_PER_CONN_PROXY_BYPASS, INTERNET_PER_CONN_PROXY_SERVER, InternetQueryOptionW, InternetSetOptionW,
        PROXY_TYPE_DIRECT, PROXY_TYPE_PROXY,
    };

    /// Loopback and single-label intranet hosts never go through the MITM proxy.
    const BYPASS_LIST: &str = "localhost;127.*;[::1];<local>";
    const SNAPSHOT_FILE: &str = "system-proxy-snapshot.json";

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    pub struct WinProxySnapshot {
        flags: u32,
        server: String,
        bypass: String,
        autoconfig_url: String,
    }

    #[derive(Serialize, Deserialize)]
    struct PersistedSnapshot {
        target_addr: String,
        snapshot: WinProxySnapshot,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn option_list(options: &mut [INTERNET_PER_CONN_OPTIONW]) -> INTERNET_PER_CONN_OPTION_LISTW {
        INTERNET_PER_CONN_OPTION_LISTW {
            dwSize: size_of::<INTERNET_PER_CONN_OPTION_LISTW>() as u32,
            // NULL selects the LAN connection used by Ethernet and Wi-Fi.
            pszConnection: std::ptr::null_mut(),
            dwOptionCount: options.len() as u32,
            dwOptionError: 0,
            pOptions: options.as_mut_ptr(),
        }
    }

    /// Take ownership of a WinINet-allocated string (freed with `GlobalFree`).
    unsafe fn take_wide(ptr: *mut u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0;
        while unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        let value = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, len) });
        unsafe { GlobalFree(ptr.cast()) };
        value
    }

    fn query_with_flags_option(flags_option: u32) -> Result<WinProxySnapshot> {
        let mut options: [INTERNET_PER_CONN_OPTIONW; 4] = Default::default();
        options[0].dwOption = flags_option;
        options[1].dwOption = INTERNET_PER_CONN_PROXY_SERVER;
        options[2].dwOption = INTERNET_PER_CONN_PROXY_BYPASS;
        options[3].dwOption = INTERNET_PER_CONN_AUTOCONFIG_URL;
        let mut list = option_list(&mut options);
        let mut size = size_of::<INTERNET_PER_CONN_OPTION_LISTW>() as u32;
        let ok = unsafe {
            InternetQueryOptionW(
                std::ptr::null(),
                INTERNET_OPTION_PER_CONNECTION_OPTION,
                (&raw mut list).cast(),
                &mut size,
            )
        };
        if ok == 0 {
            return Err(anyhow!("读取 Windows 系统代理设置失败 (错误码 {})", unsafe { GetLastError() }));
        }
        unsafe {
            Ok(WinProxySnapshot {
                flags: options[0].Value.dwValue,
                server: take_wide(options[1].Value.pszValue),
                bypass: take_wide(options[2].Value.pszValue),
                autoconfig_url: take_wide(options[3].Value.pszValue),
            })
        }
    }

    fn query() -> Result<WinProxySnapshot> {
        // FLAGS_UI reflects the "Automatically detect settings" toggle on Windows 7+.
        query_with_flags_option(INTERNET_PER_CONN_FLAGS_UI)
            .or_else(|_| query_with_flags_option(INTERNET_PER_CONN_FLAGS))
    }

    fn apply_with_flags_option(flags_option: u32, snap: &WinProxySnapshot) -> Result<()> {
        let mut server = wide(&snap.server);
        let mut bypass = wide(&snap.bypass);
        let mut autoconfig = wide(&snap.autoconfig_url);
        let mut options: [INTERNET_PER_CONN_OPTIONW; 4] = Default::default();
        options[0].dwOption = flags_option;
        options[0].Value.dwValue = snap.flags;
        options[1].dwOption = INTERNET_PER_CONN_PROXY_SERVER;
        options[1].Value.pszValue = server.as_mut_ptr();
        options[2].dwOption = INTERNET_PER_CONN_PROXY_BYPASS;
        options[2].Value.pszValue = bypass.as_mut_ptr();
        options[3].dwOption = INTERNET_PER_CONN_AUTOCONFIG_URL;
        options[3].Value.pszValue = autoconfig.as_mut_ptr();
        let list = option_list(&mut options);
        let ok = unsafe {
            InternetSetOptionW(
                std::ptr::null(),
                INTERNET_OPTION_PER_CONNECTION_OPTION,
                (&raw const list).cast(),
                size_of::<INTERNET_PER_CONN_OPTION_LISTW>() as u32,
            )
        };
        if ok == 0 {
            return Err(anyhow!("写入 Windows 系统代理设置失败 (错误码 {})", unsafe { GetLastError() }));
        }
        Ok(())
    }

    fn apply(snap: &WinProxySnapshot) -> Result<()> {
        apply_with_flags_option(INTERNET_PER_CONN_FLAGS_UI, snap)
            .or_else(|_| apply_with_flags_option(INTERNET_PER_CONN_FLAGS, snap))?;
        unsafe {
            InternetSetOptionW(std::ptr::null(), INTERNET_OPTION_PROXY_SETTINGS_CHANGED, std::ptr::null(), 0);
            InternetSetOptionW(std::ptr::null(), INTERNET_OPTION_SETTINGS_CHANGED, std::ptr::null(), 0);
            InternetSetOptionW(std::ptr::null(), INTERNET_OPTION_REFRESH, std::ptr::null(), 0);
        }
        Ok(())
    }

    fn proxy_target(target_addr: &str) -> WinProxySnapshot {
        WinProxySnapshot {
            // Manual proxy only: PAC and auto-detect would otherwise take precedence.
            flags: PROXY_TYPE_DIRECT | PROXY_TYPE_PROXY,
            server: target_addr.to_owned(),
            bypass: BYPASS_LIST.to_owned(),
            autoconfig_url: String::new(),
        }
    }

    fn points_to(current: &WinProxySnapshot, target_addr: &str) -> bool {
        current.flags & PROXY_TYPE_PROXY != 0 && current.server.eq_ignore_ascii_case(target_addr)
    }

    pub fn os_proxy_matches(target_addr: &str) -> Option<bool> {
        query().ok().map(|current| points_to(&current, target_addr))
    }

    pub fn enable_proxy(target_addr: &str) -> Result<WinProxySnapshot> {
        let previous = query()?;
        apply(&proxy_target(target_addr))?;
        Ok(previous)
    }

    pub fn restore_proxy(snap: &WinProxySnapshot) -> Result<()> {
        apply(snap)
    }

    fn snapshot_path() -> PathBuf {
        crate::profiles::app_data_dir().join(SNAPSHOT_FILE)
    }

    pub fn persist_snapshot(target_addr: &str, snapshot: &WinProxySnapshot) -> Result<()> {
        let path = snapshot_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("创建目录失败: {}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(&PersistedSnapshot {
            target_addr: target_addr.to_owned(),
            snapshot: snapshot.clone(),
        })?;
        std::fs::write(&path, json).with_context(|| format!("写入系统代理快照失败: {}", path.display()))
    }

    pub fn clear_persisted_snapshot() {
        let _ = std::fs::remove_file(snapshot_path());
    }

    pub fn recover_stale_snapshot() -> Result<()> {
        let path = snapshot_path();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Ok(());
        };
        let persisted: Option<PersistedSnapshot> = serde_json::from_str(&raw).ok();
        // Only roll back if the OS still points at our proxy; the user may have changed it since.
        if let Some(persisted) = persisted
            && points_to(&query()?, &persisted.target_addr)
        {
            apply(&persisted.snapshot)?;
        }
        clear_persisted_snapshot();
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn proxy_target_disables_pac_and_auto_detect() {
            let target = proxy_target("127.0.0.1:7788");
            assert_eq!(target.flags, PROXY_TYPE_DIRECT | PROXY_TYPE_PROXY);
            assert!(target.autoconfig_url.is_empty());
            assert!(points_to(&target, "127.0.0.1:7788"));
            assert!(!points_to(&target, "127.0.0.1:7789"));
        }

        #[test]
        fn detects_user_changed_proxy() {
            let mut current = proxy_target("127.0.0.1:7788");
            current.flags = PROXY_TYPE_DIRECT;
            assert!(!points_to(&current, "127.0.0.1:7788"));
        }

        #[test]
        fn persisted_snapshot_round_trips() {
            let snap = WinProxySnapshot {
                flags: 9,
                server: "corp:8080".to_owned(),
                bypass: "<local>".to_owned(),
                autoconfig_url: "http://wpad/proxy.pac".to_owned(),
            };
            let json = serde_json::to_string(&PersistedSnapshot {
                target_addr: "127.0.0.1:7788".to_owned(),
                snapshot: snap.clone(),
            })
            .unwrap();
            let back: PersistedSnapshot = serde_json::from_str(&json).unwrap();
            assert_eq!(back.snapshot, snap);
            assert_eq!(back.target_addr, "127.0.0.1:7788");
        }
    }
}
