use crate::model::{StubMatchResult, StubRuleVerdict, StubVerdictKind};

pub fn exact_rule_url(authority: &str, path: &str) -> String {
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    format!("https://{host}{path}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedExactUrl {
    pub authority: String,
    pub path: String,
    pub ignored_query: bool,
}

pub fn parse_exact_url(input: &str) -> Result<ParsedExactUrl, String> {
    let mut rest = input.trim();
    if let Some(pos) = rest.find("://") {
        let scheme = &rest[..pos];
        if !scheme.eq_ignore_ascii_case("https") {
            return Err("MITM 只解密 HTTPS，请使用 https:// 地址".to_owned());
        }
        rest = &rest[pos + 3..];
    }
    let split = rest.find(['/', '?', '#']);
    let (host_raw, tail) = match split {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let host = host_raw.to_ascii_lowercase();
    if host.is_empty() {
        return Err("请填写地址，例如 https://api.example.com/api/profile".to_owned());
    }
    if host.chars().any(char::is_whitespace) || host.contains('@') {
        return Err("域名格式无效".to_owned());
    }
    let path_end = tail.find(['?', '#']);
    let path_raw = match path_end {
        Some(idx) => &tail[..idx],
        None => tail,
    };
    let path = if path_raw.is_empty() { "/" } else { path_raw }.to_owned();
    let has_port = host
        .rsplit_once(':')
        .map(|(_, port)| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or(false);
    let authority = if has_port { host } else { format!("{host}:443") };
    let ignored_query = path_end.map(|idx| tail.len() > idx + 1).unwrap_or(false);
    Ok(ParsedExactUrl {
        authority,
        path,
        ignored_query,
    })
}

pub fn regex_from_exact_url(input: &str) -> String {
    match parse_exact_url(input) {
        Ok(parsed) => exact_rule_url(&parsed.authority, &parsed.path),
        Err(_) => String::new(),
    }
}

pub fn rule_label(id: &str, ui_ids: &[String]) -> String {
    if id.starts_with("file:") {
        return "配置文件规则".to_owned();
    }
    match ui_ids.iter().position(|item| item == id) {
        Some(idx) => format!("规则 {}", idx + 1),
        None => "其他规则".to_owned(),
    }
}

pub struct VerdictDisplay {
    pub text: String,
    pub active: bool,
}

pub fn describe_verdict(verdict: &StubRuleVerdict, ui_ids: &[String]) -> VerdictDisplay {
    match verdict.verdict {
        StubVerdictKind::Response => VerdictDisplay {
            text: "决定响应".to_owned(),
            active: true,
        },
        StubVerdictKind::Headers => VerdictDisplay {
            text: "修改 Header / 正文".to_owned(),
            active: true,
        },
        StubVerdictKind::Shadowed => VerdictDisplay {
            text: format!("被屏蔽：响应已由「{}」决定", rule_label(verdict.by.as_deref().unwrap_or(""), ui_ids)),
            active: false,
        },
        StubVerdictKind::Disabled => VerdictDisplay {
            text: if verdict.matched {
                "已停用（URL 匹配）".to_owned()
            } else {
                "已停用 · 未匹配".to_owned()
            },
            active: false,
        },
        StubVerdictKind::Unmatched => VerdictDisplay {
            text: "未匹配".to_owned(),
            active: false,
        },
    }
}

pub fn summarize_match(result: &StubMatchResult, ui_ids: &[String]) -> String {
    let header_rules = result
        .verdicts
        .iter()
        .filter(|v| v.verdict == StubVerdictKind::Headers)
        .count();
    if result.decided_by.is_none() && header_rules == 0 {
        return "没有生效的规则，请求原样发往原始服务".to_owned();
    }
    let source = match &result.decided_by {
        Some(id) => format!("响应由「{}」决定", rule_label(id, ui_ids)),
        None => "响应来自原始服务".to_owned(),
    };
    if header_rules > 0 {
        format!("{source}，{header_rules} 条规则修改 Header / 正文")
    } else {
        source
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_exact_urls() {
        let parsed = parse_exact_url("https://api.example.com/v1/user?foo=bar").unwrap();
        assert_eq!(parsed.authority, "api.example.com:443");
        assert_eq!(parsed.path, "/v1/user");
        assert!(parsed.ignored_query);

        assert!(parse_exact_url("http://api.example.com/v1").is_err());
    }
}
