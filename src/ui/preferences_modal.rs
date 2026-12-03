use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px, rems,
};
use gpui_component::ActiveTheme as _;
use gpui_component::Disableable as _;
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::scroll::ScrollableElement as _;

use crate::format::format_bytes;
use crate::native_os;
use crate::profiles::{self, AppConfig, FontArea, FontScales};
use crate::shell;
use crate::system_proxy;
use crate::ui::scaled::{modal_max_size, rpx};
use crate::ui::{a11y_heading, a11y_text, pref_switch_row};
use crate::updater::{self, UpdateStatus};
use crate::version;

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

    pub fn sync_config(&mut self, config: AppConfig, cx: &mut Context<Self>) {
        self.config = config;
        cx.notify();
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

    fn set_system_proxy(&mut self, enabled: bool, cx: &mut Context<Self>) {
        match shell::set_system_proxy_enabled(enabled, self.remote_origin.as_deref()) {
            Ok((state, cfg)) => {
                self.config = cfg;
                self.error = None;
                self.notice = Some(match state {
                    system_proxy::SystemProxyState::Active => {
                        format!("已接管系统代理（{}）", system_proxy::active_target().unwrap_or_default())
                    }
                    system_proxy::SystemProxyState::Inactive => {
                        "已开启接管系统代理，启动内置代理后将自动生效".to_owned()
                    }
                    system_proxy::SystemProxyState::Off => "已关闭并还原系统代理设置".to_owned(),
                });
                cx.emit(PreferencesEvent::ConfigUpdated(Box::new(self.config.clone())));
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

    fn render_version_section(&self, border: gpui::Hsla, muted: gpui::Hsla, cx: &Context<Self>) -> Stateful<gpui::Div> {
        let theme = cx.theme();
        let primary = theme.primary;
        let success = theme.success;
        let danger = theme.danger;
        let secondary = theme.secondary;
        let status = shell::current_update_status(cx);

        let is_busy = matches!(
            status,
            UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Installing { .. }
        );
        let release_url = match &status {
            UpdateStatus::Available(rel) | UpdateStatus::Downloading { release: rel, .. } => rel.html_url.clone(),
            _ => updater::GITHUB_RELEASES_PAGE_URL.to_owned(),
        };

        let status_block = match &status {
            UpdateStatus::Idle => div()
                .id("pref-update-status")
                .role(Role::Status)
                .text_xs()
                .text_color(muted)
                .child(a11y_text("pref-update-status-text", "点击「检查更新」获取 GitHub 最新正式版本")),
            UpdateStatus::Checking => div()
                .id("pref-update-status")
                .role(Role::Status)
                .text_xs()
                .text_color(primary)
                .child(a11y_text("pref-update-status-text", "正在检查最新版本…")),
            UpdateStatus::UpToDate { checked_at } => div()
                .id("pref-update-status")
                .role(Role::Status)
                .text_xs()
                .text_color(success)
                .child(a11y_text("pref-update-status-text", format!("✓ 当前已是最新版本（检查时间 {checked_at}）"))),
            UpdateStatus::Available(rel) => {
                let rel_for_install = rel.clone();
                let preview = summarize_release_notes(&rel.body);
                let size_hint = rel
                    .asset
                    .as_ref()
                    .filter(|a| a.size > 0)
                    .map(|a| format!(" · {}", format_bytes(a.size)))
                    .unwrap_or_default();
                let has_asset = rel.asset.is_some();
                div()
                    .id("pref-update-status")
                    .role(Role::Status)
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(primary.opacity(0.08))
                    .border_1()
                    .border_color(primary.opacity(0.28))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(primary)
                                    .child(a11y_text(
                                        "pref-update-status-text",
                                        format!("发现新版本 v{}{size_hint}", rel.version),
                                    )),
                            )
                            .child(
                                Button::new("pref-update-install")
                                    .xsmall()
                                    .primary()
                                    .disabled(!has_asset)
                                    .label(if has_asset {
                                        "下载并安装"
                                    } else {
                                        "无当前架构包"
                                    })
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        shell::trigger_update_install(rel_for_install.clone(), cx);
                                    })),
                            ),
                    )
                    .when(!preview.is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(a11y_text("pref-update-notes", preview)),
                        )
                    })
            }
            UpdateStatus::Downloading {
                release,
                downloaded,
                total,
            } => {
                let (pct_label, ratio) = match total {
                    Some(t) if *t > 0 => {
                        let r = (*downloaded as f32 / *t as f32).clamp(0.0, 1.0);
                        (
                            format!(
                                "正在下载 v{}：{} / {} ({:.0}%)",
                                release.version,
                                format_bytes(*downloaded),
                                format_bytes(*t),
                                r * 100.0
                            ),
                            r,
                        )
                    }
                    _ => (format!("正在下载 v{}：{}…", release.version, format_bytes(*downloaded)), 0.0),
                };
                div()
                    .id("pref-update-status")
                    .role(Role::Status)
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_xs()
                            .text_color(primary)
                            .child(a11y_text("pref-update-status-text", pct_label)),
                    )
                    .child(
                        div()
                            .id("pref-update-progress")
                            .role(Role::ProgressIndicator)
                            .aria_label("更新下载进度")
                            .aria_min_numeric_value(0.0)
                            .aria_max_numeric_value(100.0)
                            .aria_numeric_value((ratio * 100.0) as f64)
                            .h(px(6.))
                            .w_full()
                            .rounded(px(3.))
                            .bg(secondary)
                            .overflow_hidden()
                            .child(div().h_full().w(gpui::relative(ratio)).bg(primary)),
                    )
            }
            UpdateStatus::Installing { version: ver } => div()
                .id("pref-update-status")
                .role(Role::Status)
                .text_xs()
                .text_color(primary)
                .child(a11y_text("pref-update-status-text", format!("正在安装 v{ver} 并重启应用…"))),
            UpdateStatus::ManualReady {
                version: ver,
                downloaded_path,
                message,
            } => {
                let open_dir = downloaded_path.parent().unwrap_or(downloaded_path).to_path_buf();
                div()
                    .id("pref-update-status")
                    .role(Role::Status)
                    .p(px(8.))
                    .rounded(px(6.))
                    .bg(success.opacity(0.10))
                    .border_1()
                    .border_color(success.opacity(0.30))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(success)
                            .child(a11y_text("pref-update-status-text", format!("v{ver} 安装包已校验并保存"))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(a11y_text("pref-update-manual-msg", message.clone())),
                    )
                    .child(
                        div().flex().items_center().gap(px(6.)).child(
                            Button::new("pref-update-open-dir")
                                .xsmall()
                                .outline()
                                .label("打开所在目录")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Err(err) = updater::open_path_in_os(&open_dir) {
                                        this.error = Some(err.to_string());
                                        cx.notify();
                                    }
                                })),
                        ),
                    )
            }
            UpdateStatus::Error { message } => div()
                .id("pref-update-status")
                .role(Role::Alert)
                .p(px(8.))
                .rounded(px(6.))
                .bg(danger.opacity(0.10))
                .text_xs()
                .text_color(danger)
                .child(a11y_text("pref-update-status-text", message.clone())),
        };

        pref_section("pref-sec-version", "版本与更新", border)
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_xs().font_weight(gpui::FontWeight::SEMIBOLD).child(a11y_text(
                                "pref-version-tag",
                                format!("MITM Desktop {}", version::display_tag()),
                            )))
                            .child(div().text_xs().text_color(muted).child(a11y_text(
                                "pref-version-meta",
                                format!("commit {} · {} · {}", version::GIT_SHA, version::BUILD_TIME, version::TARGET),
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Button::new("pref-check-updates")
                                    .xsmall()
                                    .outline()
                                    .loading(matches!(status, UpdateStatus::Checking))
                                    .disabled(is_busy)
                                    .label("检查更新")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        shell::trigger_update_check(true, cx);
                                    })),
                            )
                            .child(
                                Button::new("pref-open-releases")
                                    .xsmall()
                                    .ghost()
                                    .label("Release")
                                    .accessibility_label("在浏览器打开 GitHub Releases 页面")
                                    .tooltip("在浏览器打开 GitHub Releases 页面")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Err(err) = updater::open_url_in_browser(&release_url) {
                                            this.error = Some(err.to_string());
                                            cx.notify();
                                        }
                                    })),
                            ),
                    ),
            )
            .child(pref_switch_row(
                "pref-auto-check-updates",
                "启动及后台自动检查更新",
                "启动后自动检查 GitHub 最新正式版，并在发现新版本时提示一键安装",
                self.config.auto_check_updates,
                muted,
                cx.listener(|this, checked, _, cx| {
                    this.config.auto_check_updates = *checked;
                    this.save(cx);
                }),
            ))
            .child(status_block)
    }

    fn render_font_scale_row(&self, area: FontArea, muted: gpui::Hsla, cx: &Context<Self>) -> Stateful<gpui::Div> {
        let (title, hint) = font_area_text(area);
        let percent = self.config.font_scales.get(area);
        div()
            .id(SharedString::from(format!("pref-font-{area:?}-row")))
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
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(a11y_text("title", title)),
                    )
                    .child(div().text_xs().text_color(muted).child(a11y_text("hint", hint))),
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
                            .accessibility_label(format!("减小{title}字号"))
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
                            .child(a11y_text("pct", format!("{percent}%"))),
                    )
                    .child(
                        Button::new(SharedString::from(format!("pref-font-{area:?}-inc")))
                            .xsmall()
                            .outline()
                            .label("A+")
                            .accessibility_label(format!("增大{title}字号"))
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
        FontArea::Dialogs => ("弹窗与提示", "设置、连接管理、Stub 规则等弹窗及右下角提示"),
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

        let sys_proxy_state = shell::system_proxy_state(&self.config);
        let sys_proxy_hint = match sys_proxy_state {
            system_proxy::SystemProxyState::Active => format!(
                "当前已生效（{}）；退出应用时自动还原原配置，下次启动时自动重新接管",
                system_proxy::active_target().unwrap_or_default()
            ),
            system_proxy::SystemProxyState::Inactive => {
                if crate::local_proxy::status().running {
                    "已开启但当前未生效（系统代理已被其他程序修改）；可在菜单栏点击「− 接管系统代理」重新接管"
                        .to_owned()
                } else {
                    "已开启但当前未生效（内置代理未启动）；重启内置代理后将自动接管".to_owned()
                }
            }
            system_proxy::SystemProxyState::Off => {
                "开启后自动接管系统代理，退出应用时自动还原原配置，避免断网".to_owned()
            }
        };

        div()
            .id("preferences-modal")
            .role(Role::Dialog)
            .aria_label("设置")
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
                        a11y_heading("prefs-title", 1, "设置")
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD),
                    )
                    .child(
                        Button::new("prefs-close")
                            .ghost()
                            .small()
                            .label("×")
                            .accessibility_label("关闭设置")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PreferencesEvent::Close))),
                    ),
            )
            .when_some(self.error.clone(), |el, err| {
                el.child(
                    div()
                        .id("prefs-error")
                        .role(Role::Alert)
                        .px(px(16.))
                        .py(px(8.))
                        .bg(theme.danger.opacity(0.15))
                        .text_color(theme.danger)
                        .text_sm()
                        .child(a11y_text("prefs-error-text", err)),
                )
            })
            .when_some(self.notice.clone(), |el, msg| {
                el.child(
                    div()
                        .id("prefs-notice")
                        .role(Role::Status)
                        .px(px(16.))
                        .py(px(8.))
                        .bg(theme.success.opacity(0.15))
                        .text_color(theme.success)
                        .text_sm()
                        .child(a11y_text("prefs-notice-text", msg)),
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
                    .child(pref_section("pref-sec-sys-proxy", "系统代理", border).child(pref_switch_row(
                        "pref-sys-proxy",
                        "接管操作系统 HTTP/HTTPS 代理",
                        sys_proxy_hint,
                        self.config.system_proxy_enabled,
                        muted,
                        cx.listener(|this, checked, _, cx| this.set_system_proxy(*checked, cx)),
                    )))
                    .child(pref_section("pref-sec-autostart", "启动与常驻", border).child(pref_switch_row(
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
                    )))
                    .child(pref_section("pref-sec-credentials", "凭据", border).child(pref_switch_row(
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
                        pref_section("pref-sec-font", "字体大小", border)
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
                                    .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(a11y_text(
                                        "pref-font-hint",
                                        format!(
                                            "按区域独立缩放，100% 时正文为 16px，范围 {}%–{}%，修改后立即生效",
                                            FontScales::MIN,
                                            FontScales::MAX
                                        ),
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
                    )
                    .child(self.render_version_section(border, muted, cx)),
            )
    }
}

fn summarize_release_notes(body: &str) -> String {
    let lines: Vec<&str> = body.lines().map(str::trim).filter(|l| !l.is_empty()).take(4).collect();
    let joined = lines.join("\n");
    if joined.chars().count() > 260 {
        let truncated: String = joined.chars().take(260).collect();
        format!("{truncated}…")
    } else {
        joined
    }
}

fn pref_section(id: &'static str, title: &'static str, border: gpui::Hsla) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::Region)
        .aria_label(title)
        .p(px(12.))
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            a11y_heading(format!("{id}-heading"), 2, title)
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD),
        )
}
