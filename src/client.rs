use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, StatusCode};
use rust_http_proxy::mitm_embedded::{self as emb, EmbeddedMitmHandle};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};

use crate::model::{
    BodyEdit, HeaderEdit, HeaderOp, HostGroup, MitmEvent, PathGroup, RecentProxyRequest, RecordDetail, RecordFilter,
    RecordPage, RecordSummary, Settings, SettingsPatch, StubMatchResult, StubMatchType, StubMode, StubRule, StubRules,
    StubTrace, Target, TlsErrorGroup,
};
use crate::profiles::ActiveConnection;

#[derive(Clone)]
enum ClientBackend {
    Remote(Client),
    Local(EmbeddedMitmHandle),
}

#[derive(Clone)]
pub struct MitmClient {
    backend: ClientBackend,
    origin: String,
    username: String,
    password: String,
    accept_invalid_certs: bool,
}

#[derive(Clone, Debug)]
pub enum StreamSignal {
    Connected,
    Disconnected(String),
    Event(MitmEvent),
}

#[derive(Clone, Debug)]
pub struct ReplayRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub via_proxy: bool,
    pub accept_invalid_certs: bool,
}

#[derive(Clone, Debug)]
pub struct ReplayResponse {
    pub status: u16,
    pub version: String,
    pub duration_ms: u128,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub body_bytes: usize,
}

#[derive(Deserialize)]
struct ErrorPayload {
    error: Option<String>,
}

impl MitmClient {
    pub fn from_connection(conn: &ActiveConnection) -> Result<Self> {
        let backend = match &conn.embedded {
            Some(handle) => ClientBackend::Local(handle.clone()),
            None => {
                let http = Client::builder()
                    .danger_accept_invalid_certs(conn.accept_invalid_certs)
                    .connect_timeout(Duration::from_secs(10))
                    .no_proxy()
                    .build()
                    .context("初始化 HTTP 客户端失败")?;
                ClientBackend::Remote(http)
            }
        };
        Ok(Self {
            backend,
            origin: conn.origin.trim_end_matches('/').to_owned(),
            username: conn.username.clone(),
            password: conn.password.clone(),
            accept_invalid_certs: conn.accept_invalid_certs,
        })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn is_local(&self) -> bool {
        matches!(self.backend, ClientBackend::Local(_))
    }

    fn api_url(&self, path: &str) -> String {
        format!("{}/mitm/api{}", self.origin, path)
    }

    fn auth_header(&self) -> Option<HeaderValue> {
        if self.username.is_empty() && self.password.is_empty() {
            return None;
        }
        use base64::Engine as _;
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", self.username, self.password));
        HeaderValue::from_str(&format!("Basic {token}")).ok()
    }

    async fn request_json<T: DeserializeOwned>(
        &self, http: &Client, method: Method, path: &str, query: Option<&[(&str, String)]>,
        body: Option<serde_json::Value>,
    ) -> Result<T> {
        let resp = self.send_raw(http, method, &self.api_url(path), query, body).await?;
        let text = resp.text().await.context("读取响应内容失败")?;
        serde_json::from_str(&text)
            .with_context(|| format!("解析 JSON 失败（{path}）: {}", truncate_preview(&text, 160)))
    }

    async fn request_empty(
        &self, http: &Client, method: Method, path: &str, body: Option<serde_json::Value>,
    ) -> Result<()> {
        let _ = self.send_raw(http, method, &self.api_url(path), None, body).await?;
        Ok(())
    }

    async fn send_raw(
        &self, http: &Client, method: Method, url: &str, query: Option<&[(&str, String)]>,
        body: Option<serde_json::Value>,
    ) -> Result<reqwest::Response> {
        let mut req = http.request(method, url);
        if let Some(auth) = self.auth_header() {
            req = req.header(AUTHORIZATION, auth);
        }
        if let Some(q) = query {
            req = req.query(q);
        }
        if let Some(json_body) = body {
            req = req.header(CONTENT_TYPE, "application/json").json(&json_body);
        }
        let resp = req
            .send()
            .await
            .map_err(|err| anyhow!("连接 {} 失败: {}", self.origin, err))?;
        let status = resp.status();
        if !status.is_success() {
            let body_text = resp.text().await.unwrap_or_default();
            let detail = serde_json::from_str::<ErrorPayload>(&body_text)
                .ok()
                .and_then(|p| p.error)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if body_text.trim().is_empty() {
                        status.canonical_reason().unwrap_or("请求失败").to_owned()
                    } else {
                        body_text.trim().to_owned()
                    }
                });
            if status == StatusCode::UNAUTHORIZED {
                return Err(anyhow!("认证失败 (401)：请检查用户名和密码"));
            }
            return Err(anyhow!("{detail} (HTTP {})", status.as_u16()));
        }
        Ok(resp)
    }

    pub async fn get_settings(&self) -> Result<Settings> {
        match &self.backend {
            ClientBackend::Local(handle) => Ok(from_emb_settings(handle.settings())),
            ClientBackend::Remote(http) => self.request_json(http, Method::GET, "/settings", None, None).await,
        }
    }

    pub async fn patch_settings(&self, patch: &SettingsPatch) -> Result<Settings> {
        match &self.backend {
            ClientBackend::Local(handle) => {
                let updated = handle
                    .patch_settings(emb::MitmSettingsPatch {
                        capture_enabled: patch.capture_enabled,
                        max_records: patch.max_records,
                        body_limit_bytes: patch.body_limit_bytes,
                    })
                    .await
                    .map_err(|e| anyhow!("{e}"))?;
                Ok(from_emb_settings(updated))
            }
            ClientBackend::Remote(http) => {
                let value = serde_json::to_value(patch)?;
                self.request_json(http, Method::PATCH, "/settings", None, Some(value))
                    .await
            }
        }
    }

    pub async fn get_targets(&self) -> Result<Vec<Target>> {
        match &self.backend {
            ClientBackend::Local(handle) => Ok(handle.targets().into_iter().map(from_emb_target).collect()),
            ClientBackend::Remote(http) => self.request_json(http, Method::GET, "/targets", None, None).await,
        }
    }

    pub async fn add_target(&self, suffix: &str) -> Result<Target> {
        match &self.backend {
            ClientBackend::Local(handle) => handle
                .add_target(suffix.to_owned())
                .await
                .map(from_emb_target)
                .map_err(|e| anyhow!("{e}")),
            ClientBackend::Remote(http) => {
                self.request_json(http, Method::POST, "/targets", None, Some(serde_json::json!({ "suffix": suffix })))
                    .await
            }
        }
    }

    pub async fn patch_target(&self, id: i64, enabled: bool) -> Result<Target> {
        match &self.backend {
            ClientBackend::Local(handle) => handle
                .set_target_enabled(id, enabled)
                .await
                .map_err(|e| anyhow!("{e}"))?
                .map(from_emb_target)
                .ok_or_else(|| anyhow!("MITM 目标不存在")),
            ClientBackend::Remote(http) => {
                self.request_json(
                    http,
                    Method::PATCH,
                    &format!("/targets/{id}"),
                    None,
                    Some(serde_json::json!({ "enabled": enabled })),
                )
                .await
            }
        }
    }

    pub async fn delete_target(&self, id: i64) -> Result<()> {
        match &self.backend {
            ClientBackend::Local(handle) => {
                let deleted = handle.delete_target(id).await.map_err(|e| anyhow!("{e}"))?;
                if deleted {
                    Ok(())
                } else {
                    Err(anyhow!("MITM 目标不存在"))
                }
            }
            ClientBackend::Remote(http) => {
                self.request_empty(http, Method::DELETE, &format!("/targets/{id}"), None)
                    .await
            }
        }
    }

    pub async fn get_groups(&self) -> Result<Vec<HostGroup>> {
        match &self.backend {
            ClientBackend::Local(handle) => handle
                .groups()
                .await
                .map(|groups| groups.into_iter().map(from_emb_host_group).collect())
                .map_err(|e| anyhow!("{e}")),
            ClientBackend::Remote(http) => self.request_json(http, Method::GET, "/groups", None, None).await,
        }
    }

    pub async fn get_tls_errors(&self) -> Result<Vec<TlsErrorGroup>> {
        match &self.backend {
            ClientBackend::Local(handle) => handle
                .tls_errors()
                .await
                .map(|errs| errs.into_iter().map(from_emb_tls_error).collect())
                .map_err(|e| anyhow!("{e}")),
            ClientBackend::Remote(http) => self.request_json(http, Method::GET, "/tls-errors", None, None).await,
        }
    }

    pub async fn clear_tls_errors(&self) -> Result<()> {
        match &self.backend {
            ClientBackend::Local(handle) => handle.clear_tls_errors().await.map_err(|e| anyhow!("{e}")),
            ClientBackend::Remote(http) => self.request_empty(http, Method::DELETE, "/tls-errors", None).await,
        }
    }

    pub async fn get_recent_requests(&self) -> Result<Vec<RecentProxyRequest>> {
        match &self.backend {
            ClientBackend::Local(handle) => Ok(handle
                .recent_proxy_requests()
                .into_iter()
                .map(from_emb_recent)
                .collect()),
            ClientBackend::Remote(http) => {
                self.request_json(http, Method::GET, "/recent-requests", None, None)
                    .await
            }
        }
    }

    pub async fn get_records(&self, filter: &RecordFilter, limit: usize, before: Option<i64>) -> Result<RecordPage> {
        match &self.backend {
            ClientBackend::Local(handle) => {
                let query = emb::RecordQuery {
                    before,
                    limit: Some(limit),
                    host: non_empty(&filter.host),
                    path: non_empty(&filter.path),
                    method: non_empty(&filter.method),
                    status: filter.status.trim().parse::<u16>().ok(),
                    client_ip: non_empty(&filter.client_ip),
                    q: non_empty(&filter.q),
                };
                let page = handle.list_records(query).await.map_err(|e| anyhow!("{e}"))?;
                Ok(RecordPage {
                    records: page.records.into_iter().map(from_emb_summary).collect(),
                    next_before: page.next_before,
                    total: page.total,
                })
            }
            ClientBackend::Remote(http) => {
                let mut query = filter.query_pairs();
                query.push(("limit", limit.to_string()));
                if let Some(b) = before {
                    query.push(("before", b.to_string()));
                }
                self.request_json(http, Method::GET, "/records", Some(&query), None)
                    .await
            }
        }
    }

    pub async fn get_record(&self, id: &str) -> Result<RecordDetail> {
        match &self.backend {
            ClientBackend::Local(handle) => handle
                .get_record(id.to_owned())
                .await
                .map_err(|e| anyhow!("{e}"))?
                .map(from_emb_detail)
                .ok_or_else(|| anyhow!("MITM 记录不存在")),
            ClientBackend::Remote(http) => {
                self.request_json(http, Method::GET, &format!("/records/{id}"), None, None)
                    .await
            }
        }
    }

    pub async fn clear_records(&self) -> Result<()> {
        match &self.backend {
            ClientBackend::Local(handle) => handle.clear_records().await.map_err(|e| anyhow!("{e}")),
            ClientBackend::Remote(http) => self.request_empty(http, Method::DELETE, "/records", None).await,
        }
    }

    pub async fn get_stubs(&self) -> Result<StubRules> {
        match &self.backend {
            ClientBackend::Local(handle) => {
                serde_json::from_value(handle.list_stubs()).context("解析本地 Stub 列表失败")
            }
            ClientBackend::Remote(http) => self.request_json(http, Method::GET, "/stubs", None, None).await,
        }
    }

    pub async fn save_stub(&self, rule: &StubRule) -> Result<StubRule> {
        match &self.backend {
            ClientBackend::Local(handle) => {
                let id = (!rule.id.is_empty()).then(|| rule.id.clone());
                let saved = handle
                    .save_stub(id, to_emb_stub_rule(rule))
                    .await
                    .map_err(|e| anyhow!("{e}"))?;
                Ok(from_emb_stub_rule(saved))
            }
            ClientBackend::Remote(http) => {
                #[derive(Serialize)]
                struct WireStubRule<'a> {
                    id: &'a str,
                    note: &'a str,
                    match_type: StubMatchType,
                    authority: &'a str,
                    path: &'a str,
                    url_pattern: &'a str,
                    enabled: bool,
                    mode: StubMode,
                    body: &'a str,
                    status: Option<u16>,
                    upstream: Option<&'a str>,
                    request_headers: &'a [HeaderEdit],
                    response_headers: &'a [HeaderEdit],
                    #[serde(skip_serializing_if = "<[BodyEdit]>::is_empty")]
                    response_body_edits: &'a [BodyEdit],
                }
                let wire = WireStubRule {
                    id: &rule.id,
                    note: &rule.note,
                    match_type: rule.match_type,
                    authority: &rule.authority,
                    path: &rule.path,
                    url_pattern: &rule.url_pattern,
                    enabled: rule.enabled,
                    mode: rule.mode,
                    body: &rule.body,
                    status: rule.status,
                    upstream: rule.upstream.as_deref(),
                    request_headers: &rule.request_headers,
                    response_headers: &rule.response_headers,
                    response_body_edits: &rule.response_body_edits,
                };
                let body = serde_json::to_value(&wire)?;
                if rule.id.is_empty() {
                    self.request_json(http, Method::POST, "/stubs", None, Some(body)).await
                } else {
                    self.request_json(http, Method::PUT, &format!("/stubs/{}", rule.id), None, Some(body))
                        .await
                }
            }
        }
    }

    pub async fn delete_stub(&self, id: &str) -> Result<()> {
        match &self.backend {
            ClientBackend::Local(handle) => handle.delete_stub(id.to_owned()).await.map_err(|e| anyhow!("{e}")),
            ClientBackend::Remote(http) => {
                self.request_empty(http, Method::DELETE, &format!("/stubs/{id}"), None)
                    .await
            }
        }
    }

    pub async fn reorder_stubs(&self, ids: &[String]) -> Result<()> {
        match &self.backend {
            ClientBackend::Local(handle) => handle.reorder_stubs(ids.to_vec()).await.map_err(|e| anyhow!("{e}")),
            ClientBackend::Remote(http) => {
                self.request_empty(http, Method::PUT, "/stubs/order", Some(serde_json::to_value(ids)?))
                    .await
            }
        }
    }

    pub async fn match_stubs(&self, url: &str) -> Result<StubMatchResult> {
        match &self.backend {
            ClientBackend::Local(handle) => {
                let value = handle.explain_stubs(url).map_err(|e| anyhow!("{e}"))?;
                serde_json::from_value(value).context("解析本地 Stub 匹配结果失败")
            }
            ClientBackend::Remote(http) => {
                let query = vec![("url", url.to_owned())];
                self.request_json(http, Method::GET, "/stubs/match", Some(&query), None)
                    .await
            }
        }
    }

    pub async fn download_ca_pem(&self) -> Result<Vec<u8>> {
        match &self.backend {
            ClientBackend::Local(handle) => handle
                .ca_cert_pem()
                .map(|pem| pem.as_bytes().to_vec())
                .ok_or_else(|| anyhow!("内置代理未配置 MITM CA")),
            ClientBackend::Remote(http) => {
                let url = format!("{}/mitm/ca.crt", self.origin);
                let resp = match self.send_raw(http, Method::GET, &url, None, None).await {
                    Ok(resp) => resp,
                    Err(err) if err.to_string().contains("(HTTP 404)") => {
                        return Err(anyhow!(
                            "远程服务端未配置 MITM CA，无法解密 HTTPS 流量。请在服务端启动参数中添加 --mitm-ca-cert 与 --mitm-ca-key 后重启"
                        ));
                    }
                    Err(err) => return Err(err),
                };
                let bytes = resp.bytes().await.context("读取 CA 证书失败")?;
                Ok(bytes.to_vec())
            }
        }
    }

    pub async fn download_ca_pem_string(&self) -> Result<String> {
        let bytes = self.download_ca_pem().await?;
        String::from_utf8(bytes).map_err(|_| anyhow!("服务端返回的 CA 证书不是有效的 UTF-8 PEM 文本"))
    }

    /// Stage 3: Replay a captured HTTP request either through the connected proxy or directly.
    pub async fn replay_request(&self, req: ReplayRequest) -> Result<ReplayResponse> {
        let method = Method::from_bytes(req.method.trim().as_bytes())
            .map_err(|_| anyhow!("无效的 HTTP 方法: {}", req.method))?;
        let mut builder = Client::builder()
            .danger_accept_invalid_certs(req.accept_invalid_certs || self.accept_invalid_certs)
            .timeout(Duration::from_secs(60));
        if req.via_proxy {
            let mut proxy =
                reqwest::Proxy::all(&self.origin).with_context(|| format!("无效的代理地址: {}", self.origin))?;
            if !self.username.is_empty() || !self.password.is_empty() {
                proxy = proxy.basic_auth(&self.username, &self.password);
            }
            builder = builder.proxy(proxy);
        } else {
            builder = builder.no_proxy();
        }
        let client = builder.build().context("初始化重放客户端失败")?;

        let mut header_map = HeaderMap::new();
        for (name, value) in &req.headers {
            let lower = name.trim().to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "" | "host" | "content-length" | "transfer-encoding" | "connection" | "keep-alive"
            ) {
                continue;
            }
            if let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(name.trim().as_bytes()), HeaderValue::from_str(value)) {
                header_map.append(hn, hv);
            }
        }

        let start = Instant::now();
        let mut request_builder = client.request(method, req.url.trim()).headers(header_map);
        if !req.body.is_empty() {
            request_builder = request_builder.body(req.body);
        }
        let resp = request_builder
            .send()
            .await
            .map_err(|err| anyhow!("重放请求失败: {err}"))?;
        let status = resp.status().as_u16();
        let version = format!("{:?}", resp.version());
        let headers = resp
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("<binary>").to_owned()))
            .collect::<Vec<_>>();
        let raw_bytes = resp.bytes().await.context("读取重放响应 Body 失败")?;
        let body_bytes = raw_bytes.len();
        let body = String::from_utf8_lossy(&raw_bytes).into_owned();
        let duration_ms = start.elapsed().as_millis();
        Ok(ReplayResponse {
            status,
            version,
            duration_ms,
            headers,
            body,
            body_bytes,
        })
    }

    /// Real-time event stream:
    /// - For embedded local proxy: subscribes directly to `tokio::sync::broadcast` in memory.
    /// - For remote proxy: runs the SSE loop over HTTP with automatic exponential backoff.
    pub fn start_event_stream(self) -> mpsc::UnboundedReceiver<StreamSignal> {
        let (tx, rx) = mpsc::unbounded_channel();
        match self.backend.clone() {
            ClientBackend::Local(handle) => {
                crate::runtime::runtime().spawn(async move {
                    let mut receiver = handle.subscribe();
                    if tx.send(StreamSignal::Connected).is_err() {
                        return;
                    }
                    loop {
                        if tx.is_closed() {
                            break;
                        }
                        match receiver.recv().await {
                            Ok(ev) => {
                                let mapped = MitmEvent {
                                    kind: ev.kind.to_owned(),
                                    record_id: ev.record_id,
                                };
                                if tx.send(StreamSignal::Event(mapped)).is_err() {
                                    break;
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                let resync = MitmEvent {
                                    kind: "resync".to_owned(),
                                    record_id: None,
                                };
                                if tx.send(StreamSignal::Event(resync)).is_err() {
                                    break;
                                }
                            }
                            Err(broadcast::error::RecvError::Closed) => {
                                let _ = tx.send(StreamSignal::Disconnected("内置代理已停止".to_owned()));
                                break;
                            }
                        }
                    }
                });
            }
            ClientBackend::Remote(http) => {
                crate::runtime::runtime().spawn(async move {
                    let mut backoff_ms = 500u64;
                    loop {
                        if tx.is_closed() {
                            break;
                        }
                        let url = self.api_url("/events");
                        let mut req = http
                            .get(&url)
                            .header("Accept", "text/event-stream")
                            .header("Cache-Control", "no-cache");
                        if let Some(auth) = self.auth_header() {
                            req = req.header(AUTHORIZATION, auth);
                        }

                        match req.send().await {
                            Ok(resp) if resp.status().is_success() => {
                                backoff_ms = 500;
                                if tx.send(StreamSignal::Connected).is_err() {
                                    break;
                                }
                                let mut stream = resp.bytes_stream();
                                let mut buffer = String::new();
                                while let Some(chunk_res) = stream.next().await {
                                    if tx.is_closed() {
                                        return;
                                    }
                                    match chunk_res {
                                        Ok(chunk) => {
                                            buffer.push_str(&String::from_utf8_lossy(&chunk));
                                            buffer = buffer.replace("\r\n", "\n");
                                            while let Some(pos) = buffer.find("\n\n") {
                                                let frame = buffer[..pos].to_owned();
                                                buffer.drain(..pos + 2);
                                                if let Some(ev) = parse_management_sse_frame(&frame)
                                                    && tx.send(StreamSignal::Event(ev)).is_err()
                                                {
                                                    return;
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            let _ = tx.send(StreamSignal::Disconnected(err.to_string()));
                                            break;
                                        }
                                    }
                                }
                                let _ = tx.send(StreamSignal::Disconnected("连接已断开".to_owned()));
                            }
                            Ok(resp) => {
                                let status = resp.status();
                                let msg = if status == StatusCode::UNAUTHORIZED {
                                    "认证失败 (401)：请检查凭据".to_owned()
                                } else {
                                    format!("SSE 连接失败 (HTTP {})", status.as_u16())
                                };
                                if tx.send(StreamSignal::Disconnected(msg)).is_err() {
                                    break;
                                }
                            }
                            Err(err) => {
                                if tx.send(StreamSignal::Disconnected(format!("连接失败: {err}"))).is_err() {
                                    break;
                                }
                            }
                        }

                        tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                        backoff_ms = (backoff_ms * 2).min(5_000);
                    }
                });
            }
        }
        rx
    }
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn from_emb_settings(s: emb::MitmSettings) -> Settings {
    Settings {
        capture_enabled: s.capture_enabled,
        capture_cli_managed: s.capture_cli_managed,
        ca_available: s.ca_available,
        max_records: s.max_records,
        body_limit_bytes: s.body_limit_bytes,
        db_bytes: s.db_bytes,
    }
}

fn from_emb_target(t: emb::MitmTarget) -> Target {
    Target {
        id: t.id,
        suffix: t.suffix,
        created_at_ms: t.created_at_ms,
        cli_managed: t.cli_managed,
        enabled: t.enabled,
    }
}

fn from_emb_recent(r: emb::RecentProxyRequest) -> RecentProxyRequest {
    RecentProxyRequest {
        id: r.id,
        started_at_ms: r.started_at_ms,
        client_ip: r.client_ip,
        method: r.method,
        url: r.url,
        host: r.host,
    }
}

fn from_emb_host_group(g: emb::UrlHostGroup) -> HostGroup {
    HostGroup {
        host: g.host,
        count: g.count,
        last_seen_ms: g.last_seen_ms,
        paths: g
            .paths
            .into_iter()
            .map(|p| PathGroup {
                path: p.path,
                count: p.count,
                last_seen_ms: p.last_seen_ms,
            })
            .collect(),
    }
}

fn from_emb_tls_error(e: emb::TlsErrorGroup) -> TlsErrorGroup {
    TlsErrorGroup {
        authority: e.authority,
        client_ip: e.client_ip,
        count: e.count,
        last_seen_ms: e.last_seen_ms,
    }
}

fn from_emb_summary(s: emb::RecordSummary) -> RecordSummary {
    RecordSummary {
        id: s.id,
        started_at_ms: s.started_at_ms,
        completed_at_ms: s.completed_at_ms,
        client_ip: s.client_ip,
        client_port: s.client_port,
        proxy_username: s.proxy_username,
        authority: s.authority,
        host: s.host,
        path: s.path,
        query: s.query,
        method: s.method,
        status: s.status,
        duration_ms: s.duration_ms,
        capture_state: s.capture_state,
    }
}

fn headers_from_value(value: serde_json::Value) -> Vec<(String, String)> {
    serde_json::from_value(value).unwrap_or_default()
}

fn from_emb_header_op(op: emb::HeaderOperation) -> HeaderOp {
    match op {
        emb::HeaderOperation::Add => HeaderOp::Add,
        emb::HeaderOperation::Set => HeaderOp::Set,
        emb::HeaderOperation::Remove => HeaderOp::Remove,
    }
}

fn to_emb_header_op(op: HeaderOp) -> emb::HeaderOperation {
    match op {
        HeaderOp::Add => emb::HeaderOperation::Add,
        HeaderOp::Set => emb::HeaderOperation::Set,
        HeaderOp::Remove => emb::HeaderOperation::Remove,
    }
}

fn from_emb_header_edit(e: emb::HeaderEdit) -> HeaderEdit {
    HeaderEdit {
        enabled: e.enabled,
        op: from_emb_header_op(e.op),
        note: e.note,
        name: e.name,
        value: e.value,
    }
}

fn to_emb_header_edit(e: &HeaderEdit) -> emb::HeaderEdit {
    emb::HeaderEdit {
        enabled: e.enabled,
        op: to_emb_header_op(e.op),
        note: e.note.clone(),
        name: e.name.clone(),
        value: e.value.clone(),
    }
}

fn from_emb_rule_mode(m: emb::RuleMode) -> StubMode {
    match m {
        emb::RuleMode::Response => StubMode::Response,
        emb::RuleMode::Upstream => StubMode::Upstream,
        emb::RuleMode::Headers => StubMode::Headers,
        emb::RuleMode::ModHeader => StubMode::ModHeader,
    }
}

fn to_emb_rule_mode(m: StubMode) -> emb::RuleMode {
    match m {
        StubMode::Response => emb::RuleMode::Response,
        StubMode::Upstream => emb::RuleMode::Upstream,
        StubMode::Headers => emb::RuleMode::Headers,
        StubMode::ModHeader => emb::RuleMode::ModHeader,
    }
}

fn from_emb_match_type(m: emb::MatchType) -> StubMatchType {
    match m {
        emb::MatchType::Exact => StubMatchType::Exact,
        emb::MatchType::Regex => StubMatchType::Regex,
    }
}

fn to_emb_match_type(m: StubMatchType) -> emb::MatchType {
    match m {
        StubMatchType::Exact => emb::MatchType::Exact,
        StubMatchType::Regex => emb::MatchType::Regex,
    }
}

fn from_emb_stub_trace(t: emb::StubTrace) -> StubTrace {
    StubTrace {
        source: t.source,
        mode: from_emb_rule_mode(t.mode),
        rule_id: t.rule_id,
        rule_ids: t.rule_ids,
        upstream: t.upstream,
        request_headers: t.request_headers.into_iter().map(from_emb_header_edit).collect(),
        response_headers: t.response_headers.into_iter().map(from_emb_header_edit).collect(),
        response_body_edits: t.response_body_edits,
    }
}

fn from_emb_detail(d: emb::RecordDetail) -> RecordDetail {
    RecordDetail {
        summary: from_emb_summary(d.summary),
        stub: d.stub.map(from_emb_stub_trace),
        request_version: d.request_version,
        request_headers: headers_from_value(d.request_headers),
        request_body: d.request_body,
        request_body_bytes: d.request_body_bytes,
        request_body_truncated: d.request_body_truncated,
        request_body_note: d.request_body_note,
        request_body_image: d.request_body_image,
        response_version: d.response_version,
        response_headers: headers_from_value(d.response_headers),
        response_body: d.response_body,
        response_body_bytes: d.response_body_bytes,
        response_body_truncated: d.response_body_truncated,
        response_body_note: d.response_body_note,
        response_body_image: d.response_body_image,
        error: d.error,
    }
}

fn from_emb_stub_rule(r: emb::UiStubRule) -> StubRule {
    StubRule {
        id: r.id,
        note: r.note,
        enabled: r.enabled,
        mode: from_emb_rule_mode(r.mode),
        match_type: from_emb_match_type(r.match_type),
        authority: r.authority,
        path: r.path,
        url_pattern: r.url_pattern,
        body: r.body,
        status: r.status,
        upstream: r.upstream,
        request_headers: r.request_headers.into_iter().map(from_emb_header_edit).collect(),
        response_headers: r.response_headers.into_iter().map(from_emb_header_edit).collect(),
        response_body_edits: r.response_body_edits,
    }
}

fn to_emb_stub_rule(r: &StubRule) -> emb::UiStubRule {
    emb::UiStubRule {
        id: r.id.clone(),
        note: r.note.clone(),
        match_type: to_emb_match_type(r.match_type),
        authority: r.authority.clone(),
        path: r.path.clone(),
        url_pattern: r.url_pattern.clone(),
        compiled_url_pattern: None,
        enabled: r.enabled,
        mode: to_emb_rule_mode(r.mode),
        body: r.body.clone(),
        status: r.status,
        upstream: r.upstream.clone(),
        request_headers: r.request_headers.iter().map(to_emb_header_edit).collect(),
        response_headers: r.response_headers.iter().map(to_emb_header_edit).collect(),
        response_body_edits: r.response_body_edits.clone(),
    }
}

fn parse_management_sse_frame(frame: &str) -> Option<MitmEvent> {
    let mut event_name: Option<String> = None;
    let mut data_lines: Vec<&str> = Vec::new();
    for line in frame.lines() {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(val) = line.strip_prefix("event:") {
            event_name = Some(val.trim().to_owned());
        } else if let Some(val) = line.strip_prefix("data:") {
            data_lines.push(val.strip_prefix(' ').unwrap_or(val));
        }
    }
    if data_lines.is_empty() && event_name.is_none() {
        return None;
    }
    let data = data_lines.join("\n");
    if let Ok(parsed) = serde_json::from_str::<MitmEvent>(&data) {
        return Some(parsed);
    }
    event_name.map(|kind| MitmEvent { kind, record_id: None })
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    #[test]
    fn body_edit_rules_roundtrip_through_embedded_and_remote_models() {
        let rule: StubRule = serde_json::from_value(serde_json::json!({
            "mode":"headers", "match_type":"exact", "authority":"example.com:443", "path":"/",
            "response_body_edits":[
                {"op":"insert_after","find":"<head>","value":"<script>patch()</script>"},
                {"enabled":false,"op":"replace","find":"old","value":"new","all":true}
            ]
        }))
        .unwrap();
        let embedded = to_emb_stub_rule(&rule);
        let wire = serde_json::to_value(&embedded).unwrap();
        assert_eq!(serde_json::from_value::<StubRule>(wire).unwrap(), rule);
        assert_eq!(from_emb_stub_rule(embedded), rule);
        let trace: emb::StubTrace = serde_json::from_value(serde_json::json!({
            "source":"ui", "mode":"headers", "rule_id":"test", "request_headers":[], "response_headers":[],
            "response_body_edits":rule.response_body_edits
        }))
        .unwrap();
        assert_eq!(from_emb_stub_trace(trace).response_body_edits, rule.response_body_edits);
        let old: StubRule = serde_json::from_value(serde_json::json!({"mode":"headers"})).unwrap();
        assert!(old.response_body_edits.is_empty());
        assert!(serde_json::to_value(old).unwrap().get("response_body_edits").is_none());
    }

    #[test]
    fn parses_sse_event_payload() {
        let frame = "event: record_created\ndata: {\"kind\":\"record_created\",\"record_id\":\"abc\"}";
        let ev = parse_management_sse_frame(frame).unwrap();
        assert_eq!(ev.kind, "record_created");
        assert_eq!(ev.record_id.as_deref(), Some("abc"));
    }

    #[test]
    fn embedded_in_memory_backend_roundtrips_without_http() {
        let tmp = std::env::temp_dir()
            .join(format!("mitm-desktop-inmem-test-{}.sqlite3", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)));
        let param = rust_http_proxy::config::Param::try_parse_from([
            "rust_http_proxy",
            "--host",
            "127.0.0.1",
            "-p",
            "0",
            "--mitm-db-file",
            &tmp.display().to_string(),
        ])
        .unwrap();

        let rt = crate::runtime::runtime();
        let _guard = rt.enter();
        let (_fut, handle) = rust_http_proxy::create_embedded(param).unwrap();
        let conn = ActiveConnection {
            name: "test-local".to_owned(),
            origin: "http://127.0.0.1:0".to_owned(),
            username: String::new(),
            password: String::new(),
            accept_invalid_certs: true,
            embedded: Some(handle.clone()),
        };
        let client = MitmClient::from_connection(&conn).unwrap();
        assert!(client.is_local());

        let mut events = client.clone().start_event_stream();
        rt.block_on(async {
            // First signal is immediate in-memory Connected
            let first = tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(first, StreamSignal::Connected));

            let settings = client.get_settings().await.unwrap();
            assert!(!settings.capture_enabled);

            let updated = client
                .patch_settings(&SettingsPatch {
                    capture_enabled: Some(true),
                    ..Default::default()
                })
                .await
                .unwrap();
            assert!(updated.capture_enabled);

            // Receive broadcast event directly from memory
            let ev_sig = tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            match ev_sig {
                StreamSignal::Event(ev) => assert_eq!(ev.kind, "settings"),
                other => panic!("expected settings event, got {other:?}"),
            }

            let target = client.add_target("example.com").await.unwrap();
            assert_eq!(target.suffix, "example.com");
            let targets = client.get_targets().await.unwrap();
            assert_eq!(targets.len(), 1);
            client.delete_target(target.id).await.unwrap();
            assert!(client.get_targets().await.unwrap().is_empty());
        });

        handle.shutdown();
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(format!("{}-wal", tmp.display()));
        let _ = std::fs::remove_file(format!("{}-shm", tmp.display()));
    }
}
