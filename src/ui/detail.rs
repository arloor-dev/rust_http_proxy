use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use gpui::{
    AppContext as _, Context, Entity, EventEmitter, ImageId, ImageSource, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, RenderImage, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Task, Window, div, img, point, prelude::FluentBuilder as _, px,
};
use gpui_component::ActiveTheme as _;
use gpui_component::Disableable as _;
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;

use crate::clipboard::{copy_base64_image_to_clipboard, copy_text_to_clipboard};
use crate::format::{
    format_bytes, format_capture_state, format_client_addr, format_duration, format_headers, is_sensitive_header,
    pretty_body, to_curl, to_http_response,
};
use crate::model::{HeaderOp, RecordDetail, RecordSummary, StubMode};
use crate::sse::{
    LARGE_SSE_BYTES, SSE_PREVIEW_LINES, is_event_stream, limit_pretty_lines, parse_sse_frames, summarize_sse_data,
};
use crate::ui::scaled::{mono_text_size, rpx};
use crate::ui::{
    DecodedRenderImage, a11y_heading, a11y_text, badge_pill, capture_state_badge, decode_image_in_background,
    method_badge, render_image_thumbnail_from_base64, status_badge,
};

/// How close to the end the detail pane must be to count as "scrolled to the bottom".
const BOTTOM_STICK_SLACK: Pixels = px(8.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailTab {
    Request,
    Response,
}

#[derive(Clone, Debug)]
pub enum DetailEvent {
    Close,
    CreateStub(RecordDetail),
    Replay(RecordDetail),
    ExportText(RecordDetail),
    ZoomImage {
        raw_base64: String,
        placeholder: Option<Arc<RenderImage>>,
        width: u32,
        height: u32,
    },
    PreviewReleased(ImageId),
    Toast(String),
    Error(String),
}

#[derive(PartialEq, Eq)]
struct BodyKey {
    record_id: String,
    tab: DetailTab,
    len: usize,
    hash: u64,
}

impl BodyKey {
    fn new(detail: &RecordDetail, tab: DetailTab, raw_body: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        raw_body.hash(&mut hasher);
        Self {
            record_id: detail.summary.id.clone(),
            tab,
            len: raw_body.len(),
            hash: hasher.finish(),
        }
    }
}

#[derive(PartialEq, Eq)]
struct ImageKey {
    body: BodyKey,
    media: String,
}

enum PreviewImage {
    None,
    Loading { key: ImageKey, _task: Task<()> },
    Loaded { key: ImageKey, decoded: DecodedRenderImage },
    Failed { key: ImageKey },
}

pub struct DetailView {
    detail: Option<RecordDetail>,
    loading_summary: Option<RecordSummary>,
    tab: DetailTab,
    pretty: bool,
    wrap_body: bool,
    headers_collapsed: bool,
    header_filter: Entity<InputState>,
    body_editor: Entity<EditorState>,
    body_editor_key: Option<(BodyKey, bool)>,
    preview_image: PreviewImage,
    image_decode_seq: u64,
    event_stream: bool,
    // SSE frame expand/show-all state per frame index.
    sse_expanded: HashMap<usize, bool>,
    sse_show_all: HashSet<usize>,
    scroll_handle: ScrollHandle,
    /// Keep the pane at the bottom across record/tab switches while the user left it there.
    stick_to_bottom: bool,
    _sub: Subscription,
}

impl EventEmitter<DetailEvent> for DetailView {}

impl DetailView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let header_filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("筛选 Header…")
                .clean_on_escape()
        });
        let body_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .soft_wrap(true)
                .line_number(true)
        });
        let _sub = cx.subscribe(&header_filter, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        cx.on_release(|this, cx| {
            if let PreviewImage::Loaded { decoded, .. } = std::mem::replace(&mut this.preview_image, PreviewImage::None)
            {
                cx.drop_image(decoded.image, None);
            }
        })
        .detach();
        Self {
            detail: None,
            loading_summary: None,
            tab: DetailTab::Request,
            pretty: true,
            wrap_body: true,
            headers_collapsed: false,
            header_filter,
            body_editor,
            body_editor_key: None,
            preview_image: PreviewImage::None,
            image_decode_seq: 0,
            event_stream: false,
            sse_expanded: HashMap::new(),
            sse_show_all: HashSet::new(),
            scroll_handle: ScrollHandle::new(),
            stick_to_bottom: false,
            _sub,
        }
    }

    /// Record whether the pane was last left at the bottom. The handle keeps the last painted
    /// frame's geometry, which is still the previous record while the loading view is shown.
    /// Content too short to scroll says nothing about intent, so it keeps the previous choice.
    fn remember_bottom_stick(&mut self) {
        let max = self.scroll_handle.max_offset().y;
        if max > px(0.) {
            self.stick_to_bottom = -self.scroll_handle.offset().y >= max - BOTTOM_STICK_SLACK;
        }
    }

    pub fn set_loading(&mut self, summary: Option<RecordSummary>, window: &mut Window, cx: &mut Context<Self>) {
        self.remember_bottom_stick();
        if let Some(summary) = &summary {
            if self
                .detail
                .as_ref()
                .is_none_or(|detail| detail.summary.id != summary.id)
            {
                self.clear_cached_image(window, cx);
                self.clear_body_editor(window, cx);
            }
        } else {
            self.sync_body_view(window, cx);
        }
        self.loading_summary = summary;
        cx.notify();
    }

    pub fn set_detail(&mut self, detail: Option<RecordDetail>, window: &mut Window, cx: &mut Context<Self>) {
        let changed_id =
            self.detail.as_ref().map(|d| d.summary.id.as_str()) != detail.as_ref().map(|d| d.summary.id.as_str());
        if changed_id {
            self.sse_expanded.clear();
            self.sse_show_all.clear();
        }
        self.remember_bottom_stick();
        if self.stick_to_bottom {
            // Also follows a still-streaming record whose body grows while it is open.
            self.scroll_handle.scroll_to_bottom();
        } else if changed_id {
            self.scroll_handle.set_offset(point(px(0.), px(0.)));
        }
        self.loading_summary = None;
        self.detail = detail;
        self.sync_body_view(window, cx);
        cx.notify();
    }

    fn raw_body<'a>(&self, detail: &'a RecordDetail) -> &'a str {
        if self.tab == DetailTab::Request {
            &detail.request_body
        } else {
            &detail.response_body
        }
    }

    fn headers<'a>(&self, detail: &'a RecordDetail) -> &'a [(String, String)] {
        if self.tab == DetailTab::Request {
            &detail.request_headers
        } else {
            &detail.response_headers
        }
    }

    fn clear_cached_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = std::mem::replace(&mut self.preview_image, PreviewImage::None);
        if !matches!(previous, PreviewImage::None) {
            self.image_decode_seq += 1;
        }
        if let PreviewImage::Loaded { decoded, .. } = previous {
            let id = decoded.image.id;
            cx.drop_image(decoded.image, Some(window));
            cx.emit(DetailEvent::PreviewReleased(id));
        }
    }

    fn clear_body_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.body_editor_key = None;
        if self.body_editor.read(cx).text().len() > 0 {
            self.body_editor.update(cx, |ed, cx| ed.set_value("", window, cx));
        }
    }

    fn sync_body_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            self.clear_cached_image(window, cx);
            self.clear_body_editor(window, cx);
            self.event_stream = false;
            return;
        };
        let is_req = self.tab == DetailTab::Request;
        let raw_body = self.raw_body(detail);
        let image_media = if is_req {
            detail.request_body_image.as_deref()
        } else {
            detail.response_body_image.as_deref()
        };
        let truncated = if is_req {
            detail.request_body_truncated
        } else {
            detail.response_body_truncated
        };

        if let Some(media) = image_media
            && !raw_body.is_empty()
            && !truncated
        {
            let key = ImageKey {
                body: BodyKey::new(detail, self.tab, raw_body),
                media: media.to_owned(),
            };
            let current_key = match &self.preview_image {
                PreviewImage::Loading { key, .. } | PreviewImage::Loaded { key, .. } | PreviewImage::Failed { key } => {
                    Some(key)
                }
                PreviewImage::None => None,
            };
            self.event_stream = false;
            if current_key != Some(&key) {
                let raw_base64 = raw_body.to_owned();
                self.clear_cached_image(window, cx);
                let seq = self.image_decode_seq;
                let window_handle = window.window_handle();
                let task = cx.spawn(async move |this, cx| {
                    let result = decode_image_in_background(raw_base64, render_image_thumbnail_from_base64).await;
                    let _ = window_handle.update(cx, |_, window, cx| {
                        let _ = this.update(cx, |this, cx| {
                            if this.image_decode_seq != seq {
                                return;
                            }
                            let PreviewImage::Loading { key, .. } =
                                std::mem::replace(&mut this.preview_image, PreviewImage::None)
                            else {
                                return;
                            };
                            this.preview_image = match result {
                                Ok(decoded) => PreviewImage::Loaded { key, decoded },
                                Err(_) => PreviewImage::Failed { key },
                            };
                            if matches!(this.preview_image, PreviewImage::Failed { .. }) {
                                this.sync_body_editor(window, cx);
                            }
                            cx.notify();
                        });
                    });
                });
                self.preview_image = PreviewImage::Loading { key, _task: task };
            }
        } else {
            self.event_stream = !is_req && is_event_stream(self.headers(detail), raw_body);
            self.clear_cached_image(window, cx);
        }

        let is_image_mode = matches!(self.preview_image, PreviewImage::Loading { .. } | PreviewImage::Loaded { .. });
        if is_image_mode || (self.event_stream && self.pretty) {
            self.clear_body_editor(window, cx);
        } else {
            self.sync_body_editor(window, cx);
        }
    }

    fn sync_body_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            return;
        };
        let raw_body = self.raw_body(detail);
        let key = (BodyKey::new(detail, self.tab, raw_body), self.pretty);
        if self.body_editor_key.as_ref() == Some(&key) {
            return;
        }

        let display_text = if raw_body.is_empty() {
            "(empty)".to_owned()
        } else if self.pretty {
            pretty_body(raw_body)
        } else {
            raw_body.to_owned()
        };
        self.body_editor_key = Some(key);
        self.body_editor
            .update(cx, |ed, cx| ed.set_value(display_text, window, cx));
    }

    fn set_tab(&mut self, tab: DetailTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.remember_bottom_stick();
        if self.stick_to_bottom {
            self.scroll_handle.scroll_to_bottom();
        }
        self.tab = tab;
        self.sync_body_view(window, cx);
        cx.notify();
    }

    fn copy_text(&self, text: &str, label: &str, cx: &mut Context<Self>) {
        match copy_text_to_clipboard(text) {
            Ok(()) => cx.emit(DetailEvent::Toast(format!("{label} 已复制"))),
            Err(err) => cx.emit(DetailEvent::Error(err.to_string())),
        }
    }
}

impl Render for DetailView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (border, bg, fg, muted, secondary, primary, warning, danger) = {
            let t = cx.theme();
            (t.border, t.background, t.foreground, t.muted_foreground, t.secondary, t.primary, t.warning, t.danger)
        };

        if let Some(loading) = &self.loading_summary {
            return div()
                .id("detail-pane")
                .role(Role::Complementary)
                .aria_label("请求详情面板")
                .size_full()
                .flex()
                .flex_col()
                .bg(bg)
                .child(
                    div()
                        .px(px(12.))
                        .py(px(10.))
                        .border_b_1()
                        .border_color(border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(method_badge(&loading.method, cx))
                                .child(status_badge(loading.status, cx)),
                        )
                        .child(
                            Button::new("det-load-close")
                                .xsmall()
                                .ghost()
                                .label("×")
                                .accessibility_label("关闭详情面板")
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(DetailEvent::Close))),
                        ),
                )
                .child(
                    div()
                        .id("det-loading-status")
                        .role(Role::Status)
                        .p(px(16.))
                        .text_xs()
                        .text_color(muted)
                        .child(a11y_text("det-loading-text", format!("正在加载详情：{}", loading.full_url()))),
                )
                .into_any_element();
        }

        let Some(detail) = &self.detail else {
            return div().size_full().into_any_element();
        };

        let is_req = self.tab == DetailTab::Request;
        let headers = self.headers(detail);
        let edits = detail
            .stub
            .as_ref()
            .map(|s| {
                if is_req {
                    s.request_headers.as_slice()
                } else {
                    s.response_headers.as_slice()
                }
            })
            .unwrap_or(&[]);
        let raw_body = self.raw_body(detail);
        let body_bytes = if is_req {
            detail.request_body_bytes
        } else {
            detail.response_body_bytes
        };
        let truncated = if is_req {
            detail.request_body_truncated
        } else {
            detail.response_body_truncated
        };
        let note = if is_req {
            detail.request_body_note.as_deref()
        } else {
            detail.response_body_note.as_deref()
        };
        let image_media = if is_req {
            detail.request_body_image.as_deref()
        } else {
            detail.response_body_image.as_deref()
        };
        let loading_image = matches!(self.preview_image, PreviewImage::Loading { .. });
        let is_image_mode = loading_image || matches!(self.preview_image, PreviewImage::Loaded { .. });
        let event_stream = self.event_stream;

        let header_query = self.header_filter.read(cx).value().trim().to_ascii_lowercase();
        let visible_headers: Vec<(usize, &(String, String))> = headers
            .iter()
            .enumerate()
            .filter(|(_, (k, v))| {
                header_query.is_empty()
                    || k.to_ascii_lowercase().contains(&header_query)
                    || v.to_ascii_lowercase().contains(&header_query)
            })
            .collect();

        let url = detail.full_url();

        let status_summary = format!(
            "{} · {} · {}",
            detail.summary.method,
            detail
                .summary
                .status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "进行中".to_owned()),
            format_capture_state(&detail.summary.capture_state)
        );
        let meta_line = {
            let mut parts = vec![format_client_addr(
                &detail.summary.client_ip,
                detail.summary.client_port,
            )];
            if !detail.summary.proxy_username.is_empty() {
                parts.push(detail.summary.proxy_username.clone());
            }
            parts.push(format_duration(detail.summary.duration_ms));
            parts.push(match &detail.response_version {
                Some(rv) => format!("{} → {rv}", detail.request_version),
                None => detail.request_version.clone(),
            });
            parts.join(" · ")
        };

        div()
            .id("detail-pane")
            .role(Role::Complementary)
            .aria_label("请求详情面板")
            .size_full()
            .flex()
            .flex_col()
            .bg(bg)
            .overflow_hidden()
            .child(
                // Sticky top: status line + Request/Response tabs
                div()
                    .flex()
                    .flex_col()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .px(px(12.))
                            .py(px(8.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .id("det-status-badges")
                                    .role(Role::Status)
                                    .aria_label(status_summary)
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(method_badge(&detail.summary.method, cx))
                                    .child(status_badge(detail.summary.status, cx))
                                    .child(capture_state_badge(&detail.summary.capture_state, cx)),
                            )
                            .child(
                                Button::new("det-close")
                                    .xsmall()
                                    .ghost()
                                    .tooltip("关闭详情 (Esc)")
                                    .label("×")
                                    .accessibility_label("关闭详情面板")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(DetailEvent::Close);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("det-tabs")
                            .role(Role::TabList)
                            .aria_label("请求与响应标签")
                            .px(px(12.))
                            .pb(px(8.))
                            .flex()
                            .gap(px(6.))
                            .child(
                                Button::new("det-tab-req")
                                    .small()
                                    .role(Role::Tab)
                                    .toggled(is_req)
                                    .when(is_req, |b| b.primary())
                                    .when(!is_req, |b| b.outline())
                                    .label(format!(
                                        "Request ({}{})",
                                        detail.request_headers.len(),
                                        if detail.request_body_bytes > 0 {
                                            format!(" · {}", format_bytes(detail.request_body_bytes as u64))
                                        } else {
                                            String::new()
                                        }
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_tab(DetailTab::Request, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("det-tab-res")
                                    .small()
                                    .role(Role::Tab)
                                    .toggled(!is_req)
                                    .when(!is_req, |b| b.primary())
                                    .when(is_req, |b| b.outline())
                                    .label(format!(
                                        "Response ({}{})",
                                        detail.response_headers.len(),
                                        if detail.response_body_bytes > 0 {
                                            format!(" · {}", format_bytes(detail.response_body_bytes as u64))
                                        } else {
                                            String::new()
                                        }
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_tab(DetailTab::Response, window, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                // Scrollable body of detail pane. The scroll handle is owned by the view so the
                // position survives the loading placeholder shown while switching records.
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("detail-scroll")
                            .role(Role::TabPanel)
                            .aria_label(if is_req { "Request 详情" } else { "Response 详情" })
                            .size_full()
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .child(
                                div()
                                    .flex_none()
                                    .min_h_full()
                                    .p(px(12.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(10.))
                                    .child(
                                        // URL & Meta
                                        div()
                                            .id("det-meta")
                                            .role(Role::Region)
                                            .aria_label("请求元数据")
                                            .p(px(8.))
                                            .rounded(px(6.))
                                            .bg(secondary.opacity(0.45))
                                            .flex()
                                            .flex_col()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .child(a11y_text("det-url", url)),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(a11y_text("det-meta-line", meta_line)),
                                            ),
                                    )
                                    .child(
                                        // Action bar
                                        div()
                                            .id("det-actions")
                                            .role(Role::Toolbar)
                                            .aria_label("请求操作")
                                            .flex()
                                            .flex_wrap()
                                            .gap(px(6.))
                                            .child(
                                                Button::new("det-create-stub")
                                                    .xsmall()
                                                    .primary()
                                                    .label("✦ 创建 Stub")
                                                    .accessibility_label("基于此请求创建 Stub 规则")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        if let Some(detail) = &this.detail {
                                                            cx.emit(DetailEvent::CreateStub(detail.clone()));
                                                        }
                                                    })),
                                            )
                                            .child(
                                                Button::new("det-replay")
                                                    .xsmall()
                                                    .outline()
                                                    .label("▶ 重放")
                                                    .accessibility_label("重放此请求")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        if let Some(detail) = &this.detail {
                                                            cx.emit(DetailEvent::Replay(detail.clone()));
                                                        }
                                                    })),
                                            )
                                            .child(
                                                Button::new("det-copy-url")
                                                    .xsmall()
                                                    .ghost()
                                                    .label("复制 URL")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        if let Some(detail) = &this.detail {
                                                            this.copy_text(&detail.full_url(), "URL", cx);
                                                        }
                                                    })),
                                            )
                                            .child(
                                                Button::new("det-copy-curl")
                                                    .xsmall()
                                                    .ghost()
                                                    .label("复制 cURL")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        if let Some(detail) = &this.detail {
                                                            this.copy_text(&to_curl(detail), "cURL", cx);
                                                        }
                                                    })),
                                            )
                                            .child(
                                                Button::new("det-copy-resp")
                                                    .xsmall()
                                                    .ghost()
                                                    .label("复制响应")
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        if let Some(detail) = &this.detail {
                                                            this.copy_text(&to_http_response(detail), "响应", cx);
                                                        }
                                                    })),
                                            )
                                            .child(
                                                Button::new("det-export").xsmall().ghost().label("导出文本").on_click(
                                                    cx.listener(|this, _, _, cx| {
                                                        if let Some(detail) = &this.detail {
                                                            cx.emit(DetailEvent::ExportText(detail.clone()));
                                                        }
                                                    }),
                                                ),
                                            ),
                                    )
                                    .when_some(detail.stub.as_ref(), |el, stub| {
                                        let source_label = if stub.source == "file" {
                                            if stub.rule_ids.len() > 1 {
                                                "配置文件 + UI 规则"
                                            } else {
                                                "配置文件"
                                            }
                                        } else {
                                            "UI 规则"
                                        };
                                        let rule_count_suffix = if stub.rule_ids.len() > 1 {
                                            format!(" · {} 条规则累积", stub.rule_ids.len())
                                        } else {
                                            String::new()
                                        };
                                        let mode_desc = if is_req {
                                            let prefix = match stub.mode {
                                                StubMode::Upstream => "请求转发至替代上游；",
                                                StubMode::Response => "直接返回配置响应，未发送到上游；",
                                                StubMode::Headers | StubMode::ModHeader => "",
                                            };
                                            let tail = if edits.is_empty() {
                                                "请求内容来自客户端。"
                                            } else {
                                                "下方标记的请求头由规则修改。"
                                            };
                                            format!("{prefix}{tail}")
                                        } else {
                                            let base = match stub.mode {
                                                StubMode::Response => "Body 与状态码来自 Stub 覆写。",
                                                StubMode::Upstream => "Body 与状态码来自 Stub 上游。",
                                                StubMode::Headers | StubMode::ModHeader => {
                                                    "Body 与状态码来自原始服务。"
                                                }
                                            };
                                            if edits.is_empty() {
                                                base.to_owned()
                                            } else {
                                                format!("{base} 标记的响应头由规则修改。")
                                            }
                                        };
                                        let mode_desc = if !is_req && !stub.response_body_edits.is_empty() {
                                            format!(
                                                "{mode_desc} 配置了 {} 个正文操作；执行结果见正文提示。",
                                                stub.response_body_edits.len()
                                            )
                                        } else {
                                            mode_desc
                                        };
                                        el.child(
                                            div()
                                                .id("det-stub-info")
                                                .role(Role::Status)
                                                .aria_label("Stub 命中说明")
                                                .p(px(8.))
                                                .rounded(px(6.))
                                                .bg(primary.opacity(0.10))
                                                .border_1()
                                                .border_color(primary.opacity(0.35))
                                                .flex()
                                                .flex_col()
                                                .gap(px(4.))
                                                .child(div().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).child(
                                                    a11y_text(
                                                        "det-stub-title",
                                                        format!("mitm-stub · {source_label}{rule_count_suffix}"),
                                                    ),
                                                ))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(muted)
                                                        .child(a11y_text("det-stub-desc", mode_desc)),
                                                )
                                                .when_some(stub.upstream.as_ref(), |d, up| {
                                                    d.child(div().text_xs().child(a11y_text("det-stub-up", up.clone())))
                                                })
                                                .when(!edits.is_empty(), |d| {
                                                    d.child(div().flex().flex_wrap().gap(px(4.)).children(
                                                        edits.iter().map(|e| {
                                                            let txt = if e.note.is_empty() {
                                                                format!("{} {}", e.op.label(), e.name)
                                                            } else {
                                                                format!("{} {} · {}", e.op.label(), e.name, e.note)
                                                            };
                                                            badge_pill(txt, secondary, fg)
                                                        }),
                                                    ))
                                                }),
                                        )
                                    })
                                    .child(
                                        // Headers section head
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(6.))
                                            .child(
                                                Button::new("det-hdr-toggle")
                                                    .xsmall()
                                                    .ghost()
                                                    .aria_expanded(!self.headers_collapsed)
                                                    .label(format!(
                                                        "{} Headers ({})",
                                                        if self.headers_collapsed { "▸" } else { "▾" },
                                                        if header_query.is_empty() {
                                                            headers.len().to_string()
                                                        } else {
                                                            format!("{}/{}", visible_headers.len(), headers.len())
                                                        }
                                                    ))
                                                    .accessibility_label(format!(
                                                        "{} Headers（共 {} 条）",
                                                        if self.headers_collapsed { "展开" } else { "折叠" },
                                                        headers.len()
                                                    ))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.headers_collapsed = !this.headers_collapsed;
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.))
                                                    .when(
                                                        !self.headers_collapsed
                                                            && (headers.len() >= 6 || !header_query.is_empty()),
                                                        |d| {
                                                            d.child(
                                                                div().w(rpx(150.)).child(
                                                                    Input::new(&self.header_filter)
                                                                        .xsmall()
                                                                        .cleanable(true)
                                                                        .aria_label("筛选 Header")
                                                                        .accessibility_id("input-det-header-filter"),
                                                                ),
                                                            )
                                                        },
                                                    )
                                                    .child(
                                                        Button::new("det-copy-hdrs")
                                                            .xsmall()
                                                            .ghost()
                                                            .disabled(headers.is_empty())
                                                            .label("复制")
                                                            .accessibility_label("复制全部 Headers")
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                if let Some(detail) = &this.detail {
                                                                    this.copy_text(
                                                                        &format_headers(this.headers(detail)),
                                                                        "Headers",
                                                                        cx,
                                                                    );
                                                                }
                                                            })),
                                                    ),
                                            ),
                                    )
                                    .when(!self.headers_collapsed, |el| {
                                        el.child(
                                            div()
                                                .id("det-headers-list")
                                                .role(Role::List)
                                                .aria_label("Headers 列表")
                                                .rounded(px(6.))
                                                .border_1()
                                                .border_color(border)
                                                .flex()
                                                .flex_col()
                                                .when(headers.is_empty(), |d| {
                                                    d.child(
                                                        div()
                                                            .p(px(8.))
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .child(a11y_text("det-hdrs-empty", "(none)")),
                                                    )
                                                })
                                                .when(!headers.is_empty() && visible_headers.is_empty(), |d| {
                                                    d.child(
                                                        div()
                                                            .p(px(8.))
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .child(a11y_text("det-hdrs-nomatch", "没有匹配的 Header")),
                                                    )
                                                })
                                                .children(visible_headers.into_iter().map(|(index, (name, value))| {
                                                    let matching_edits: Vec<_> = edits
                                                        .iter()
                                                        .filter(|e| e.name.eq_ignore_ascii_case(name))
                                                        .collect();
                                                    let add_count =
                                                        matching_edits.iter().filter(|e| e.op == HeaderOp::Add).count();
                                                    let remaining_same = headers[index..]
                                                        .iter()
                                                        .filter(|(other, _)| other.eq_ignore_ascii_case(name))
                                                        .count();
                                                    let from_stub = (!is_req
                                                        && detail
                                                            .stub
                                                            .as_ref()
                                                            .map(|s| s.mode == StubMode::Response)
                                                            .unwrap_or(false))
                                                        || matching_edits.iter().any(|e| e.op == HeaderOp::Set)
                                                        || (matching_edits.iter().any(|e| e.op == HeaderOp::Remove)
                                                            && add_count > 0)
                                                        || (add_count > 0 && remaining_same <= add_count);
                                                    let sensitive = is_sensitive_header(name);
                                                    div()
                                                        .id(SharedString::from(format!("det-hdr-row-{index}")))
                                                        .role(Role::ListItem)
                                                        .px(px(8.))
                                                        .py(px(5.))
                                                        .border_b_1()
                                                        .border_color(border.opacity(0.6))
                                                        .when(sensitive, |d| d.bg(warning.opacity(0.08)))
                                                        .flex()
                                                        .items_start()
                                                        .gap(px(8.))
                                                        .child(
                                                            div()
                                                                .w(rpx(145.))
                                                                .flex_shrink_0()
                                                                .flex()
                                                                .flex_wrap()
                                                                .items_center()
                                                                .gap(px(4.))
                                                                .child(
                                                                    div()
                                                                        .max_w_full()
                                                                        .text_xs()
                                                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                                                        .child(a11y_text("k", name.clone())),
                                                                )
                                                                .when(from_stub, |d| {
                                                                    d.child(badge_pill(
                                                                        "stub",
                                                                        primary.opacity(0.18),
                                                                        primary,
                                                                    ))
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .text_xs()
                                                                .text_color(muted)
                                                                .child(a11y_text("v", value.clone())),
                                                        )
                                                        .child(
                                                            Button::new(SharedString::from(format!("hdr-cp-{index}")))
                                                                .flex_shrink_0()
                                                                .xsmall()
                                                                .ghost()
                                                                .label("复制")
                                                                .accessibility_label(format!("复制 Header {name}"))
                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                    if let Some(detail) = &this.detail
                                                                        && let Some((name, value)) =
                                                                            this.headers(detail).get(index)
                                                                    {
                                                                        this.copy_text(
                                                                            &format!("{name}\n{value}"),
                                                                            name,
                                                                            cx,
                                                                        );
                                                                    }
                                                                })),
                                                        )
                                                })),
                                        )
                                    })
                                    .child(
                                        // Body section header
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.))
                                                    .child(
                                                        a11y_heading("det-body-heading", 2, "Body")
                                                            .text_xs()
                                                            .font_weight(gpui::FontWeight::SEMIBOLD),
                                                    )
                                                    .child(div().text_xs().text_color(muted).child(a11y_text(
                                                        "det-body-meta",
                                                        format!(
                                                            "{}{}{}",
                                                            format_bytes(body_bytes.max(0) as u64),
                                                            if truncated { " · 已截断" } else { "" },
                                                            image_media.map(|m| format!(" · {m}")).unwrap_or_default()
                                                        ),
                                                    ))),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.))
                                                    .when(!is_image_mode && !(event_stream && self.pretty), |d| {
                                                        d.child(
                                                            Button::new("det-wrap")
                                                                .xsmall()
                                                                .toggled(self.wrap_body)
                                                                .when(self.wrap_body, |b| b.primary())
                                                                .when(!self.wrap_body, |b| b.outline())
                                                                .label("换行")
                                                                .accessibility_label("自动换行")
                                                                .on_click(cx.listener(|this, _, window, cx| {
                                                                    this.wrap_body = !this.wrap_body;
                                                                    this.body_editor.update(cx, |ed, cx| {
                                                                        ed.set_soft_wrap(this.wrap_body, window, cx);
                                                                    });
                                                                    cx.notify();
                                                                })),
                                                        )
                                                    })
                                                    .when(!is_image_mode, |d| {
                                                        d.child(
                                                            Button::new("det-pretty")
                                                                .xsmall()
                                                                .toggled(self.pretty)
                                                                .when(self.pretty, |b| b.primary())
                                                                .when(!self.pretty, |b| b.outline())
                                                                .label(if event_stream {
                                                                    "事件视图"
                                                                } else {
                                                                    "格式化"
                                                                })
                                                                .on_click(cx.listener(|this, _, window, cx| {
                                                                    this.pretty = !this.pretty;
                                                                    this.sync_body_view(window, cx);
                                                                    cx.notify();
                                                                })),
                                                        )
                                                    })
                                                    .when(!loading_image, |d| {
                                                        d.child(if is_image_mode {
                                                            Button::new("det-copy-img")
                                                                .xsmall()
                                                                .ghost()
                                                                .label("复制图片")
                                                                .on_click(cx.listener(|this, _, _, cx| {
                                                                    let Some(detail) = &this.detail else {
                                                                        return;
                                                                    };
                                                                    match copy_base64_image_to_clipboard(
                                                                        this.raw_body(detail),
                                                                    ) {
                                                                        Ok(()) => cx.emit(DetailEvent::Toast(
                                                                            "图片已复制到剪贴板".to_owned(),
                                                                        )),
                                                                        Err(err) => {
                                                                            cx.emit(DetailEvent::Error(err.to_string()))
                                                                        }
                                                                    }
                                                                }))
                                                        } else {
                                                            Button::new("det-copy-body")
                                                                .xsmall()
                                                                .ghost()
                                                                .disabled(raw_body.is_empty())
                                                                .label("复制")
                                                                .accessibility_label("复制 Body 内容")
                                                                .on_click(cx.listener(|this, _, _, cx| {
                                                                    if let Some(detail) = &this.detail {
                                                                        let raw_body = this.raw_body(detail);
                                                                        if this.pretty {
                                                                            this.copy_text(
                                                                                &pretty_body(raw_body),
                                                                                "Body",
                                                                                cx,
                                                                            );
                                                                        } else {
                                                                            this.copy_text(raw_body, "Body", cx);
                                                                        }
                                                                    }
                                                                }))
                                                        })
                                                    }),
                                            ),
                                    )
                                    .when_some(note, |el, n| {
                                        el.child(
                                            div()
                                                .id("det-body-note")
                                                .role(Role::Note)
                                                .p(px(8.))
                                                .rounded(px(6.))
                                                .bg(secondary)
                                                .text_xs()
                                                .text_color(muted)
                                                .child(a11y_text("det-body-note-text", n.to_owned())),
                                        )
                                    })
                                    .child(if let PreviewImage::Loaded { decoded, .. } = &self.preview_image {
                                        let (w, h) = (decoded.orig_width, decoded.orig_height);
                                        div()
                                            .id("det-img-preview")
                                            .role(Role::Button)
                                            .aria_label(format!("预览图片 {w} × {h}，点击查看大图"))
                                            .p(px(8.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(border)
                                            .bg(secondary.opacity(0.35))
                                            .cursor_pointer()
                                            .flex()
                                            .flex_col()
                                            .items_center()
                                            .gap(px(6.))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if let Some(detail) = &this.detail
                                                    && let PreviewImage::Loaded { decoded, .. } = &this.preview_image
                                                {
                                                    cx.emit(DetailEvent::ZoomImage {
                                                        raw_base64: this.raw_body(detail).to_owned(),
                                                        placeholder: Some(decoded.image.clone()),
                                                        width: decoded.orig_width,
                                                        height: decoded.orig_height,
                                                    });
                                                }
                                            }))
                                            .child(
                                                img(ImageSource::Render(decoded.image.clone()))
                                                    .max_w_full()
                                                    .max_h(px(360.)),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(format!("{w} × {h} · 点击查看大图")),
                                            )
                                            .into_any_element()
                                    } else if loading_image {
                                        div()
                                            .id("det-img-loading")
                                            .role(Role::Status)
                                            .p(px(16.))
                                            .text_xs()
                                            .text_color(muted)
                                            .child(a11y_text("det-img-loading-text", "正在解码图片…"))
                                            .into_any_element()
                                    } else if event_stream && self.pretty {
                                        self.render_sse_cards(raw_body, cx).into_any_element()
                                    } else {
                                        div()
                                            .h(rpx(360.))
                                            .child(
                                                Editor::new(&self.body_editor)
                                                    .h(rpx(360.))
                                                    .text_size(mono_text_size(cx))
                                                    .readonly(true)
                                                    .aria_label(if is_req {
                                                        "请求 Body 内容"
                                                    } else {
                                                        "响应 Body 内容"
                                                    }),
                                            )
                                            .into_any_element()
                                    })
                                    .when_some(detail.error.clone(), |el, err| {
                                        el.child(
                                            div()
                                                .id("det-error")
                                                .role(Role::Alert)
                                                .p(px(8.))
                                                .rounded(px(6.))
                                                .bg(danger.opacity(0.15))
                                                .text_xs()
                                                .text_color(danger)
                                                .child(a11y_text("det-error-text", err)),
                                        )
                                    }),
                            ),
                    )
                    .vertical_scrollbar(&self.scroll_handle),
            )
            .into_any_element()
    }
}

impl DetailView {
    fn render_sse_cards(&self, body: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let frames = parse_sse_frames(body);

        if frames.is_empty() {
            return div()
                .id("det-sse-empty")
                .role(Role::Status)
                .p(px(16.))
                .rounded(px(6.))
                .border_1()
                .border_color(border)
                .text_xs()
                .text_color(muted)
                .child(a11y_text("det-sse-empty-text", "等待首个事件…"));
        }

        div()
            .id("det-sse-list")
            .role(Role::List)
            .aria_label("SSE 事件列表")
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(frames.into_iter().enumerate().map(|(index, frame)| {
                let is_large = frame.has_data && frame.data.len() >= LARGE_SSE_BYTES;
                let expanded = *self.sse_expanded.get(&index).unwrap_or(&!is_large);
                let show_all = self.sse_show_all.contains(&index);
                let title = if !frame.comments.is_empty() && !frame.has_data {
                    "heartbeat".to_owned()
                } else {
                    frame.event.clone()
                };
                let summary = if is_large && !expanded {
                    summarize_sse_data(&frame.data)
                } else {
                    None
                };
                let preview = if frame.has_data && expanded {
                    let pretty = pretty_body(&frame.data);
                    if show_all {
                        let total_lines = pretty.lines().count();
                        Some((pretty, 0usize, total_lines))
                    } else {
                        let p = limit_pretty_lines(&pretty, SSE_PREVIEW_LINES);
                        Some((p.text, p.hidden_lines, p.total_lines))
                    }
                } else {
                    None
                };
                div()
                    .id(SharedString::from(format!("sse-card-{index}")))
                    .role(Role::ListItem)
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if frame.pending { theme.primary } else { border })
                    .bg(theme.secondary.opacity(0.35))
                    .p(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(badge_pill(format!("#{}", index + 1), theme.secondary, muted))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(a11y_text("title", format!("#{} {title}", index + 1))),
                                    )
                                    .when(is_large, |d| {
                                        d.child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(a11y_text("size", format_bytes(frame.data.len() as u64))),
                                        )
                                    })
                                    .when_some(frame.id.clone(), |d, id| {
                                        d.child(div().text_xs().text_color(muted).child(a11y_text(
                                            "ev-id",
                                            format!("id: {}", if id.is_empty() { "(empty)" } else { &id }),
                                        )))
                                    })
                                    .when_some(frame.retry, |d, r| {
                                        d.child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(a11y_text("retry", format!("retry: {r}ms"))),
                                        )
                                    })
                                    .when(frame.pending, |d| {
                                        d.child(badge_pill("接收中", theme.primary.opacity(0.2), theme.primary))
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(4.))
                                    .when(is_large || frame.has_data, |d| {
                                        d.child(
                                            Button::new(SharedString::from(format!("sse-exp-{index}")))
                                                .xsmall()
                                                .ghost()
                                                .aria_expanded(expanded)
                                                .label(if expanded { "收起" } else { "展开" })
                                                .accessibility_label(format!(
                                                    "{}事件 #{}",
                                                    if expanded { "收起" } else { "展开" },
                                                    index + 1
                                                ))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.sse_expanded.insert(index, !expanded);
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .when(frame.has_data || !frame.comments.is_empty(), |d| {
                                        d.child(
                                            Button::new(SharedString::from(format!("sse-cp-{index}")))
                                                .xsmall()
                                                .ghost()
                                                .label("复制")
                                                .accessibility_label(format!("复制事件 #{}", index + 1))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(detail) = &this.detail
                                                        && let Some(payload) =
                                                            sse_copy_payload(this.raw_body(detail), index)
                                                    {
                                                        this.copy_text(&payload, &format!("事件 #{}", index + 1), cx);
                                                    }
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .children(frame.comments.iter().enumerate().map(|(ci, c)| {
                        div().text_xs().text_color(muted).child(a11y_text(
                            SharedString::from(format!("cmt-{ci}")),
                            format!(": {}", if c.is_empty() { "(heartbeat)" } else { c }),
                        ))
                    }))
                    .children(frame.unknown_fields.iter().enumerate().map(|(ui, (k, v))| {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(a11y_text(SharedString::from(format!("unk-{ui}")), format!("{k}: {v}")))
                    }))
                    .when_some(summary, |el, sum| {
                        el.when(!sum.facts.is_empty() || !sum.large_fields.is_empty(), |d| {
                            d.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(4.))
                                    .children(
                                        sum.facts
                                            .into_iter()
                                            .map(|f| badge_pill(f, theme.secondary, theme.foreground)),
                                    )
                                    .children(sum.large_fields.into_iter().map(|lf| {
                                        badge_pill(
                                            format!("{} {}", lf.name, format_bytes(lf.bytes as u64)),
                                            theme.warning.opacity(0.18),
                                            theme.warning,
                                        )
                                    })),
                            )
                        })
                    })
                    .when_some(preview, |el, (text, hidden_lines, total_lines)| {
                        el.child(
                            div()
                                .p(px(8.))
                                .rounded(px(4.))
                                .bg(theme.background)
                                .text_xs()
                                .child(a11y_text(
                                    "data",
                                    if text.is_empty() {
                                        "(empty data)".to_owned()
                                    } else {
                                        text
                                    },
                                )),
                        )
                        .when(
                            hidden_lines > 0 || (show_all && total_lines > SSE_PREVIEW_LINES),
                            |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(a11y_text(
                                            "lines",
                                            if hidden_lines > 0 {
                                                format!(
                                                    "预览前 {} 行 · 共 {} 行",
                                                    total_lines - hidden_lines,
                                                    total_lines
                                                )
                                            } else {
                                                format!("共 {total_lines} 行")
                                            },
                                        ))
                                        .child(if hidden_lines > 0 {
                                            Button::new(SharedString::from(format!("sse-all-{index}")))
                                                .xsmall()
                                                .ghost()
                                                .label("显示全部")
                                                .accessibility_label(format!("显示事件 #{} 全部内容", index + 1))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.sse_show_all.insert(index);
                                                    cx.notify();
                                                }))
                                        } else {
                                            Button::new(SharedString::from(format!("sse-less-{index}")))
                                                .xsmall()
                                                .ghost()
                                                .label("仅预览")
                                                .accessibility_label(format!("仅预览事件 #{}", index + 1))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.sse_show_all.remove(&index);
                                                    cx.notify();
                                                }))
                                        }),
                                )
                            },
                        )
                    })
            }))
    }
}

fn sse_copy_payload(body: &str, index: usize) -> Option<String> {
    let frame = parse_sse_frames(body).into_iter().nth(index)?;
    if frame.has_data {
        Some(pretty_body(&frame.data))
    } else if !frame.comments.is_empty() {
        Some(frame.comments.join("\n"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_the_selected_sse_frame() {
        let body = "data: unrelated\n\n: ping\n: keep-alive\n\ndata: {\n data: ignored\ndata: \"count\":2}\n\nid: done";
        assert_eq!(sse_copy_payload(body, 0).as_deref(), Some("unrelated"));
        assert_eq!(sse_copy_payload(body, 1).as_deref(), Some("ping\nkeep-alive"));
        assert_eq!(sse_copy_payload(body, 2).as_deref(), Some("{\n  \"count\": 2\n}"));
        assert_eq!(sse_copy_payload(body, 3), None);
        assert_eq!(sse_copy_payload(body, 4), None);
    }
}
