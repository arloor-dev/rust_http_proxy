use std::fs;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, anyhow};
use clap::Parser as _;
use rcgen::{BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair, KeyUsagePurpose};
use rust_http_proxy::config::Param;
use rust_http_proxy::mitm_embedded::EmbeddedMitmHandle;

use crate::profiles::{ActiveConnection, LocalProxyConfig};

struct EmbeddedProxySlot {
    handle: EmbeddedMitmHandle,
    host: String,
    port: u16,
    origin: String,
    listen_addr: String,
    name: String,
}

static EMBEDDED_PROXY: OnceLock<Mutex<Option<EmbeddedProxySlot>>> = OnceLock::new();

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
    if cfg.force_dump {
        args.push("--mitm-dump".to_owned());
    }
    for suffix in cfg
        .domain_suffixes
        .split([',', '\n', ' ', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("--mitm-domain-suffix".to_owned());
        args.push(suffix.to_owned());
    }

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

    rt.spawn(async move {
        let _ = service_future.await;
        if let Ok(mut guard) = slot().lock() {
            *guard = None;
        }
    });

    if let Ok(mut guard) = slot().lock() {
        *guard = Some(EmbeddedProxySlot {
            handle: handle.clone(),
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

pub fn stop_local_proxy() {
    let _ = crate::system_proxy::disable();
    if let Ok(mut guard) = slot().lock()
        && let Some(active) = guard.take()
    {
        active.handle.shutdown();
    }
}
