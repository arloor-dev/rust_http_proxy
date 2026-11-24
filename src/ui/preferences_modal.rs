use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, SharedString, Styled as _, Window, div, prelude::FluentBuilder as _, px, rems,
};
use gpui_component::ActiveTheme as _;
use gpui_component::Disableable as _;
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::scroll::ScrollableElement as _;

use crate::native_os;
use crate::profiles::{self, AppConfig, FontArea, FontScales};
use crate::shell;
use crate::system_proxy;
use crate::ui::pref_switch_row;
use crate::ui::scaled::{modal_max_size, rpx};

#[derive(Clone, Debug)]
pub enum PreferencesEvent {
    Close,
    ConfigUpdated(Box<AppConfig>),
    SystemProxyChanged,
}

pub struct PreferencesView {
    focus_handle: FocusHandle,
    config: AppConfig,
    /// Origin of the current remote connection, used as the system proxy target when the
    /// embedded proxy is not running (same fallback as the tray toggle).
    remote_origin: Option<String>,
    error: Option<String>,
    notice: Option<String>,
}

impl EventEmitter<PreferencesEvent> for PreferencesView {}

impl Focusable for PreferencesView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl PreferencesView {
    pub fn new(config: AppConfig, remote_origin: Option<String>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            config,
            remote_origin,
            error: None,
            notice: None,
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        match profiles::save_config(&self.config) {
            Ok(()) => {
                self.error = None;
                cx.emit(PreferencesEvent::ConfigUpdated(Box::new(self.config.clone())));
                shell::sync_tray(cx);
            }
            Err(err) => {
                self.notice = None;
                self.error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    fn toggle_system_proxy(&mut self, cx: &mut Context<Self>) {
        match shell::toggle_system_proxy(self.remote_origin.as_deref()) {
            Ok(true) => {
                self.error = None;
                self.notice = Some(format!("已接管系统代理（{}）", system_proxy::active_target().unwrap_or_default()));
            }
            Ok(false) => {
                self.error = None;
                self.notice = Some("已还原系统代理设置".to_owned());
            }
            Err(err) => {
                self.notice = None;
                self.error = Some(err.to_string());
            }
        }
        cx.emit(PreferencesEvent::SystemProxyChanged);
        cx.notify();
    }

    fn set_login_autostart(&mut self, enabled: bool, cx: &mut Context<Self>) {
        match native_os::set_autostart(enabled) {
            Ok(()) => {
                self.error = None;
                self.notice = Some(if enabled {
                    "已开启登录时静默自启".to_owned()
                } else {
                    "已关闭登录时自启".to_owned()
                });
            }
            Err(err) => {
                self.notice = None;
                self.error = Some(err.to_string());
            }
        }
        shell::sync_tray(cx);
        cx.notify();
    }

    fn set_font_scale(&mut self, area: FontArea, percent: u16, cx: &mut Context<Self>) {
        self.config.font_scales.set(area, percent);
        self.save(cx);
    }

    fn reset_font_scales(&mut self, cx: &mut Context<Self>) {
        self.config.font_scales = FontScales::default();
        self.save(cx);
    }

    fn render_font_scale_row(&self, area: FontArea, muted: gpui::Hsla, cx: &Context<Self>) -> gpui::Div {
        let (title, hint) = font_area_text(area);
        let percent = self.config.font_scales.get(area);
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(div().text_xs().font_weight(gpui::FontWeight::MEDIUM).child(title))
                    .child(div().text_xs().text_color(muted).child(hint)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        Button::new(SharedString::from(format!("pref-font-{area:?}-dec")))
                            .xsmall()
                            .outline()
                            .label("A−")
                            .disabled(percent <= FontScales::MIN)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_font_scale(area, percent.saturating_sub(FontScales::STEP), cx);
                            })),
                    )
                    .child(
                        div()
                            .w(rems(3.))
                            .text_center()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(format!("{percent}%")),
                    )
                    .child(
                        Button::new(SharedString::from(format!("pref-font-{area:?}-inc")))
                            .xsmall()
                            .outline()
                            .label("A+")
                            .disabled(percent >= FontScales::MAX)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_font_scale(area, percent.saturating_add(FontScales::STEP), cx);
                            })),
                    ),
            )
    }
}

fn font_area_text(area: FontArea) -> (&'static str, &'static str) {
    match area {
        FontArea::Toolbar => ("顶部工具栏", "连接、抓取开关、状态徽标及其下方的提示条"),
        FontArea::Sidebar => ("左侧边栏", "解密域名后缀与 URL 分类"),
        FontArea::Records => ("请求列表", "筛选栏、请求表格与分页，行高与列宽随字号同步调整"),
        FontArea::Detail => ("请求详情", "Headers、Body 预览与代码视图"),
        FontArea::Dialogs => ("弹窗与提示", "偏好设置、连接管理、Stub 规则等弹窗及右下角提示"),
    }
}

impl Render for PreferencesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let max_size = modal_max_size(window);
        let tray_word = if cfg!(target_os = "windows") {
            "系统托盘"
        } else {
            "菜单栏 / 系统托盘"
        };
        let keychain_label = if cfg!(target_os = "windows") {
            "使用 Windows 凭据管理器保存远程连接密码"
        } else {
            "使用系统钥匙串保存远程连接密码"
        };
        let keychain_hint = if cfg!(target_os = "windows") {
            "关闭时保存在当前用户 AppData 下的本地凭据文件。切换后已保存的密码不会自动迁移"
        } else {
            "关闭时保存在仅当前用户可读的 0600 本地文件（未签名构建不会反复弹出钥匙串授权）。切换后已保存的密码不会自动迁移"
        };

        div()
            .id("preferences-modal")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(PreferencesEvent::Close);
                }
            }))
            .flex()
            .flex_col()
            .w(rpx(560.))
            .h(rpx(640.))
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
                    .px(px(16.))
                    .py(px(12.))
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("偏好设置"),
                    )
                    .child(
                        Button::new("prefs-close")
                            .ghost()
                            .small()
                            .label("×")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PreferencesEvent::Close))),
                    ),
            )
            .when_some(self.error.clone(), |el, err| {
                el.child(
                    div()
                        .px(px(16.))
                        .py(px(8.))
                        .bg(theme.danger.opacity(0.15))
                        .text_color(theme.danger)
                        .text_sm()
                        .child(err),
                )
            })
            .when_some(self.notice.clone(), |el, msg| {
                el.child(
                    div()
                        .px(px(16.))
                        .py(px(8.))
                        .bg(theme.success.opacity(0.15))
                        .text_color(theme.success)
                        .text_sm()
                        .child(msg),
                )
            })
            .child(
                div()
                    .id("prefs-body")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scrollbar()
                    .p(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(
                        pref_section("系统代理", border)
                            .child(pref_switch_row(
                                "pref-sys-proxy",
                                "接管操作系统 HTTP/HTTPS 代理",
                                "开启前保存原代理配置，停止内置代理或退出应用时自动还原，避免断网",
                                system_proxy::is_enabled(),
                                muted,
                                cx.listener(|this, _, _, cx| this.toggle_system_proxy(cx)),
                            ))
                            .child(pref_switch_row(
                                "pref-auto-sys-proxy",
                                "自动启动内置代理后同时接管系统代理",
                                "仅在下方「打开应用时自动启动内置代理」开启时生效",
                                self.config.auto_enable_system_proxy,
                                muted,
                                cx.listener(|this, checked, _, cx| {
                                    this.config.auto_enable_system_proxy = *checked;
                                    this.save(cx);
                                }),
                            )),
                    )
                    .child(
                        pref_section("启动与常驻", border)
                            .child(pref_switch_row(
                                "pref-autostart-lp",
                                "打开应用时自动启动内置代理",
                                "无需每次手动启动，打开应用即可抓包",
                                self.config.auto_start_local_proxy,
                                muted,
                                cx.listener(|this, checked, _, cx| {
                                    this.config.auto_start_local_proxy = *checked;
                                    this.save(cx);
                                }),
                            ))
                            .child(pref_switch_row(
                                "pref-login-autostart",
                                format!("登录系统时自动启动（静默驻留{tray_word}）"),
                                if cfg!(target_os = "windows") {
                                    "写入当前用户的 Run 注册表项"
                                } else {
                                    "写入用户级 LaunchAgent"
                                },
                                native_os::is_autostart_enabled(),
                                muted,
                                cx.listener(|this, checked, _, cx| this.set_login_autostart(*checked, cx)),
                            ))
                            .child(pref_switch_row(
                                "pref-close-tray",
                                format!("关闭窗口时驻留{tray_word}"),
                                "点击窗口关闭按钮不退出程序，内置代理继续在后台运行",
                                self.config.close_to_tray,
                                muted,
                                cx.listener(|this, checked, _, cx| {
                                    this.config.close_to_tray = *checked;
                                    this.save(cx);
                                }),
                            ))
                            .children(cfg!(target_os = "macos").then(|| {
                                pref_switch_row(
                                    "pref-hide-dock",
                                    "隐藏窗口时隐藏 Dock 图标",
                                    "仅保留顶部菜单栏图标，点击图标可随时重新打开主窗口",
                                    self.config.hide_dock_when_closed,
                                    muted,
                                    cx.listener(|this, checked, _, cx| {
                                        this.config.hide_dock_when_closed = *checked;
                                        this.save(cx);
                                    }),
                                )
                            })),
                    )
                    .child(pref_section("凭据", border).child(pref_switch_row(
                        "pref-use-keychain",
                        keychain_label,
                        keychain_hint,
                        self.config.use_system_keychain,
                        muted,
                        cx.listener(|this, checked, _, cx| {
                            this.config.use_system_keychain = *checked;
                            this.save(cx);
                        }),
                    )))
                    .child(
                        pref_section("字体大小", border)
                            .children(
                                FontArea::ALL
                                    .into_iter()
                                    .map(|area| self.render_font_scale_row(area, muted, cx)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.))
                                    .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(format!(
                                        "按区域独立缩放，100% 时正文为 16px，范围 {}%–{}%，修改后立即生效",
                                        FontScales::MIN,
                                        FontScales::MAX
                                    )))
                                    .child(
                                        div().flex_none().child(
                                            Button::new("pref-font-reset")
                                                .xsmall()
                                                .ghost()
                                                .label("全部恢复默认")
                                                .disabled(self.config.font_scales.is_default())
                                                .on_click(cx.listener(|this, _, _, cx| this.reset_font_scales(cx))),
                                        ),
                                    ),
                            ),
                    ),
            )
    }
}

fn pref_section(title: &'static str, border: gpui::Hsla) -> gpui::Div {
    div()
        .p(px(12.))
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(div().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
}
