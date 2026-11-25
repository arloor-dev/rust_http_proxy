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
        windows::read_run_command().is_some()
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
        if !enabled {
            return windows::delete_run_command();
        }
        let exe = std::env::current_exe().map_err(|e| anyhow::anyhow!("无法获取当前程序路径: {e}"))?;
        windows::write_run_command(&windows::run_command_for(&exe))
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
        let Some(current) = windows::read_run_command() else {
            return Ok(false);
        };
        let expected = windows::run_command_for(&exe);
        if current.eq_ignore_ascii_case(&expected) {
            return Ok(false);
        }
        windows::write_run_command(&expected)?;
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

/// Check whether the given MITM CA PEM certificate file is currently trusted by the OS for TLS/SSL.
/// Returns `None` when the file is missing/unreadable/invalid PEM or the current platform does not
/// support automatic trust checks.
pub fn is_ca_certificate_trusted(cert_path: &Path) -> Option<bool> {
    if !cert_path.is_file() {
        return None;
    }
    let pem = std::fs::read_to_string(cert_path).ok()?;
    let der = pem_to_der(&pem).ok()?;

    #[cfg(target_os = "macos")]
    {
        let _ = der;
        is_ca_file_trusted_macos(cert_path)
    }

    #[cfg(target_os = "windows")]
    {
        windows::is_root_certificate_trusted(&der)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = der;
        None
    }
}

/// Check whether a MITM CA PEM certificate string (e.g. fetched from a remote proxy or embedded
/// proxy handle) is currently trusted by the OS for TLS/SSL.
/// Returns `None` when the PEM is invalid or the current platform does not support trust checks.
pub fn is_ca_pem_trusted(pem: &str) -> Option<bool> {
    let der = pem_to_der(pem).ok()?;

    #[cfg(target_os = "macos")]
    {
        let _ = der;
        with_temp_ca_file_macos(pem, is_ca_file_trusted_macos).ok().flatten()
    }

    #[cfg(target_os = "windows")]
    {
        windows::is_root_certificate_trusted(&der)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = der;
        None
    }
}

/// Install and trust the given MITM CA PEM certificate file in the current user's OS trust store.
pub fn trust_ca_certificate(cert_path: &Path) -> Result<String> {
    if !cert_path.exists() {
        return Err(anyhow::anyhow!(
            "CA 证书文件不存在：{}（请先点击「生成本地 CA」或启动内置代理）",
            cert_path.display()
        ));
    }

    #[cfg(target_os = "macos")]
    {
        trust_ca_file_macos(cert_path)
    }

    #[cfg(target_os = "windows")]
    {
        let pem = std::fs::read_to_string(cert_path)
            .map_err(|e| anyhow::anyhow!("读取 CA 证书失败 {}: {e}", cert_path.display()))?;
        trust_ca_pem(&pem)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Err(anyhow::anyhow!("请手动信任证书文件：{}", cert_path.display()))
    }
}

/// Install and trust a MITM CA PEM certificate string (e.g. fetched from a remote proxy)
/// in the current user's OS trust store.
pub fn trust_ca_pem(pem: &str) -> Result<String> {
    let der = pem_to_der(pem)?;

    #[cfg(target_os = "macos")]
    {
        let _ = der;
        with_temp_ca_file_macos(pem, trust_ca_file_macos)?
    }

    #[cfg(target_os = "windows")]
    {
        windows::trust_root_certificate(&der)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = der;
        Err(anyhow::anyhow!("当前平台暂不支持一键信任 CA，请点击「下载 CA」后手动导入系统或浏览器信任库"))
    }
}

#[cfg(target_os = "macos")]
fn with_temp_ca_file_macos<T>(pem: &str, f: impl FnOnce(&Path) -> T) -> Result<T> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = std::env::temp_dir().join(format!("mitm-desktop-ca-{}-{unique}-{seq}.crt", std::process::id()));
    std::fs::write(&tmp_path, pem).map_err(|e| anyhow::anyhow!("写入临时 CA 证书失败 {}: {e}", tmp_path.display()))?;
    let result = f(&tmp_path);
    let _ = std::fs::remove_file(&tmp_path);
    Ok(result)
}

#[cfg(target_os = "macos")]
fn is_ca_file_trusted_macos(cert_path: &Path) -> Option<bool> {
    if !cert_path.is_file() {
        return None;
    }
    let output = std::process::Command::new("security")
        .args(["verify-cert", "-L", "-l", "-q", "-p", "ssl", "-c"])
        .arg(cert_path)
        .output()
        .ok()?;
    Some(output.status.success())
}

#[cfg(target_os = "macos")]
fn trust_ca_file_macos(cert_path: &Path) -> Result<String> {
    if is_ca_file_trusted_macos(cert_path) == Some(true) {
        return Ok("MITM CA 已被当前系统信任，无需重复安装".to_owned());
    }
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

fn pem_to_der(pem: &str) -> Result<Vec<u8>> {
    use base64::Engine as _;
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let start = pem
        .find(BEGIN)
        .ok_or_else(|| anyhow::anyhow!("CA 证书不是 PEM 格式（缺少 {BEGIN}）"))?
        + BEGIN.len();
    let end = pem[start..]
        .find(END)
        .ok_or_else(|| anyhow::anyhow!("CA 证书 PEM 不完整（缺少 {END}）"))?
        + start;
    let body: String = pem[start..end].chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|e| anyhow::anyhow!("CA 证书 PEM 解码失败: {e}"))
}

#[cfg(target_os = "windows")]
mod windows {
    use std::path::Path;

    use anyhow::{Result, anyhow};
    use windows_sys::Win32::Foundation::{ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, GetLastError};
    use windows_sys::Win32::Security::Cryptography::{
        CALG_SHA1, CERT_FIND_SHA1_HASH, CERT_STORE_ADD_NEW, CERT_STORE_PROV_SYSTEM_W, CERT_STORE_READONLY_FLAG,
        CERT_SYSTEM_STORE_CURRENT_USER, CERT_SYSTEM_STORE_LOCAL_MACHINE, CRYPT_INTEGER_BLOB,
        CertAddEncodedCertificateToStore, CertCloseStore, CertFindCertificateInStore, CertFreeCertificateContext,
        CertOpenStore, CryptHashCertificate, PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const RUN_VALUE: &str = "RustHttpProxyMitmDesktop";
    const CRYPT_E_EXISTS: u32 = 0x8009_2005;
    const HRESULT_CANCELLED: u32 = 0x8007_0000 | ERROR_CANCELLED;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn run_command_for(exe: &Path) -> String {
        format!("\"{}\" --background", exe.display())
    }

    pub fn read_run_command() -> Option<String> {
        let key = wide(RUN_KEY);
        let value = wide(RUN_VALUE);
        let mut size = 0u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS || size == 0 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    pub fn write_run_command(command: &str) -> Result<()> {
        let key = wide(RUN_KEY);
        let value = wide(RUN_VALUE);
        let data = wide(command);
        let status = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                REG_SZ,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(anyhow!("写入开机自启注册表失败 (错误码 {status})"));
        }
        Ok(())
    }

    pub fn delete_run_command() -> Result<()> {
        let key = wide(RUN_KEY);
        let value = wide(RUN_VALUE);
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) };
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            return Err(anyhow!("删除开机自启注册表项失败 (错误码 {status})"));
        }
        Ok(())
    }

    fn sha1_thumbprint(der: &[u8]) -> Option<([u8; 20], u32)> {
        let mut sha1 = [0u8; 20];
        let mut sha1_len = sha1.len() as u32;
        let hashed = unsafe {
            CryptHashCertificate(0, CALG_SHA1, 0, der.as_ptr(), der.len() as u32, sha1.as_mut_ptr(), &mut sha1_len)
        };
        (hashed != 0).then_some((sha1, sha1_len))
    }

    fn root_store_contains_sha1(store_flag: u32, sha1: &[u8], sha1_len: u32) -> Option<bool> {
        let encoding = X509_ASN_ENCODING | PKCS_7_ASN_ENCODING;
        let store_name = wide("Root");
        let store = unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                0,
                0,
                store_flag | CERT_STORE_READONLY_FLAG,
                store_name.as_ptr().cast(),
            )
        };
        if store.is_null() {
            return None;
        }
        let blob = CRYPT_INTEGER_BLOB {
            cbData: sha1_len,
            pbData: sha1.as_ptr().cast_mut(),
        };
        let existing = unsafe {
            CertFindCertificateInStore(
                store,
                encoding,
                0,
                CERT_FIND_SHA1_HASH,
                (&raw const blob).cast(),
                std::ptr::null(),
            )
        };
        let found = !existing.is_null();
        if found {
            unsafe { CertFreeCertificateContext(existing) };
        }
        unsafe { CertCloseStore(store, 0) };
        Some(found)
    }

    pub fn is_root_certificate_trusted(der: &[u8]) -> Option<bool> {
        let (sha1, sha1_len) = sha1_thumbprint(der)?;
        let mut checked_any = false;
        for store_flag in [CERT_SYSTEM_STORE_CURRENT_USER, CERT_SYSTEM_STORE_LOCAL_MACHINE] {
            if let Some(found) = root_store_contains_sha1(store_flag, &sha1, sha1_len) {
                checked_any = true;
                if found {
                    return Some(true);
                }
            }
        }
        checked_any.then_some(false)
    }

    /// Add a DER certificate to CurrentUser\Root. Windows itself shows the security
    /// confirmation dialog for root store changes, the same way macOS prompts for Keychain trust.
    pub fn trust_root_certificate(der: &[u8]) -> Result<String> {
        if is_root_certificate_trusted(der) == Some(true) {
            return Ok("MITM CA 已被当前系统信任，无需重复安装".to_owned());
        }
        let encoding = X509_ASN_ENCODING | PKCS_7_ASN_ENCODING;
        let store_name = wide("Root");
        let store = unsafe {
            CertOpenStore(CERT_STORE_PROV_SYSTEM_W, 0, 0, CERT_SYSTEM_STORE_CURRENT_USER, store_name.as_ptr().cast())
        };
        if store.is_null() {
            return Err(anyhow!("打开当前用户根证书存储失败 (错误码 {})", unsafe { GetLastError() }));
        }

        let result = (|| {
            if let Some((mut sha1, sha1_len)) = sha1_thumbprint(der) {
                let blob = CRYPT_INTEGER_BLOB {
                    cbData: sha1_len,
                    pbData: sha1.as_mut_ptr(),
                };
                let existing = unsafe {
                    CertFindCertificateInStore(
                        store,
                        encoding,
                        0,
                        CERT_FIND_SHA1_HASH,
                        (&raw const blob).cast(),
                        std::ptr::null(),
                    )
                };
                if !existing.is_null() {
                    unsafe { CertFreeCertificateContext(existing) };
                    return Ok("MITM CA 已在当前用户的「受信任的根证书颁发机构」中，无需重复安装".to_owned());
                }
            }

            let added = unsafe {
                CertAddEncodedCertificateToStore(
                    store,
                    X509_ASN_ENCODING,
                    der.as_ptr(),
                    der.len() as u32,
                    CERT_STORE_ADD_NEW,
                    std::ptr::null_mut(),
                )
            };
            if added == 0 {
                let code = unsafe { GetLastError() };
                return match code {
                    CRYPT_E_EXISTS => Ok("MITM CA 已在当前用户的「受信任的根证书颁发机构」中".to_owned()),
                    ERROR_CANCELLED | HRESULT_CANCELLED => {
                        Err(anyhow!("已取消安装 MITM CA（系统安全警告中选择了「否」）"))
                    }
                    _ => Err(anyhow!("安装信任 CA 失败 (错误码 0x{code:08X})")),
                };
            }
            Ok("已将 MITM CA 安装至当前用户的「受信任的根证书颁发机构」".to_owned())
        })();

        unsafe { CertCloseStore(store, 0) };
        result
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

    #[test]
    fn decodes_pem_certificate_body() {
        let pem = "-----BEGIN CERTIFICATE-----\nAAEC\nAwQ=\n-----END CERTIFICATE-----\n";
        assert_eq!(super::pem_to_der(pem).expect("decode pem"), vec![0, 1, 2, 3, 4]);
        assert!(super::pem_to_der("not a pem").is_err());
    }

    #[test]
    fn trust_ca_pem_rejects_non_pem_payloads() {
        assert!(super::trust_ca_pem("").is_err());
        assert!(super::trust_ca_pem("<html>404</html>").is_err());
        assert!(super::trust_ca_pem("-----BEGIN CERTIFICATE-----\n!!!invalid!!!\n-----END CERTIFICATE-----").is_err());
        assert_eq!(super::is_ca_pem_trusted(""), None);
        assert_eq!(super::is_ca_pem_trusted("<html>404</html>"), None);
        assert_eq!(super::is_ca_certificate_trusted(Path::new("/nonexistent/mitm-ca.pem")), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_reports_untrusted_for_ephemeral_ca() {
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "mitm-desktop-untrusted-test-ca");
        let key = rcgen::KeyPair::generate().expect("generate key");
        let cert = params.self_signed(&key).expect("self-sign ca");
        let pem = cert.pem();

        assert_eq!(super::is_ca_pem_trusted(&pem), Some(false));

        let path = std::env::temp_dir().join(format!("mitm-desktop-untrusted-test-{}.pem", std::process::id()));
        std::fs::write(&path, &pem).expect("write temp cert");
        assert_eq!(super::is_ca_certificate_trusted(&path), Some(false));
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_run_command_quotes_path_and_runs_in_background() {
        let cmd = super::windows::run_command_for(Path::new(r"C:\Program Files\MITM Desktop\mitm-desktop.exe"));
        assert_eq!(cmd, r#""C:\Program Files\MITM Desktop\mitm-desktop.exe" --background"#);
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
