use std::path::PathBuf;

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::ActiveTheme as _;
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::switch::Switch;

use crate::client::MitmClient;
use crate::local_proxy;
use crate::native_os;
use crate::profiles::{self, ActiveConnection, AppConfig, ConnectionProfile, LocalProxyConfig, normalize_origin};
use crate::shell;
use crate::system_proxy;

#[derive(Clone, Debug)]
pub enum ConnectionModalEvent {
    Close,
    Connect(ActiveConnection),
    ConfigUpdated(AppConfig),
    LocalProxyChanged,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModalTab {
    Profiles,
    LocalProxy,
}

pub struct ConnectionModalView {
    tab: ModalTab,
    config: AppConfig,
    selected_id: String,
    // Profile editor inputs
    name_input: Entity<InputState>,
    origin_input: Entity<InputState>,
    user_input: Entity<InputState>,
    pass_input: Entity<InputState>,
    accept_invalid_certs: bool,
    password_loaded_for: Option<String>,
    // Local proxy inputs
    lp_host: Entity<InputState>,
    lp_port: Entity<InputState>,
    lp_user: Entity<InputState>,
    lp_pass: Entity<InputState>,
    lp_ca_cert: Entity<InputState>,
    lp_ca_key: Entity<InputState>,
    lp_db_file: Entity<InputState>,
    lp_suffixes: Entity<InputState>,
    lp_force_dump: bool,
    // Status / feedback
    busy: bool,
    error: Option<String>,
    notice: Option<String>,
}

impl EventEmitter<ConnectionModalEvent> for ConnectionModalView {}

impl ConnectionModalView {
    pub fn new(config: AppConfig, initial_local_tab: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let selected_id = config.active_profile_id.clone();
        let active = config
            .profiles
            .iter()
            .find(|p| p.id == selected_id)
            .cloned()
            .unwrap_or_else(|| AppConfig::default().profiles[0].clone());
        // Lazy-load remote password only when opening the remote Profiles tab so local-proxy-only
        // usage never touches credential storage or macOS Keychain.
        let (saved_pw, password_loaded_for) = if initial_local_tab {
            (String::new(), None)
        } else {
            (profiles::load_password(&active.id, config.use_system_keychain), Some(active.id.clone()))
        };

        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("例如：开发机代理")
                .default_value(active.name.clone())
        });
        let origin_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://127.0.0.1:444 或 http://127.0.0.1:7788")
                .default_value(active.origin.clone())
        });
        let user_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("MITM 用户名")
                .default_value(active.username.clone())
        });
        let pass_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("远程代理密码")
                .masked(true)
                .default_value(saved_pw)
        });

        let lp = &config.local_proxy;
        let lp_host = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("127.0.0.1")
                .default_value(lp.host.clone())
        });
        let lp_port = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("7788")
                .default_value(lp.port.to_string())
        });
        let lp_user = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("留空（仅进程内直连管理，关闭 Web /mitm）")
                .default_value(lp.username.clone())
        });
        let lp_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("留空则不开放外部 Web 管理")
                .masked(true)
                .default_value(lp.password.clone())
        });
        let lp_ca_cert = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("CA 证书 PEM 路径")
                .default_value(lp.ca_cert_path.clone())
        });
        let lp_ca_key = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("CA 私钥 PEM 路径")
                .default_value(lp.ca_key_path.clone())
        });
        let lp_db_file = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("SQLite 数据库路径")
                .default_value(lp.db_file.clone())
        });
        let lp_suffixes = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("逗号分隔，如 example.com, api.test.local（可留空后续在面板添加）")
                .default_value(lp.domain_suffixes.clone())
        });

        Self {
            tab: if initial_local_tab {
                ModalTab::LocalProxy
            } else {
                ModalTab::Profiles
            },
            accept_invalid_certs: active.accept_invalid_certs,
            password_loaded_for,
            lp_force_dump: lp.force_dump,
            config,
            selected_id,
            name_input,
            origin_input,
            user_input,
            pass_input,
            lp_host,
            lp_port,
            lp_user,
            lp_pass,
            lp_ca_cert,
            lp_ca_key,
            lp_db_file,
            lp_suffixes,
            busy: false,
            error: None,
            notice: None,
        }
    }

    fn ensure_selected_password_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.password_loaded_for.as_deref() == Some(self.selected_id.as_str()) {
            return;
        }
        let pw = profiles::load_password(&self.selected_id, self.config.use_system_keychain);
        self.pass_input.update(cx, |s, cx| s.set_value(pw, window, cx));
        self.password_loaded_for = Some(self.selected_id.clone());
    }

    fn load_profile_into_inputs(&mut self, profile: &ConnectionProfile, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_id = profile.id.clone();
        self.accept_invalid_certs = profile.accept_invalid_certs;
        let pw = profiles::load_password(&profile.id, self.config.use_system_keychain);
        self.password_loaded_for = Some(profile.id.clone());
        self.name_input
            .update(cx, |s, cx| s.set_value(profile.name.clone(), window, cx));
        self.origin_input
            .update(cx, |s, cx| s.set_value(profile.origin.clone(), window, cx));
        self.user_input
            .update(cx, |s, cx| s.set_value(profile.username.clone(), window, cx));
        self.pass_input.update(cx, |s, cx| s.set_value(pw, window, cx));
        self.error = None;
        self.notice = None;
        cx.notify();
    }

    fn new_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = format!("profile-{}", chrono::Utc::now().timestamp_millis());
        let profile = ConnectionProfile {
            id: id.clone(),
            name: "新代理连接".to_owned(),
            origin: "https://127.0.0.1:444".to_owned(),
            username: "admin".to_owned(),
            accept_invalid_certs: true,
            is_embedded: false,
        };
        self.config.profiles.push(profile.clone());
        self.load_profile_into_inputs(&profile, window, cx);
    }

    fn delete_selected_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.config.profiles.len() <= 1 {
            self.error = Some("至少需要保留一个连接配置".to_owned());
            cx.notify();
            return;
        }
        let removing = self.selected_id.clone();
        profiles::delete_password(&removing, self.config.use_system_keychain);
        self.config.profiles.retain(|p| p.id != removing);
        if self.config.active_profile_id == removing
            && let Some(first) = self.config.profiles.first()
        {
            self.config.active_profile_id = first.id.clone();
        }
        if let Some(next) = self.config.profiles.first().cloned() {
            self.load_profile_into_inputs(&next, window, cx);
        }
        let _ = profiles::save_config(&self.config);
        cx.emit(ConnectionModalEvent::ConfigUpdated(self.config.clone()));
    }

    fn read_profile_draft(&self, cx: &App) -> Result<(ConnectionProfile, String), String> {
        let origin = normalize_origin(self.origin_input.read(cx).value().as_ref())?;
        let name_raw = self.name_input.read(cx).value().trim().to_owned();
        let name = if name_raw.is_empty() { origin.clone() } else { name_raw };
        let username = self.user_input.read(cx).value().trim().to_owned();
        let password = self.pass_input.read(cx).value().to_string();
        Ok((
            ConnectionProfile {
                id: self.selected_id.clone(),
                name,
                origin,
                username,
                accept_invalid_certs: self.accept_invalid_certs,
                is_embedded: false,
            },
            password,
        ))
    }

    fn test_connection(&mut self, cx: &mut Context<Self>) {
        let (profile, password) = match self.read_profile_draft(cx) {
            Ok(v) => v,
            Err(err) => {
                self.error = Some(err);
                cx.notify();
                return;
            }
        };
        let conn = ActiveConnection {
            name: profile.name,
            origin: profile.origin,
            username: profile.username,
            password,
            accept_invalid_certs: profile.accept_invalid_certs,
            embedded: None,
        };
        self.busy = true;
        self.error = None;
        self.notice = Some("正在测试连接…".to_owned());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = crate::runtime::spawn(async move {
                let client = MitmClient::from_connection(&conn)?;
                client.get_settings().await
            })
            .await;

            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(Ok(settings)) => {
                        this.error = None;
                        this.notice = Some(format!(
                            "连接成功！CA: {} · 明文抓取: {}",
                            if settings.ca_available { "可用" } else { "未配置" },
                            if settings.capture_enabled {
                                "已开启"
                            } else {
                                "已关闭"
                            }
                        ));
                    }
                    Ok(Err(err)) => {
                        this.notice = None;
                        this.error = Some(err.to_string());
                    }
                    Err(err) => {
                        this.notice = None;
                        this.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_and_connect(&mut self, cx: &mut Context<Self>) {
        let (profile, password) = match self.read_profile_draft(cx) {
            Ok(v) => v,
            Err(err) => {
                self.error = Some(err);
                cx.notify();
                return;
            }
        };
        if let Some(slot) = self.config.profiles.iter_mut().find(|p| p.id == profile.id) {
            *slot = profile.clone();
        } else {
            self.config.profiles.push(profile.clone());
        }
        self.config.active_profile_id = profile.id.clone();
        if let Err(err) = profiles::save_config(&self.config) {
            self.error = Some(err.to_string());
            cx.notify();
            return;
        }
        let pw_warn = profiles::save_password(&profile.id, &password, self.config.use_system_keychain).err();
        cx.emit(ConnectionModalEvent::ConfigUpdated(self.config.clone()));
        cx.emit(ConnectionModalEvent::Connect(ActiveConnection {
            name: profile.name,
            origin: profile.origin,
            username: profile.username,
            password,
            accept_invalid_certs: profile.accept_invalid_certs,
            embedded: None,
        }));
        if let Some(warn) = pw_warn {
            self.notice = Some(warn);
        }
        cx.emit(ConnectionModalEvent::Close);
    }

    fn read_local_proxy_config(&self, cx: &App) -> Result<LocalProxyConfig, String> {
        let port_str = self.lp_port.read(cx).value().trim().to_owned();
        let port: u16 = port_str
            .parse()
            .map_err(|_| "监听端口必须是 1~65535 的整数".to_owned())?;
        if port == 0 {
            return Err("监听端口不能为 0".to_owned());
        }
        Ok(LocalProxyConfig {
            host: self.lp_host.read(cx).value().trim().to_owned(),
            port,
            username: self.lp_user.read(cx).value().trim().to_owned(),
            password: self.lp_pass.read(cx).value().to_string(),
            ca_cert_path: self.lp_ca_cert.read(cx).value().trim().to_owned(),
            ca_key_path: self.lp_ca_key.read(cx).value().trim().to_owned(),
            db_file: self.lp_db_file.read(cx).value().trim().to_owned(),
            domain_suffixes: self.lp_suffixes.read(cx).value().trim().to_owned(),
            force_dump: self.lp_force_dump,
        })
    }

    fn generate_ca(&mut self, cx: &mut Context<Self>) {
        let cfg = match self.read_local_proxy_config(cx) {
            Ok(c) => c,
            Err(err) => {
                self.error = Some(err);
                cx.notify();
                return;
            }
        };
        let cert_path = PathBuf::from(&cfg.ca_cert_path);
        let key_path = PathBuf::from(&cfg.ca_key_path);
        match local_proxy::generate_local_ca(&cert_path, &key_path) {
            Ok(()) => {
                self.error = None;
                self.notice = Some(format!("已生成本地 MITM CA 证书：{}", cert_path.display()));
            }
            Err(err) => {
                self.notice = None;
                self.error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    fn start_embedded_proxy(&mut self, cx: &mut Context<Self>) {
        let cfg = match self.read_local_proxy_config(cx) {
            Ok(c) => c,
            Err(err) => {
                self.error = Some(err);
                cx.notify();
                return;
            }
        };
        self.config.local_proxy = cfg.clone();
        let _ = profiles::save_config(&self.config);
        cx.emit(ConnectionModalEvent::ConfigUpdated(self.config.clone()));

        match local_proxy::start_local_proxy(&cfg) {
            Ok(conn) => {
                self.error = None;
                self.notice = Some(format!("内置代理已启动并监听 {}", conn.origin));
                cx.emit(ConnectionModalEvent::LocalProxyChanged);
                cx.emit(ConnectionModalEvent::Connect(conn));
                cx.emit(ConnectionModalEvent::Close);
            }
            Err(err) => {
                self.notice = None;
                self.error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    fn stop_embedded_proxy(&mut self, cx: &mut Context<Self>) {
        local_proxy::stop_local_proxy();
        self.error = None;
        self.notice = Some("已停止内置本地代理（如开启了系统代理已自动还原）".to_owned());
        cx.emit(ConnectionModalEvent::LocalProxyChanged);
        cx.notify();
    }

    fn trust_ca(&mut self, cx: &mut Context<Self>) {
        let cert_path = PathBuf::from(self.lp_ca_cert.read(cx).value().trim());
        self.busy = true;
        self.error = None;
        self.notice = Some("正在唤起系统证书信任授权…".to_owned());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move {
                tokio::task::spawn_blocking(move || native_os::trust_ca_certificate(&cert_path))
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}"))?
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(Ok(msg)) => {
                        this.error = None;
                        this.notice = Some(msg);
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.notice = None;
                        this.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_desktop_prefs(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = profiles::save_config(&self.config) {
            self.error = Some(err.to_string());
        } else {
            cx.emit(ConnectionModalEvent::ConfigUpdated(self.config.clone()));
            shell::sync_tray(cx);
        }
        cx.notify();
    }
}

impl Render for ConnectionModalView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let bg = theme.background;
        let muted_fg = theme.muted_foreground;
        let lp_status = local_proxy::status();

        div()
            .flex()
            .flex_col()
            .w(px(760.))
            .max_h(px(620.))
            .bg(bg)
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
                    .px(px(16.))
                    .py(px(12.))
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("连接与内置代理"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(4.))
                                    .child(
                                        Button::new("tab-profiles")
                                            .small()
                                            .label("远程 / 多环境连接")
                                            .when(self.tab == ModalTab::Profiles, |b| b.primary())
                                            .when(self.tab != ModalTab::Profiles, |b| b.ghost())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.tab = ModalTab::Profiles;
                                                this.ensure_selected_password_loaded(window, cx);
                                                this.error = None;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new("tab-local-proxy")
                                            .small()
                                            .label(if lp_status.running {
                                                "内置本地代理 ●"
                                            } else {
                                                "内置本地代理"
                                            })
                                            .when(self.tab == ModalTab::LocalProxy, |b| b.primary())
                                            .when(self.tab != ModalTab::LocalProxy, |b| b.ghost())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.tab = ModalTab::LocalProxy;
                                                this.error = None;
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        Button::new("conn-close")
                            .ghost()
                            .small()
                            .label("×")
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ConnectionModalEvent::Close);
                            })),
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
            .child(match self.tab {
                ModalTab::Profiles => self.render_profiles_tab(cx).into_any_element(),
                ModalTab::LocalProxy => self.render_local_proxy_tab(&lp_status, muted_fg, cx).into_any_element(),
            })
    }
}

impl ConnectionModalView {
    fn render_profiles_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let active_bg = theme.accent;

        div()
            .flex()
            .flex_1()
            .min_h(px(380.))
            .overflow_hidden()
            .child(
                // Left profile list
                div()
                    .w(px(230.))
                    .border_r_1()
                    .border_color(border)
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px(px(12.))
                            .py(px(8.))
                            .border_b_1()
                            .border_color(border)
                            .child(div().text_xs().text_color(muted).child("已保存连接"))
                            .child(
                                Button::new("add-profile")
                                    .xsmall()
                                    .label("+ 新建")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.new_profile(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("profile-list-scroll")
                            .flex_1()
                            .overflow_y_scrollbar()
                            .p(px(6.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .children(self.config.profiles.iter().map(|profile| {
                                let selected = profile.id == self.selected_id;
                                let is_active = profile.id == self.config.active_profile_id;
                                let id = SharedString::from(format!("prof-{}", profile.id));
                                let p_clone = profile.clone();
                                div()
                                    .id(id)
                                    .px(px(10.))
                                    .py(px(8.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .when(selected, |d| d.bg(active_bg))
                                    .hover(|s| s.bg(active_bg.opacity(0.6)))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.load_profile_into_inputs(&p_clone, window, cx);
                                    }))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .truncate()
                                                    .child(profile.name.clone()),
                                            )
                                            .when(is_active, |d| {
                                                d.child(div().text_xs().text_color(theme.success).child("当前"))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .truncate()
                                            .child(profile.origin.clone()),
                                    )
                            })),
                    ),
            )
            .child(
                // Right form
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .p(px(16.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(12.))
                            .child(form_row("配置名称", Input::new(&self.name_input).small()))
                            .child(form_row("服务地址 (Origin)", Input::new(&self.origin_input).small()))
                            .child(form_row("用户名", Input::new(&self.user_input).small()))
                            .child(form_row(
                                match (self.config.use_system_keychain, cfg!(target_os = "windows")) {
                                    (true, true) => "密码（Windows 凭据管理器）",
                                    (true, false) => "密码（系统钥匙串）",
                                    (false, true) => "密码（本地凭据文件）",
                                    (false, false) => "密码（本地 0600 凭据文件）",
                                },
                                Input::new(&self.pass_input).small().mask_toggle(),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .pt(px(4.))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(div().text_sm().child("允许自签 HTTPS 证书"))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child("连接使用 --over-tls 自签证书的远程代理时开启"),
                                            ),
                                    )
                                    .child(
                                        Switch::new("accept-invalid-certs")
                                            .checked(self.accept_invalid_certs)
                                            .on_change(cx.listener(|this, checked, _, cx| {
                                                this.accept_invalid_certs = *checked;
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(pref_switch_row(
                                "pref-use-keychain",
                                if cfg!(target_os = "windows") {
                                    "使用 Windows 凭据管理器保存远程密码"
                                } else {
                                    "使用系统钥匙串保存远程密码"
                                },
                                if cfg!(target_os = "windows") {
                                    "关闭时保存在当前用户 AppData 下的本地凭据文件"
                                } else {
                                    "关闭时保存在本机 0600 仅当前用户可读文件（重新编译未签名版不弹 macOS 钥匙串授权）"
                                },
                                self.config.use_system_keychain,
                                muted,
                                cx.listener(|this, checked, window, cx| {
                                    this.config.use_system_keychain = *checked;
                                    this.password_loaded_for = None;
                                    this.ensure_selected_password_loaded(window, cx);
                                    this.save_desktop_prefs(cx);
                                }),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .pt(px(12.))
                            .border_t_1()
                            .border_color(border)
                            .child(
                                Button::new("delete-profile")
                                    .danger()
                                    .ghost()
                                    .small()
                                    .label("删除此配置")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.delete_selected_profile(window, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .child(
                                        Button::new("test-conn")
                                            .small()
                                            .label(if self.busy { "测试中…" } else { "测试连接" })
                                            .loading(self.busy)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.test_connection(cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("save-connect")
                                            .primary()
                                            .small()
                                            .label("保存并连接")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.save_and_connect(cx);
                                            })),
                                    ),
                            ),
                    ),
            )
    }

    fn render_local_proxy_tab(
        &self, status: &local_proxy::LocalProxyStatus, muted: gpui::Hsla, cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let cert_exists = std::path::Path::new(self.lp_ca_cert.read(cx).value().trim()).exists();

        div()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .id("local-proxy-scroll")
                    .flex_1()
                    .overflow_y_scrollbar()
                    .p(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div()
                            .p(px(10.))
                            .rounded(px(6.))
                            .bg(theme.secondary)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(div().text_sm().font_weight(gpui::FontWeight::MEDIUM).child(
                                        if status.running {
                                            format!("内置 rust_http_proxy 运行中 · {}", status.listen_addr)
                                        } else {
                                            "内置 rust_http_proxy 未启动".to_owned()
                                        },
                                    ))
                                    .child(div().text_xs().text_color(muted).child(
                                        if status.running {
                                            format!("代理地址：{}（进程内零 HTTP 内存直连管理，代理端口供流量转发）", status.origin)
                                        } else {
                                            "进程内直接启动 rust_http_proxy，桌面端通过内存通道直连管理（不走 loopback HTTP/SSE）".to_owned()
                                        },
                                    )),
                            )
                            .child(if status.running {
                                div()
                                    .flex()
                                    .gap(px(6.))
                                    .child(
                                        Button::new("reconnect-lp")
                                            .small()
                                            .primary()
                                            .label("切换到此代理")
                                            .on_click(cx.listener(|_, _, _, cx| {
                                                if let Some(conn) = local_proxy::active_connection() {
                                                    cx.emit(ConnectionModalEvent::Connect(conn));
                                                    cx.emit(ConnectionModalEvent::Close);
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new("stop-lp")
                                            .danger()
                                            .small()
                                            .label("停止内置代理")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.stop_embedded_proxy(cx);
                                            })),
                                    )
                                    .into_any_element()
                            } else {
                                Button::new("start-lp")
                                    .primary()
                                    .small()
                                    .label("启动并直连")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_embedded_proxy(cx);
                                    }))
                                    .into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(10.))
                            .child(div().flex_1().child(form_row("监听 IP", Input::new(&self.lp_host).small())))
                            .child(div().w(px(140.)).child(form_row("端口", Input::new(&self.lp_port).small()))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(10.))
                            .child(div().flex_1().child(form_row("Web /mitm 用户名（可选）", Input::new(&self.lp_user).small())))
                            .child(div().flex_1().child(form_row("Web /mitm 密码（可选）", Input::new(&self.lp_pass).small().mask_toggle()))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap(px(8.))
                            .child(div().flex_1().child(form_row("CA 证书路径 (PEM)", Input::new(&self.lp_ca_cert).small())))
                            .child(
                                Button::new("gen-ca")
                                    .small()
                                    .label(if cert_exists { "重新生成 CA" } else { "生成本地 CA" })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.generate_ca(cx);
                                    })),
                            )
                            .child(
                                Button::new("trust-ca")
                                    .small()
                                    .primary()
                                    .loading(self.busy)
                                    .label("一键信任 CA")
                                    .tooltip("将本地 MITM CA 安装到当前用户系统信任库")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.trust_ca(cx);
                                    })),
                            ),
                    )
                    .child(form_row("CA 私钥路径 (PEM)", Input::new(&self.lp_ca_key).small()))
                    .child(form_row("SQLite 数据库路径", Input::new(&self.lp_db_file).small()))
                    .child(form_row("启动参数默认域名后缀（可选）", Input::new(&self.lp_suffixes).small()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .pt(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_sm().child("启动时强制开启明文抓取 (--mitm-dump)"))
                                    .child(div().text_xs().text_color(muted).child("不勾选时可在顶部工具栏随时开关明文抓取")),
                            )
                            .child(
                                Switch::new("lp-force-dump")
                                    .checked(self.lp_force_dump)
                                    .on_change(cx.listener(|this, checked, _, cx| {
                                        this.lp_force_dump = *checked;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        // Native desktop residency & OS integration settings
                        div()
                            .p(px(12.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(border)
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("原生桌面常驻与系统集成"),
                            )
                            .child(pref_switch_row(
                                "pref-sys-proxy",
                                "接管操作系统 HTTP/HTTPS 代理",
                                "开启后自动保存原代理配置，停止代理或退出应用时自动还原防断网",
                                system_proxy::is_enabled(),
                                muted,
                                cx.listener(|this, _, _, cx| {
                                    match shell::toggle_system_proxy(None) {
                                        Ok(true) => {
                                            this.error = None;
                                            this.notice = Some("已接管系统代理".to_owned());
                                        }
                                        Ok(false) => {
                                            this.error = None;
                                            this.notice = Some("已还原系统代理设置".to_owned());
                                        }
                                        Err(err) => {
                                            this.notice = None;
                                            this.error = Some(err.to_string());
                                        }
                                    }
                                    cx.emit(ConnectionModalEvent::LocalProxyChanged);
                                    cx.notify();
                                }),
                            ))
                            .child(pref_switch_row(
                                "pref-autostart-lp",
                                "打开应用时自动启动内置代理",
                                "无需每次手动点击启动，启动即可直接抓包",
                                self.config.auto_start_local_proxy,
                                muted,
                                cx.listener(|this, checked, _, cx| {
                                    this.config.auto_start_local_proxy = *checked;
                                    this.save_desktop_prefs(cx);
                                }),
                            ))
                            .child(pref_switch_row(
                                "pref-close-tray",
                                if cfg!(target_os = "windows") {
                                    "关闭窗口时驻留系统托盘"
                                } else {
                                    "关闭窗口时驻留菜单栏 / 系统托盘"
                                },
                                "点击窗口关闭按钮不退出程序，代理持续在后台运行",
                                self.config.close_to_tray,
                                muted,
                                cx.listener(|this, checked, _, cx| {
                                    this.config.close_to_tray = *checked;
                                    this.save_desktop_prefs(cx);
                                }),
                            ))
                            .children(cfg!(target_os = "macos").then(|| {
                                pref_switch_row(
                                    "pref-hide-dock",
                                    "隐藏窗口时隐藏 Dock 图标（macOS）",
                                    "仅保留顶部菜单栏图标，点击图标可随时重新唤起主窗口",
                                    self.config.hide_dock_when_closed,
                                    muted,
                                    cx.listener(|this, checked, _, cx| {
                                        this.config.hide_dock_when_closed = *checked;
                                        this.save_desktop_prefs(cx);
                                    }),
                                )
                            }))
                            .child(pref_switch_row(
                                "pref-login-autostart",
                                if cfg!(target_os = "windows") {
                                    "登录系统时自动启动（静默驻留系统托盘）"
                                } else {
                                    "登录系统时自动启动（静默驻留菜单栏）"
                                },
                                "macOS 写入用户级 LaunchAgent，Windows 写入当前用户 Run 注册表",
                                native_os::is_autostart_enabled(),
                                muted,
                                cx.listener(|this, checked, _, cx| {
                                    match native_os::set_autostart(*checked) {
                                        Ok(()) => {
                                            this.error = None;
                                            this.notice = Some(if *checked {
                                                "已开启登录时静默自启".to_owned()
                                            } else {
                                                "已关闭登录时自启".to_owned()
                                            });
                                        }
                                        Err(err) => {
                                            this.notice = None;
                                            this.error = Some(err.to_string());
                                        }
                                    }
                                    shell::sync_tray(cx);
                                    cx.notify();
                                }),
                            )),
                    ),
            )
    }
}

fn form_row(label: &str, control: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(label.to_owned()),
        )
        .child(control)
}

fn pref_switch_row(
    id: &'static str, title: &str, subtitle: &str, checked: bool, muted: gpui::Hsla,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(title.to_owned()),
                )
                .child(div().text_xs().text_color(muted).child(subtitle.to_owned())),
        )
        .child(Switch::new(id).small().checked(checked).on_change(on_change))
}
