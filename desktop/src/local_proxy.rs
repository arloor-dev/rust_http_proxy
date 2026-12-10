use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use clap::Parser as _;
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair, KeyUsagePurpose};
use rust_http_proxy::config::Param;
use rust_http_proxy::mitm_embedded::EmbeddedMitmHandle;
use tokio::sync::watch;

use crate::profiles::{ActiveConnection, LocalProxyConfig};

const STOP_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

struct EmbeddedProxySlot {
    generation: u64,
    handle: EmbeddedMitmHandle,
    config: LocalProxyConfig,
    stopped: watch::Receiver<bool>,
    host: String,
    port: u16,
    origin: String,
    listen_addr: String,
    name: String,
}

static EMBEDDED_PROXY: OnceLock<Mutex<Option<EmbeddedProxySlot>>> = OnceLock::new();
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

fn slot() -> &'static Mutex<Option<EmbeddedProxySlot>> {
    EMBEDDED_PROXY.get_or_init(|| Mutex::new(None))
}

#[derive(Clone, Debug)]
pub struct LocalProxyStatus {
    pub running: bool,
    pub listen_addr: String,
    pub origin: String,
}

pub fn status() -> LocalProxyStatus {
    let Ok(guard) = slot().lock() else {
        return LocalProxyStatus {
            running: false,
            listen_addr: String::new(),
            origin: String::new(),
        };
    };
    match guard.as_ref() {
        Some(active) => LocalProxyStatus {
            running: true,
            listen_addr: active.listen_addr.clone(),
            origin: active.origin.clone(),
        },
        None => LocalProxyStatus {
            running: false,
            listen_addr: String::new(),
            origin: String::new(),
        },
    }
}

pub fn active_connection() -> Option<ActiveConnection> {
    let guard = slot().lock().ok()?;
    let active = guard.as_ref()?;
    Some(ActiveConnection {
        name: active.name.clone(),
        origin: active.origin.clone(),
        username: String::new(),
        password: String::new(),
        accept_invalid_certs: true,
        embedded: Some(active.handle.clone()),
    })
}

pub fn active_handle() -> Option<EmbeddedMitmHandle> {
    slot()
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|a| a.handle.clone()))
}

pub fn active_host_port() -> Option<(String, u16)> {
    slot()
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|a| (a.host.clone(), a.port)))
}

/// The config the running instance was started with, used to tell whether edits need a restart.
pub fn running_config() -> Option<LocalProxyConfig> {
    slot()
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|a| a.config.clone()))
}

/// Generate a self-signed root CA certificate + private key PEM for local MITM decryption.
pub fn generate_local_ca(cert_path: &Path, key_path: &Path) -> Result<()> {
    if let Some(parent) = cert_path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("创建证书目录失败: {}", parent.display()))?;
    }
    if let Some(parent) = key_path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("创建私钥目录失败: {}", parent.display()))?;
    }

    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "rust_http_proxy Local MITM CA");
    dn.push(DnType::OrganizationName, "rust_http_proxy");
    params.distinguished_name = dn;
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];

    let key_pair = KeyPair::generate().context("生成 CA 密钥对失败")?;
    let cert = params.self_signed(&key_pair).context("自签发 MITM CA 证书失败")?;
    fs::write(cert_path, cert.pem()).with_context(|| format!("写入 CA 证书失败: {}", cert_path.display()))?;
    fs::write(key_path, key_pair.serialize_pem())
        .with_context(|| format!("写入 CA 私钥失败: {}", key_path.display()))?;
    Ok(())
}

/// Start an in-process `rust_http_proxy` instance on the background Tokio runtime
/// and return an `ActiveConnection` wired directly to its in-memory `EmbeddedMitmHandle`.
pub fn start_local_proxy(cfg: &LocalProxyConfig) -> Result<ActiveConnection> {
    stop_local_proxy();

    let cert_path = Path::new(cfg.ca_cert_path.trim());
    let key_path = Path::new(cfg.ca_key_path.trim());
    if !cfg.ca_cert_path.trim().is_empty()
        && !cfg.ca_key_path.trim().is_empty()
        && (!cert_path.exists() || !key_path.exists())
    {
        generate_local_ca(cert_path, key_path)?;
    }

    if let Some(db_parent) = Path::new(cfg.db_file.trim()).parent()
        && !db_parent.as_os_str().is_empty()
    {
        fs::create_dir_all(db_parent).with_context(|| format!("创建数据库目录失败: {}", db_parent.display()))?;
    }

    let host = if cfg.host.trim().is_empty() {
        "127.0.0.1"
    } else {
        cfg.host.trim()
    };

    let args = build_proxy_args(cfg, host);
    let param = Param::try_parse_from(&args).map_err(|err| anyhow!("解析本地代理启动参数失败: {err}"))?;

    let rt = crate::runtime::runtime();
    let _guard = rt.enter();
    let (service_future, handle) =
        rust_http_proxy::create_embedded(param).map_err(|err| anyhow!("启动内置代理失败: {err}"))?;

    let connect_host = match host {
        "0.0.0.0" | "::" => "127.0.0.1",
        other => other,
    };
    let listen_addr = format!("{host}:{}", cfg.port);
    let origin = if connect_host.contains(':') {
        format!("http://[{connect_host}]:{}", cfg.port)
    } else {
        format!("http://{connect_host}:{}", cfg.port)
    };
    let name = format!("内置代理 :{}", cfg.port);

    let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    let (stopped_tx, stopped_rx) = watch::channel(false);
    rt.spawn(async move {
        let _ = service_future.await;
        // A restart may already have installed a newer instance; only clear our own slot.
        if let Ok(mut guard) = slot().lock()
            && guard.as_ref().is_some_and(|active| active.generation == generation)
        {
            *guard = None;
        }
        let _ = stopped_tx.send(true);
    });

    if let Ok(mut guard) = slot().lock() {
        *guard = Some(EmbeddedProxySlot {
            generation,
            handle: handle.clone(),
            config: cfg.clone(),
            stopped: stopped_rx,
            host: connect_host.to_owned(),
            port: cfg.port,
            origin: origin.clone(),
            listen_addr,
            name: name.clone(),
        });
    }

    Ok(ActiveConnection {
        name,
        origin,
        username: String::new(),
        password: String::new(),
        accept_invalid_certs: true,
        embedded: Some(handle),
    })
}

fn build_proxy_args(cfg: &LocalProxyConfig, host: &str) -> Vec<String> {
    let mut args = vec![
        "rust_http_proxy".to_owned(),
        "--host".to_owned(),
        host.to_owned(),
        "-p".to_owned(),
        cfg.port.to_string(),
        "--mitm-db-file".to_owned(),
        cfg.db_file.trim().to_owned(),
    ];
    // Optional Web /mitm credentials: leave empty to keep HTTP /mitm locked (401) while
    // desktop manages MITM directly in memory.
    let web_user = cfg.username.trim();
    if !web_user.is_empty() && !cfg.password.is_empty() {
        args.push("--mitm-users".to_owned());
        args.push(format!("{web_user}:{}", cfg.password));
    }
    if !cfg.ca_cert_path.trim().is_empty() && !cfg.ca_key_path.trim().is_empty() {
        args.push("--mitm-ca-cert".to_owned());
        args.push(cfg.ca_cert_path.trim().to_owned());
        args.push("--mitm-ca-key".to_owned());
        args.push(cfg.ca_key_path.trim().to_owned());
    }
    let forward_bypass_url = cfg.forward_bypass_url.trim();
    if !forward_bypass_url.is_empty() {
        args.push("--forward-bypass-url".to_owned());
        args.push(forward_bypass_url.to_owned());
    }
    args
}

pub fn stop_local_proxy() {
    let _ = crate::system_proxy::disable();
    let _ = take_and_shutdown();
}

fn take_and_shutdown() -> Option<watch::Receiver<bool>> {
    let active = slot().lock().ok()?.take()?;
    active.handle.shutdown();
    Some(active.stopped)
}

/// Restart the embedded proxy with `cfg`, waiting for the old listener to release its port first.
/// Enables system proxy on the new listen address when `enable_system_proxy` is set or when a
/// system proxy takeover was active on the previous listen address.
pub async fn restart_local_proxy(cfg: LocalProxyConfig, enable_system_proxy: bool) -> Result<ActiveConnection> {
    let keep_system_proxy = enable_system_proxy
        || active_host_port()
            .zip(crate::system_proxy::active_target())
            .is_some_and(|((host, port), target)| target == format!("{host}:{port}"));
    if let Some(mut stopped) = take_and_shutdown() {
        tokio::time::timeout(STOP_WAIT_TIMEOUT, stopped.wait_for(|done| *done))
            .await
            .map_err(|_| anyhow!("等待旧的内置代理退出超时，请稍后重试"))?
            .map_err(|_| anyhow!("等待旧的内置代理退出失败"))?;
    }
    let conn = start_local_proxy(&cfg)?;
    if keep_system_proxy && let Some((host, port)) = active_host_port() {
        crate::system_proxy::enable(&host, port).context("内置代理已重启，但重新接管系统代理失败")?;
    }
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use std::net::{TcpListener, TcpStream};
    use std::time::Instant;

    use super::*;

    fn wait_until_listening(port: u16) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn build_proxy_args_includes_forward_bypass_url_when_configured() {
        let mut cfg = LocalProxyConfig {
            host: "127.0.0.1".to_owned(),
            port: 7788,
            username: String::new(),
            password: String::new(),
            ca_cert_path: String::new(),
            ca_key_path: String::new(),
            db_file: "/tmp/mitm.sqlite3".to_owned(),
            forward_bypass_url: String::new(),
        };
        let without_bypass = build_proxy_args(&cfg, "127.0.0.1");
        assert!(!without_bypass.iter().any(|a| a == "--forward-bypass-url"));
        assert!(!without_bypass.iter().any(|a| a == "--mitm-dump"));
        assert!(!without_bypass.iter().any(|a| a == "--mitm-domain-suffix"));
        Param::try_parse_from(&without_bypass).expect("parse args without forward bypass");

        cfg.forward_bypass_url = "  https://user:p%40ss@parent.example.com:8443  ".to_owned();
        let with_bypass = build_proxy_args(&cfg, "127.0.0.1");
        let idx = with_bypass
            .iter()
            .position(|a| a == "--forward-bypass-url")
            .expect("expected --forward-bypass-url flag");
        assert_eq!(with_bypass[idx + 1], "https://user:p%40ss@parent.example.com:8443");
        Param::try_parse_from(&with_bypass).expect("parse args with forward bypass");
    }

    #[test]
    fn restart_on_same_port_keeps_new_instance_registered() {
        let dir = std::env::temp_dir().join(format!("mitm-desktop-restart-{}", std::process::id()));
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let cfg = LocalProxyConfig {
            host: "127.0.0.1".to_owned(),
            port,
            username: String::new(),
            password: String::new(),
            ca_cert_path: String::new(),
            ca_key_path: String::new(),
            db_file: dir.join("mitm.sqlite3").display().to_string(),
            forward_bypass_url: String::new(),
        };

        start_local_proxy(&cfg).unwrap();
        assert!(wait_until_listening(port), "first instance never started listening");

        let next = LocalProxyConfig {
            forward_bypass_url: "http://127.0.0.1:7890".to_owned(),
            ..cfg.clone()
        };
        crate::runtime::runtime()
            .block_on(restart_local_proxy(next.clone(), false))
            .unwrap();

        // The old instance has fully exited by now; it must not have cleared the new slot.
        assert_eq!(running_config(), Some(next));
        assert!(wait_until_listening(port), "restarted instance never started listening");

        stop_local_proxy();
        assert!(!status().running);
        let _ = std::fs::remove_dir_all(dir);
    }
}
