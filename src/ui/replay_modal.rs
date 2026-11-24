use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::ActiveTheme as _;
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Editor, EditorState, Input, InputState, Textarea, TextareaState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::switch::Switch;

use crate::client::{MitmClient, ReplayRequest, ReplayResponse};
use crate::clipboard::copy_text_to_clipboard;
use crate::format::{format_bytes, format_headers, pretty_body};
use crate::model::RecordDetail;
use crate::ui::scaled::{modal_max_size, mono_text_size, rpx};
use crate::ui::status_badge;

const REPLAY_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"];

#[derive(Clone, Debug)]
pub enum ReplayModalEvent {
    Close,
    Toast(String),
}

pub struct ReplayModalView {
    client: MitmClient,
    method: String,
    url_input: Entity<InputState>,
    headers_input: Entity<TextareaState>,
    body_input: Entity<TextareaState>,
    via_proxy: bool,
    accept_invalid_certs: bool,
    sending: bool,
    error: Option<String>,
    response: Option<ReplayResponse>,
    response_body_editor: Entity<EditorState>,
}

impl EventEmitter<ReplayModalEvent> for ReplayModalView {}

impl ReplayModalView {
    pub fn new(client: MitmClient, record: &RecordDetail, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://api.example.com/path")
                .default_value(record.full_url())
        });
        let filtered_headers: Vec<(String, String)> = record
            .request_headers
            .iter()
            .filter(|(k, _)| {
                !matches!(
                    k.to_ascii_lowercase().as_str(),
                    "host" | "content-length" | "transfer-encoding" | "connection"
                )
            })
            .cloned()
            .collect();
        let headers_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Header-Name: value（每行一条）")
                .soft_wrap(false)
                .default_value(format_headers(&filtered_headers))
        });
        let body_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("请求体（可留空）")
                .soft_wrap(true)
                .default_value(record.request_body.clone())
        });
        let response_body_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .soft_wrap(true)
                .line_number(true)
        });

        Self {
            client,
            method: record.summary.method.clone(),
            url_input,
            headers_input,
            body_input,
            via_proxy: true,
            accept_invalid_certs: true,
            sending: false,
            error: None,
            response: None,
            response_body_editor,
        }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        let url = self.url_input.read(cx).value().trim().to_owned();
        if url.is_empty() {
            self.error = Some("请求 URL 不能为空".to_owned());
            cx.notify();
            return;
        }
        let headers_raw = self.headers_input.read(cx).value().to_string();
        let mut headers = Vec::new();
        for line in headers_raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                headers.push((k.trim().to_owned(), v.trim().to_owned()));
            }
        }
        let body = self.body_input.read(cx).value().to_string();
        let req = ReplayRequest {
            method: self.method.clone(),
            url,
            headers,
            body,
            via_proxy: self.via_proxy,
            accept_invalid_certs: self.accept_invalid_certs,
        };
        let client = self.client.clone();
        self.sending = true;
        self.error = None;
        cx.notify();

        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = crate::runtime::spawn(async move { client.replay_request(req).await }).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.sending = false;
                    match result {
                        Ok(Ok(resp)) => {
                            let pretty = pretty_body(&resp.body);
                            this.response_body_editor
                                .update(cx, |ed, cx| ed.set_value(pretty, window, cx));
                            this.response = Some(resp);
                            this.error = None;
                        }
                        Ok(Err(err)) => {
                            this.error = Some(err.to_string());
                        }
                        Err(err) => {
                            this.error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }
}

impl Render for ReplayModalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let max_size = modal_max_size(window);

        div()
            .flex()
            .flex_col()
            .w(rpx(920.))
            .h(rpx(680.))
            .max_w(max_size.width)
            .max_h(max_size.height)
            .bg(theme.background)
            .border_1()
            .border_color(border)
            .rounded(px(10.))
            .shadow_lg()
            .overflow_hidden()
            .child(
                // Header
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .px(px(16.))
                    .py(px(12.))
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex_none()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("重放请求 (Replay)"),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("修改参数后可经由当前 MITM 代理或直连重发"),
                            ),
                    )
                    .child(
                        Button::new("replay-close")
                            .ghost()
                            .small()
                            .label("×")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ReplayModalEvent::Close);
                            })),
                    ),
            )
            .child(
                // Request URL + Method + Send bar
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .p(px(12.))
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .gap(px(3.))
                                    .children(REPLAY_METHODS.iter().map(|m| {
                                        let selected = self.method.eq_ignore_ascii_case(m);
                                        let method_str = (*m).to_owned();
                                        Button::new(SharedString::from(format!("replay-m-{m}")))
                                            .xsmall()
                                            .label(*m)
                                            .when(selected, |b| b.primary())
                                            .when(!selected, |b| b.outline())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.method = method_str.clone();
                                                cx.notify();
                                            }))
                                    })),
                            )
                            .child(div().flex_1().min_w_0().child(Input::new(&self.url_input).small()))
                            .child(
                                div().flex_none().child(
                                    Button::new("replay-send")
                                        .primary()
                                        .small()
                                        .loading(self.sending)
                                        .label(if self.sending { "发送中…" } else { "▶ 发送" })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.send(window, cx);
                                        })),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(18.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        Switch::new("replay-via-proxy")
                                            .small()
                                            .checked(self.via_proxy)
                                            .on_change(cx.listener(|this, checked, _, cx| {
                                                this.via_proxy = *checked;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .child(format!("经由代理转发 ({})", self.client.origin())),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        Switch::new("replay-insecure")
                                            .small()
                                            .checked(self.accept_invalid_certs)
                                            .on_change(cx.listener(|this, checked, _, cx| {
                                                this.accept_invalid_certs = *checked;
                                                cx.notify();
                                            })),
                                    )
                                    .child(div().text_xs().child("忽略 MITM/自签 TLS 证书校验")),
                            ),
                    ),
            )
            .when_some(self.error.clone(), |el, err| {
                el.child(
                    div()
                        .px(px(14.))
                        .py(px(8.))
                        .bg(theme.danger.opacity(0.15))
                        .text_color(theme.danger)
                        .text_sm()
                        .child(err),
                )
            })
            .child(
                // Split request editor (left) & response viewer (right)
                div()
                    .flex_1()
                    .flex()
                    .overflow_hidden()
                    .child(
                        div()
                            .w(rpx(420.))
                            .flex_none()
                            .border_r_1()
                            .border_color(border)
                            .p(px(12.))
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(div().text_xs().text_color(muted).child("请求头 (Key: Value)"))
                                    .child(Textarea::new(&self.headers_input).h(px(180.))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(div().text_xs().text_color(muted).child("请求 Body"))
                                    .child(Textarea::new(&self.body_input).h(px(260.))),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .p(px(12.))
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .overflow_hidden()
                            .child(match &self.response {
                                None => div()
                                    .flex_1()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_sm()
                                    .text_color(muted)
                                    .child(if self.sending {
                                        "正在等待响应…"
                                    } else {
                                        "点击右上角「▶ 发送」执行请求重放"
                                    })
                                    .into_any_element(),
                                Some(resp) => {
                                    let body_copy = resp.body.clone();
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap(px(8.))
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(8.))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(8.))
                                                        .child(status_badge(Some(resp.status), cx))
                                                        .child(div().text_xs().text_color(muted).child(format!(
                                                            "{} · {}ms · {}",
                                                            resp.version,
                                                            resp.duration_ms,
                                                            format_bytes(resp.body_bytes as u64)
                                                        ))),
                                                )
                                                .child(
                                                    div().flex_none().child(
                                                        Button::new("replay-copy-body")
                                                            .xsmall()
                                                            .ghost()
                                                            .label("复制响应 Body")
                                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                                if copy_text_to_clipboard(&body_copy).is_ok() {
                                                                    cx.emit(ReplayModalEvent::Toast(
                                                                        "响应 Body 已复制".to_owned(),
                                                                    ));
                                                                }
                                                            })),
                                                    ),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .id("replay-resp-headers")
                                                .max_h(rpx(140.))
                                                .overflow_y_scrollbar()
                                                .p(px(8.))
                                                .rounded(px(6.))
                                                .bg(theme.secondary.opacity(0.5))
                                                .flex()
                                                .flex_col()
                                                .gap(px(2.))
                                                .children(resp.headers.iter().map(|(k, v)| {
                                                    div()
                                                        .flex()
                                                        .gap(px(6.))
                                                        .text_xs()
                                                        .child(
                                                            div()
                                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                                .child(format!("{k}:")),
                                                        )
                                                        .child(div().text_color(muted).child(v.clone()))
                                                })),
                                        )
                                        .child(
                                            div().flex_1().min_h(px(200.)).child(
                                                Editor::new(&self.response_body_editor)
                                                    .text_size(mono_text_size(cx))
                                                    .readonly(true),
                                            ),
                                        )
                                        .into_any_element()
                                }
                            }),
                    ),
            )
    }
}
