use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    pub capture_enabled: bool,
    pub capture_cli_managed: bool,
    pub ca_available: bool,
    pub max_records: usize,
    pub body_limit_bytes: usize,
    pub db_bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct SettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_records: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_limit_bytes: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Target {
    pub id: i64,
    pub suffix: String,
    pub created_at_ms: i64,
    pub cli_managed: bool,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentProxyRequest {
    pub id: u64,
    pub started_at_ms: i64,
    pub client_ip: String,
    pub method: String,
    pub url: String,
    pub host: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecordSummary {
    pub id: String,
    pub started_at_ms: i64,
    pub completed_at_ms: Option<i64>,
    pub client_ip: String,
    pub client_port: u16,
    pub proxy_username: String,
    pub authority: String,
    pub host: String,
    pub path: String,
    pub query: Option<String>,
    pub method: String,
    pub status: Option<u16>,
    pub duration_ms: Option<i64>,
    pub capture_state: String,
}

impl RecordSummary {
    pub fn full_url(&self) -> String {
        full_url(&self.authority, &self.path, self.query.as_deref())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordDetail {
    #[serde(flatten)]
    pub summary: RecordSummary,
    #[serde(default)]
    pub stub: Option<StubTrace>,
    pub request_version: String,
    #[serde(default)]
    pub request_headers: Vec<(String, String)>,
    #[serde(default)]
    pub request_body: String,
    #[serde(default)]
    pub request_body_bytes: i64,
    #[serde(default)]
    pub request_body_truncated: bool,
    pub request_body_note: Option<String>,
    pub request_body_image: Option<String>,
    pub response_version: Option<String>,
    #[serde(default)]
    pub response_headers: Vec<(String, String)>,
    #[serde(default)]
    pub response_body: String,
    #[serde(default)]
    pub response_body_bytes: i64,
    #[serde(default)]
    pub response_body_truncated: bool,
    pub response_body_note: Option<String>,
    pub response_body_image: Option<String>,
    pub error: Option<String>,
}

impl RecordDetail {
    pub fn full_url(&self) -> String {
        self.summary.full_url()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RecordPage {
    pub records: Vec<RecordSummary>,
    pub next_before: Option<i64>,
    pub total: i64,
}

#[derive(Clone, Debug, Default)]
pub struct RecordFilter {
    pub host: String,
    pub path: String,
    pub method: String,
    pub status: String,
    pub client_ip: String,
    pub q: String,
}

impl RecordFilter {
    pub fn is_empty(&self) -> bool {
        self.host.is_empty()
            && self.path.is_empty()
            && self.method.is_empty()
            && self.status.is_empty()
            && self.client_ip.is_empty()
            && self.q.is_empty()
    }

    pub fn query_pairs(&self) -> Vec<(&'static str, String)> {
        let mut pairs = Vec::new();
        if !self.host.is_empty() {
            pairs.push(("host", self.host.clone()));
        }
        if !self.path.is_empty() {
            pairs.push(("path", self.path.clone()));
        }
        if !self.method.is_empty() {
            pairs.push(("method", self.method.clone()));
        }
        if !self.status.is_empty() {
            pairs.push(("status", self.status.clone()));
        }
        if !self.client_ip.is_empty() {
            pairs.push(("client_ip", self.client_ip.clone()));
        }
        if !self.q.is_empty() {
            pairs.push(("q", self.q.clone()));
        }
        pairs
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PathGroup {
    pub path: String,
    pub count: i64,
    pub last_seen_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostGroup {
    pub host: String,
    pub count: i64,
    pub last_seen_ms: i64,
    pub paths: Vec<PathGroup>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TlsErrorGroup {
    pub authority: String,
    pub client_ip: String,
    pub count: i64,
    pub last_seen_ms: i64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HeaderOp {
    Add,
    Set,
    Remove,
}

impl HeaderOp {
    pub fn label(self) -> &'static str {
        match self {
            Self::Add => "增加",
            Self::Set => "覆盖",
            Self::Remove => "删除",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeaderEdit {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub op: HeaderOp,
    #[serde(default)]
    pub note: String,
    pub name: String,
    #[serde(default)]
    pub value: String,
}

fn default_true() -> bool {
    true
}

pub use rust_http_proxy::mitm_embedded::{BodyEdit, BodyOperation};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StubMode {
    Response,
    Upstream,
    Headers,
    ModHeader,
}

impl StubMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Response => "静态响应",
            Self::Upstream => "替代上游",
            Self::Headers | Self::ModHeader => "原始服务",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Response => "不访问上游，直接返回下方的状态码和 Body。",
            Self::Upstream => "转发到指定地址，原路径和 query 追加在其后，保留原 Host。",
            Self::Headers | Self::ModHeader => "照常请求原服务，按顺序应用 Header 和响应正文修改。",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StubMatchType {
    #[default]
    Exact,
    Regex,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StubRule {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub note: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub mode: StubMode,
    #[serde(default)]
    pub match_type: StubMatchType,
    #[serde(default)]
    pub authority: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub url_pattern: String,
    #[serde(default)]
    pub body: String,
    pub status: Option<u16>,
    pub upstream: Option<String>,
    #[serde(default)]
    pub request_headers: Vec<HeaderEdit>,
    #[serde(default)]
    pub response_headers: Vec<HeaderEdit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub response_body_edits: Vec<BodyEdit>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileStubRule {
    pub id: String,
    pub authority: String,
    pub path: String,
    pub mode: StubMode,
    pub status: Option<u16>,
    pub body: Option<String>,
    pub upstream: Option<Value>,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StubRules {
    #[serde(default)]
    pub file: Vec<FileStubRule>,
    #[serde(default)]
    pub ui: Vec<StubRule>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StubVerdictKind {
    Response,
    Headers,
    Shadowed,
    Unmatched,
    Disabled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StubRuleVerdict {
    pub id: String,
    pub verdict: StubVerdictKind,
    pub matched: bool,
    pub by: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StubMatchResult {
    pub authority: String,
    pub path: String,
    pub url: String,
    pub decided_by: Option<String>,
    #[serde(default)]
    pub verdicts: Vec<StubRuleVerdict>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StubTrace {
    pub source: String,
    pub mode: StubMode,
    pub rule_id: String,
    #[serde(default)]
    pub rule_ids: Vec<String>,
    pub upstream: Option<String>,
    #[serde(default)]
    pub request_headers: Vec<HeaderEdit>,
    #[serde(default)]
    pub response_headers: Vec<HeaderEdit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub response_body_edits: Vec<BodyEdit>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MitmEvent {
    pub kind: String,
    pub record_id: Option<String>,
}

pub fn full_url(authority: &str, path: &str, query: Option<&str>) -> String {
    match query {
        Some(q) if !q.is_empty() => format!("https://{authority}{path}?{q}"),
        _ => format!("https://{authority}{path}"),
    }
}
