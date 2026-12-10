use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

const KEYRING_SERVICE: &str = "dev.arloor.rust-http-proxy.mitm-desktop";

static MEMORY_PASSWORDS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectionProfile {
    pub id: String,
    pub name: String,
    pub origin: String,
    pub username: String,
    #[serde(default)]
    pub accept_invalid_certs: bool,
    #[serde(default)]
    pub is_embedded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalProxyConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub ca_cert_path: String,
    pub ca_key_path: String,
    pub db_file: String,
    pub forward_bypass_url: String,
}

impl Default for LocalProxyConfig {
    fn default() -> Self {
        let base = app_data_dir();
        Self {
            host: "127.0.0.1".to_owned(),
            port: 7788,
            username: String::new(),
            password: String::new(),
            ca_cert_path: base.join("ca").join("mitm-ca-cert.pem").display().to_string(),
            ca_key_path: base.join("ca").join("mitm-ca-key.pem").display().to_string(),
            db_file: base.join("mitm.sqlite3").display().to_string(),
            forward_bypass_url: String::new(),
        }
    }
}

fn default_true() -> bool {
    true
}

/// A region of the main window whose font size can be adjusted independently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontArea {
    Toolbar,
    Sidebar,
    Records,
    Detail,
    Dialogs,
}

impl FontArea {
    pub const ALL: [FontArea; 5] = [
        FontArea::Toolbar,
        FontArea::Sidebar,
        FontArea::Records,
        FontArea::Detail,
        FontArea::Dialogs,
    ];
}

/// Per-area font scale in percent of the theme base font size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FontScales {
    pub toolbar: u16,
    pub sidebar: u16,
    pub records: u16,
    pub detail: u16,
    pub dialogs: u16,
}

impl FontScales {
    pub const MIN: u16 = 70;
    pub const MAX: u16 = 200;
    pub const DEFAULT: u16 = 100;
    pub const STEP: u16 = 10;
    /// Body text is `text_xs()` (0.75rem of the 16px theme base); this makes it 16px at 100%.
    pub const BASE_FACTOR: f32 = 4.0 / 3.0;

    pub fn get(&self, area: FontArea) -> u16 {
        let raw = match area {
            FontArea::Toolbar => self.toolbar,
            FontArea::Sidebar => self.sidebar,
            FontArea::Records => self.records,
            FontArea::Detail => self.detail,
            FontArea::Dialogs => self.dialogs,
        };
        raw.clamp(Self::MIN, Self::MAX)
    }

    pub fn set(&mut self, area: FontArea, percent: u16) {
        let percent = percent.clamp(Self::MIN, Self::MAX);
        match area {
            FontArea::Toolbar => self.toolbar = percent,
            FontArea::Sidebar => self.sidebar = percent,
            FontArea::Records => self.records = percent,
            FontArea::Detail => self.detail = percent,
            FontArea::Dialogs => self.dialogs = percent,
        }
    }

    pub fn factor(&self, area: FontArea) -> f32 {
        f32::from(self.get(area)) / 100.0 * Self::BASE_FACTOR
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for FontScales {
    fn default() -> Self {
        Self {
            toolbar: Self::DEFAULT,
            sidebar: Self::DEFAULT,
            records: Self::DEFAULT,
            detail: Self::DEFAULT,
            dialogs: Self::DEFAULT,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppConfig {
    pub active_profile_id: String,
    pub profiles: Vec<ConnectionProfile>,
    /// The last connection picked for the main window was the built-in proxy rather than `active_profile_id`.
    #[serde(default = "default_true")]
    pub use_local_proxy: bool,
    #[serde(default)]
    pub local_proxy: LocalProxyConfig,
    #[serde(default)]
    pub dark_mode: bool,
    /// Persistent preference for "接管系统代理": whenever the built-in proxy starts, it
    /// automatically takes over the OS system proxy, and restores it on stop/exit.
    #[serde(default, alias = "auto_enable_system_proxy")]
    pub system_proxy_enabled: bool,
    #[serde(default)]
    pub use_system_keychain: bool,
    #[serde(default)]
    pub font_scales: FontScales,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub skipped_update_version: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            active_profile_id: String::new(),
            profiles: Vec::new(),
            use_local_proxy: true,
            local_proxy: LocalProxyConfig::default(),
            dark_mode: false,
            system_proxy_enabled: false,
            use_system_keychain: false,
            font_scales: FontScales::default(),
            auto_check_updates: true,
            skipped_update_version: String::new(),
        }
    }
}

impl AppConfig {
    /// The remote profile the main window should open with; `None` means the built-in proxy (or nothing).
    pub fn startup_profile(&self, local_proxy_running: bool) -> Option<&ConnectionProfile> {
        let remote = self
            .profiles
            .iter()
            .find(|p| p.id == self.active_profile_id)
            .or_else(|| self.profiles.first());
        if local_proxy_running && (self.use_local_proxy || remote.is_none()) {
            None
        } else {
            remote
        }
    }
}

#[derive(Clone, Debug)]
pub struct ActiveConnection {
    pub name: String,
    pub origin: String,
    pub username: String,
    pub password: String,
    pub accept_invalid_certs: bool,
    pub embedded: Option<rust_http_proxy::mitm_embedded::EmbeddedMitmHandle>,
}

pub fn app_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .or_else(dirs::config_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rust-http-proxy-mitm")
}

fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(app_data_dir)
        .join("rust-http-proxy-mitm")
        .join("desktop-config.json")
}

pub fn load_config() -> AppConfig {
    let path = config_path();
    let Ok(raw) = fs::read_to_string(&path) else {
        return AppConfig::default();
    };
    let Ok(cfg) = serde_json::from_str::<AppConfig>(&raw) else {
        return AppConfig::default();
    };
    let removed = builtin_duplicate_ids(&cfg);
    let (cfg, changed) = prepare_config(cfg);
    if changed {
        for id in removed {
            delete_password(&id, cfg.use_system_keychain);
        }
        let _ = save_config(&cfg);
    }
    cfg
}

/// Drop the seeded remote profile that only duplicated the built-in proxy, and
/// point `active_profile_id` at a profile that still exists.
fn prepare_config(mut cfg: AppConfig) -> (AppConfig, bool) {
    let origin = builtin_proxy_origin(&cfg.local_proxy);
    let before = cfg.profiles.len();
    cfg.profiles
        .retain(|profile| !is_builtin_proxy_duplicate(profile, &origin));
    let mut changed = cfg.profiles.len() != before;

    let resolved = if cfg.profiles.iter().any(|profile| profile.id == cfg.active_profile_id) {
        cfg.active_profile_id.clone()
    } else {
        cfg.profiles
            .first()
            .map(|profile| profile.id.clone())
            .unwrap_or_default()
    };
    if cfg.active_profile_id != resolved {
        cfg.active_profile_id = resolved;
        changed = true;
    }
    (cfg, changed)
}

fn builtin_duplicate_ids(cfg: &AppConfig) -> Vec<String> {
    let origin = builtin_proxy_origin(&cfg.local_proxy);
    cfg.profiles
        .iter()
        .filter(|profile| is_builtin_proxy_duplicate(profile, &origin))
        .map(|profile| profile.id.clone())
        .collect()
}

fn builtin_proxy_origin(cfg: &LocalProxyConfig) -> String {
    let host = cfg.host.trim();
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    let host = match host {
        "0.0.0.0" | "::" => "127.0.0.1",
        other => other,
    };
    if host.contains(':') {
        format!("http://[{host}]:{}", cfg.port)
    } else {
        format!("http://{host}:{}", cfg.port)
    }
}

/// The old default config stored the built-in proxy as remote profile `local-default`.
fn is_builtin_proxy_duplicate(profile: &ConnectionProfile, local_origin: &str) -> bool {
    profile.id == "local-default"
        && normalize_origin(&profile.origin)
            .ok()
            .is_some_and(|origin| origin == local_origin)
}

pub fn save_config(cfg: &AppConfig) -> Result<()> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("创建配置目录失败: {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(cfg)?;
    fs::write(&path, json).with_context(|| format!("写入配置文件失败: {}", path.display()))?;
    Ok(())
}

fn credentials_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(app_data_dir)
        .join("rust-http-proxy-mitm")
        .join("credentials.json")
}

fn load_file_credentials() -> HashMap<String, String> {
    let Ok(raw) = fs::read_to_string(credentials_path()) else {
        return HashMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_file_credentials(map: &HashMap<String, String>) -> Result<()> {
    let path = credentials_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("创建凭据目录失败: {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(map)?;
    fs::write(&path, json).with_context(|| format!("写入本地凭据文件失败: {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn memory_map() -> &'static Mutex<HashMap<String, String>> {
    MEMORY_PASSWORDS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn save_password(profile_id: &str, password: &str, use_keychain: bool) -> Result<(), String> {
    if let Ok(mut guard) = memory_map().lock() {
        guard.insert(profile_id.to_owned(), password.to_owned());
    }
    if password.is_empty() {
        delete_password(profile_id, use_keychain);
        return Ok(());
    }
    if use_keychain {
        // Clear any old local-file entry when migrating to OS Keychain.
        let mut file_map = load_file_credentials();
        if file_map.remove(profile_id).is_some() {
            let _ = save_file_credentials(&file_map);
        }
        match keyring::Entry::new(KEYRING_SERVICE, profile_id) {
            Ok(entry) => entry
                .set_password(password)
                .map_err(|err| format!("系统钥匙串保存失败（已保存在本次会话内存中）: {err}")),
            Err(err) => Err(format!("无法访问系统钥匙串（已保存在本次会话内存中）: {err}")),
        }
    } else {
        let mut file_map = load_file_credentials();
        file_map.insert(profile_id.to_owned(), password.to_owned());
        save_file_credentials(&file_map).map_err(|err| format!("本地凭据保存失败（已保存在本次会话内存中）: {err}"))
    }
}

pub fn load_password(profile_id: &str, use_keychain: bool) -> String {
    if let Ok(guard) = memory_map().lock()
        && let Some(pw) = guard.get(profile_id)
    {
        return pw.clone();
    }
    let loaded = if use_keychain {
        keyring::Entry::new(KEYRING_SERVICE, profile_id)
            .ok()
            .and_then(|entry| entry.get_password().ok())
            .or_else(|| load_file_credentials().remove(profile_id))
    } else {
        load_file_credentials().remove(profile_id)
    };
    if let Some(pw) = loaded {
        if let Ok(mut guard) = memory_map().lock() {
            guard.insert(profile_id.to_owned(), pw.clone());
        }
        return pw;
    }
    String::new()
}

pub fn delete_password(profile_id: &str, use_keychain: bool) {
    if let Ok(mut guard) = memory_map().lock() {
        guard.remove(profile_id);
    }
    let mut file_map = load_file_credentials();
    if file_map.remove(profile_id).is_some() {
        let _ = save_file_credentials(&file_map);
    }
    if use_keychain && let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, profile_id) {
        let _ = entry.delete_credential();
    }
}

pub fn normalize_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("服务地址不能为空".to_owned());
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| "服务地址格式无效，例如 http://127.0.0.1:7788".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("服务地址必须以 http:// 或 https:// 开头".to_owned());
    }
    if parsed.host_str().is_none() {
        return Err("服务地址缺少主机名".to_owned());
    }
    let mut origin = format!("{}://{}", parsed.scheme(), parsed.host_str().unwrap_or_default());
    if let Some(port) = parsed.port() {
        origin.push_str(&format!(":{port}"));
    }
    Ok(origin)
}

pub fn validate_forward_bypass_url(raw: &str) -> Result<String, String> {
    use clap::Parser as _;

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("上游代理地址不能包含空白字符".to_owned());
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        "上游代理地址格式无效，例如 http://127.0.0.1:7890 或 https://user:pass@proxy.example.com:8443".to_owned()
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("上游代理地址必须以 http:// 或 https:// 开头".to_owned());
    }
    if parsed.host_str().is_none() {
        return Err("上游代理地址缺少主机名".to_owned());
    }
    rust_http_proxy::config::Param::try_parse_from(["rust_http_proxy", "--forward-bypass-url", trimmed]).map_err(
        |_| "上游代理地址包含未编码字符或格式不被代理接受，请对用户名/密码中的特殊字符进行 URL 编码".to_owned(),
    )?;
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_origins() {
        assert_eq!(normalize_origin("https://127.0.0.1:444/mitm/").unwrap(), "https://127.0.0.1:444");
        assert_eq!(normalize_origin("http://localhost:7788").unwrap(), "http://localhost:7788");
        assert!(normalize_origin("ftp://example.com").is_err());
    }

    #[test]
    fn validates_forward_bypass_url() {
        assert_eq!(validate_forward_bypass_url("  ").unwrap(), "");
        assert_eq!(validate_forward_bypass_url("  http://127.0.0.1:7890 ").unwrap(), "http://127.0.0.1:7890");
        assert_eq!(
            validate_forward_bypass_url("https://user:p%40ss@proxy.example.com:8443").unwrap(),
            "https://user:p%40ss@proxy.example.com:8443"
        );
        assert!(validate_forward_bypass_url("socks5://127.0.0.1:1080").is_err());
        assert!(validate_forward_bypass_url("http://127.0.0.1:7890 extra").is_err());
        assert!(validate_forward_bypass_url("http://用户:密码@127.0.0.1:7890").is_err());
        assert!(validate_forward_bypass_url("not-a-url").is_err());
    }

    #[test]
    fn local_proxy_config_migrates_legacy_json() {
        let legacy = r#"{
            "host": "127.0.0.1",
            "port": 7788,
            "username": "",
            "password": "",
            "ca_cert_path": "/tmp/ca.pem",
            "ca_key_path": "/tmp/ca.key",
            "db_file": "/tmp/mitm.sqlite3",
            "domain_suffixes": "example.com",
            "force_dump": true
        }"#;
        let cfg: LocalProxyConfig = serde_json::from_str(legacy).unwrap();
        assert_eq!(cfg.port, 7788);
        assert!(cfg.forward_bypass_url.is_empty());
    }

    fn profile(id: &str, name: &str, origin: &str) -> ConnectionProfile {
        ConnectionProfile {
            id: id.to_owned(),
            name: name.to_owned(),
            origin: origin.to_owned(),
            username: "admin".to_owned(),
            accept_invalid_certs: true,
            is_embedded: false,
        }
    }

    #[test]
    fn font_scales_default_when_missing_from_config() {
        let raw = r#"{"active_profile_id":"","profiles":[]}"#;
        let cfg: AppConfig = serde_json::from_str(raw).unwrap();
        assert!(cfg.font_scales.is_default());

        let raw = r#"{"active_profile_id":"","profiles":[],"font_scales":{"detail":130}}"#;
        let cfg: AppConfig = serde_json::from_str(raw).unwrap();
        assert_eq!(cfg.font_scales.get(FontArea::Detail), 130);
        assert_eq!(cfg.font_scales.get(FontArea::Records), FontScales::DEFAULT);
    }

    #[test]
    fn font_scales_are_clamped() {
        let mut scales = FontScales::default();
        scales.set(FontArea::Sidebar, 10);
        assert_eq!(scales.get(FontArea::Sidebar), FontScales::MIN);
        scales.set(FontArea::Sidebar, 999);
        assert_eq!(scales.get(FontArea::Sidebar), FontScales::MAX);

        let cfg: AppConfig =
            serde_json::from_str(r#"{"active_profile_id":"","profiles":[],"font_scales":{"toolbar":5}}"#).unwrap();
        assert_eq!(cfg.font_scales.get(FontArea::Toolbar), FontScales::MIN);
        assert!((cfg.font_scales.factor(FontArea::Toolbar) - 0.7 * FontScales::BASE_FACTOR).abs() < 1e-6);
    }

    #[test]
    fn default_font_scale_renders_body_text_at_16px() {
        let factor = FontScales::default().factor(FontArea::Records);
        let body_text_px = 16.0 * 0.75 * factor;
        assert!((body_text_px - 16.0).abs() < 1e-4);
    }

    #[test]
    fn default_config_has_no_remote_profile() {
        let cfg = AppConfig::default();
        assert!(cfg.profiles.is_empty());
        assert!(cfg.active_profile_id.is_empty());
    }

    #[test]
    fn startup_profile_follows_last_choice() {
        let mut cfg = AppConfig::default();
        cfg.profiles.push(profile("remote-1", "开发机", "https://10.0.0.8:444"));
        cfg.profiles.push(profile("remote-2", "测试机", "https://10.0.0.9:444"));
        cfg.active_profile_id = "remote-2".to_owned();

        assert!(cfg.startup_profile(true).is_none());
        assert_eq!(cfg.startup_profile(false).map(|p| p.id.as_str()), Some("remote-2"));

        cfg.use_local_proxy = false;
        assert_eq!(cfg.startup_profile(true).map(|p| p.id.as_str()), Some("remote-2"));

        cfg.profiles.clear();
        assert!(cfg.startup_profile(true).is_none());
        assert!(cfg.startup_profile(false).is_none());
    }

    #[test]
    fn use_local_proxy_defaults_to_true_for_old_configs() {
        let cfg: AppConfig = serde_json::from_str(r#"{"active_profile_id":"","profiles":[]}"#).unwrap();
        assert!(cfg.use_local_proxy);
    }

    #[test]
    fn drops_seeded_builtin_proxy_from_remote_profiles() {
        let mut cfg = AppConfig::default();
        cfg.profiles
            .push(profile("local-default", "本地代理 (7788)", "http://127.0.0.1:7788"));
        cfg.profiles.push(profile("remote-1", "开发机", "https://10.0.0.8:444"));
        cfg.active_profile_id = "local-default".to_owned();

        let (cfg, changed) = prepare_config(cfg);

        assert!(changed);
        assert_eq!(cfg.profiles.len(), 1);
        assert_eq!(cfg.profiles[0].id, "remote-1");
        assert_eq!(cfg.active_profile_id, "remote-1");
    }

    #[test]
    fn keeps_edited_local_default_that_points_elsewhere() {
        let mut cfg = AppConfig::default();
        cfg.profiles
            .push(profile("local-default", "另一台", "http://192.168.1.9:7788"));
        cfg.active_profile_id = "local-default".to_owned();

        let (cfg, changed) = prepare_config(cfg);

        assert!(!changed);
        assert_eq!(cfg.profiles.len(), 1);
        assert_eq!(cfg.active_profile_id, "local-default");
    }

    #[test]
    fn clears_active_profile_when_only_the_builtin_duplicate_remains() {
        let mut cfg = AppConfig::default();
        cfg.profiles
            .push(profile("local-default", "本地代理 (7788)", "http://127.0.0.1:7788/"));
        cfg.active_profile_id = "local-default".to_owned();

        let (cfg, changed) = prepare_config(cfg);

        assert!(changed);
        assert!(cfg.profiles.is_empty());
        assert!(cfg.active_profile_id.is_empty());
    }

    #[test]
    fn system_proxy_enabled_reads_legacy_auto_enable_field() {
        let cfg: AppConfig = serde_json::from_str(
            r#"{"active_profile_id":"","profiles":[],"auto_start_local_proxy":false,"auto_enable_system_proxy":true}"#,
        )
        .unwrap();
        assert!(cfg.system_proxy_enabled);
    }
}
