//! Compile-time version metadata and SemVer comparison utilities.

use std::cmp::Ordering;

pub const PKG_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const APP_VERSION: &str = env!("APP_VERSION");
pub const GIT_SHA: &str = env!("APP_GIT_SHA");
pub const BUILD_TIME: &str = env!("APP_BUILD_TIME");
pub const TARGET: &str = env!("APP_TARGET");

pub fn long_version() -> String {
    format!("{APP_VERSION} (commit {GIT_SHA}, built {BUILD_TIME}, {TARGET})")
}

pub fn display_tag() -> String {
    if APP_VERSION == PKG_VERSION {
        format!("v{PKG_VERSION}+desktop")
    } else {
        format!("v{APP_VERSION}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreIdent {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreIdent>,
}

impl SemVer {
    /// Parse a SemVer string with optional `desktop-v` / `v` prefix and optional `+build` metadata.
    /// Historical `desktop-v*` tags and `v*+desktop` tags both parse; `+build` is ignored.
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let without_desktop = trimmed.strip_prefix("desktop-").unwrap_or(trimmed);
        let without_v = without_desktop
            .strip_prefix('v')
            .or_else(|| without_desktop.strip_prefix('V'))
            .unwrap_or(without_desktop);
        let without_build = without_v.split('+').next()?;
        let (core, pre_str) = match without_build.split_once('-') {
            Some((core, pre)) if !pre.is_empty() => (core, Some(pre)),
            Some(_) => return None,
            None => (without_build, None),
        };

        let mut core_parts = core.split('.');
        let major = core_parts.next()?.parse::<u64>().ok()?;
        let minor = core_parts.next()?.parse::<u64>().ok()?;
        let patch = core_parts.next()?.parse::<u64>().ok()?;
        if core_parts.next().is_some() {
            return None;
        }

        let pre = match pre_str {
            None => Vec::new(),
            Some(pre) => {
                let mut idents = Vec::new();
                for part in pre.split('.') {
                    if part.is_empty() {
                        return None;
                    }
                    if part.bytes().all(|b| b.is_ascii_digit()) {
                        idents.push(PreIdent::Numeric(part.parse::<u64>().ok()?));
                    } else {
                        idents.push(PreIdent::AlphaNumeric(part.to_owned()));
                    }
                }
                idents
            }
        };

        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Returns `true` when `candidate` is strictly newer than `current` according to SemVer 2.0.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (SemVer::parse(current), SemVer::parse(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_valid_build_version_metadata() {
        assert!(APP_VERSION.starts_with(PKG_VERSION));
        assert!(!GIT_SHA.is_empty());
        assert!(!BUILD_TIME.is_empty());
        assert!(!TARGET.is_empty());
        let long = long_version();
        assert!(long.contains(APP_VERSION));
        assert!(long.contains(GIT_SHA));
        assert!(long.contains(BUILD_TIME));
    }

    #[test]
    fn compares_semver_versions_correctly() {
        assert!(is_newer_version("0.1.5", "0.1.6"));
        assert!(is_newer_version("0.1.8", "desktop-v0.1.9"));
        assert!(!is_newer_version("0.1.9", "desktop-v0.1.9"));
        assert!(is_newer_version("0.1.9", "v0.1.10+desktop"));
        assert!(!is_newer_version("0.1.10", "v0.1.10+desktop"));
        assert!(is_newer_version("0.1.5+dev.12.g1234abcd", "v0.1.6"));
        assert!(!is_newer_version("0.1.5+dev.12.g1234abcd", "v0.1.5"));
        assert!(!is_newer_version("0.1.5", "v0.1.5"));
        assert!(!is_newer_version("0.1.6", "v0.1.5"));
        assert!(is_newer_version("0.2.0-rc.1", "0.2.0-rc.2"));
        assert!(is_newer_version("0.2.0-rc.2", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0-rc.2"));
        assert!(is_newer_version("0.1.9", "0.1.10"));
        assert!(!is_newer_version("0.1.5", "not-a-version"));
    }

    #[test]
    fn display_tag_uses_desktop_metadata_for_exact_releases() {
        if APP_VERSION == PKG_VERSION {
            assert_eq!(display_tag(), format!("v{PKG_VERSION}+desktop"));
        } else {
            assert_eq!(display_tag(), format!("v{APP_VERSION}"));
            assert!(!display_tag().contains("+desktop+"));
        }
    }
}
