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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalProxyConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub ca_cert_path: String,
    pub ca_key_path: String,
    pub db_file: String,
    pub domain_suffixes: String,
    pub force_dump: bool,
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
            domain_suffixes: String::new(),
            force_dump: false,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppConfig {
    pub active_profile_id: String,
    pub profiles: Vec<ConnectionProfile>,
    #[serde(default)]
    pub local_proxy: LocalProxyConfig,
    #[serde(default)]
    pub dark_mode: bool,
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default = "default_true")]
    pub hide_dock_when_closed: bool,
    #[serde(default = "default_true")]
    pub auto_start_local_proxy: bool,
    #[serde(default)]
    pub auto_enable_system_proxy: bool,
    #[serde(default)]
    pub use_system_keychain: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        let default_profile = ConnectionProfile {
            id: "local-default".to_owned(),
            name: "本地代理 (7788)".to_owned(),
            origin: "http://127.0.0.1:7788".to_owned(),
            username: "admin".to_owned(),
            accept_invalid_certs: true,
            is_embedded: false,
        };
        Self {
            active_profile_id: default_profile.id.clone(),
            profiles: vec![default_profile],
            local_proxy: LocalProxyConfig::default(),
            dark_mode: false,
            close_to_tray: true,
            hide_dock_when_closed: true,
            auto_start_local_proxy: true,
            auto_enable_system_proxy: false,
            use_system_keychain: false,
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
    let mut cfg: AppConfig = serde_json::from_str(&raw).unwrap_or_default();
    if cfg.profiles.is_empty() {
        cfg = AppConfig::default();
    }
    if !cfg.profiles.iter().any(|p| p.id == cfg.active_profile_id)
        && let Some(first) = cfg.profiles.first()
    {
        cfg.active_profile_id = first.id.clone();
    }
    cfg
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_origins() {
        assert_eq!(normalize_origin("https://127.0.0.1:444/mitm/").unwrap(), "https://127.0.0.1:444");
        assert_eq!(normalize_origin("http://localhost:7788").unwrap(), "http://localhost:7788");
        assert!(normalize_origin("ftp://example.com").is_err());
    }
}
