use chrono::{DateTime, Local, TimeZone};

use crate::model::RecordDetail;

pub fn format_capture_state(state: &str) -> &str {
    match state {
        "complete" => "完成",
        "capturing" => "抓取中",
        "interrupted" => "中断",
        "capture_stopped" => "已停止",
        "upgraded" => "已提升",
        "error" => "错误",
        other => other,
    }
}

pub fn format_time(millis: i64) -> String {
    let Some(dt) = Local.timestamp_millis_opt(millis).single() else {
        return millis.to_string();
    };
    let now: DateTime<Local> = Local::now();
    if dt.date_naive() == now.date_naive() {
        dt.format("%H:%M:%S%.3f").to_string()
    } else {
        dt.format("%m/%d %H:%M:%S%.3f").to_string()
    }
}

pub fn format_duration(ms: Option<i64>) -> String {
    match ms {
        None => "…".to_owned(),
        Some(v) if v < 1000 => format!("{v}ms"),
        Some(v) => format!("{:.2}s", v as f64 / 1000.0),
    }
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub fn parse_positive_int(raw: &str) -> Option<usize> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: usize = trimmed.parse().ok()?;
    (value >= 1).then_some(value)
}

pub fn format_client_addr(ip: &str, port: u16) -> String {
    if port == 0 {
        return ip.to_owned();
    }
    if ip.contains(':') {
        format!("[{ip}]:{port}")
    } else {
        format!("{ip}:{port}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusTone {
    Pending,
    Info,
    Success,
    Redirect,
    ClientError,
    ServerError,
}

pub fn status_tone(status: Option<u16>) -> StatusTone {
    match status {
        None => StatusTone::Pending,
        Some(s) if s < 200 => StatusTone::Info,
        Some(s) if s < 300 => StatusTone::Success,
        Some(s) if s < 400 => StatusTone::Redirect,
        Some(s) if s < 500 => StatusTone::ClientError,
        Some(_) => StatusTone::ServerError,
    }
}

pub fn pretty_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if ((trimmed.starts_with('{') && trimmed.ends_with('}')) || (trimmed.starts_with('[') && trimmed.ends_with(']')))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Ok(pretty) = serde_json::to_string_pretty(&val)
    {
        return pretty;
    }
    body.to_owned()
}

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn to_curl(detail: &RecordDetail) -> String {
    let mut lines = vec![format!("curl {}", shell_quote(&detail.full_url()))];
    if !detail.summary.method.is_empty() && detail.summary.method != "GET" {
        lines.push(format!("  -X {}", detail.summary.method));
    }
    for (name, value) in &detail.request_headers {
        let lower = name.to_ascii_lowercase();
        if lower == "host" || lower == "content-length" {
            continue;
        }
        lines.push(format!("  -H {}", shell_quote(&format!("{name}: {value}"))));
    }
    if !detail.request_body.is_empty() {
        lines.push(format!("  --data-raw {}", shell_quote(&detail.request_body)));
    }
    lines.join(" \\\n")
}

fn reason_phrase(status: u16) -> Option<&'static str> {
    Some(match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => return None,
    })
}

pub fn status_line(detail: &RecordDetail) -> String {
    let version = detail.response_version.as_deref().unwrap_or("HTTP/1.1");
    match detail.summary.status {
        None => version.to_owned(),
        Some(code) => match reason_phrase(code) {
            Some(reason) => format!("{version} {code} {reason}"),
            None => format!("{version} {code}"),
        },
    }
}

pub fn format_headers(headers: &[(String, String)]) -> String {
    headers
        .iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn to_http_response(detail: &RecordDetail) -> String {
    let headers = format_headers(&detail.response_headers);
    let sep = if headers.is_empty() { "" } else { "\n" };
    format!("{}\n{}{}\n{}", status_line(detail), headers, sep, detail.response_body)
}

pub fn to_export_text(detail: &RecordDetail) -> String {
    format!("{}\n\n{}", to_curl(detail), to_http_response(detail))
}

pub fn export_filename(detail: &RecordDetail) -> String {
    let stamp = Local
        .timestamp_millis_opt(detail.summary.started_at_ms)
        .single()
        .map(|dt| dt.format("%Y%m%d-%H%M%S").to_string())
        .unwrap_or_else(|| detail.summary.started_at_ms.to_string());
    let sanitize = |value: &str| {
        let replaced: String = value
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let mut collapsed = String::with_capacity(replaced.len());
        let mut prev_underscore = false;
        for c in replaced.chars() {
            if c == '_' {
                if !prev_underscore {
                    collapsed.push(c);
                }
                prev_underscore = true;
            } else {
                collapsed.push(c);
                prev_underscore = false;
            }
        }
        collapsed.trim_matches('_').to_owned()
    };
    let mut path = sanitize(&detail.summary.path);
    if path.len() > 48 {
        path.truncate(48);
    }
    if path.is_empty() {
        path = "root".to_owned();
    }
    format!("{}_{}_{}_{}.txt", detail.summary.method, sanitize(&detail.summary.host), path, stamp)
}

pub fn is_sensitive_header(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "authorization" | "cookie" | "set-cookie" | "proxy-authorization")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_and_duration() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MiB");
        assert_eq!(format_duration(None), "…");
        assert_eq!(format_duration(Some(120)), "120ms");
        assert_eq!(format_duration(Some(1500)), "1.50s");
    }

    #[test]
    fn parses_positive_ints() {
        assert_eq!(parse_positive_int("100"), Some(100));
        assert_eq!(parse_positive_int("0"), None);
        assert_eq!(parse_positive_int("-5"), None);
        assert_eq!(parse_positive_int("12.3"), None);
    }

    #[test]
    fn formats_client_addr_v4_and_v6() {
        assert_eq!(format_client_addr("127.0.0.1", 0), "127.0.0.1");
        assert_eq!(format_client_addr("127.0.0.1", 51234), "127.0.0.1:51234");
        assert_eq!(format_client_addr("::1", 51234), "[::1]:51234");
    }

    #[test]
    fn pretty_prints_json_only() {
        assert_eq!(pretty_body(r#"{"a":1}"#), "{\n  \"a\": 1\n}");
        assert_eq!(pretty_body("plain text"), "plain text");
    }
}
