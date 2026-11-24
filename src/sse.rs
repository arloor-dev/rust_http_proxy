use serde_json::{Map, Value};

pub const LARGE_SSE_BYTES: usize = 8 * 1024;
pub const SSE_PREVIEW_LINES: usize = 80;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseFrame {
    pub event: String,
    pub data: String,
    pub has_data: bool,
    pub id: Option<String>,
    pub retry: Option<u64>,
    pub comments: Vec<String>,
    pub unknown_fields: Vec<(String, String)>,
    pub pending: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseLargeField {
    pub name: String,
    pub bytes: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseDataSummary {
    pub facts: Vec<String>,
    pub large_fields: Vec<SseLargeField>,
}

fn has_event_stream_content_type(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(name, value)| {
        if !name.eq_ignore_ascii_case("content-type") {
            return false;
        }
        value
            .split(';')
            .next()
            .map(|part| part.trim().eq_ignore_ascii_case("text/event-stream"))
            .unwrap_or(false)
    })
}

fn normalize_newlines(body: &str) -> String {
    let stripped = body.strip_prefix('\u{FEFF}').unwrap_or(body);
    stripped.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn looks_like_event_stream(body: &str) -> bool {
    let normalized = normalize_newlines(body);
    if normalized.trim().is_empty() {
        return false;
    }

    let mut data_lines = 0usize;
    let mut comments = 0usize;
    let mut known_fields = 0usize;
    let mut unknown_fields = 0usize;

    for line in normalized.split('\n') {
        if line.is_empty() {
            continue;
        }
        if line.starts_with(':') {
            comments += 1;
            continue;
        }
        let field = match line.find(':') {
            Some(pos) => &line[..pos],
            None => line,
        };
        if field.is_empty() || field.chars().any(|c| c == '\0' || c.is_whitespace()) {
            return false;
        }
        match field {
            "data" => {
                data_lines += 1;
                known_fields += 1;
            }
            "event" | "id" | "retry" => {
                known_fields += 1;
            }
            _ => {
                unknown_fields += 1;
            }
        }
    }

    if data_lines > 0 {
        return unknown_fields == 0 || normalized.contains("\n\n");
    }
    if known_fields > 0 && unknown_fields == 0 && normalized.contains("\n\n") {
        return true;
    }
    if comments == 0 || unknown_fields > 0 {
        return false;
    }
    normalized.contains("\n\n") || comments + known_fields > 1
}

pub fn is_event_stream(headers: &[(String, String)], body: &str) -> bool {
    has_event_stream_content_type(headers) || looks_like_event_stream(body)
}

pub fn parse_sse_frames(body: &str) -> Vec<SseFrame> {
    if body.is_empty() {
        return Vec::new();
    }
    let normalized = normalize_newlines(body);
    let mut blocks: Vec<&str> = normalized.split("\n\n").collect();
    let has_pending = !normalized.ends_with("\n\n");
    if !has_pending {
        blocks.pop();
    }

    let mut last_event_id: Option<String> = None;
    let block_count = blocks.len();
    let mut frames = Vec::new();

    for (index, block) in blocks.into_iter().enumerate() {
        if block.split('\n').all(|line| line.is_empty()) {
            continue;
        }
        let mut event = "message".to_owned();
        let mut data: Vec<String> = Vec::new();
        let mut comments: Vec<String> = Vec::new();
        let mut unknown_fields: Vec<(String, String)> = Vec::new();
        let mut retry: Option<u64> = None;

        for line in block.split('\n') {
            if let Some(rest) = line.strip_prefix(':') {
                comments.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
                continue;
            }
            let (field, value) = match line.find(':') {
                Some(pos) => {
                    let raw = &line[pos + 1..];
                    (&line[..pos], raw.strip_prefix(' ').unwrap_or(raw))
                }
                None => (line, ""),
            };
            match field {
                "event" => {
                    event = if value.is_empty() {
                        "message".to_owned()
                    } else {
                        value.to_owned()
                    };
                }
                "data" => data.push(value.to_owned()),
                "id" => {
                    if !value.contains('\0') {
                        last_event_id = Some(value.to_owned());
                    }
                }
                "retry" => {
                    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
                        retry = value.parse().ok();
                    }
                }
                "" => {}
                other => unknown_fields.push((other.to_owned(), value.to_owned())),
            }
        }

        let has_data = !data.is_empty();
        frames.push(SseFrame {
            event,
            data: data.join("\n"),
            has_data,
            id: last_event_id.clone(),
            retry,
            comments,
            unknown_fields,
            pending: has_pending && index + 1 == block_count,
        });
    }

    frames
}

fn json_bytes(value: &Value) -> usize {
    match value {
        Value::String(s) => s.len(),
        other => serde_json::to_string(other).map(|s| s.len()).unwrap_or(0),
    }
}

fn collect_large_fields(map: &Map<String, Value>, nested: &[&str]) -> Vec<SseLargeField> {
    let mut fields = Vec::new();
    for (name, value) in map {
        if nested.contains(&name.as_str()) && value.is_object() {
            continue;
        }
        let bytes = json_bytes(value);
        if bytes >= LARGE_SSE_BYTES {
            fields.push(SseLargeField {
                name: name.clone(),
                bytes,
            });
        }
    }
    fields
}

pub fn summarize_sse_data(data: &str) -> Option<SseDataSummary> {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(trimmed) else {
        return Some(SseDataSummary::default());
    };
    let response = root.get("response").and_then(Value::as_object);
    let item = root.get("item").and_then(Value::as_object);
    let mut facts = Vec::new();

    let status = response.and_then(|r| r.get("status")).or_else(|| root.get("status"));
    if let Some(val) = status {
        match val {
            Value::String(s) => facts.push(s.clone()),
            Value::Number(n) => facts.push(n.to_string()),
            _ => {}
        }
    }
    let model = response.and_then(|r| r.get("model")).or_else(|| root.get("model"));
    if let Some(Value::String(s)) = model
        && !s.is_empty()
    {
        facts.push(s.clone());
    }
    if let Some(Value::String(s)) = item.and_then(|i| i.get("type"))
        && !s.is_empty()
    {
        facts.push(s.clone());
    }
    if let Some(Value::String(s)) = item.and_then(|i| i.get("name"))
        && !s.is_empty()
    {
        facts.push(s.clone());
    }
    let output = response.and_then(|r| r.get("output")).or_else(|| root.get("output"));
    if let Some(Value::Array(arr)) = output {
        facts.push(format!("output ×{}", arr.len()));
    }

    let mut large_fields = collect_large_fields(&root, &["response", "item"]);
    if let Some(resp) = response {
        large_fields.extend(collect_large_fields(resp, &[]));
    }
    if let Some(it) = item {
        large_fields.extend(collect_large_fields(it, &[]));
    }
    large_fields.sort_by_key(|a| std::cmp::Reverse(a.bytes));

    Some(SseDataSummary { facts, large_fields })
}

pub struct PrettyPreview {
    pub text: String,
    pub hidden_lines: usize,
    pub total_lines: usize,
}

pub fn limit_pretty_lines(pretty: &str, max_lines: usize) -> PrettyPreview {
    if pretty.is_empty() {
        return PrettyPreview {
            text: String::new(),
            hidden_lines: 0,
            total_lines: 0,
        };
    }
    let mut total_lines = 1usize;
    let mut cut: Option<usize> = None;
    for (idx, b) in pretty.bytes().enumerate() {
        if b == b'\n' {
            if total_lines == max_lines && cut.is_none() {
                cut = Some(idx);
            }
            total_lines += 1;
        }
    }
    match cut {
        None => PrettyPreview {
            text: pretty.to_owned(),
            hidden_lines: 0,
            total_lines,
        },
        Some(idx) => PrettyPreview {
            text: pretty[..idx].to_owned(),
            hidden_lines: total_lines.saturating_sub(max_lines),
            total_lines,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sse_frames_with_pending_and_comments() {
        let body = ": keep-alive\n\nevent: delta\nid: 42\ndata: {\"text\":\"hi\"}\n\ndata: tail";
        let frames = parse_sse_frames(body);
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].comments, vec!["keep-alive"]);
        assert!(!frames[0].has_data);
        assert_eq!(frames[1].event, "delta");
        assert_eq!(frames[1].id.as_deref(), Some("42"));
        assert!(!frames[1].pending);
        assert_eq!(frames[2].data, "tail");
        assert!(frames[2].pending);
    }

    #[test]
    fn detects_event_stream() {
        assert!(looks_like_event_stream("data: hello\n\n"));
        assert!(!looks_like_event_stream("{\"hello\":\"world\"}"));
    }
}
