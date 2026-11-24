use url::Url;

use crate::model::HostGroup;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupSearchQuery {
    Text(String),
    Url { host: String, path: String },
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .to_ascii_lowercase()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_owned()
}

fn normalize_path(path: &str) -> String {
    if path.is_empty() || path == "/" {
        return "/".to_owned();
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn host_matches_suffix(host: &str, suffix: &str) -> bool {
    let h = normalize_host(host);
    let s = suffix
        .trim()
        .to_ascii_lowercase()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_owned();
    !s.is_empty() && (h == s || h.ends_with(&format!(".{s}")))
}

fn unwrap_pasted_url(query: &str) -> String {
    let value = query.trim();
    if (value.starts_with('<') && value.ends_with('>'))
        || (value.starts_with('"') && value.ends_with('"'))
        || (value.starts_with('\'') && value.ends_with('\''))
    {
        return value[1..value.len() - 1].trim().to_owned();
    }
    value.to_owned()
}

pub fn parse_group_search_query(query: &str) -> GroupSearchQuery {
    let trimmed = unwrap_pasted_url(query);
    if trimmed.contains("://")
        && let Ok(parsed) = Url::parse(&trimmed)
        && let Some(host) = parsed.host_str()
    {
        let normalized_host = normalize_host(host);
        if !normalized_host.is_empty() {
            return GroupSearchQuery::Url {
                host: normalized_host,
                path: normalize_path(parsed.path()),
            };
        }
    }
    GroupSearchQuery::Text(trimmed.to_ascii_lowercase())
}

fn path_matches(stored: &str, wanted: &str) -> bool {
    let actual = normalize_path(stored).to_ascii_lowercase();
    let expected = wanted.to_ascii_lowercase();
    actual == expected || actual.starts_with(&format!("{expected}/")) || expected.starts_with(&format!("{actual}/"))
}

pub fn filter_url_groups(groups: &[HostGroup], query: &str, suffix: &str) -> Vec<HostGroup> {
    let parsed = parse_group_search_query(query);
    groups
        .iter()
        .filter_map(|group| {
            if !suffix.is_empty() && !host_matches_suffix(&group.host, suffix) {
                return None;
            }
            match &parsed {
                GroupSearchQuery::Url { host, path } => {
                    if normalize_host(&group.host) != *host {
                        return None;
                    }
                    if path == "/" {
                        return Some(group.clone());
                    }
                    let paths: Vec<_> = group
                        .paths
                        .iter()
                        .filter(|item| path_matches(&item.path, path))
                        .cloned()
                        .collect();
                    if paths.is_empty() {
                        None
                    } else {
                        Some(HostGroup { paths, ..group.clone() })
                    }
                }
                GroupSearchQuery::Text(text) => {
                    if text.is_empty() || group.host.to_ascii_lowercase().contains(text) {
                        return Some(group.clone());
                    }
                    let paths: Vec<_> = group
                        .paths
                        .iter()
                        .filter(|item| item.path.to_ascii_lowercase().contains(text))
                        .cloned()
                        .collect();
                    if paths.is_empty() {
                        None
                    } else {
                        Some(HostGroup { paths, ..group.clone() })
                    }
                }
            }
        })
        .collect()
}

pub fn domain_suffixes(host: &str) -> Vec<String> {
    let normalized = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return Vec::new();
    }
    let is_ipv4 = normalized.split('.').count() == 4
        && normalized
            .split('.')
            .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()));
    if normalized == "localhost" || normalized.contains(':') || is_ipv4 {
        return vec![normalized];
    }
    let labels: Vec<&str> = normalized.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() < 2 {
        return vec![normalized];
    }
    (0..labels.len() - 1).map(|i| labels[i..].join(".")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_domain_suffixes() {
        assert_eq!(domain_suffixes("api.v1.example.com"), vec!["api.v1.example.com", "v1.example.com", "example.com"]);
        assert_eq!(domain_suffixes("127.0.0.1"), vec!["127.0.0.1"]);
        assert_eq!(domain_suffixes("localhost"), vec!["localhost"]);
    }

    #[test]
    fn matches_host_suffix() {
        assert!(host_matches_suffix("api.example.com", "example.com"));
        assert!(host_matches_suffix("example.com", "example.com"));
        assert!(!host_matches_suffix("badexample.com", "example.com"));
    }
}
