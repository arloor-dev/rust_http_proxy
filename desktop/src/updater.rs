//! Automatic update checking, streaming download with SHA-256 verification, and in-place
//! self-update helpers for macOS `.app` bundles and Windows user installs.

use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt as _;
use reqwest::{Client, Proxy};
use serde::Deserialize;

use crate::profiles::{self, AppConfig};
use crate::version;

const GITHUB_RELEASES_URL: &str = "https://api.github.com/repos/arloor-dev/rust_http_proxy/releases?per_page=30";
pub const GITHUB_RELEASES_PAGE_URL: &str = "https://github.com/arloor-dev/rust_http_proxy/releases";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size: u64,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub name: String,
    pub body: String,
    pub html_url: String,
    pub published_at: String,
    pub asset: Option<ReleaseAsset>,
    pub checksums_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate {
        checked_at: String,
    },
    Available(ReleaseInfo),
    Downloading {
        release: ReleaseInfo,
        downloaded: u64,
        total: Option<u64>,
    },
    Installing {
        version: String,
    },
    ManualReady {
        version: String,
        downloaded_path: PathBuf,
        message: String,
    },
    Error {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate { latest_tag: String },
    UpdateAvailable(Box<ReleaseInfo>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    /// Detached updater script was spawned; caller should now invoke `shell::request_quit(cx)`.
    Restarting { version: String },
    /// Update archive was downloaded and verified, but current run is not an in-place install.
    ManualRequired {
        version: String,
        downloaded_path: PathBuf,
        message: String,
    },
}

#[derive(Deserialize)]
struct GithubReleaseDto {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAssetDto>,
}

#[derive(Deserialize)]
struct GithubAssetDto {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

fn build_http_client(cfg: &AppConfig, request_timeout: Option<Duration>) -> Result<Client> {
    let mut builder = Client::builder()
        .user_agent(format!("mitm-desktop/{}", version::APP_VERSION))
        .connect_timeout(Duration::from_secs(15));
    if let Some(timeout) = request_timeout {
        builder = builder.timeout(timeout);
    }

    // Honor standard proxy environment variables first; if unset, fall back to the configured
    // upstream bypass proxy so users behind corporate/regional firewalls can check updates.
    let has_env_proxy = [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ]
    .iter()
    .any(|key| std::env::var(key).ok().is_some_and(|v| !v.trim().is_empty()));
    if !has_env_proxy {
        let bypass = cfg.local_proxy.forward_bypass_url.trim();
        if !bypass.is_empty()
            && let Ok(proxy) = Proxy::all(bypass)
        {
            builder = builder.proxy(proxy);
        }
    }

    builder.build().context("初始化更新检查 HTTP 客户端失败")
}

pub async fn check_for_updates(cfg: &AppConfig) -> Result<CheckOutcome> {
    let client = build_http_client(cfg, Some(Duration::from_secs(20)))?;
    let resp = client
        .get(GITHUB_RELEASES_URL)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .context("连接 GitHub Releases 失败（请检查网络或代理设置）")?;

    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!("GitHub Releases 返回错误状态码: {status}"));
    }

    let dtos: Vec<GithubReleaseDto> = resp.json().await.context("解析 GitHub Release 响应失败")?;
    let current_is_pre = version::PKG_VERSION.contains('-');
    let mut best: Option<ReleaseInfo> = None;
    for dto in dtos {
        if dto.draft {
            continue;
        }
        if dto.prerelease && !current_is_pre {
            continue;
        }
        let tag = dto.tag_name.trim();
        if !is_desktop_release_tag(tag) {
            continue;
        }
        let info = release_info_from_dto(dto, current_platform_asset_suffix());
        let take = match &best {
            None => true,
            Some(cur) => version::is_newer_version(&cur.version, &info.version),
        };
        if take {
            best = Some(info);
        }
    }

    let Some(info) = best else {
        return Ok(CheckOutcome::UpToDate {
            latest_tag: version::display_tag(),
        });
    };
    if version::is_newer_version(version::PKG_VERSION, &info.version) {
        Ok(CheckOutcome::UpdateAvailable(Box::new(info)))
    } else {
        Ok(CheckOutcome::UpToDate {
            latest_tag: info.tag_name,
        })
    }
}

fn is_desktop_release_tag(tag: &str) -> bool {
    let trimmed = tag.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("desktop-v") {
        return true;
    }
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    match without_v.split_once('+') {
        Some((_, meta)) => meta
            .split('.')
            .next()
            .is_some_and(|segment| segment.eq_ignore_ascii_case("desktop")),
        None => false,
    }
}

fn clean_release_version(tag: &str) -> String {
    let trimmed = tag.trim();
    let without_desktop = trimmed
        .strip_prefix("desktop-v")
        .or_else(|| trimmed.strip_prefix("desktop-V"))
        .unwrap_or(trimmed);
    let without_v = without_desktop
        .strip_prefix('v')
        .or_else(|| without_desktop.strip_prefix('V'))
        .unwrap_or(without_desktop);
    without_v.split('+').next().unwrap_or(without_v).to_owned()
}

fn release_info_from_dto(dto: GithubReleaseDto, target_suffix: Option<&str>) -> ReleaseInfo {
    let clean_version = clean_release_version(&dto.tag_name);

    let checksums_url = dto
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .map(|a| a.browser_download_url.clone());

    let asset = target_suffix.and_then(|suffix| {
        dto.assets
            .iter()
            .find(|a| a.name.ends_with(suffix))
            .map(|a| ReleaseAsset {
                name: a.name.clone(),
                download_url: a.browser_download_url.clone(),
                size: a.size,
                sha256: parse_github_digest(a.digest.as_deref()),
            })
    });

    ReleaseInfo {
        tag_name: dto.tag_name,
        version: clean_version,
        name: dto.name.unwrap_or_default(),
        body: dto.body.unwrap_or_default(),
        html_url: dto.html_url,
        published_at: dto.published_at.unwrap_or_default(),
        asset,
        checksums_url,
    }
}

fn current_platform_asset_suffix() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("-macos-arm64.zip")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("-macos-x64.zip")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("-windows-x64.zip")
    } else {
        None
    }
}

fn parse_github_digest(digest: Option<&str>) -> Option<String> {
    let raw = digest?.trim();
    let hex = raw.strip_prefix("sha256:").or_else(|| raw.strip_prefix("SHA256:"))?;
    normalize_sha256_hex(hex)
}

fn normalize_sha256_hex(raw: &str) -> Option<String> {
    let hex = raw.trim().to_ascii_lowercase();
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex)
    } else {
        None
    }
}

fn parse_sha256_sums_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let hash = parts.next()?.trim();
        let file = parts.next()?.trim().trim_start_matches('*');
        let file_name = Path::new(file).file_name().and_then(|n| n.to_str()).unwrap_or(file);
        if file_name == asset_name {
            return normalize_sha256_hex(hash);
        }
    }
    None
}

/// Download the platform archive, verify SHA-256 (when published by the release), and either
/// spawn the detached in-place installer (returning `InstallOutcome::Restarting`) or keep the
/// verified archive for manual installation in dev/unsupported environments.
pub async fn download_and_install(
    release: &ReleaseInfo, cfg: &AppConfig, mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<InstallOutcome> {
    let asset = release
        .asset
        .as_ref()
        .ok_or_else(|| anyhow!("该版本暂无匹配当前系统架构的自动安装包，请前往 GitHub Release 页面手动下载"))?;

    let client = build_http_client(cfg, None)?;

    let mut expected_sha256 = asset.sha256.clone();
    if expected_sha256.is_none()
        && let Some(sums_url) = &release.checksums_url
        && let Ok(resp) = client.get(sums_url).send().await
        && resp.status().is_success()
        && let Ok(text) = resp.text().await
    {
        expected_sha256 = parse_sha256_sums_for_asset(&text, &asset.name);
    }

    let update_dir = profiles::app_data_dir().join("updates").join(&release.version);
    fs::create_dir_all(&update_dir).with_context(|| format!("创建更新目录失败: {}", update_dir.display()))?;

    let final_zip = update_dir.join(&asset.name);
    let part_zip = update_dir.join(format!("{}.part", asset.name));

    let resp = client
        .get(&asset.download_url)
        .send()
        .await
        .with_context(|| format!("下载安装包失败: {}", asset.name))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow!("下载安装包失败，服务器返回状态码: {status}"));
    }

    let total = resp.content_length().or_else(|| (asset.size > 0).then_some(asset.size));
    let mut file = File::create(&part_zip).with_context(|| format!("创建临时安装包失败: {}", part_zip.display()))?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;
    let mut stream = resp.bytes_stream();

    on_progress(0, total);
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.context("读取安装包数据流失败")?;
        file.write_all(&bytes).context("写入安装包文件失败")?;
        hasher.update(&bytes);
        downloaded += bytes.len() as u64;
        on_progress(downloaded, total);
    }
    file.flush().context("刷新安装包文件失败")?;
    drop(file);

    let actual_sha256 = hasher.finalize_hex();
    if let Some(expected) = expected_sha256
        && actual_sha256 != expected
    {
        let _ = fs::remove_file(&part_zip);
        return Err(anyhow!(
            "安装包 SHA-256 校验失败（期望 {}…，实际 {}…），已中止安装",
            &expected[..12],
            &actual_sha256[..12]
        ));
    }

    if final_zip.exists() {
        let _ = fs::remove_file(&final_zip);
    }
    fs::rename(&part_zip, &final_zip).context("保存下载完成的安装包失败")?;

    let current_exe = std::env::current_exe().context("无法获取当前程序路径")?;
    install_downloaded_archive(&final_zip, &current_exe, &release.version)
}

fn install_downloaded_archive(zip_path: &Path, current_exe: &Path, new_version: &str) -> Result<InstallOutcome> {
    #[cfg(target_os = "macos")]
    {
        install_macos_zip(zip_path, current_exe, new_version)
    }

    #[cfg(target_os = "windows")]
    {
        install_windows_zip(zip_path, current_exe, new_version)
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = current_exe;
        Ok(InstallOutcome::ManualRequired {
            version: new_version.to_owned(),
            downloaded_path: zip_path.to_path_buf(),
            message: format!("已下载并校验更新包：{}，当前平台请手动解压替换", zip_path.display()),
        })
    }
}

#[cfg(target_os = "macos")]
fn detect_macos_app_bundle(exe: &Path) -> Option<PathBuf> {
    let raw = exe.to_string_lossy();
    if raw.contains("AppTranslocation") || raw.contains("/target/debug/") || raw.contains("/target/release/") {
        return None;
    }
    // Expected layout: <Bundle>.app/Contents/MacOS/<exe>
    let macos_dir = exe.parent()?;
    if macos_dir.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let app_dir = contents_dir.parent()?;
    if app_dir.extension().and_then(|e| e.to_str()) == Some("app") {
        Some(app_dir.to_path_buf())
    } else {
        None
    }
}

#[cfg(target_os = "windows")]
fn detect_windows_install_dir(exe: &Path) -> Option<PathBuf> {
    let raw = exe.to_string_lossy().to_ascii_lowercase();
    if raw.contains("\\target\\debug\\") || raw.contains("\\target\\release\\") {
        return None;
    }
    exe.parent().map(Path::to_path_buf)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn ensure_dir_writable(dir: &Path) -> Result<()> {
    let probe = dir.join(format!(".mitm-desktop-update-probe-{}", std::process::id()));
    File::create(&probe).with_context(|| format!("当前账号对安装目录无写入权限: {}", dir.display()))?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

#[cfg(target_os = "macos")]
fn install_macos_zip(zip_path: &Path, current_exe: &Path, new_version: &str) -> Result<InstallOutcome> {
    let Some(target_app) = detect_macos_app_bundle(current_exe) else {
        let _ = open_path_in_os(zip_path.parent().unwrap_or(zip_path));
        return Ok(InstallOutcome::ManualRequired {
            version: new_version.to_owned(),
            downloaded_path: zip_path.to_path_buf(),
            message: format!(
                "当前并非从 .app 应用包运行（开发态或 AppTranslocation），已下载更新包至：{}",
                zip_path.display()
            ),
        });
    };

    let target_parent = target_app
        .parent()
        .ok_or_else(|| anyhow!("无法定位应用所在目录: {}", target_app.display()))?;
    if let Err(err) = ensure_dir_writable(target_parent) {
        let _ = open_path_in_os(zip_path.parent().unwrap_or(zip_path));
        return Ok(InstallOutcome::ManualRequired {
            version: new_version.to_owned(),
            downloaded_path: zip_path.to_path_buf(),
            message: format!("{err}；已将更新包下载至：{}，请手动解压覆盖", zip_path.display()),
        });
    }

    let stage_root = zip_path
        .parent()
        .unwrap_or_else(|| Path::new("/tmp"))
        .join(format!("stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage_root);
    fs::create_dir_all(&stage_root).context("创建更新解压目录失败")?;

    let status = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(zip_path)
        .arg(&stage_root)
        .status()
        .context("调用 ditto 解压更新包失败")?;
    if !status.success() {
        let _ = fs::remove_dir_all(&stage_root);
        return Err(anyhow!("解压 macOS 更新包失败 ({status})"));
    }

    let staged_app = find_macos_app_in_dir(&stage_root).ok_or_else(|| anyhow!("更新包中未找到有效的 .app 应用包"))?;
    let staged_bin = staged_app.join("Contents").join("MacOS").join("mitm-desktop");
    if !staged_bin.is_file() {
        let _ = fs::remove_dir_all(&stage_root);
        return Err(anyhow!("更新包中缺少可执行文件: {}", staged_bin.display()));
    }

    let script_path = stage_root.join("apply-update.sh");
    let script = r#"#!/bin/sh
set -e
PID="$1"
STAGE_APP="$2"
TARGET_APP="$3"
STAGE_ROOT="$4"

i=0
while kill -0 "$PID" 2>/dev/null && [ "$i" -lt 120 ]; do
  sleep 0.15
  i=$((i + 1))
done

BACKUP="${TARGET_APP}.backup-$$"
rm -rf "$BACKUP"
mv "$TARGET_APP" "$BACKUP"
if mv "$STAGE_APP" "$TARGET_APP"; then
  xattr -dr com.apple.quarantine "$TARGET_APP" 2>/dev/null || true
  rm -rf "$BACKUP" "$STAGE_ROOT"
  open -n "$TARGET_APP" || open "$TARGET_APP"
else
  mv "$BACKUP" "$TARGET_APP" 2>/dev/null || true
  exit 1
fi
"#;
    fs::write(&script_path, script).context("写入 macOS 更新脚本失败")?;

    Command::new("/bin/sh")
        .arg(&script_path)
        .arg(std::process::id().to_string())
        .arg(&staged_app)
        .arg(&target_app)
        .arg(&stage_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("启动 macOS 更新替换脚本失败")?;

    Ok(InstallOutcome::Restarting {
        version: new_version.to_owned(),
    })
}

#[cfg(target_os = "macos")]
fn find_macos_app_in_dir(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("MITM Desktop.app");
    if direct.is_dir() {
        return Some(direct);
    }
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() && path.extension().and_then(|e| e.to_str()) == Some("app") {
            return Some(path);
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn install_windows_zip(zip_path: &Path, current_exe: &Path, new_version: &str) -> Result<InstallOutcome> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let Some(install_dir) = detect_windows_install_dir(current_exe) else {
        let _ = open_path_in_os(zip_path.parent().unwrap_or(zip_path));
        return Ok(InstallOutcome::ManualRequired {
            version: new_version.to_owned(),
            downloaded_path: zip_path.to_path_buf(),
            message: format!("当前为开发环境构建，已下载更新包至：{}", zip_path.display()),
        });
    };

    if let Err(err) = ensure_dir_writable(&install_dir) {
        let _ = open_path_in_os(zip_path.parent().unwrap_or(zip_path));
        return Ok(InstallOutcome::ManualRequired {
            version: new_version.to_owned(),
            downloaded_path: zip_path.to_path_buf(),
            message: format!("{err}；已将更新包下载至：{}，请手动解压覆盖", zip_path.display()),
        });
    }

    let stage_root = zip_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!("stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage_root);
    fs::create_dir_all(&stage_root).context("创建更新解压目录失败")?;

    let expand_cmd = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        escape_ps_single_quote(&zip_path.display().to_string()),
        escape_ps_single_quote(&stage_root.display().to_string()),
    );
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &expand_cmd])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .context("调用 PowerShell 解压更新包失败")?;
    if !status.success() {
        let _ = fs::remove_dir_all(&stage_root);
        return Err(anyhow!("解压 Windows 更新包失败 ({status})"));
    }

    let staged_exe = stage_root.join("mitm-desktop.exe");
    if !staged_exe.is_file() {
        let _ = fs::remove_dir_all(&stage_root);
        return Err(anyhow!("更新包中缺少 mitm-desktop.exe"));
    }

    let script_path = stage_root.join("apply-update.ps1");
    let script = r#"param(
    [int]$OldPid,
    [string]$StageDir,
    [string]$InstallDir,
    [string]$NewVersion
)
$ErrorActionPreference = 'Stop'
$deadline = (Get-Date).AddSeconds(20)
while ((Get-Date) -lt $deadline) {
    if (-not (Get-Process -Id $OldPid -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 200
}
$targetExe = Join-Path $InstallDir 'mitm-desktop.exe'
$backupExe = Join-Path $InstallDir "mitm-desktop.exe.bak-$OldPid"
$stagedExe = Join-Path $StageDir 'mitm-desktop.exe'
if (Test-Path $backupExe) { Remove-Item -LiteralPath $backupExe -Force -ErrorAction SilentlyContinue }
if (Test-Path $targetExe) { Move-Item -LiteralPath $targetExe -Destination $backupExe -Force }
try {
    Copy-Item -LiteralPath $stagedExe -Destination $targetExe -Force
    $stagedScript = Join-Path $StageDir 'package-windows.ps1'
    if (Test-Path $stagedScript) {
        Copy-Item -LiteralPath $stagedScript -Destination (Join-Path $InstallDir 'package-windows.ps1') -Force
    }
    $stagedFonts = Join-Path $StageDir 'fonts'
    if (Test-Path $stagedFonts) {
        $targetFonts = Join-Path $InstallDir 'fonts'
        New-Item -ItemType Directory -Path $targetFonts -Force | Out-Null
        Copy-Item -Path (Join-Path $stagedFonts '*') -Destination $targetFonts -Recurse -Force
    }
    $uninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\MITMDesktop'
    if (Test-Path $uninstallKey) {
        Set-ItemProperty -Path $uninstallKey -Name 'DisplayVersion' -Value $NewVersion -ErrorAction SilentlyContinue
    }
    Remove-Item -LiteralPath $backupExe -Force -ErrorAction SilentlyContinue
    Start-Process -FilePath $targetExe -WorkingDirectory $InstallDir
} catch {
    if ((Test-Path $backupExe) -and -not (Test-Path $targetExe)) {
        Move-Item -LiteralPath $backupExe -Destination $targetExe -Force -ErrorAction SilentlyContinue
    }
    throw
} finally {
    Start-Sleep -Milliseconds 500
    Remove-Item -LiteralPath $StageDir -Recurse -Force -ErrorAction SilentlyContinue
}
"#;
    fs::write(&script_path, script).context("写入 Windows 更新脚本失败")?;

    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script_path)
        .args(["-OldPid", &std::process::id().to_string()])
        .arg("-StageDir")
        .arg(&stage_root)
        .arg("-InstallDir")
        .arg(&install_dir)
        .args(["-NewVersion", new_version])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("启动 Windows 更新替换脚本失败")?;

    Ok(InstallOutcome::Restarting {
        version: new_version.to_owned(),
    })
}

#[cfg(target_os = "windows")]
fn escape_ps_single_quote(input: &str) -> String {
    input.replace('\'', "''")
}

pub fn open_url_in_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(url).spawn().context("打开浏览器失败")?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .context("打开浏览器失败")?;
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Command::new("xdg-open").arg(url).spawn().context("打开浏览器失败")?;
        Ok(())
    }
}

pub fn open_path_in_os(path: &Path) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(path).spawn().context("打开目录失败")?;
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        Command::new("explorer").arg(path).spawn().context("打开目录失败")?;
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Command::new("xdg-open").arg(path).spawn().context("打开目录失败")?;
        Ok(())
    }
}

/// Minimal FIPS 180-4 SHA-256 implementation to verify downloaded release archives without extra crates.
struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buffer: [0; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        self.total_bytes += input.len() as u64;
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(input.len());
            self.buffer[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while input.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&input[..64]);
            self.compress(&block);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.buffer[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let total_bits = self.total_bytes * 8;
        self.update(&[0x80]);
        if self.buf_len > 56 {
            let pad = [0u8; 64];
            self.update(&pad[..64 - self.buf_len]);
        }
        let pad = [0u8; 56];
        if self.buf_len < 56 {
            self.update(&pad[..56 - self.buf_len]);
        }
        self.update(&total_bits.to_be_bytes());

        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(out, "{word:08x}");
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (slot, chunk) in w.iter_mut().zip(block.as_chunks::<4>().0.iter()) {
            *slot = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&k, &word) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(k).wrapping_add(word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_fips_test_vectors() {
        let empty = Sha256::new().finalize_hex();
        assert_eq!(empty, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");

        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(h.finalize_hex(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");

        let mut long = Sha256::new();
        long.update(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
        assert_eq!(long.finalize_hex(), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
    }

    #[test]
    fn identifies_desktop_release_tags_and_strips_metadata() {
        assert!(is_desktop_release_tag("v0.1.10+desktop"));
        assert!(is_desktop_release_tag("v0.2.0-rc.1+desktop"));
        assert!(is_desktop_release_tag("desktop-v0.1.9"));
        assert!(is_desktop_release_tag("desktop-V0.1.9"));
        assert!(!is_desktop_release_tag("v0.1.10"));
        assert!(!is_desktop_release_tag("v0.1.10+cli"));
        assert!(!is_desktop_release_tag("latest"));
        assert_eq!(clean_release_version("v0.1.10+desktop"), "0.1.10");
        assert_eq!(clean_release_version("desktop-v0.1.9"), "0.1.9");
        assert_eq!(clean_release_version("v0.2.0-rc.1+desktop"), "0.2.0-rc.1");
    }

    #[test]
    fn parses_github_release_and_checksums() {
        let json = r###"{
            "tag_name": "v0.2.0+desktop",
            "name": "MITM Desktop v0.2.0",
            "body": "## What's Changed\n- Auto update",
            "html_url": "https://github.com/arloor-dev/rust_http_proxy/releases/tag/v0.2.0+desktop",
            "published_at": "2026-11-27T08:00:00Z",
            "draft": false,
            "assets": [
                {
                    "name": "MITM-Desktop-0.2.0-macos-arm64.zip",
                    "browser_download_url": "https://example.invalid/macos.zip",
                    "size": 12345,
                    "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                },
                {
                    "name": "MITM-Desktop-0.2.0-windows-x64.zip",
                    "browser_download_url": "https://example.invalid/win.zip",
                    "size": 23456
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://example.invalid/SHA256SUMS.txt",
                    "size": 200
                }
            ]
        }"###;
        let dto: GithubReleaseDto = serde_json::from_str(json).expect("parse dto");
        assert!(is_desktop_release_tag(&dto.tag_name));
        let mac = release_info_from_dto(dto, Some("-macos-arm64.zip"));
        assert_eq!(mac.version, "0.2.0");
        assert_eq!(mac.checksums_url.as_deref(), Some("https://example.invalid/SHA256SUMS.txt"));
        let asset = mac.asset.expect("macos asset");
        assert_eq!(asset.name, "MITM-Desktop-0.2.0-macos-arm64.zip");
        assert_eq!(asset.sha256.as_deref(), Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"));

        let historical = r###"{
            "tag_name": "desktop-v0.1.9",
            "name": "desktop-v0.1.9",
            "body": "",
            "html_url": "https://github.com/arloor-dev/rust_http_proxy/releases/tag/desktop-v0.1.9",
            "published_at": "2026-11-01T08:00:00Z",
            "draft": false,
            "assets": []
        }"###;
        let historical_dto: GithubReleaseDto = serde_json::from_str(historical).expect("parse historical dto");
        assert!(is_desktop_release_tag(&historical_dto.tag_name));
        let historical_info = release_info_from_dto(historical_dto, Some("-macos-arm64.zip"));
        assert_eq!(historical_info.version, "0.1.9");

        let sums =
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  MITM-Desktop-0.2.0-windows-x64.zip\n";
        assert_eq!(
            parse_sha256_sums_for_asset(sums, "MITM-Desktop-0.2.0-windows-x64.zip").as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(parse_sha256_sums_for_asset(sums, "other.zip"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn detects_macos_packaged_app_bundle_and_skips_dev_runs() {
        assert_eq!(
            detect_macos_app_bundle(Path::new("/Applications/MITM Desktop.app/Contents/MacOS/mitm-desktop")),
            Some(PathBuf::from("/Applications/MITM Desktop.app"))
        );
        assert_eq!(detect_macos_app_bundle(Path::new("/Users/me/mitm-desktop/target/debug/mitm-desktop")), None);
        assert_eq!(
            detect_macos_app_bundle(Path::new(
                "/private/var/folders/ab/AppTranslocation/1234/d/MITM Desktop.app/Contents/MacOS/mitm-desktop"
            )),
            None
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn detects_windows_install_dir_and_skips_dev_runs() {
        assert_eq!(
            detect_windows_install_dir(Path::new(r"C:\Users\me\AppData\Local\Programs\MITM Desktop\mitm-desktop.exe")),
            Some(PathBuf::from(r"C:\Users\me\AppData\Local\Programs\MITM Desktop"))
        );
        assert_eq!(detect_windows_install_dir(Path::new(r"C:\repo\mitm-desktop\target\debug\mitm-desktop.exe")), None);
    }
}
