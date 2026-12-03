use std::collections::{HashMap, HashSet};

use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::ActiveTheme as _;
use gpui_component::Disableable as _;
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;

use crate::format::format_time;
use crate::model::{RecentProxyRequest, Target};
use crate::ui::scaled::{modal_max_size, rpx};
use crate::ui::{a11y_heading, a11y_text, method_badge};
use crate::url_groups::domain_suffixes;

#[derive(Clone, Debug)]
pub enum RecentRequestsEvent {
    Close,
    Refresh,
    AddTarget(String),
}

pub struct RecentRequestsView {
    requests: Vec<RecentProxyRequest>,
    targets: Vec<Target>,
    filter_input: Entity<InputState>,
    selections: HashMap<u64, String>,
    _sub: Subscription,
}

impl EventEmitter<RecentRequestsEvent> for RecentRequestsView {}

impl RecentRequestsView {
    pub fn new(
        requests: Vec<RecentProxyRequest>, targets: Vec<Target>, window: &mut Window, cx: &mut Context<Self>,
    ) -> Self {
        let filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("筛选域名 / URL / IP / 方法…")
                .clean_on_escape()
        });
        let _sub = cx.subscribe(&filter_input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            requests,
            targets,
            filter_input,
            selections: HashMap::new(),
            _sub,
        }
    }

    pub fn update_data(&mut self, requests: Vec<RecentProxyRequest>, targets: Vec<Target>, cx: &mut Context<Self>) {
        self.requests = requests;
        self.targets = targets;
        cx.notify();
    }
}

impl Render for RecentRequestsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let max_size = modal_max_size(window);
        let query = self.filter_input.read(cx).value().trim().to_ascii_lowercase();
        let existing: HashSet<String> = self.targets.iter().map(|t| t.suffix.clone()).collect();
        let filtered: Vec<&RecentProxyRequest> = if query.is_empty() {
            self.requests.iter().collect()
        } else {
            self.requests
                .iter()
                .filter(|req| {
                    req.host.to_ascii_lowercase().contains(&query)
                        || req.url.to_ascii_lowercase().contains(&query)
                        || req.client_ip.to_ascii_lowercase().contains(&query)
                        || req.method.to_ascii_lowercase().contains(&query)
                })
                .collect()
        };

        div()
            .id("recent-requests-modal")
            .role(Role::Dialog)
            .aria_label("最近代理请求")
            .flex()
            .flex_col()
            .w(rpx(780.))
            .h(rpx(580.))
            .max_w(max_size.width)
            .max_h(max_size.height)
            .bg(theme.background)
            .border_1()
            .border_color(border)
            .rounded(px(10.))
            .shadow_lg()
            .overflow_hidden()
            .child(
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
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                a11y_heading("recent-title", 1, "最近代理请求")
                                    .text_base()
                                    .font_weight(gpui::FontWeight::SEMIBOLD),
                            )
                            .child(div().text_xs().text_color(muted).child(a11y_text(
                                "recent-subtitle",
                                if query.is_empty() {
                                    format!(
                                        "显示代理进程最近 {} 条普通请求，可选择域名后缀级别一键加入 MITM 目标",
                                        self.requests.len()
                                    )
                                } else {
                                    format!("匹配 {} / 共 {} 条请求", filtered.len(), self.requests.len())
                                },
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div().w(rpx(220.)).child(
                                    Input::new(&self.filter_input)
                                        .small()
                                        .cleanable(true)
                                        .aria_label("筛选最近代理请求")
                                        .accessibility_id("input-recent-filter"),
                                ),
                            )
                            .child(
                                Button::new("recent-refresh")
                                    .small()
                                    .label("刷新")
                                    .accessibility_label("刷新最近代理请求")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(RecentRequestsEvent::Refresh);
                                    })),
                            )
                            .child(
                                Button::new("recent-close")
                                    .ghost()
                                    .small()
                                    .label("×")
                                    .accessibility_label("关闭最近代理请求")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(RecentRequestsEvent::Close);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .id("recent-requests-list")
                    .role(Role::List)
                    .aria_label("最近代理请求列表")
                    .flex_1()
                    .overflow_y_scrollbar()
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .when(filtered.is_empty(), |el| {
                        el.child(
                            div()
                                .id("recent-empty")
                                .role(Role::Status)
                                .py(px(64.))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(6.))
                                .text_color(muted)
                                .child(div().text_sm().child(a11y_text(
                                    "recent-empty-title",
                                    if query.is_empty() {
                                        "还没有代理请求"
                                    } else {
                                        "没有匹配的代理请求"
                                    },
                                )))
                                .child(div().text_xs().child(a11y_text(
                                    "recent-empty-hint",
                                    if query.is_empty() {
                                        "通过本代理访问 HTTP 或 HTTPS 地址后，请求会出现在这里。"
                                    } else {
                                        "试试更换关键词或清空筛选条件。"
                                    },
                                ))),
                        )
                    })
                    .children(filtered.into_iter().map(|req| {
                        let req_id = req.id;
                        let suffixes = domain_suffixes(&req.host);
                        let selected_suffix = self
                            .selections
                            .get(&req_id)
                            .cloned()
                            .or_else(|| suffixes.first().cloned())
                            .unwrap_or_default();
                        let already_added = existing.contains(&selected_suffix);
                        let add_suffix = selected_suffix.clone();
                        let time_str = format_time(req.started_at_ms);

                        div()
                            .id(SharedString::from(format!("rec-card-{req_id}")))
                            .role(Role::ListItem)
                            .p(px(10.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(border)
                            .bg(theme.secondary.opacity(0.35))
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(method_badge(&req.method, cx))
                                    .child(div().text_xs().text_color(muted).child(a11y_text(
                                        "meta",
                                        format!("{} · {} · {}", req.method, time_str, req.client_ip),
                                    ))),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .truncate()
                                    .child(a11y_text("url", req.url.clone())),
                            )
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
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(4.))
                                            .children(suffixes.into_iter().enumerate().map(|(i, suf)| {
                                                let is_sel = suf == selected_suffix;
                                                let label =
                                                    if i == 0 { format!("{suf} (精确)") } else { suf.clone() };
                                                let suf_click = suf.clone();
                                                Button::new(SharedString::from(format!("rec-suf-{req_id}-{i}")))
                                                    .xsmall()
                                                    .label(label)
                                                    .toggled(is_sel)
                                                    .when(is_sel, |b| b.primary())
                                                    .when(!is_sel, |b| b.outline())
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.selections.insert(req_id, suf_click.clone());
                                                        cx.notify();
                                                    }))
                                            })),
                                    )
                                    .child(
                                        div().flex_none().child(
                                            Button::new(SharedString::from(format!("rec-add-{req_id}")))
                                                .small()
                                                .when(!already_added, |b| b.primary())
                                                .when(already_added, |b| b.ghost())
                                                .disabled(add_suffix.is_empty() || already_added)
                                                .label(if already_added { "已添加" } else { "加入目标" })
                                                .accessibility_label(if already_added {
                                                    format!("{add_suffix} 已添加为目标")
                                                } else {
                                                    format!("将 {add_suffix} 加入解密目标")
                                                })
                                                .on_click(cx.listener(move |_, _, _, cx| {
                                                    if !add_suffix.is_empty() {
                                                        cx.emit(RecentRequestsEvent::AddTarget(add_suffix.clone()));
                                                    }
                                                })),
                                        ),
                                    ),
                            )
                    })),
            )
    }
}
