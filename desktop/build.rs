use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    emit_version_metadata();

    #[cfg(target_os = "windows")]
    windows::embed_resources();
}

fn emit_version_metadata() {
    println!("cargo:rerun-if-env-changed=APP_RELEASE_TAG");
    println!("cargo:rerun-if-env-changed=APP_GIT_SHA");
    println!("cargo:rerun-if-env-changed=APP_GIT_DIRTY");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");

    emit_git_rerun_hints();

    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let expected_tag = format!("desktop-v{pkg_version}");

    let git_sha = env_non_empty("APP_GIT_SHA").or_else(|| git_output(&["rev-parse", "--short=8", "HEAD"]));
    let is_dirty = env_bool("APP_GIT_DIRTY").unwrap_or_else(detect_git_dirty);
    let exact_release_tag = match env_non_empty("APP_RELEASE_TAG") {
        Some(tag) => tag == expected_tag,
        None => head_has_exact_tag(&expected_tag),
    };

    let commits_since_tag = if exact_release_tag {
        None
    } else {
        commits_since_ancestor_tag(&expected_tag)
    };

    let app_version =
        format_app_version(&pkg_version, git_sha.as_deref(), exact_release_tag, commits_since_tag, is_dirty);
    let build_time = format_utc_build_time();
    let target = env::var("TARGET").unwrap_or_else(|_| "unknown".to_owned());

    println!("cargo:rustc-env=APP_VERSION={app_version}");
    println!("cargo:rustc-env=APP_GIT_SHA={}", git_sha.as_deref().unwrap_or("unknown"));
    println!("cargo:rustc-env=APP_BUILD_TIME={build_time}");
    println!("cargo:rustc-env=APP_TARGET={target}");
}

fn env_non_empty(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn env_bool(name: &str) -> Option<bool> {
    let raw = env_non_empty(name)?;
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Some(true),
        "0" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn git_output(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn git_success(args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn detect_git_dirty() -> bool {
    git_output(&["status", "--porcelain", "--untracked-files=no"]).is_some()
}

fn head_has_exact_tag(expected_tag: &str) -> bool {
    git_output(&["tag", "--points-at", "HEAD"])
        .map(|tags| tags.lines().any(|line| line.trim() == expected_tag))
        .unwrap_or(false)
}

fn commits_since_ancestor_tag(tag: &str) -> Option<u64> {
    if !git_success(&["merge-base", "--is-ancestor", tag, "HEAD"]) {
        return None;
    }
    let range = format!("{tag}..HEAD");
    git_output(&["rev-list", "--count", &range])?.parse::<u64>().ok()
}

fn emit_git_rerun_hints() {
    let Some(git_dir_raw) = git_output(&["rev-parse", "--absolute-git-dir"]) else {
        return;
    };
    let git_dir = PathBuf::from(git_dir_raw);
    let common_dir = git_output(&["rev-parse", "--git-common-dir"])
        .map(|raw| {
            let path = PathBuf::from(raw);
            if path.is_absolute() {
                path
            } else {
                env::current_dir().map(|cwd| cwd.join(&path)).unwrap_or(path)
            }
        })
        .unwrap_or_else(|| git_dir.clone());

    let head_path = git_dir.join("HEAD");
    emit_rerun_if_exists(&head_path);
    emit_rerun_if_exists(&git_dir.join("index"));
    emit_rerun_if_exists(&common_dir.join("packed-refs"));
    emit_rerun_if_exists(&common_dir.join("refs").join("tags"));

    if let Ok(head_contents) = fs::read_to_string(&head_path)
        && let Some(reference) = head_contents.trim().strip_prefix("ref: ")
    {
        emit_rerun_if_exists(&common_dir.join(reference));
    }
}

fn emit_rerun_if_exists(path: &Path) {
    if path.exists() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

fn format_app_version(
    pkg_version: &str, git_sha: Option<&str>, exact_release_tag: bool, commits_since_tag: Option<u64>, is_dirty: bool,
) -> String {
    if exact_release_tag {
        if is_dirty {
            return match git_sha {
                Some(sha) => format!("{pkg_version}+dirty.g{sha}"),
                None => format!("{pkg_version}+dirty"),
            };
        }
        return pkg_version.to_owned();
    }

    match git_sha {
        Some(sha) => {
            let mut metadata = match commits_since_tag {
                Some(count) if count > 0 => format!("dev.{count}.g{sha}"),
                _ => format!("dev.g{sha}"),
            };
            if is_dirty {
                metadata.push_str(".dirty");
            }
            format!("{pkg_version}+{metadata}")
        }
        None => {
            if is_dirty {
                format!("{pkg_version}+dirty")
            } else {
                pkg_version.to_owned()
            }
        }
    }
}

fn format_utc_build_time() -> String {
    let secs = env_non_empty("SOURCE_DATE_EPOCH")
        .and_then(|raw| raw.parse::<u64>().ok())
        .or_else(|| SystemTime::now().duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs()))
        .unwrap_or(0);

    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// Howard Hinnant's civil-from-days algorithm converting Unix epoch days to UTC (year, month, day).
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

#[cfg(target_os = "windows")]
mod windows {
    use std::path::{Path, PathBuf};

    const ICON_SIZES: [u32; 4] = [16, 32, 48, 128];

    pub fn embed_resources() {
        let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
        let icons_dir = manifest_dir.join("assets").join("icons");
        println!("cargo:rerun-if-changed={}", icons_dir.display());

        let ico_path = out_dir.join("mitm-desktop.ico");
        let pngs: Vec<(u32, Vec<u8>)> = ICON_SIZES
            .iter()
            .map(|size| {
                let path = icons_dir.join(format!("icon-{size}.png"));
                let data = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                (*size, data)
            })
            .collect();
        std::fs::write(&ico_path, build_png_ico(&pngs)).expect("write .ico");

        let version = std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
        let mut parts: Vec<u16> = version
            .split(['.', '-', '+'])
            .take(3)
            .map(|p| p.parse().unwrap_or(0))
            .collect();
        parts.resize(4, 0);
        let numeric = parts.iter().map(u16::to_string).collect::<Vec<_>>().join(",");

        // GPUI loads the window/taskbar icon from icon resource ID 1. The application manifest
        // (DPI awareness, Common Controls v6) is already embedded by gpui's `windows-manifest` feature.
        let rc = format!(
            r#"#pragma code_page(65001)
1 ICON "{ico}"

1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "080404b0"
    BEGIN
      VALUE "CompanyName", "arloor"
      VALUE "FileDescription", "MITM Desktop"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "mitm-desktop"
      VALUE "OriginalFilename", "mitm-desktop.exe"
      VALUE "ProductName", "MITM Desktop"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0804, 1200
  END
END
"#,
            ico = rc_path(&ico_path),
        );
        let rc_file = out_dir.join("mitm-desktop.rc");
        std::fs::write(&rc_file, rc).expect("write .rc");
        embed_resource::compile(&rc_file, embed_resource::NONE)
            .manifest_optional()
            .expect("compile Windows resources");
    }

    fn rc_path(path: &Path) -> String {
        path.display().to_string().replace('\\', "\\\\")
    }

    /// Build a Vista+ `.ico` container that stores each size as an embedded PNG.
    fn build_png_ico(pngs: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let header_len = 6 + 16 * pngs.len();
        let mut out = Vec::with_capacity(header_len + pngs.iter().map(|(_, d)| d.len()).sum::<usize>());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(pngs.len() as u16).to_le_bytes());

        let mut offset = header_len as u32;
        for (size, data) in pngs {
            let dim = if *size >= 256 { 0 } else { *size as u8 };
            out.push(dim);
            out.push(dim);
            out.push(0);
            out.push(0);
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&32u16.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
            offset += data.len() as u32;
        }
        for (_, data) in pngs {
            out.extend_from_slice(data);
        }
        out
    }
}
