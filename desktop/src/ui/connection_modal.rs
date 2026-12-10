use std::path::PathBuf;

use gpui::{
    App, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, Orientation, ParentElement as _, Render, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::ActiveTheme as _;
use gpui_component::Disableable as _;
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;

use crate::client::MitmClient;
use crate::local_proxy::{self, LocalProxyStatus};
use crate::native_os;
use crate::profiles::{
    self, ActiveConnection, AppConfig, ConnectionProfile, LocalProxyConfig, normalize_origin,
    validate_forward_bypass_url,
};
use crate::ui::scaled::{modal_max_size, rpx};
use crate::ui::{a11y_heading, a11y_text, form_row, status_colors};

#[derive(Clone, Debug)]
pub enum ConnectionModalEvent {
    Close,
    Connect(ActiveConnection),
    ConfigUpdated(AppConfig),
    LocalProxyChanged,
    CaTrustChanged,
    OpenPreferences,
}

#[derive(Clone, PartialEq, Eq)]
enum Selection {
    Local,
    Profile(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BusyAction {
    RestartLocal,
    TrustLocalCa,
    TestRemote,
    TrustRemoteCa,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NoticeTone {
    Success,
    Warning,
}

pub struct ConnectionModalView {
    focus_handle: FocusHandle,
    config: AppConfig,
    selection: Selection,
    /// Whether the main window is currently attached to the embedded proxy.
    connected_embedded: bool,
    /// Known CA availability for the currently active remote connection (passed from main window).
    active_remote_ca_available: Option<bool>,
    /// Known OS CA trust status for the currently active remote connection (passed from main window).
    active_remote_ca_trusted: Option<bool>,
    /// Known or probed CA availability for the currently selected remote profile draft.
    remote_ca_available: Option<bool>,
    /// Known or probed OS CA trust status for the currently selected remote profile draft.
    remote_ca_trusted: Option<bool>,
    checking_remote_ca: bool,
    remote_ca_check_seq: u64,
    /// Probed OS CA trust status for the local embedded proxy's configured CA cert file.
    local_ca_trusted: Option<bool>,
    checking_local_ca: bool,
    local_ca_check_seq: u64,
    // Remote connection editor
    name_input: Entity<InputState>,
    origin_input: Entity<InputState>,
    user_input: Entity<InputState>,
    pass_input: Entity<InputState>,
    accept_invalid_certs: bool,
    confirm_delete_profile: bool,
    // Embedded proxy editor
    lp_host: Entity<InputState>,
    lp_port: Entity<InputState>,
    lp_user: Entity<InputState>,
    lp_pass: Entity<InputState>,
    lp_ca_cert: Entity<InputState>,
    lp_ca_key: Entity<InputState>,
    lp_db_file: Entity<InputState>,
    lp_forward_bypass_url: Entity<InputState>,
    show_advanced: bool,
    // Status / feedback
    busy: Option<BusyAction>,
    error: Option<String>,
    notice: Option<(NoticeTone, String)>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ConnectionModalEvent> for ConnectionModalView {}

impl Focusable for ConnectionModalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn text_input(
    window: &mut Window, cx: &mut Context<ConnectionModalView>, placeholder: &'static str, value: String,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value)
    })
}

impl ConnectionModalView {
    pub fn new(
        config: AppConfig, connected_embedded: bool, active_ca_available: Option<bool>,
        active_ca_trusted: Option<bool>, force_local: bool, window: &mut Window, cx: &mut Context<Self>,
    ) -> Self {
        let name_input = text_input(window, cx, "例如：开发机", String::new());
        let origin_input = text_input(window, cx, "https://127.0.0.1:444 或 http://127.0.0.1:7788", String::new());
        let user_input = text_input(window, cx, "MITM 管理用户名", String::new());
        let pass_input = cx.new(|cx| InputState::new(window, cx).placeholder("MITM 管理密码").masked(true));

        let lp = config.local_proxy.clone();
        let lp_host = text_input(window, cx, "127.0.0.1", lp.host);
        let lp_port = text_input(window, cx, "7788", lp.port.to_string());
        let lp_user = text_input(window, cx, "留空则关闭 Web 管理面板", lp.username);
        let lp_pass = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("留空则关闭 Web 管理面板")
                .masked(true)
                .default_value(lp.password)
        });
        let lp_ca_cert = text_input(window, cx, "CA 证书 PEM 路径", lp.ca_cert_path);
        let lp_ca_key = text_input(window, cx, "CA 私钥 PEM 路径", lp.ca_key_path);
        let lp_db_file = text_input(window, cx, "SQLite 数据库路径", lp.db_file);
        let lp_forward_bypass_url = text_input(
            window,
            cx,
            "留空直连，如 http://127.0.0.1:7890 或 https://user:pass@proxy.example.com:8443",
            lp.forward_bypass_url,
        );

        // Re-render on edits so the "needs restart" hint and CA status stay current.
        let mut subs: Vec<Subscription> = [
            &lp_host,
            &lp_port,
            &lp_user,
            &lp_pass,
            &lp_ca_key,
            &lp_db_file,
            &lp_forward_bypass_url,
        ]
        .into_iter()
        .map(|input| {
            cx.subscribe(input, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            })
        })
        .collect();

        subs.push(cx.subscribe(&lp_ca_cert, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.check_local_ca_trust(false, cx);
            }
        }));

        // Editing remote connection target/credentials invalidates previously probed CA state.
        for input in [&origin_input, &user_input, &pass_input] {
            subs.push(cx.subscribe(input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change)
                    && (this.remote_ca_available.is_some()
                        || this.remote_ca_trusted.is_some()
                        || this.checking_remote_ca)
                {
                    this.invalidate_remote_ca_state();
                    cx.notify();
                }
            }));
        }

        let selection = if force_local || connected_embedded {
            Selection::Local
        } else {
            Selection::Profile(config.active_profile_id.clone())
        };
        let active_remote_ca_available = (!connected_embedded).then_some(active_ca_available).flatten();
        let active_remote_ca_trusted = (!connected_embedded).then_some(active_ca_trusted).flatten();

        let mut this = Self {
            focus_handle: cx.focus_handle(),
            config,
            selection: Selection::Local,
            connected_embedded,
            active_remote_ca_available,
            active_remote_ca_trusted,
            remote_ca_available: None,
            remote_ca_trusted: None,
            checking_remote_ca: false,
            remote_ca_check_seq: 0,
            local_ca_trusted: None,
            checking_local_ca: false,
            local_ca_check_seq: 0,
            name_input,
            origin_input,
            user_input,
            pass_input,
            accept_invalid_certs: true,
            confirm_delete_profile: false,
            lp_host,
            lp_port,
            lp_user,
            lp_pass,
            lp_ca_cert,
            lp_ca_key,
            lp_db_file,
            lp_forward_bypass_url,
            show_advanced: false,
            busy: None,
            error: None,
            notice: None,
            _subs: subs,
        };
        this.check_local_ca_trust(false, cx);
        // Load the remote password lazily so local-only usage never touches the OS credential store.
        if let Selection::Profile(id) = selection {
            this.select_profile(&id, window, cx);
        }
        this
    }

    fn invalidate_remote_ca_state(&mut self) {
        self.remote_ca_available = None;
        self.remote_ca_trusted = None;
        self.checking_remote_ca = false;
        self.remote_ca_check_seq += 1;
    }

    fn clear_feedback(&mut self) {
        self.error = None;
        self.notice = None;
        self.confirm_delete_profile = false;
    }

    fn select_local(&mut self, cx: &mut Context<Self>) {
        self.selection = Selection::Local;
        self.clear_feedback();
        self.check_local_ca_trust(false, cx);
        cx.notify();
    }

    fn select_profile(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.select_profile_with_probe(id, true, window, cx);
    }

    fn select_profile_with_probe(&mut self, id: &str, auto_probe: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.config.profiles.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        let password = profiles::load_password(&profile.id, self.config.use_system_keychain);
        self.selection = Selection::Profile(profile.id.clone());
        self.accept_invalid_certs = profile.accept_invalid_certs;
        self.name_input
            .update(cx, |s, cx| s.set_value(profile.name.clone(), window, cx));
        self.origin_input
            .update(cx, |s, cx| s.set_value(profile.origin.clone(), window, cx));
        self.user_input
            .update(cx, |s, cx| s.set_value(profile.username.clone(), window, cx));
        self.pass_input.update(cx, |s, cx| s.set_value(password, window, cx));
        // Set after `set_value` so the InputEvent::Change subscriptions do not clear it immediately.
        self.remote_ca_check_seq += 1;
        self.checking_remote_ca = false;
        let is_active_remote = !self.connected_embedded && profile.id == self.config.active_profile_id;
        self.remote_ca_available = if is_active_remote {
            self.active_remote_ca_available
        } else {
            None
        };
        self.remote_ca_trusted = if is_active_remote {
            self.active_remote_ca_trusted
        } else {
            None
        };
        self.clear_feedback();
        if auto_probe
            && (self.remote_ca_available.is_none()
                || (self.remote_ca_available == Some(true) && self.remote_ca_trusted.is_none()))
        {
            self.probe_remote_ca_trust(true, cx);
        } else {
            cx.notify();
        }
    }

    fn selected_profile_id(&self) -> Option<&str> {
        match &self.selection {
            Selection::Profile(id) => Some(id),
            Selection::Local => None,
        }
    }

    fn new_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = ConnectionProfile {
            id: format!("profile-{}", chrono::Utc::now().timestamp_millis()),
            name: "新远程连接".to_owned(),
            origin: "https://127.0.0.1:444".to_owned(),
            username: "admin".to_owned(),
            accept_invalid_certs: true,
            is_embedded: false,
        };
        let id = profile.id.clone();
        self.config.profiles.push(profile);
        self.select_profile_with_probe(&id, false, window, cx);
    }

    fn delete_selected_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(removing) = self.selected_profile_id().map(str::to_owned) else {
            return;
        };
        profiles::delete_password(&removing, self.config.use_system_keychain);
        self.config.profiles.retain(|p| p.id != removing);
        if self.config.active_profile_id == removing {
            self.config.active_profile_id = self
                .config
                .profiles
                .first()
                .map(|profile| profile.id.clone())
                .unwrap_or_default();
        }
        if let Err(err) = profiles::save_config(&self.config) {
            self.error = Some(err.to_string());
        }
        cx.emit(ConnectionModalEvent::ConfigUpdated(self.config.clone()));
        if let Some(next) = self.config.profiles.first().map(|p| p.id.clone()) {
            self.select_profile(&next, window, cx);
        } else {
            self.select_local(cx);
        }
    }

    fn read_profile_draft(&self, cx: &App) -> Result<(ConnectionProfile, String), String> {
        let id = self
            .selected_profile_id()
            .ok_or_else(|| "请先选择一个远程连接".to_owned())?;
        let origin = normalize_origin(self.origin_input.read(cx).value().as_ref())?;
        let name_raw = self.name_input.read(cx).value().trim().to_owned();
        let name = if name_raw.is_empty() { origin.clone() } else { name_raw };
        Ok((
            ConnectionProfile {
                id: id.to_owned(),
                name,
                origin,
                username: self.user_input.read(cx).value().trim().to_owned(),
                accept_invalid_certs: self.accept_invalid_certs,
                is_embedded: false,
            },
            self.pass_input.read(cx).value().to_string(),
        ))
    }

    fn check_local_ca_trust(&mut self, notify: bool, cx: &mut Context<Self>) {
        let cert_path = PathBuf::from(self.lp_ca_cert.read(cx).value().trim());
        self.local_ca_check_seq += 1;
        let seq = self.local_ca_check_seq;
        if !cert_path.is_file() {
            self.local_ca_trusted = None;
            self.checking_local_ca = false;
            if notify {
                self.error = None;
                self.notice = Some((NoticeTone::Warning, "本地 CA 证书文件不存在，请先点击「生成 CA」".to_owned()));
            }
            cx.notify();
            return;
        }
        self.checking_local_ca = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move {
                tokio::task::spawn_blocking(move || native_os::is_ca_certificate_trusted(&cert_path))
                    .await
                    .ok()
                    .flatten()
            })
            .await;

            let _ = this.update(cx, |this, cx| {
                if this.local_ca_check_seq != seq {
                    return;
                }
                this.checking_local_ca = false;
                let trusted = res.ok().flatten();
                this.local_ca_trusted = trusted;
                if notify {
                    this.error = None;
                    this.notice = Some(match trusted {
                        Some(true) => (NoticeTone::Success, "本地内置代理 CA 已被本机系统信任".to_owned()),
                        Some(false) => (
                            NoticeTone::Warning,
                            "本地内置代理 CA 尚未被本机系统信任，请点击「信任 CA」安装到系统".to_owned(),
                        ),
                        None => {
                            (NoticeTone::Warning, "当前平台暂不支持自动检查 CA 信任状态，或证书文件格式无效".to_owned())
                        }
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn probe_remote_ca_trust(&mut self, silent: bool, cx: &mut Context<Self>) {
        let (profile, password) = match self.read_profile_draft(cx) {
            Ok(v) => v,
            Err(err) => {
                if !silent {
                    self.notice = None;
                    self.error = Some(err);
                    cx.notify();
                }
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
        self.remote_ca_check_seq += 1;
        let seq = self.remote_ca_check_seq;
        self.checking_remote_ca = true;
        if !silent {
            self.error = None;
            self.notice = Some((NoticeTone::Success, "正在检查远程代理 CA 及本机系统信任状态…".to_owned()));
        }
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move {
                let client = MitmClient::from_connection(&conn)?;
                let settings = client.get_settings().await?;
                let trusted = if settings.ca_available {
                    let pem = client.download_ca_pem_string().await?;
                    tokio::task::spawn_blocking(move || native_os::is_ca_pem_trusted(&pem))
                        .await
                        .ok()
                        .flatten()
                } else {
                    None
                };
                Ok::<_, anyhow::Error>((settings.ca_available, trusted))
            })
            .await;

            let _ = this.update(cx, |this, cx| {
                if this.remote_ca_check_seq != seq {
                    return;
                }
                this.checking_remote_ca = false;
                match res {
                    Ok(Ok((ca_available, trusted))) => {
                        this.remote_ca_available = Some(ca_available);
                        this.remote_ca_trusted = if ca_available { trusted } else { None };
                        if !silent {
                            this.error = None;
                            this.notice = Some(if !ca_available {
                                (NoticeTone::Warning, "远程服务端未配置 MITM CA，无法进行 HTTPS 解密".to_owned())
                            } else {
                                match trusted {
                                    Some(true) => (NoticeTone::Success, "远程代理 CA 已被本机系统信任".to_owned()),
                                    Some(false) => (
                                        NoticeTone::Warning,
                                        "远程代理 CA 尚未被本机系统信任，请点击「信任远程 CA」安装到系统".to_owned(),
                                    ),
                                    None => (
                                        NoticeTone::Success,
                                        "远程服务端已配置 MITM CA（当前平台暂不支持自动检查系统信任状态）".to_owned(),
                                    ),
                                }
                            });
                        }
                    }
                    Ok(Err(err)) | Err(err) => {
                        if !silent {
                            this.notice = None;
                            this.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn test_connection(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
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
        self.busy = Some(BusyAction::TestRemote);
        self.remote_ca_check_seq += 1;
        let seq = self.remote_ca_check_seq;
        self.checking_remote_ca = false;
        self.error = None;
        self.notice = Some((NoticeTone::Success, "正在测试连接…".to_owned()));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = crate::runtime::spawn(async move {
                let client = MitmClient::from_connection(&conn)?;
                let settings = client.get_settings().await?;
                let trusted = if settings.ca_available {
                    match client.download_ca_pem_string().await {
                        Ok(pem) => tokio::task::spawn_blocking(move || native_os::is_ca_pem_trusted(&pem))
                            .await
                            .ok()
                            .flatten(),
                        Err(_) => None,
                    }
                } else {
                    None
                };
                Ok::<_, anyhow::Error>((settings, trusted))
            })
            .await;

            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(Ok((settings, trusted))) => {
                        if this.remote_ca_check_seq == seq {
                            this.remote_ca_available = Some(settings.ca_available);
                            this.remote_ca_trusted = if settings.ca_available { trusted } else { None };
                        }
                        this.error = None;
                        let capture_label = if settings.capture_enabled {
                            "已开启"
                        } else {
                            "已关闭"
                        };
                        if settings.ca_available {
                            let (tone, trust_hint) = match trusted {
                                Some(true) => (NoticeTone::Success, "（本机已信任）"),
                                Some(false) => (NoticeTone::Warning, "（本机未信任，请点击「信任远程 CA」）"),
                                None => (NoticeTone::Success, ""),
                            };
                            this.notice = Some((
                                tone,
                                format!("连接成功！CA: 可用{trust_hint} · 明文抓取: {capture_label}"),
                            ));
                        } else {
                            this.notice = Some((
                                NoticeTone::Warning,
                                format!(
                                    "连接成功，但服务端未配置 MITM CA，无法进行 HTTPS 解密（需配置 --mitm-ca-cert 与 --mitm-ca-key 后重启）· 明文抓取: {capture_label}"
                                ),
                            ));
                        }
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

    fn trust_remote_ca(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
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
        self.busy = Some(BusyAction::TrustRemoteCa);
        self.remote_ca_check_seq += 1;
        let seq = self.remote_ca_check_seq;
        self.checking_remote_ca = false;
        self.error = None;
        self.notice = Some((NoticeTone::Success, "正在从远程服务拉取 CA 并唤起系统信任授权…".to_owned()));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = crate::runtime::spawn(async move {
                let client = MitmClient::from_connection(&conn)?;
                let pem = client.download_ca_pem_string().await?;
                tokio::task::spawn_blocking(move || {
                    let msg = native_os::trust_ca_pem(&pem)?;
                    let trusted = native_os::is_ca_pem_trusted(&pem).or(Some(true));
                    Ok::<_, anyhow::Error>((msg, trusted))
                })
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?
            })
            .await;

            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(Ok((msg, trusted))) => {
                        if this.remote_ca_check_seq == seq {
                            this.remote_ca_available = Some(true);
                            this.remote_ca_trusted = trusted;
                        }
                        this.error = None;
                        this.notice = Some((NoticeTone::Success, msg));
                        cx.emit(ConnectionModalEvent::CaTrustChanged);
                    }
                    Ok(Err(err)) | Err(err) => {
                        let msg = err.to_string();
                        if msg.contains("未配置 MITM CA") && this.remote_ca_check_seq == seq {
                            this.remote_ca_available = Some(false);
                            this.remote_ca_trusted = None;
                        }
                        this.notice = None;
                        this.error = Some(msg);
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
        self.config.use_local_proxy = false;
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
            // Keep the dialog open so the credential-store warning is actually seen.
            self.connected_embedded = false;
            self.notice = None;
            self.error = Some(warn);
            cx.notify();
            return;
        }
        cx.emit(ConnectionModalEvent::Close);
    }

    fn read_local_proxy_config(&self, cx: &App) -> Result<LocalProxyConfig, String> {
        let port: u16 = self
            .lp_port
            .read(cx)
            .value()
            .trim()
            .parse()
            .map_err(|_| "监听端口必须是 1~65535 的整数".to_owned())?;
        if port == 0 {
            return Err("监听端口不能为 0".to_owned());
        }
        let forward_bypass_url = validate_forward_bypass_url(self.lp_forward_bypass_url.read(cx).value().as_ref())?;
        Ok(LocalProxyConfig {
            host: self.lp_host.read(cx).value().trim().to_owned(),
            port,
            username: self.lp_user.read(cx).value().trim().to_owned(),
            password: self.lp_pass.read(cx).value().to_string(),
            ca_cert_path: self.lp_ca_cert.read(cx).value().trim().to_owned(),
            ca_key_path: self.lp_ca_key.read(cx).value().trim().to_owned(),
            db_file: self.lp_db_file.read(cx).value().trim().to_owned(),
            forward_bypass_url,
        })
    }

    /// Persist the embedded proxy draft. Returns the saved config on success.
    fn save_local_config(&mut self, cx: &mut Context<Self>) -> Option<LocalProxyConfig> {
        let cfg = match self.read_local_proxy_config(cx) {
            Ok(c) => c,
            Err(err) => {
                self.notice = None;
                self.error = Some(err);
                cx.notify();
                return None;
            }
        };
        self.config.local_proxy = cfg.clone();
        if let Err(err) = profiles::save_config(&self.config) {
            self.notice = None;
            self.error = Some(err.to_string());
            cx.notify();
            return None;
        }
        cx.emit(ConnectionModalEvent::ConfigUpdated(self.config.clone()));
        Some(cfg)
    }

    fn restart_local(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(cfg) = self.save_local_config(cx) else {
            return;
        };
        self.busy = Some(BusyAction::RestartLocal);
        self.error = None;
        self.notice = Some((NoticeTone::Success, "正在重启内置代理…".to_owned()));
        cx.notify();

        let enable_system_proxy = self.config.system_proxy_enabled;
        cx.spawn(async move |this, cx| {
            let result = crate::runtime::spawn(local_proxy::restart_local_proxy(cfg, enable_system_proxy)).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(Ok(conn)) => {
                        this.error = None;
                        this.notice =
                            Some((NoticeTone::Success, format!("内置代理已按新配置重启，监听 {}", conn.origin)));
                        cx.emit(ConnectionModalEvent::LocalProxyChanged);
                        if this.connected_embedded || this.config.use_local_proxy {
                            cx.emit(ConnectionModalEvent::Connect(conn));
                        }
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.notice = None;
                        this.error = Some(err.to_string());
                        cx.emit(ConnectionModalEvent::LocalProxyChanged);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn switch_to_local(&mut self, cx: &mut Context<Self>) {
        if let Some(conn) = local_proxy::active_connection() {
            self.config.use_local_proxy = true;
            if let Err(err) = profiles::save_config(&self.config) {
                self.error = Some(err.to_string());
            }
            cx.emit(ConnectionModalEvent::ConfigUpdated(self.config.clone()));
            cx.emit(ConnectionModalEvent::Connect(conn));
            cx.emit(ConnectionModalEvent::Close);
        }
    }

    fn generate_ca(&mut self, cx: &mut Context<Self>) {
        let cert_path = PathBuf::from(self.lp_ca_cert.read(cx).value().trim());
        let key_path = PathBuf::from(self.lp_ca_key.read(cx).value().trim());
        match local_proxy::generate_local_ca(&cert_path, &key_path) {
            Ok(()) => {
                self.error = None;
                self.notice = Some((
                    NoticeTone::Success,
                    if local_proxy::status().running {
                        format!("已生成新的 CA：{}。需重启内置代理并重新信任 CA 后生效", cert_path.display())
                    } else {
                        format!("已生成新的 CA：{}。请点击「信任 CA」安装到系统", cert_path.display())
                    },
                ));
                self.check_local_ca_trust(false, cx);
                cx.emit(ConnectionModalEvent::CaTrustChanged);
            }
            Err(err) => {
                self.notice = None;
                self.error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    fn trust_ca(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let cert_path = PathBuf::from(self.lp_ca_cert.read(cx).value().trim());
        self.busy = Some(BusyAction::TrustLocalCa);
        self.local_ca_check_seq += 1;
        let seq = self.local_ca_check_seq;
        self.checking_local_ca = false;
        self.error = None;
        self.notice = Some((NoticeTone::Success, "正在唤起系统证书信任授权…".to_owned()));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move {
                tokio::task::spawn_blocking(move || {
                    let msg = native_os::trust_ca_certificate(&cert_path)?;
                    let trusted = native_os::is_ca_certificate_trusted(&cert_path).or(Some(true));
                    Ok::<_, anyhow::Error>((msg, trusted))
                })
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match res {
                    Ok(Ok((msg, trusted))) => {
                        if this.local_ca_check_seq == seq {
                            this.local_ca_trusted = trusted;
                        }
                        this.error = None;
                        this.notice = Some((NoticeTone::Success, msg));
                        cx.emit(ConnectionModalEvent::CaTrustChanged);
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
}

fn needs_restart(draft: &LocalProxyConfig) -> bool {
    local_proxy::running_config().is_some_and(|running| &running != draft)
}

impl Render for ConnectionModalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let lp_status = local_proxy::status();
        let max_size = modal_max_size(window);

        div()
            .id("connection-modal")
            .role(Role::Dialog)
            .aria_label("连接管理")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(ConnectionModalEvent::Close);
                }
            }))
            .flex()
            .flex_col()
            .w(rpx(820.))
            .h(rpx(600.))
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
                            .items_center()
                            .gap(px(10.))
                            .child(
                                a11y_heading("conn-title", 1, "连接")
                                    .flex_none()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::SEMIBOLD),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(a11y_text("conn-subtitle", "选择主窗口要查看和管理的代理")),
                            ),
                    )
                    .child(
                        Button::new("conn-close")
                            .ghost()
                            .small()
                            .label("×")
                            .accessibility_label("关闭连接管理")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ConnectionModalEvent::Close))),
                    ),
            )
            .when_some(self.error.clone(), |el, err| {
                el.child(
                    div()
                        .id("conn-error")
                        .role(Role::Alert)
                        .px(px(16.))
                        .py(px(8.))
                        .bg(theme.danger.opacity(0.15))
                        .text_color(theme.danger)
                        .text_sm()
                        .child(a11y_text("conn-error-text", err)),
                )
            })
            .when_some(self.notice.clone(), |el, (tone, msg)| {
                let (bg, fg) = match tone {
                    NoticeTone::Success => (theme.success.opacity(0.15), theme.success),
                    NoticeTone::Warning => status_colors(Some(400), theme.is_dark()),
                };
                el.child(
                    div()
                        .id("conn-notice")
                        .role(Role::Status)
                        .px(px(16.))
                        .py(px(8.))
                        .bg(bg)
                        .text_color(fg)
                        .text_sm()
                        .child(a11y_text("conn-notice-text", msg)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_sidebar(&lp_status, cx))
                    .child(match self.selection {
                        Selection::Local => self.render_local_pane(&lp_status, cx).into_any_element(),
                        Selection::Profile(_) => self.render_profile_pane(cx).into_any_element(),
                    }),
            )
    }
}

impl ConnectionModalView {
    fn render_sidebar(&self, lp_status: &LocalProxyStatus, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let active_bg = theme.accent;
        let success = theme.success;
        let local_selected = self.selection == Selection::Local;

        let local_label = format!(
            "内置代理{} · {}",
            if self.connected_embedded {
                "（当前连接）"
            } else {
                ""
            },
            if lp_status.running {
                format!("运行中 {}", lp_status.listen_addr)
            } else {
                "未启动".to_owned()
            }
        );

        div()
            .id("conn-sidebar")
            .role(Role::Navigation)
            .aria_label("连接列表")
            .w(rpx(240.))
            .flex_shrink_0()
            .border_r_1()
            .border_color(border)
            .flex()
            .flex_col()
            .child(
                a11y_heading("conn-local-heading", 2, "本机")
                    .px(px(12.))
                    .pt(px(10.))
                    .pb(px(4.))
                    .text_xs()
                    .text_color(muted),
            )
            .child(
                div()
                    .id("conn-local-tablist")
                    .role(Role::TabList)
                    .aria_orientation(Orientation::Vertical)
                    .aria_label("本机代理")
                    .px(px(6.))
                    .child(
                        list_item("conn-item-local", local_selected, local_label, active_bg)
                            .on_click(cx.listener(|this, _, _, cx| this.select_local(cx)))
                            .child(item_title("内置代理", self.connected_embedded, success))
                            .child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .when(lp_status.running, |d| {
                                        d.text_color(success)
                                            .child(format!("● 运行中 · {}", lp_status.listen_addr))
                                    })
                                    .when(!lp_status.running, |d| d.text_color(muted).child("○ 未启动")),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(12.))
                    .pt(px(12.))
                    .pb(px(4.))
                    .child(
                        a11y_heading("conn-remote-heading", 2, "远程连接")
                            .text_xs()
                            .text_color(muted),
                    )
                    .child(
                        Button::new("add-profile")
                            .xsmall()
                            .ghost()
                            .label("+ 新建")
                            .accessibility_label("新建远程连接")
                            .on_click(cx.listener(|this, _, window, cx| this.new_profile(window, cx))),
                    ),
            )
            .child(
                div()
                    .id("profile-list-scroll")
                    .role(Role::TabList)
                    .aria_orientation(Orientation::Vertical)
                    .aria_label("远程连接列表")
                    .flex_1()
                    .overflow_y_scrollbar()
                    .px(px(6.))
                    .pb(px(6.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .when(self.config.profiles.is_empty(), |list| {
                        list.child(
                            div()
                                .px(px(10.))
                                .py(px(8.))
                                .text_xs()
                                .text_color(muted)
                                .child(a11y_text("conn-profiles-empty", "还没有远程连接")),
                        )
                    })
                    .children(self.config.profiles.iter().map(|profile| {
                        let selected = self.selected_profile_id() == Some(profile.id.as_str());
                        let is_current = !self.connected_embedded && profile.id == self.config.active_profile_id;
                        let id = profile.id.clone();
                        let label = format!(
                            "{}{} · {}",
                            profile.name,
                            if is_current { "（当前连接）" } else { "" },
                            profile.origin
                        );
                        list_item(SharedString::from(format!("prof-{}", profile.id)), selected, label, active_bg)
                            .on_click(cx.listener(move |this, _, window, cx| this.select_profile(&id, window, cx)))
                            .child(item_title(profile.name.clone(), is_current, success))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .truncate()
                                    .child(profile.origin.clone()),
                            )
                    })),
            )
            .child(
                div().p(px(8.)).border_t_1().border_color(border).child(
                    Button::new("open-prefs")
                        .xsmall()
                        .ghost()
                        .w_full()
                        .label("⚙ 设置（系统代理、自启、字体…）")
                        .accessibility_label("打开设置（系统代理、自启、字体）")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ConnectionModalEvent::OpenPreferences))),
                ),
            )
    }

    fn render_local_pane(&self, status: &LocalProxyStatus, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let warning = theme.warning;
        let (warn_bg, warn_fg) = status_colors(Some(400), theme.is_dark());
        let cert_exists = std::path::Path::new(self.lp_ca_cert.read(cx).value().trim()).is_file();
        let local_ca_trusted = cert_exists.then_some(self.local_ca_trusted).flatten();
        let restart_needed = self
            .read_local_proxy_config(cx)
            .map(|draft| needs_restart(&draft))
            .unwrap_or(status.running);

        let status_card = div()
            .id("conn-local-status")
            .role(Role::Status)
            .p(px(12.))
            .rounded(px(6.))
            .bg(theme.secondary)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .min_w_0()
                    .child(div().text_sm().font_weight(gpui::FontWeight::MEDIUM).child(a11y_text(
                        "conn-local-status-title",
                        if status.running {
                            format!("运行中 · 监听 {}", status.listen_addr)
                        } else {
                            "未启动".to_owned()
                        },
                    )))
                    .child(div().text_xs().text_color(muted).child(a11y_text(
                        "conn-local-status-desc",
                        "在本应用进程内运行 rust_http_proxy，主窗口直接管理，无需账号密码",
                    ))),
            )
            .when(status.running && !self.connected_embedded, |d| {
                d.child(
                    div().flex().flex_shrink_0().gap(px(6.)).child(
                        Button::new("switch-lp")
                            .small()
                            .primary()
                            .label("切换到内置代理")
                            .on_click(cx.listener(|this, _, _, cx| this.switch_to_local(cx))),
                    ),
                )
            });

        let advanced = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(div().flex_1().child(form_row(
                        "Web 管理面板用户名",
                        Input::new(&self.lp_user)
                            .small()
                            .aria_label("Web 管理面板用户名")
                            .accessibility_id("input-lp-user"),
                    )))
                    .child(div().flex_1().child(form_row(
                        "Web 管理面板密码",
                        Input::new(&self.lp_pass)
                            .small()
                            .mask_toggle()
                            .aria_label("Web 管理面板密码")
                            .accessibility_id("input-lp-pass"),
                    ))),
            )
            .child(hint(
                "lp-adv-web-hint",
                "填写后可在浏览器打开 <代理地址>/mitm 管理；桌面端本身不需要这组账号",
                muted,
            ))
            .child(form_row(
                "上游代理（--forward-bypass-url）",
                Input::new(&self.lp_forward_bypass_url)
                    .small()
                    .cleanable(true)
                    .aria_label("上游代理 URL")
                    .accessibility_id("input-lp-forward-bypass"),
            ))
            .child(hint(
                "lp-adv-bypass-hint",
                "将内置代理的出站流量经由上游 HTTP/HTTPS 代理链式转发；如需认证请写入 URL（特殊字符需 URL 编码），留空则直连",
                muted,
            ));

        let content = div()
            .id("local-proxy-scroll")
            .role(Role::TabPanel)
            .aria_label("内置代理配置")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(status_card)
            .child(
                section("conn-sec-listen", "监听地址").child(
                    div()
                        .flex()
                        .gap(px(10.))
                        .child(
                            div().flex_1().child(form_row(
                                "IP",
                                Input::new(&self.lp_host)
                                    .small()
                                    .aria_label("内置代理监听 IP")
                                    .accessibility_id("input-lp-host"),
                            )),
                        )
                        .child(
                            div().w(rpx(140.)).child(form_row(
                                "端口",
                                Input::new(&self.lp_port)
                                    .small()
                                    .aria_label("内置代理监听端口")
                                    .accessibility_id("input-lp-port"),
                            )),
                        ),
                ),
            )
            .child(
                section("conn-sec-local-ca", "MITM 证书")
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap(px(8.))
                            .child(
                                div().flex_1().child(form_row(
                                    "CA 证书 (PEM)",
                                    Input::new(&self.lp_ca_cert)
                                        .small()
                                        .aria_label("CA 证书 PEM 路径")
                                        .accessibility_id("input-lp-ca-cert"),
                                )),
                            )
                            .child(
                                Button::new("gen-ca")
                                    .small()
                                    .label(if cert_exists { "重新生成" } else { "生成 CA" })
                                    .on_click(cx.listener(|this, _, _, cx| this.generate_ca(cx))),
                            )
                            .child(if local_ca_trusted == Some(true) {
                                Button::new("trust-ca")
                                    .small()
                                    .outline()
                                    .loading(self.checking_local_ca)
                                    .disabled(self.busy.is_some() || self.checking_local_ca)
                                    .label("✓ 已信任")
                                    .accessibility_label("本地 CA 已信任，点击重新检查")
                                    .tooltip("此 CA 已被本机系统信任（点击重新检查）")
                                    .on_click(cx.listener(|this, _, _, cx| this.check_local_ca_trust(true, cx)))
                            } else {
                                Button::new("trust-ca")
                                    .small()
                                    .primary()
                                    .loading(self.busy == Some(BusyAction::TrustLocalCa))
                                    .disabled(self.busy.is_some())
                                    .label("信任 CA")
                                    .tooltip("将 CA 证书安装到当前用户的系统信任库")
                                    .on_click(cx.listener(|this, _, _, cx| this.trust_ca(cx)))
                            }),
                    )
                    .child(form_row(
                        "CA 私钥 (PEM)",
                        Input::new(&self.lp_ca_key)
                            .small()
                            .aria_label("CA 私钥 PEM 路径")
                            .accessibility_id("input-lp-ca-key"),
                    ))
                    .child(
                        div()
                            .id("conn-local-ca-status")
                            .role(Role::Status)
                            .p(px(8.))
                            .rounded(px(6.))
                            .bg(if local_ca_trusted == Some(false) {
                                warn_bg
                            } else {
                                theme.secondary
                            })
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(if !cert_exists || self.checking_local_ca {
                                        muted
                                    } else if local_ca_trusted == Some(true) {
                                        theme.success
                                    } else if local_ca_trusted == Some(false) {
                                        warn_fg
                                    } else {
                                        muted
                                    })
                                    .child(a11y_text(
                                        "conn-local-ca-status-text",
                                        if !cert_exists {
                                            "证书文件不存在，启动时会自动生成"
                                        } else if self.checking_local_ca {
                                            "正在检查本机系统信任状态…"
                                        } else if local_ca_trusted == Some(true) {
                                            "✓ 证书已存在，且已被本机系统信任"
                                        } else if local_ca_trusted == Some(false) {
                                            "⚠ 证书已存在，但尚未被本机系统信任。本机通过该代理抓包时需先信任此 CA"
                                        } else {
                                            "证书已存在。设备需信任此 CA，否则解密 HTTPS 时会报证书错误"
                                        },
                                    )),
                            )
                            .when(cert_exists, |d| {
                                d.child(
                                    Button::new("recheck-local-ca")
                                        .xsmall()
                                        .ghost()
                                        .loading(self.checking_local_ca)
                                        .disabled(self.busy.is_some() || self.checking_local_ca)
                                        .label("重新检查")
                                        .accessibility_label("重新检查本地 CA 信任状态")
                                        .on_click(cx.listener(|this, _, _, cx| this.check_local_ca_trust(true, cx))),
                                )
                            }),
                    ),
            )
            .child(
                section("conn-sec-storage", "数据存储").child(form_row(
                    "SQLite 数据库",
                    Input::new(&self.lp_db_file)
                        .small()
                        .aria_label("SQLite 数据库路径")
                        .accessibility_id("input-lp-db-file"),
                )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(
                        div().child(
                            Button::new("toggle-advanced")
                                .xsmall()
                                .ghost()
                                .aria_expanded(self.show_advanced)
                                .label(if self.show_advanced {
                                    "▾ 高级设置"
                                } else {
                                    "▸ 高级设置"
                                })
                                .accessibility_label("高级设置")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_advanced = !this.show_advanced;
                                    cx.notify();
                                })),
                        ),
                    )
                    .when(self.show_advanced, |d| d.child(advanced)),
            );

        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .px(px(16.))
            .py(px(10.))
            .border_t_1()
            .border_color(border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(warning)
                    .when(status.running && restart_needed, |d| {
                        d.child(a11y_text("conn-restart-needed", "配置已修改，重启后生效"))
                    }),
            )
            .child(
                div().flex().flex_none().gap(px(8.)).child(
                    Button::new("restart-lp")
                        .small()
                        .primary()
                        .loading(self.busy == Some(BusyAction::RestartLocal))
                        .disabled(self.busy.is_some())
                        .label("保存并重启")
                        .on_click(cx.listener(|this, _, _, cx| this.restart_local(cx))),
                ),
            );

        div().flex_1().min_w_0().flex().flex_col().child(content).child(footer)
    }

    fn render_profile_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let is_current = !self.connected_embedded && self.selected_profile_id() == Some(&self.config.active_profile_id);
        let password_store = match (self.config.use_system_keychain, cfg!(target_os = "windows")) {
            (true, true) => "Windows 凭据管理器",
            (true, false) => "系统钥匙串",
            (false, _) => "本地凭据文件",
        };

        let is_dark = theme.is_dark();
        let (warn_bg, warn_fg) = status_colors(Some(400), is_dark);
        let trusting_remote = self.busy == Some(BusyAction::TrustRemoteCa);
        let testing_remote = self.busy == Some(BusyAction::TestRemote);
        let ca_known_missing = self.remote_ca_available == Some(false);
        let ca_known_ready = self.remote_ca_available == Some(true);
        let ca_trusted = ca_known_ready.then_some(self.remote_ca_trusted).flatten();
        let show_warn_card = ca_known_missing || ca_trusted == Some(false);

        let remote_ca_section = section("conn-sec-remote-ca", "MITM 证书").child(
            div()
                .id("conn-remote-ca-status")
                .role(Role::Status)
                .p(px(10.))
                .rounded(px(6.))
                .bg(if show_warn_card { warn_bg } else { theme.secondary })
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(if show_warn_card {
                                    warn_fg
                                } else if ca_known_ready {
                                    theme.success
                                } else {
                                    muted
                                })
                                .child(a11y_text(
                                    "conn-remote-ca-status-text",
                                    if ca_known_missing {
                                        "⚠ 远程服务端未配置 MITM CA，无法对 HTTPS 流量进行 MITM 解密和明文抓取（仅按普通隧道转发）"
                                    } else if ca_trusted == Some(true) {
                                        "✓ 远程服务端已配置 MITM CA，且已被本机系统信任"
                                    } else if ca_trusted == Some(false) {
                                        "⚠ 远程服务端已配置 MITM CA，但尚未被本机系统信任。本机通过该代理抓包时需先信任此 CA"
                                    } else if ca_known_ready {
                                        "● 远程服务端已配置 MITM CA。本机通过该代理抓包时，需信任此 CA"
                                    } else if self.checking_remote_ca {
                                        "正在检查远程服务端 CA 与本机系统信任状态…"
                                    } else {
                                        "从远程服务端拉取 CA 证书并检查或安装到当前用户的系统信任库"
                                    },
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(6.))
                                .when(!ca_known_missing, |d| {
                                    d.child(
                                        Button::new("check-remote-ca")
                                            .small()
                                            .outline()
                                            .loading(self.checking_remote_ca)
                                            .disabled(self.busy.is_some() || self.checking_remote_ca)
                                            .label(if self.checking_remote_ca {
                                                "检查中…"
                                            } else if ca_trusted.is_some() {
                                                "重新检查"
                                            } else {
                                                "检查信任"
                                            })
                                            .tooltip("拉取远程服务端 CA 并检查本机系统是否已信任")
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.probe_remote_ca_trust(false, cx)),
                                            ),
                                    )
                                })
                                .child(if ca_trusted == Some(true) {
                                    Button::new("trust-remote-ca")
                                        .small()
                                        .outline()
                                        .disabled(true)
                                        .label("✓ 已信任")
                                        .accessibility_label("远程 CA 已信任")
                                        .tooltip("远程 CA 已被本机系统信任")
                                } else {
                                    Button::new("trust-remote-ca")
                                        .small()
                                        .when(ca_known_ready, |b| b.primary())
                                        .when(!ca_known_ready, |b| b.outline())
                                        .loading(trusting_remote)
                                        .disabled(self.busy.is_some() || ca_known_missing)
                                        .label(if trusting_remote { "信任中…" } else { "信任远程 CA" })
                                        .tooltip(if ca_known_missing {
                                            "远程服务端未配置 MITM CA"
                                        } else {
                                            "拉取远程服务端的 /mitm/ca.crt 并安装到当前用户的系统信任库"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| this.trust_remote_ca(cx)))
                                }),
                        ),
                )
                .when(ca_known_missing, |d| {
                    d.child(
                        div().text_xs().text_color(warn_fg).child(a11y_text(
                            "conn-remote-ca-missing-hint",
                            "请在远程服务端启动参数中添加 --mitm-ca-cert <证书.pem> --mitm-ca-key <私钥.pem> 后重启。",
                        )),
                    )
                }),
        );

        let content = div()
            .id("profile-scroll")
            .role(Role::TabPanel)
            .aria_label("远程连接配置")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(hint(
                "conn-remote-intro",
                "连接到另一台机器上运行的 rust_http_proxy（需开启 --mitm-users），通过 HTTP 管理接口查看和管理",
                muted,
            ))
            .child(form_row(
                "名称",
                Input::new(&self.name_input)
                    .small()
                    .aria_label("远程连接名称")
                    .accessibility_id("input-prof-name"),
            ))
            .child(form_row(
                "服务地址",
                Input::new(&self.origin_input)
                    .small()
                    .aria_label("远程服务地址")
                    .accessibility_id("input-prof-origin"),
            ))
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .child(
                        div().flex_1().child(form_row(
                            "用户名",
                            Input::new(&self.user_input)
                                .small()
                                .aria_label("远程管理用户名")
                                .accessibility_id("input-prof-user"),
                        )),
                    )
                    .child(
                        div().flex_1().child(form_row(
                            "密码",
                            Input::new(&self.pass_input)
                                .small()
                                .mask_toggle()
                                .aria_label("远程管理密码")
                                .accessibility_id("input-prof-pass"),
                        )),
                    ),
            )
            .child(hint("conn-pw-store-hint", format!("密码保存在{password_store}，可在设置中更改"), muted))
            .child(crate::ui::pref_switch_row(
                "accept-invalid-certs",
                "允许自签 HTTPS 证书",
                "连接使用 --over-tls 自签证书的服务时开启",
                self.accept_invalid_certs,
                muted,
                cx.listener(|this, checked, _, cx| {
                    this.accept_invalid_certs = *checked;
                    this.invalidate_remote_ca_state();
                    cx.notify();
                }),
            ))
            .child(remote_ca_section);

        let delete_controls = if self.confirm_delete_profile {
            div()
                .id("conn-del-confirm")
                .role(Role::Alert)
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(a11y_text("conn-del-confirm-text", "确认删除此连接？")),
                )
                .child(
                    Button::new("delete-profile-ok")
                        .small()
                        .danger()
                        .label("删除")
                        .accessibility_label("确认删除此远程连接")
                        .on_click(cx.listener(|this, _, window, cx| this.delete_selected_profile(window, cx))),
                )
                .child(
                    Button::new("delete-profile-cancel")
                        .small()
                        .ghost()
                        .label("取消")
                        .accessibility_label("取消删除远程连接")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_delete_profile = false;
                            cx.notify();
                        })),
                )
        } else {
            div().id("conn-del-wrap").child(
                Button::new("delete-profile")
                    .danger()
                    .ghost()
                    .small()
                    .label("删除")
                    .accessibility_label("删除此远程连接")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_delete_profile = true;
                        cx.notify();
                    })),
            )
        };

        let footer = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .px(px(16.))
            .py(px(10.))
            .border_t_1()
            .border_color(border)
            .child(delete_controls)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(8.))
                    .child(
                        Button::new("test-conn")
                            .small()
                            .outline()
                            .label(if testing_remote { "测试中…" } else { "测试连接" })
                            .loading(testing_remote)
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.test_connection(cx))),
                    )
                    .child(
                        Button::new("save-connect")
                            .primary()
                            .small()
                            .label(if is_current {
                                "保存并重新连接"
                            } else {
                                "保存并连接"
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.save_and_connect(cx))),
                    ),
            );

        div().flex_1().min_w_0().flex().flex_col().child(content).child(footer)
    }
}

fn list_item(
    id: impl Into<gpui::ElementId>, selected: bool, label: impl Into<SharedString>, active_bg: Hsla,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Tab)
        .aria_selected(selected)
        .aria_label(label)
        .px(px(10.))
        .py(px(8.))
        .rounded(px(6.))
        .cursor_pointer()
        .flex()
        .flex_col()
        .gap(px(2.))
        .when(selected, |d| d.bg(active_bg))
        .hover(|s| s.bg(active_bg.opacity(0.6)))
}

fn item_title(title: impl Into<SharedString>, is_current: bool, success: Hsla) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .truncate()
                .child(title.into()),
        )
        .when(is_current, |d| d.child(div().flex_shrink_0().text_xs().text_color(success).child("当前")))
}

fn section(id: &'static str, title: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Region)
        .aria_label(title)
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            a11y_heading(format!("{id}-heading"), 2, title)
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD),
        )
}

fn hint(id: &'static str, text: impl Into<SharedString>, muted: Hsla) -> Div {
    div().text_xs().text_color(muted).child(a11y_text(id, text))
}
