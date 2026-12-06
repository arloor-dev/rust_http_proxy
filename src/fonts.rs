#[cfg(target_os = "windows")]
use std::borrow::Cow;
#[cfg(target_os = "windows")]
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[cfg(target_os = "windows")]
use gpui::TextRenderingMode;
use gpui::{App, FontFallbacks, SharedString};
use gpui_component::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FontPlatform {
    Windows,
    MacOs,
    Other,
}

impl FontPlatform {
    const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }

    const fn ui_latin_candidates(self) -> &'static [&'static str] {
        match self {
            Self::Windows => &["Inter", "Segoe UI Variable Text", "Segoe UI"],
            Self::MacOs => &[],
            Self::Other => &["Inter", "Noto Sans"],
        }
    }

    const fn system_cjk_fallbacks(self) -> &'static [&'static str] {
        match self {
            Self::Windows => &[
                "HarmonyOS Sans SC",
                "HarmonyOS SansSC",
                "鸿蒙黑体",
                "PingFang SC",
                "MiSans",
                "Noto Sans SC",
                "Source Han Sans SC",
                "Microsoft YaHei UI",
                "微软雅黑 UI",
                "Microsoft YaHei",
            ],
            Self::MacOs => &[],
            Self::Other => &[
                "HarmonyOS Sans SC",
                "Noto Sans CJK SC",
                "Noto Sans SC",
                "Source Han Sans SC",
                "WenQuanYi Micro Hei",
            ],
        }
    }

    const fn mono_font_candidates(self) -> &'static [&'static str] {
        match self {
            Self::Windows => &["JetBrains Mono", "Cascadia Mono", "Cascadia Code", "Consolas"],
            Self::MacOs => &["JetBrains Mono", "SF Mono", "Menlo", "Monaco"],
            Self::Other => &["JetBrains Mono", "Noto Sans Mono", "DejaVu Sans Mono"],
        }
    }
}

const HARMONY_CJK_CANDIDATES: &[&str] = &["HarmonyOS Sans SC", "HarmonyOS SansSC", "鸿蒙黑体", "PingFang SC"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedFonts {
    ui_family: Option<SharedString>,
    mono_family: Option<SharedString>,
    ui_fallbacks: Option<FontFallbacks>,
}

static UI_FONT_FALLBACKS: OnceLock<Option<FontFallbacks>> = OnceLock::new();

pub fn ui_font_fallbacks() -> Option<FontFallbacks> {
    UI_FONT_FALLBACKS.get().cloned().flatten()
}

/// On Windows, load bundled TTF/OTF fonts (`Inter`, `HarmonyOS Sans SC`, `JetBrains Mono`) from
/// the sibling `fonts/` directory, apply the Tuka-aligned typography to both light and dark GPUI
/// themes, and enable grayscale text smoothing. macOS keeps its native system typography.
pub fn init(cx: &mut App) {
    let system_fonts = cx.text_system().all_font_names();
    let loaded = load_bundled_fonts(cx);
    let all_fonts = if loaded > 0 {
        cx.text_system().all_font_names()
    } else {
        system_fonts.clone()
    };

    let resolved = resolve_fonts(&system_fonts, &all_fonts, FontPlatform::current());
    let _ = UI_FONT_FALLBACKS.set(resolved.ui_fallbacks.clone());

    #[cfg(target_os = "windows")]
    cx.set_text_rendering_mode(TextRenderingMode::Grayscale);

    log::info!(
        "Initialized UI typography (bundled={loaded}, ui={:?}, mono={:?}, fallbacks={})",
        resolved.ui_family,
        resolved.mono_family,
        resolved.ui_fallbacks.is_some()
    );

    Theme::update(cx, |theme| {
        if let Some(family) = resolved.ui_family.as_ref() {
            theme.font_family = family.clone();
            for config in [&mut theme.light_theme, &mut theme.dark_theme] {
                std::rc::Rc::make_mut(config).font_family = Some(family.clone());
            }
        }
        if let Some(mono) = resolved.mono_family.as_ref() {
            theme.mono_font_family = mono.clone();
            for config in [&mut theme.light_theme, &mut theme.dark_theme] {
                std::rc::Rc::make_mut(config).mono_font_family = Some(mono.clone());
            }
        }
    });
}

#[cfg(target_os = "windows")]
fn candidate_font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        dirs.push(exe_dir.join("fonts"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("assets").join("fonts"));
    }
    dirs
}

#[cfg(target_os = "windows")]
fn is_supported_font_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    if !matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc") {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    // Skip ultra-light Inter weights so DirectWrite never maps regular UI text to thin digits.
    let lower = name.to_ascii_lowercase();
    !(lower.starts_with("inter-thin")
        || lower.starts_with("inter-extralight")
        || lower.starts_with("inter-light")
        || lower.starts_with("inter_18pt-thin")
        || lower.starts_with("inter_18pt-extralight")
        || lower.starts_with("inter_18pt-light"))
}

#[cfg(target_os = "windows")]
fn load_bundled_fonts(cx: &App) -> usize {
    for dir in candidate_font_dirs() {
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && is_supported_font_file(p))
            .collect();
        paths.sort();
        if paths.is_empty() {
            continue;
        }
        let mut blobs: Vec<Cow<'static, [u8]>> = Vec::with_capacity(paths.len());
        for path in paths {
            match std::fs::read(&path) {
                Ok(bytes) if !bytes.is_empty() => blobs.push(Cow::Owned(bytes)),
                Ok(_) => {}
                Err(err) => {
                    log::warn!("failed to read bundled font {}: {err}", path.display());
                }
            }
        }
        let count = blobs.len();
        if count > 0 {
            if let Err(err) = cx.text_system().add_fonts(blobs) {
                log::warn!("failed to register bundled fonts from {}: {err}", dir.display());
                return 0;
            }
            log::info!("loaded {count} bundled font files from {}", dir.display());
            return count;
        }
    }
    0
}

#[cfg(not(target_os = "windows"))]
fn load_bundled_fonts(_cx: &App) -> usize {
    0
}

fn pick_font(candidates: &[&str], available: &[String]) -> Option<SharedString> {
    candidates
        .iter()
        .find(|cand| available.iter().any(|name| name == *cand))
        .map(|name| SharedString::from(*name))
}

fn pick_fallbacks(candidates: &[&str], available: &[String]) -> Option<FontFallbacks> {
    let matched: Vec<String> = candidates
        .iter()
        .filter(|cand| available.iter().any(|name| name == **cand))
        .map(|name| (*name).to_string())
        .collect();
    if matched.is_empty() {
        None
    } else {
        Some(FontFallbacks::from_fonts(matched))
    }
}

fn resolve_fonts(system_fonts: &[String], all_fonts: &[String], platform: FontPlatform) -> ResolvedFonts {
    let mono_family = pick_font(platform.mono_font_candidates(), all_fonts);

    if platform == FontPlatform::Windows {
        // On Windows, GPUI DirectWrite looks up `FontFallbacks` only inside `system_font_collection`,
        // whereas primary `font_family` searches `custom_font_collection` (from `add_fonts`) first.
        // - If HarmonyOS Sans SC / PingFang SC is installed in the OS, use `Inter` + CJK fallback
        //   (exact Tuka typography).
        // - Otherwise, if HarmonyOS Sans SC is loaded from our bundled `fonts/`, use it directly as
        //   `font_family` so BOTH Latin and Chinese render cleanly from the bundled font without
        //   degrading Chinese to Microsoft YaHei.
        let system_has_preferred_cjk = pick_font(HARMONY_CJK_CANDIDATES, system_fonts).is_some();
        if system_has_preferred_cjk {
            let ui_family = pick_font(platform.ui_latin_candidates(), all_fonts);
            let ui_fallbacks = pick_fallbacks(platform.system_cjk_fallbacks(), system_fonts);
            return ResolvedFonts {
                ui_family,
                mono_family,
                ui_fallbacks,
            };
        }

        if let Some(bundled_harmony) = pick_font(HARMONY_CJK_CANDIDATES, all_fonts) {
            let ui_fallbacks = pick_fallbacks(&["Microsoft YaHei UI", "微软雅黑 UI", "Microsoft YaHei"], system_fonts);
            return ResolvedFonts {
                ui_family: Some(bundled_harmony),
                mono_family,
                ui_fallbacks,
            };
        }

        let ui_family = pick_font(
            &[
                "Inter",
                "Segoe UI Variable Text",
                "Segoe UI",
                "Microsoft YaHei UI",
                "微软雅黑 UI",
                "Microsoft YaHei",
            ],
            all_fonts,
        );
        let ui_fallbacks = pick_fallbacks(platform.system_cjk_fallbacks(), system_fonts);
        return ResolvedFonts {
            ui_family,
            mono_family,
            ui_fallbacks,
        };
    }

    let ui_family = pick_font(platform.ui_latin_candidates(), all_fonts);
    let ui_fallbacks = pick_fallbacks(platform.system_cjk_fallbacks(), all_fonts);
    ResolvedFonts {
        ui_family,
        mono_family,
        ui_fallbacks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn windows_with_system_harmony_uses_inter_plus_harmony_fallback() {
        let sys = s(&["Segoe UI", "Microsoft YaHei UI", "鸿蒙黑体", "Inter"]);
        let all = s(&["Segoe UI", "Microsoft YaHei UI", "鸿蒙黑体", "Inter", "JetBrains Mono"]);
        let r = resolve_fonts(&sys, &all, FontPlatform::Windows);
        assert_eq!(r.ui_family, Some("Inter".into()));
        assert_eq!(r.mono_family, Some("JetBrains Mono".into()));
        assert_eq!(r.ui_fallbacks, Some(FontFallbacks::from_fonts(s(&["鸿蒙黑体", "Microsoft YaHei UI"]))));
    }

    #[test]
    fn windows_clean_os_with_bundled_fonts_uses_bundled_harmony_directly() {
        let sys = s(&["Segoe UI", "Microsoft YaHei UI", "Consolas"]);
        let all = s(&[
            "Segoe UI",
            "Microsoft YaHei UI",
            "Consolas",
            "Inter",
            "HarmonyOS Sans SC",
            "JetBrains Mono",
        ]);
        let r = resolve_fonts(&sys, &all, FontPlatform::Windows);
        assert_eq!(r.ui_family, Some("HarmonyOS Sans SC".into()));
        assert_eq!(r.mono_family, Some("JetBrains Mono".into()));
        assert_eq!(r.ui_fallbacks, Some(FontFallbacks::from_fonts(s(&["Microsoft YaHei UI"]))));
    }

    #[test]
    fn windows_without_any_custom_fonts_falls_back_gracefully() {
        let sys = s(&["Segoe UI", "Microsoft YaHei UI", "Consolas"]);
        let r = resolve_fonts(&sys, &sys, FontPlatform::Windows);
        assert_eq!(r.ui_family, Some("Segoe UI".into()));
        assert_eq!(r.mono_family, Some("Consolas".into()));
        assert_eq!(r.ui_fallbacks, Some(FontFallbacks::from_fonts(s(&["Microsoft YaHei UI"]))));
    }

    #[test]
    fn macos_keeps_native_ui_font_and_picks_macos_mono() {
        let sys = s(&["Inter", "PingFang SC", "SF Mono", "Menlo"]);
        let r = resolve_fonts(&sys, &sys, FontPlatform::MacOs);
        assert_eq!(r.ui_family, None);
        assert_eq!(r.mono_family, Some("SF Mono".into()));
        assert_eq!(r.ui_fallbacks, None);
    }
}
