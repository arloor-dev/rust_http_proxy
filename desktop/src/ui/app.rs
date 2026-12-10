use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AccessibleAction, AppContext as _, Context, Entity, FocusHandle, Focusable, ImageSource, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, Rems, Render, RenderImage, Role, ScrollEvent, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Toggled, UniformListScrollHandle,
    Window, WindowVisibility, div, img, prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::ActiveTheme as _;
use gpui_component::Disableable as _;
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::switch::Switch;
use gpui_component::theme::{Theme, ThemeMode};
use gpui_component::{h_resizable, resizable_panel};

use crate::client::{MitmClient, StreamSignal};
use crate::clipboard::copy_text_to_clipboard;
use crate::format::{
    export_filename, format_bytes, format_capture_state, format_client_addr, format_duration, format_time,
    parse_positive_int, to_export_text,
};
use crate::local_proxy;
use crate::model::{
    HostGroup, RecentProxyRequest, RecordDetail, RecordFilter, RecordSummary, Settings, SettingsPatch, Target,
    TlsErrorGroup,
};
use crate::native_os;
use crate::profiles::{self, ActiveConnection, AppConfig, FontArea};
use crate::shell;
use crate::system_proxy;
use crate::ui::connection_modal::{ConnectionModalEvent, ConnectionModalView};
use crate::ui::detail::{DetailEvent, DetailView};
use crate::ui::preferences_modal::{PreferencesEvent, PreferencesView};
use crate::ui::recent_requests::{RecentRequestsEvent, RecentRequestsView};
use crate::ui::replay_modal::{ReplayModalEvent, ReplayModalView};
use crate::ui::scaled::{rpx, scaled};
use crate::ui::stub_rules::{StubRulesEvent, StubRulesView};
use crate::ui::{
    a11y_heading, a11y_text, badge_pill, capture_state_badge, decode_image_in_background, method_badge,
    render_image_full_from_base64, status_badge, status_colors,
};
use crate::updater::{self, UpdateStatus};
use crate::url_groups::filter_url_groups;
use crate::version;

const METHODS: &[&str] = &["", "GET", "POST", "PUT", "PATCH", "DELETE"];
const BODY_LIMITS: &[(usize, &str)] = &[
    (16_384, "16 KiB"),
    (65_536, "64 KiB"),
    (262_144, "256 KiB"),
    (1_048_576, "1 MiB"),
    (4_194_304, "4 MiB"),
    (10_485_760, "10 MiB"),
];

const RECORD_ROW_HEIGHT: Rems = rpx(30.);
const COL_TIME: Rems = rpx(92.);
const COL_CLIENT: Rems = rpx(112.);
const COL_METHOD: Rems = rpx(58.);
const COL_STATUS: Rems = rpx(48.);
const COL_DURATION: Rems = rpx(58.);
const COL_CAPTURE: Rems = rpx(54.);

const SIDEBAR_MIN_WIDTH: Pixels = px(190.);
const RECORDS_MIN_WIDTH: Pixels = px(360.);
const DETAIL_MIN_WIDTH: Rems = rpx(480.);
const DETAIL_MAX_WIDTH: Rems = rpx(720.);
const DETAIL_MIN_WIDTH_FLOOR: Pixels = px(340.);

/// Width range of the detail panel, measured in the detail area's scaled rems so it fits the same
/// amount of text at any font size. The minimum yields on small windows so the sidebar and the
/// records list keep their own minimums.
fn detail_width_range(window: &Window, font_factor: f32) -> Range<Pixels> {
    let rem_size = window.rem_size() * font_factor;
    let room = window.viewport_size().width - SIDEBAR_MIN_WIDTH - RECORDS_MIN_WIDTH;
    let min = DETAIL_MIN_WIDTH
        .to_pixels(rem_size)
        .min(room)
        .max(DETAIL_MIN_WIDTH_FLOOR);
    let max = DETAIL_MAX_WIDTH.to_pixels(rem_size).max(min);
    min..max
}

struct LightboxState {
    placeholder: Option<Arc<RenderImage>>,
    full_image: Option<Arc<RenderImage>>,
    loading_full: bool,
    width: u32,
    height: u32,
    zoom: f32,
    decode_seq: u64,
    _decode_task: Task<()>,
}

enum ActiveModal {
    Connection {
        view: Entity<ConnectionModalView>,
        _sub: Subscription,
    },
    Preferences {
        view: Entity<PreferencesView>,
        _sub: Subscription,
    },
    RecentRequests {
        view: Entity<RecentRequestsView>,
        _sub: Subscription,
    },
    StubRules {
        view: Entity<StubRulesView>,
        _sub: Subscription,
    },
    Replay {
        view: Entity<ReplayModalView>,
        _sub: Subscription,
    },
    ConfirmClear,
    ConfirmDeleteTarget {
        id: i64,
        suffix: String,
    },
}

pub struct MitmDesktopApp {
    focus_handle: FocusHandle,
    config: AppConfig,
    connection: ActiveConnection,
    client: Option<MitmClient>,
    connection_epoch: u64,

    // Server state
    settings: Option<Settings>,
    targets: Vec<Target>,
    groups: Vec<HostGroup>,
    tls_errors: Vec<TlsErrorGroup>,
    records: Vec<RecordSummary>,
    records_total: i64,
    next_before: Option<i64>,
    recent_requests: Vec<RecentProxyRequest>,
    live: bool,

    // UI state & filters
    filter: RecordFilter,
    target_suffix_filter: String,
    expanded_host: String,
    show_tls_errors: bool,
    ca_warning_dismissed: bool,
    update_banner_dismissed: bool,
    ca_trusted: Option<bool>,
    checking_ca_trust: bool,
    ca_trust_req_seq: u64,
    ca_trust_checked_epoch: Option<u64>,
    trusting_ca: bool,
    show_body_limit_menu: bool,
    pin_to_latest: bool,
    history_dirty: bool,
    loading_more: bool,
    clearing_records: bool,
    clearing_tls_errors: bool,
    deleting_target: bool,
    active_record_id: Option<String>,
    show_detail: bool,
    error: Option<String>,
    toast: Option<String>,
    toast_seq: u64,

    // Request sequence guards
    records_req_seq: u64,
    meta_req_seq: u64,
    detail_req_seq: u64,
    search_debounce_seq: u64,
    refresh_pending_records: bool,
    refresh_pending_meta: bool,
    refresh_pending_detail: bool,
    refresh_pending_recent_requests: bool,
    hidden_ui_dirty: bool,
    refresh_scheduled: bool,

    // Inputs & child views
    max_records_input: Entity<InputState>,
    max_records_dirty: bool,
    new_target_input: Entity<InputState>,
    group_search_input: Entity<InputState>,
    search_input: Entity<InputState>,
    client_ip_input: Entity<InputState>,
    status_input: Entity<InputState>,
    detail_view: Entity<DetailView>,
    records_scroll: UniformListScrollHandle,

    // Overlays
    modal: Option<ActiveModal>,
    lightbox: Option<LightboxState>,
    lightbox_seq: u64,
    _meta_poll_task: Option<Task<()>>,
    _event_stream_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl Focusable for MitmDesktopApp {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl MitmDesktopApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let config = profiles::load_config();
        let theme_mode = if config.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(theme_mode, Some(window), cx);

        let local_conn = local_proxy::active_connection();
        let connection = if let Some(active_profile) = config.startup_profile(local_conn.is_some()).cloned() {
            let password = profiles::load_password(&active_profile.id, config.use_system_keychain);
            ActiveConnection {
                name: active_profile.name,
                origin: active_profile.origin,
                username: active_profile.username,
                password,
                accept_invalid_certs: active_profile.accept_invalid_certs,
                embedded: None,
            }
        } else if let Some(local_conn) = local_conn {
            local_conn
        } else {
            ActiveConnection {
                name: "未连接".to_owned(),
                origin: String::new(),
                username: String::new(),
                password: String::new(),
                accept_invalid_certs: true,
                embedded: None,
            }
        };
        let should_connect = connection.embedded.is_some() || !connection.origin.is_empty();

        let max_records_input = cx.new(|cx| InputState::new(window, cx).placeholder("1000").default_value("1000"));
        let new_target_input = cx.new(|cx| InputState::new(window, cx).placeholder("example.com").clean_on_escape());
        let group_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索 host / path 或粘贴 URL…")
                .clean_on_escape()
        });
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(if cfg!(target_os = "macos") {
                    "搜索 URL…（按 ⌘F 或 / 聚焦）"
                } else {
                    "搜索 URL…（按 Ctrl+F 或 / 聚焦）"
                })
                .clean_on_escape()
        });
        let client_ip_input = cx.new(|cx| InputState::new(window, cx).placeholder("客户端 IP").clean_on_escape());
        let status_input = cx.new(|cx| InputState::new(window, cx).placeholder("状态码").clean_on_escape());
        let detail_view = cx.new(|cx| DetailView::new(window, cx));

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&max_records_input, window, |this, state, ev: &InputEvent, _w, cx| match ev {
            InputEvent::Change => {
                let cur = this.settings.as_ref().map(|s| s.max_records).unwrap_or(1000);
                this.max_records_dirty = state.read(cx).value().trim() != cur.to_string();
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                this.commit_max_records(cx);
            }
            _ => {}
        }));
        subs.push(cx.subscribe_in(&new_target_input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.submit_new_target(window, cx);
            }
        }));
        subs.push(cx.subscribe(&group_search_input, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        }));
        subs.push(cx.subscribe(&search_input, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.schedule_filter_sync(cx);
            }
        }));
        subs.push(cx.subscribe(&client_ip_input, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.schedule_filter_sync(cx);
            }
        }));
        subs.push(cx.subscribe(&status_input, |this, state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let digits: String = state
                    .read(cx)
                    .value()
                    .chars()
                    .filter(|c| c.is_ascii_digit())
                    .take(3)
                    .collect();
                if this.filter.status != digits {
                    this.filter.status = digits;
                    this.reset_and_reload_records(cx);
                }
            }
        }));
        subs.push(cx.subscribe_in(&detail_view, window, |this, _, ev: &DetailEvent, window, cx| match ev {
            DetailEvent::Close => this.close_detail(window, cx),
            DetailEvent::CreateStub(rec) => this.open_stub_modal(Some(rec.clone()), window, cx),
            DetailEvent::Replay(rec) => this.open_replay_modal(rec.clone(), window, cx),
            DetailEvent::ExportText(rec) => this.export_record_text(rec.clone(), cx),
            DetailEvent::ZoomImage {
                raw_base64,
                placeholder,
                width,
                height,
            } => this.open_lightbox(raw_base64.clone(), placeholder.clone(), *width, *height, window, cx),
            DetailEvent::PreviewReleased(id) => {
                // An evicted preview must not be painted again by a borrowing lightbox.
                if this
                    .lightbox
                    .as_ref()
                    .and_then(|lb| lb.placeholder.as_ref())
                    .is_some_and(|image| image.id == *id)
                {
                    this.close_lightbox(window, cx);
                }
            }
            DetailEvent::Toast(msg) => this.show_toast(msg.clone(), cx),
            DetailEvent::Error(err) => {
                this.error = Some(err.clone());
                cx.notify();
            }
        }));

        subs.push(cx.observe_window_visibility(window, |this, visibility, window, cx| {
            this.handle_window_visibility_change(visibility, window, cx);
        }));

        cx.on_release(|this, cx| {
            if let Some(image) = this.lightbox.take().and_then(|lb| lb.full_image) {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let mut app = Self {
            focus_handle: cx.focus_handle(),
            config,
            connection: connection.clone(),
            client: None,
            connection_epoch: 0,
            settings: None,
            targets: Vec::new(),
            groups: Vec::new(),
            tls_errors: Vec::new(),
            records: Vec::new(),
            records_total: 0,
            next_before: None,
            recent_requests: Vec::new(),
            live: false,
            filter: RecordFilter::default(),
            target_suffix_filter: String::new(),
            expanded_host: String::new(),
            show_tls_errors: false,
            ca_warning_dismissed: false,
            update_banner_dismissed: false,
            ca_trusted: None,
            checking_ca_trust: false,
            ca_trust_req_seq: 0,
            ca_trust_checked_epoch: None,
            trusting_ca: false,
            show_body_limit_menu: false,
            pin_to_latest: true,
            history_dirty: false,
            loading_more: false,
            clearing_records: false,
            clearing_tls_errors: false,
            deleting_target: false,
            active_record_id: None,
            show_detail: false,
            error: None,
            toast: None,
            toast_seq: 0,
            records_req_seq: 0,
            meta_req_seq: 0,
            detail_req_seq: 0,
            search_debounce_seq: 0,
            refresh_pending_records: false,
            refresh_pending_meta: false,
            refresh_pending_detail: false,
            refresh_pending_recent_requests: false,
            hidden_ui_dirty: false,
            refresh_scheduled: false,
            max_records_input,
            max_records_dirty: false,
            new_target_input,
            group_search_input,
            search_input,
            client_ip_input,
            status_input,
            detail_view,
            records_scroll: UniformListScrollHandle::new(),
            modal: None,
            lightbox: None,
            lightbox_seq: 0,
            _meta_poll_task: None,
            _event_stream_task: None,
            _subs: subs,
        };

        window.focus(&app.focus_handle, cx);
        if should_connect {
            app.connect(connection, window, cx);
        }
        app.start_periodic_meta_poll(window, cx);
        app
    }

    pub fn focus_root(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    fn sync_tray(&self, cx: &mut Context<Self>) {
        let enabled = self.settings.as_ref().map(|s| s.capture_enabled).unwrap_or(false);
        let locked = self.settings.as_ref().map(|s| s.capture_cli_managed).unwrap_or(false);
        shell::update_tray_mirror(enabled, locked, self.connection.origin.clone(), cx);
    }

    pub fn open_connection_from_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_connection_modal(window, cx);
    }

    pub fn open_preferences_from_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_preferences_modal(window, cx);
    }

    pub fn sync_config_from_shell(&mut self, cfg: AppConfig, cx: &mut Context<Self>) {
        self.config = cfg.clone();
        if let Some(ActiveModal::Preferences { view, .. }) = &self.modal {
            view.update(cx, |v, cx| v.sync_config(cfg, cx));
        }
        cx.notify();
    }

    pub fn refresh_preferences_from_shell(&mut self, cx: &mut Context<Self>) {
        if let Some(ActiveModal::Preferences { view, .. }) = &self.modal {
            view.update(cx, |_, cx| cx.notify());
        }
    }

    pub fn refresh_update_status_from_shell(&mut self, cx: &mut Context<Self>) {
        if let Some(ActiveModal::Preferences { view, .. }) = &self.modal {
            view.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    pub fn refresh_from_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_meta(window, cx);
        self.refresh_records(cx);
        self.show_toast("已刷新记录".to_owned(), cx);
    }

    pub fn focus_search_from_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_some() || self.lightbox.is_some() {
            return;
        }
        self.search_input.update(cx, |s, cx| s.focus(window, cx));
    }

    pub fn open_clear_confirm_from_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.records_total == 0 {
            self.show_toast("当前没有可清空的记录".to_owned(), cx);
            return;
        }
        self.modal = Some(ActiveModal::ConfirmClear);
        self.focus_root(window, cx);
        cx.notify();
    }

    pub fn open_stub_rules_from_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_stub_modal(None, window, cx);
    }

    pub fn open_recent_requests_from_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_recent_requests_modal(window, cx);
    }

    pub fn toggle_capture_from_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = &self.settings else {
            return;
        };
        if settings.capture_cli_managed {
            return;
        }
        let next = !settings.capture_enabled;
        self.patch_settings(
            SettingsPatch {
                capture_enabled: Some(next),
                ..Default::default()
            },
            window,
            cx,
        );
    }

    pub fn notify_system_proxy_result(
        &mut self, result: anyhow::Result<system_proxy::SystemProxyState>, _window: &mut Window, cx: &mut Context<Self>,
    ) {
        match result {
            Ok(system_proxy::SystemProxyState::Active) => {
                let target = system_proxy::active_target().unwrap_or_default();
                self.error = None;
                self.show_toast(format!("已接管系统代理 ({target})"), cx);
            }
            Ok(system_proxy::SystemProxyState::Inactive) => {
                self.error = None;
                self.show_toast("已开启接管系统代理（启动内置代理后将自动生效）".to_owned(), cx);
            }
            Ok(system_proxy::SystemProxyState::Off) => {
                self.error = None;
                self.show_toast("已关闭并还原系统代理设置".to_owned(), cx);
            }
            Err(err) => {
                self.error = Some(err.to_string());
                cx.notify();
            }
        }
        self.sync_tray(cx);
    }

    fn start_periodic_meta_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let window_handle = window.window_handle();
        let task = cx.spawn(async move |this, cx| {
            loop {
                let _ = crate::runtime::spawn(async {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                })
                .await;
                let ok = window_handle
                    .update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| {
                            if !this.live {
                                return;
                            }
                            if window.is_visible() {
                                this.refresh_meta(window, cx);
                            } else {
                                this.refresh_pending_meta = true;
                            }
                        })
                        .is_ok()
                    })
                    .unwrap_or(false);
                if !ok {
                    break;
                }
            }
        });
        self._meta_poll_task = Some(task);
    }

    fn handle_window_visibility_change(
        &mut self, visibility: WindowVisibility, window: &mut Window, cx: &mut Context<Self>,
    ) {
        if !visibility.is_visible() {
            return;
        }
        let do_rec = std::mem::take(&mut self.refresh_pending_records);
        let do_meta = std::mem::take(&mut self.refresh_pending_meta);
        let do_det = std::mem::take(&mut self.refresh_pending_detail);
        let do_recent = std::mem::take(&mut self.refresh_pending_recent_requests);
        let dirty = std::mem::take(&mut self.hidden_ui_dirty);
        if do_rec {
            self.refresh_records(cx);
        }
        if do_meta {
            self.refresh_meta(window, cx);
        }
        if do_det {
            self.refresh_active_detail(window, cx);
        }
        if do_recent && matches!(self.modal, Some(ActiveModal::RecentRequests { .. })) {
            self.refresh_recent_requests(cx);
        }
        if dirty {
            cx.notify();
        }
    }

    fn connect(&mut self, conn: ActiveConnection, window: &mut Window, cx: &mut Context<Self>) {
        self._event_stream_task = None;
        self.connection = conn.clone();
        self.connection_epoch += 1;
        let epoch = self.connection_epoch;
        self.live = false;
        self.settings = None;
        self.ca_warning_dismissed = false;
        self.ca_trusted = None;
        self.checking_ca_trust = false;
        self.ca_trust_req_seq += 1;
        self.ca_trust_checked_epoch = None;
        self.error = None;
        self.records.clear();
        self.records_total = 0;
        self.next_before = None;
        self.refresh_pending_records = false;
        self.refresh_pending_meta = false;
        self.refresh_pending_detail = false;
        self.refresh_pending_recent_requests = false;
        self.hidden_ui_dirty = false;
        self.close_detail(window, cx);

        let client = match MitmClient::from_connection(&conn) {
            Ok(c) => c,
            Err(err) => {
                self.client = None;
                self.error = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        self.client = Some(client.clone());
        window.set_window_title(&format!("MITM Desktop · {}", conn.origin));

        self.refresh_meta(window, cx);
        self.refresh_records(cx);
        self.sync_tray(cx);

        // Start SSE event stream listener bound to this connection epoch
        let mut rx = client.start_event_stream();
        let window_handle = window.window_handle();
        let stream_task = cx.spawn(async move |this, cx| {
            loop {
                let next_sig = crate::runtime::spawn(async move {
                    let item = rx.recv().await;
                    (item, rx)
                })
                .await;
                let Ok((Some(signal), returned_rx)) = next_sig else {
                    break;
                };
                rx = returned_rx;

                let keep_going = window_handle
                    .update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| {
                            if this.connection_epoch != epoch {
                                return false;
                            }
                            this.handle_stream_signal(signal, window, cx);
                            true
                        })
                        .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        });
        self._event_stream_task = Some(stream_task);
    }

    fn handle_stream_signal(&mut self, signal: StreamSignal, window: &mut Window, cx: &mut Context<Self>) {
        match signal {
            StreamSignal::Connected => {
                let changed = !self.live || self.error.is_some();
                self.live = true;
                self.error = None;
                self.queue_refresh(true, true, true, window, cx);
                if changed {
                    if window.is_visible() {
                        cx.notify();
                    } else {
                        self.hidden_ui_dirty = true;
                    }
                }
            }
            StreamSignal::Disconnected(msg) => {
                let next_error = if msg.contains("401") { Some(msg) } else { None };
                let changed = self.live || (next_error.is_some() && self.error != next_error);
                self.live = false;
                if let Some(err) = next_error {
                    self.error = Some(err);
                }
                if changed {
                    if window.is_visible() {
                        cx.notify();
                    } else {
                        self.hidden_ui_dirty = true;
                    }
                }
            }
            StreamSignal::Event(ev) => match ev.kind.as_str() {
                "record_created" => {
                    let det = ev.record_id.as_deref() == self.active_record_id.as_deref();
                    self.queue_refresh(true, true, det, window, cx);
                }
                "record_updated" => {
                    let det = ev.record_id.as_deref() == self.active_record_id.as_deref();
                    self.queue_refresh(true, false, det, window, cx);
                }
                "record_body_updated" => {
                    if ev.record_id.as_deref() == self.active_record_id.as_deref() {
                        self.queue_refresh(false, false, true, window, cx);
                    }
                }
                "settings" | "targets" | "tls_errors" => {
                    self.queue_refresh(false, true, false, window, cx);
                }
                "recent_requests" => {
                    if matches!(self.modal, Some(ActiveModal::RecentRequests { .. })) {
                        if window.is_visible() {
                            self.refresh_recent_requests(cx);
                        } else {
                            self.refresh_pending_recent_requests = true;
                        }
                    }
                }
                "records_cleared" => {
                    self.records.clear();
                    self.records_total = 0;
                    self.next_before = None;
                    self.pin_to_latest = true;
                    self.history_dirty = false;
                    self.close_detail(window, cx);
                    self.queue_refresh(true, true, false, window, cx);
                    if !window.is_visible() {
                        self.hidden_ui_dirty = true;
                    }
                }
                _ => {
                    self.queue_refresh(true, true, true, window, cx);
                }
            },
        }
    }

    fn queue_refresh(&mut self, records: bool, meta: bool, detail: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_pending_records |= records;
        self.refresh_pending_meta |= meta;
        self.refresh_pending_detail |= detail;
        if !window.is_visible() || self.refresh_scheduled {
            return;
        }
        self.refresh_scheduled = true;
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let _ = crate::runtime::spawn(async {
                tokio::time::sleep(Duration::from_millis(240)).await;
            })
            .await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.refresh_scheduled = false;
                    if !window.is_visible() {
                        return;
                    }
                    let do_rec = std::mem::take(&mut this.refresh_pending_records);
                    let do_meta = std::mem::take(&mut this.refresh_pending_meta);
                    let do_det = std::mem::take(&mut this.refresh_pending_detail);
                    if do_rec {
                        this.refresh_records(cx);
                    }
                    if do_meta {
                        this.refresh_meta(window, cx);
                    }
                    if do_det {
                        this.refresh_active_detail(window, cx);
                    }
                });
            });
        })
        .detach();
    }

    fn show_toast(&mut self, msg: String, cx: &mut Context<Self>) {
        self.show_toast_for(msg, Duration::from_millis(1800), cx);
    }

    fn show_toast_for(&mut self, msg: String, duration: Duration, cx: &mut Context<Self>) {
        self.toast_seq += 1;
        let seq = self.toast_seq;
        self.toast = Some(msg);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let _ = crate::runtime::spawn(async move {
                tokio::time::sleep(duration).await;
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                if this.toast_seq == seq {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn refresh_meta(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.meta_req_seq += 1;
        let seq = self.meta_req_seq;
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move {
                let (s, t, g, e) = tokio::try_join!(
                    client.get_settings(),
                    client.get_targets(),
                    client.get_groups(),
                    client.get_tls_errors(),
                )?;
                Ok::<_, anyhow::Error>((s, t, g, e))
            })
            .await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.meta_req_seq != seq {
                        return;
                    }
                    match res {
                        Ok(Ok((settings, targets, groups, tls_errors))) => {
                            let mut changed = false;
                            if !this.max_records_dirty {
                                let desired = settings.max_records.to_string();
                                if this.max_records_input.read(cx).value().as_ref() != desired {
                                    this.max_records_input
                                        .update(cx, |inp, cx| inp.set_value(desired, window, cx));
                                    changed = true;
                                }
                            }
                            if !this.target_suffix_filter.is_empty()
                                && !targets.iter().any(|t| t.suffix == this.target_suffix_filter)
                            {
                                this.target_suffix_filter.clear();
                                changed = true;
                            }
                            let prev_ca_available = this.settings.as_ref().map(|s| s.ca_available);
                            let tray_changed = this.settings.as_ref().is_none_or(|prev| {
                                prev.capture_enabled != settings.capture_enabled
                                    || prev.capture_cli_managed != settings.capture_cli_managed
                            });
                            let ca_available = settings.ca_available;
                            if prev_ca_available == Some(true) && !ca_available && this.ca_warning_dismissed {
                                this.ca_warning_dismissed = false;
                                changed = true;
                            }
                            if this.settings.as_ref() != Some(&settings) {
                                this.settings = Some(settings);
                                changed = true;
                            }
                            let targets_changed = this.targets != targets;
                            if targets_changed {
                                this.targets = targets.clone();
                                changed = true;
                            }
                            if this.groups != groups {
                                this.groups = groups;
                                changed = true;
                            }
                            if this.tls_errors != tls_errors {
                                this.tls_errors = tls_errors;
                                changed = true;
                            }
                            if !ca_available {
                                if this.ca_trusted.is_some()
                                    || this.checking_ca_trust
                                    || this.ca_trust_checked_epoch.is_some()
                                {
                                    this.ca_trusted = None;
                                    this.checking_ca_trust = false;
                                    this.ca_trust_req_seq += 1;
                                    this.ca_trust_checked_epoch = None;
                                    changed = true;
                                }
                            } else if this.ca_trust_checked_epoch != Some(this.connection_epoch)
                                || prev_ca_available == Some(false)
                            {
                                this.ca_trust_checked_epoch = Some(this.connection_epoch);
                                this.check_active_ca_trust(false, cx);
                                changed = true;
                            }
                            if targets_changed && let Some(ActiveModal::RecentRequests { view, .. }) = &this.modal {
                                let reqs = this.recent_requests.clone();
                                view.update(cx, |v, cx| v.update_data(reqs, targets, cx));
                            }
                            if tray_changed {
                                this.sync_tray(cx);
                            }
                            if changed {
                                cx.notify();
                            }
                        }
                        Ok(Err(err)) | Err(err) => {
                            let msg = err.to_string();
                            if this.error.as_deref() != Some(msg.as_str()) {
                                this.error = Some(msg);
                                cx.notify();
                            }
                        }
                    }
                });
            });
        })
        .detach();
    }

    fn refresh_records(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if !self.pin_to_latest || self.loading_more {
            if !self.history_dirty {
                self.history_dirty = true;
                cx.notify();
            }
            return;
        }
        self.records_req_seq += 1;
        let seq = self.records_req_seq;
        let filter = self.filter.clone();
        let target_count = self.records.len().max(100);

        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move {
                let mut all = Vec::new();
                let mut before: Option<i64> = None;
                let mut total;
                loop {
                    let chunk = (target_count - all.len()).min(500);
                    let page = client.get_records(&filter, chunk, before).await?;
                    total = page.total;
                    all.extend(page.records);
                    before = page.next_before;
                    if all.len() >= target_count || before.is_none() {
                        break;
                    }
                }
                Ok::<_, anyhow::Error>((all, before, total))
            })
            .await;

            let _ = this.update(cx, |this, cx| {
                if this.records_req_seq != seq {
                    return;
                }
                if !this.pin_to_latest {
                    if !this.history_dirty {
                        this.history_dirty = true;
                        cx.notify();
                    }
                    return;
                }
                match res {
                    Ok(Ok((records, next_before, total))) => {
                        let changed = this.records != records
                            || this.next_before != next_before
                            || this.records_total != total
                            || this.history_dirty;
                        if changed {
                            this.records = records;
                            this.next_before = next_before;
                            this.records_total = total;
                            this.history_dirty = false;
                            cx.notify();
                        }
                    }
                    Ok(Err(err)) | Err(err) => {
                        let msg = err.to_string();
                        if this.error.as_deref() != Some(msg.as_str()) {
                            this.error = Some(msg);
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn load_more_records(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(before) = self.next_before else {
            return;
        };
        if self.loading_more {
            return;
        }
        self.loading_more = true;
        self.pin_to_latest = false;
        self.records_req_seq += 1;
        let seq = self.records_req_seq;
        let filter = self.filter.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.get_records(&filter, 100, Some(before)).await }).await;
            let _ = this.update(cx, |this, cx| {
                if this.records_req_seq != seq {
                    return;
                }
                this.loading_more = false;
                match res {
                    Ok(Ok(page)) => {
                        let existing: HashSet<String> = this.records.iter().map(|r| r.id.clone()).collect();
                        for rec in page.records {
                            if !existing.contains(&rec.id) {
                                this.records.push(rec);
                            }
                        }
                        this.next_before = page.next_before;
                        this.records_total = page.total;
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reset_and_reload_records(&mut self, cx: &mut Context<Self>) {
        self.pin_to_latest = true;
        self.history_dirty = false;
        self.loading_more = false;
        self.next_before = None;
        self.records.clear();
        self.refresh_records(cx);
        cx.notify();
    }

    fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        self.records_scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.reset_and_reload_records(cx);
    }

    fn schedule_filter_sync(&mut self, cx: &mut Context<Self>) {
        self.search_debounce_seq += 1;
        let seq = self.search_debounce_seq;
        cx.spawn(async move |this, cx| {
            let _ = crate::runtime::spawn(async {
                tokio::time::sleep(Duration::from_millis(260)).await;
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                if this.search_debounce_seq != seq {
                    return;
                }
                let q = this.search_input.read(cx).value().trim().to_owned();
                let ip = this.client_ip_input.read(cx).value().trim().to_owned();
                if this.filter.q != q || this.filter.client_ip != ip {
                    this.filter.q = q;
                    this.filter.client_ip = ip;
                    this.reset_and_reload_records(cx);
                }
            });
        })
        .detach();
    }

    fn reset_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = RecordFilter::default();
        self.expanded_host.clear();
        self.search_input.update(cx, |s, cx| s.set_value("", window, cx));
        self.client_ip_input.update(cx, |s, cx| s.set_value("", window, cx));
        self.status_input.update(cx, |s, cx| s.set_value("", window, cx));
        self.reset_and_reload_records(cx);
    }

    fn select_record(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.close_lightbox(window, cx);
        let summary = self.records.iter().find(|r| r.id == id).cloned();
        self.active_record_id = Some(id.clone());
        self.show_detail = true;
        self.detail_req_seq += 1;
        let seq = self.detail_req_seq;
        self.detail_view.update(cx, |v, cx| v.set_loading(summary, window, cx));
        cx.notify();

        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.get_record(&id).await }).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.detail_req_seq != seq {
                        return;
                    }
                    match res {
                        Ok(Ok(detail)) => {
                            this.detail_view
                                .update(cx, |v, cx| v.set_detail(Some(detail), window, cx));
                        }
                        Ok(Err(err)) | Err(err) => {
                            this.error = Some(err.to_string());
                            this.detail_view.update(cx, |v, cx| v.set_loading(None, window, cx));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn refresh_active_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active_record_id.clone() else {
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        self.detail_req_seq += 1;
        let seq = self.detail_req_seq;
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.get_record(&id).await }).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.detail_req_seq != seq {
                        return;
                    }
                    if let Ok(Ok(detail)) = res {
                        this.detail_view
                            .update(cx, |v, cx| v.set_detail(Some(detail), window, cx));
                    }
                });
            });
        })
        .detach();
    }

    fn close_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_lightbox(window, cx);
        self.detail_req_seq += 1;
        self.active_record_id = None;
        self.show_detail = false;
        self.detail_view.update(cx, |v, cx| v.set_detail(None, window, cx));
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.records.is_empty() {
            return;
        }
        let cur = self
            .active_record_id
            .as_deref()
            .and_then(|id| self.records.iter().position(|r| r.id == id))
            .unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, (self.records.len() - 1) as isize) as usize;
        let next_id = self.records[next].id.clone();
        self.records_scroll.scroll_to_item(next, gpui::ScrollStrategy::Center);
        self.select_record(next_id, window, cx);
    }

    fn patch_settings(&mut self, patch: SettingsPatch, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.patch_settings(&patch).await }).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| match res {
                    Ok(Ok(next)) => {
                        this.max_records_dirty = false;
                        this.max_records_input
                            .update(cx, |inp, cx| inp.set_value(next.max_records.to_string(), window, cx));
                        this.settings = Some(next);
                        this.error = None;
                        this.sync_tray(cx);
                        this.show_toast("设置已保存".to_owned(), cx);
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.error = Some(err.to_string());
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    fn commit_max_records(&mut self, cx: &mut Context<Self>) {
        let raw = self.max_records_input.read(cx).value().to_string();
        let Some(parsed) = parse_positive_int(&raw) else {
            self.error = Some("留存记录数必须是正整数".to_owned());
            cx.notify();
            return;
        };
        let Some(client) = self.client.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move {
                client
                    .patch_settings(&SettingsPatch {
                        max_records: Some(parsed),
                        ..Default::default()
                    })
                    .await
            })
            .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(next)) => {
                    this.settings = Some(next);
                    this.max_records_dirty = false;
                    this.show_toast("留存记录数已更新".to_owned(), cx);
                }
                Ok(Err(err)) | Err(err) => {
                    this.error = Some(err.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn submit_new_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let suffix = self.new_target_input.read(cx).value().trim().to_owned();
        if suffix.is_empty() {
            return;
        }
        self.add_target(suffix, true, window, cx);
    }

    fn add_target(&mut self, suffix: String, clear_input: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.add_target(&suffix).await }).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| match res {
                    Ok(Ok(_)) => {
                        if clear_input {
                            this.new_target_input
                                .update(cx, |inp, cx| inp.set_value("", window, cx));
                        }
                        this.error = None;
                        this.refresh_meta(window, cx);
                        this.show_toast("已添加解密域名后缀".to_owned(), cx);
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.error = Some(err.to_string());
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    fn toggle_target(&mut self, id: i64, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.patch_target(id, enabled).await }).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| match res {
                    Ok(Ok(_)) => this.refresh_meta(window, cx),
                    Ok(Err(err)) | Err(err) => {
                        this.error = Some(err.to_string());
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    fn confirm_delete_target(&mut self, id: i64, suffix: String, window: &mut Window, cx: &mut Context<Self>) {
        self.modal = Some(ActiveModal::ConfirmDeleteTarget { id, suffix });
        self.focus_root(window, cx);
        cx.notify();
    }

    fn delete_target(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.deleting_target {
            return;
        }
        self.deleting_target = true;
        cx.notify();
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.delete_target(id).await }).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.deleting_target = false;
                    match res {
                        Ok(Ok(())) => {
                            if matches!(this.modal, Some(ActiveModal::ConfirmDeleteTarget { id: pending, .. }) if pending == id)
                            {
                                this.modal = None;
                            }
                            this.refresh_meta(window, cx);
                            this.show_toast("已删除目标后缀".to_owned(), cx);
                        }
                        Ok(Err(err)) | Err(err) => {
                            this.error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn clear_all_records(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.clearing_records = true;
        cx.notify();
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.clear_records().await }).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.clearing_records = false;
                    match res {
                        Ok(Ok(())) => {
                            this.modal = None;
                            this.records.clear();
                            this.records_total = 0;
                            this.next_before = None;
                            this.pin_to_latest = true;
                            this.history_dirty = false;
                            this.close_detail(window, cx);
                            this.refresh_meta(window, cx);
                            this.show_toast("已清空全部抓取记录".to_owned(), cx);
                        }
                        Ok(Err(err)) | Err(err) => {
                            this.error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn clear_tls_errors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.clearing_tls_errors {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.clearing_tls_errors = true;
        cx.notify();
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.clear_tls_errors().await }).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.clearing_tls_errors = false;
                    match res {
                        Ok(Ok(())) => {
                            this.tls_errors.clear();
                            this.show_tls_errors = false;
                            this.refresh_meta(window, cx);
                            this.show_toast("已清空 CA 未信任统计".to_owned(), cx);
                        }
                        Ok(Err(err)) | Err(err) => {
                            this.error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn download_ca_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let default_dir = dirs::download_dir().unwrap_or_else(|| PathBuf::from("."));
        let save_rx = cx.prompt_for_new_path(&default_dir, Some("mitm-ca.crt"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(dest))) = save_rx.await else {
                return;
            };
            let res = crate::runtime::spawn(async move {
                let pem = client.download_ca_pem().await?;
                std::fs::write(&dest, pem)?;
                Ok::<_, anyhow::Error>(dest)
            })
            .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(path)) => this.show_toast(format!("CA 已保存至 {}", path.display()), cx),
                Ok(Err(err)) | Err(err) => {
                    this.error = Some(format!("保存 CA 失败: {err}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn check_active_ca_trust(&mut self, notify_toast: bool, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.ca_trust_req_seq += 1;
        let seq = self.ca_trust_req_seq;
        self.checking_ca_trust = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move {
                let pem = client.download_ca_pem_string().await?;
                let trusted = tokio::task::spawn_blocking(move || native_os::is_ca_pem_trusted(&pem))
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                Ok::<_, anyhow::Error>(trusted)
            })
            .await;

            let _ = this.update(cx, |this, cx| {
                if this.ca_trust_req_seq != seq {
                    return;
                }
                this.checking_ca_trust = false;
                match res {
                    Ok(Ok(trusted)) => {
                        this.ca_trusted = trusted;
                        if notify_toast {
                            let msg = match trusted {
                                Some(true) => "当前代理的 MITM CA 已被本机系统信任",
                                Some(false) => "当前代理的 MITM CA 尚未被本机系统信任，请点击「⚠ 信任 CA」安装",
                                None => "当前平台暂不支持自动检查 CA 系统信任状态",
                            };
                            this.show_toast_for(msg.to_owned(), Duration::from_millis(2800), cx);
                        } else {
                            cx.notify();
                        }
                    }
                    Ok(Err(err)) | Err(err) => {
                        if notify_toast {
                            this.error = Some(format!("检查 CA 信任状态失败: {err}"));
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn trust_active_ca(&mut self, cx: &mut Context<Self>) {
        if self.trusting_ca {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.trusting_ca = true;
        self.ca_trust_req_seq += 1;
        let seq = self.ca_trust_req_seq;
        self.checking_ca_trust = false;
        self.error = None;
        self.show_toast("正在拉取 CA 并唤起系统信任授权…".to_owned(), cx);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move {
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
                this.trusting_ca = false;
                match res {
                    Ok(Ok((msg, trusted))) => {
                        if this.ca_trust_req_seq == seq {
                            this.ca_trusted = trusted;
                            this.ca_trust_checked_epoch = Some(this.connection_epoch);
                        }
                        this.error = None;
                        this.show_toast_for(msg, Duration::from_millis(3600), cx);
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.error = Some(format!("信任 CA 失败: {err}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn export_record_text(&mut self, record: RecordDetail, cx: &mut Context<Self>) {
        let default_dir = dirs::download_dir().unwrap_or_else(|| PathBuf::from("."));
        let suggested = export_filename(&record);
        let content = to_export_text(&record);
        let save_rx = cx.prompt_for_new_path(&default_dir, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(dest))) = save_rx.await else {
                return;
            };
            let res = crate::runtime::spawn(async move {
                std::fs::write(&dest, content)?;
                Ok::<_, anyhow::Error>(dest)
            })
            .await;
            let _ = this.update(cx, |this, cx| match res {
                Ok(Ok(path)) => this.show_toast(format!("已导出至 {}", path.display()), cx),
                Ok(Err(err)) | Err(err) => {
                    this.error = Some(format!("导出失败: {err}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_preferences_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = self.config.clone();
        let remote_origin = self
            .connection
            .embedded
            .is_none()
            .then(|| self.connection.origin.clone())
            .filter(|origin| !origin.is_empty());
        let view = cx.new(|cx| PreferencesView::new(cfg, remote_origin, cx));
        window.focus(&view.focus_handle(cx), cx);
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &PreferencesEvent, window, cx| match ev {
            PreferencesEvent::Close => {
                this.modal = None;
                this.focus_root(window, cx);
                cx.notify();
            }
            PreferencesEvent::ConfigUpdated(cfg) => {
                this.config = (**cfg).clone();
                cx.notify();
            }
            PreferencesEvent::SystemProxyChanged => {
                this.sync_tray(cx);
                cx.notify();
            }
        });
        self.modal = Some(ActiveModal::Preferences { view, _sub: sub });
        cx.notify();
    }

    fn open_connection_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_connection_modal_impl(false, window, cx);
    }

    fn open_connection_modal_impl(&mut self, force_local: bool, window: &mut Window, cx: &mut Context<Self>) {
        let cfg = self.config.clone();
        let connected_embedded = self.connection.embedded.is_some();
        let active_ca_available = self.settings.as_ref().map(|s| s.ca_available);
        let active_ca_trusted = self.ca_trusted;
        let view = cx.new(|cx| {
            ConnectionModalView::new(
                cfg,
                connected_embedded,
                active_ca_available,
                active_ca_trusted,
                force_local,
                window,
                cx,
            )
        });
        // Move focus off main-window inputs: their `clean_on_escape` would otherwise consume Esc.
        window.focus(&view.focus_handle(cx), cx);
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &ConnectionModalEvent, window, cx| match ev {
            ConnectionModalEvent::Close => {
                this.modal = None;
                this.focus_root(window, cx);
                cx.notify();
            }
            ConnectionModalEvent::ConfigUpdated(cfg) => {
                this.config = cfg.clone();
                cx.notify();
            }
            ConnectionModalEvent::Connect(conn) => {
                this.connect(conn.clone(), window, cx);
            }
            ConnectionModalEvent::LocalProxyChanged => {
                this.sync_tray(cx);
                if this.connection.embedded.is_some() && this.settings.as_ref().is_some_and(|s| s.ca_available) {
                    this.check_active_ca_trust(false, cx);
                }
                cx.notify();
            }
            ConnectionModalEvent::CaTrustChanged => {
                if this.settings.as_ref().is_some_and(|s| s.ca_available) {
                    this.check_active_ca_trust(false, cx);
                }
            }
            ConnectionModalEvent::OpenPreferences => {
                // Defer so the connection modal's subscription is not dropped while it is dispatching.
                cx.defer_in(window, |this, window, cx| this.open_preferences_modal(window, cx));
            }
        });
        self.modal = Some(ActiveModal::Connection { view, _sub: sub });
        cx.notify();
    }

    fn refresh_recent_requests(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.get_recent_requests().await }).await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(Ok(reqs)) = res
                    && this.recent_requests != reqs
                {
                    this.recent_requests = reqs.clone();
                    let targets = this.targets.clone();
                    if let Some(ActiveModal::RecentRequests { view, .. }) = &this.modal {
                        view.update(cx, |v, cx| v.update_data(reqs, targets, cx));
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn open_recent_requests_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reqs = self.recent_requests.clone();
        let targets = self.targets.clone();
        let view = cx.new(|cx| RecentRequestsView::new(reqs, targets, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &RecentRequestsEvent, window, cx| match ev {
            RecentRequestsEvent::Close => {
                this.modal = None;
                cx.notify();
            }
            RecentRequestsEvent::Refresh => this.refresh_recent_requests(cx),
            RecentRequestsEvent::AddTarget(suffix) => {
                this.add_target(suffix.clone(), false, window, cx);
            }
        });
        self.modal = Some(ActiveModal::RecentRequests { view, _sub: sub });
        self.refresh_recent_requests(cx);
        cx.notify();
    }

    fn open_stub_modal(&mut self, record: Option<RecordDetail>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            self.error = Some("请先连接代理服务".to_owned());
            cx.notify();
            return;
        };
        let view = cx.new(|cx| StubRulesView::new(client, record, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &StubRulesEvent, window, cx| match ev {
            StubRulesEvent::Close => {
                this.modal = None;
                cx.notify();
            }
            StubRulesEvent::RulesChanged => {
                this.refresh_meta(window, cx);
            }
        });
        self.modal = Some(ActiveModal::StubRules { view, _sub: sub });
        cx.notify();
    }

    fn open_replay_modal(&mut self, record: RecordDetail, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let view = cx.new(|cx| ReplayModalView::new(client, &record, window, cx));
        let sub = cx.subscribe(&view, |this, _, ev: &ReplayModalEvent, cx| match ev {
            ReplayModalEvent::Close => {
                this.modal = None;
                cx.notify();
            }
            ReplayModalEvent::Toast(msg) => this.show_toast(msg.clone(), cx),
        });
        self.modal = Some(ActiveModal::Replay { view, _sub: sub });
        cx.notify();
    }

    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.dark_mode = !self.config.dark_mode;
        let mode = if self.config.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, Some(window), cx);
        let _ = profiles::save_config(&self.config);
        cx.notify();
    }
}

impl Render for MitmDesktopApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (border, bg, fg, muted, danger, warning, secondary, primary, primary_fg, is_dark) = {
            let t = cx.theme();
            (
                t.border,
                t.background,
                t.foreground,
                t.muted_foreground,
                t.danger,
                t.warning,
                t.secondary,
                t.primary,
                t.primary_foreground,
                t.is_dark(),
            )
        };
        let tls_error_total: i64 = self.tls_errors.iter().map(|g| g.count).sum();
        let ca_missing = self.settings.as_ref().is_some_and(|s| !s.ca_available);
        let ca_available = self.settings.as_ref().is_some_and(|s| s.ca_available);
        let is_local = self.client.as_ref().is_some_and(MitmClient::is_local);
        let (warn_bg, warn_fg) = status_colors(Some(400), is_dark);
        let font_scales = self.config.font_scales;
        let update_status = shell::current_update_status(cx);
        let show_update_banner = match &update_status {
            UpdateStatus::Available(rel) => {
                !self.update_banner_dismissed && self.config.skipped_update_version != rel.version
            }
            UpdateStatus::Downloading { .. } | UpdateStatus::Installing { .. } | UpdateStatus::ManualReady { .. } => {
                !self.update_banner_dismissed
            }
            _ => false,
        };

        let font_family = cx.theme().font_family.clone();

        div()
            .id("mitm-desktop-root")
            .track_focus(&self.focus_handle)
            .font_family(font_family)
            .when_some(crate::fonts::ui_font_fallbacks(), |mut el, fallbacks| {
                el.style().text.font_fallbacks = Some(fallbacks);
                el
            })
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let ks = &ev.keystroke;
                if ks.key == "escape" {
                    if this.lightbox.is_some() {
                        this.close_lightbox(window, cx);
                        return;
                    }
                    if this.modal.is_some() {
                        this.modal = None;
                        this.focus_root(window, cx);
                        cx.notify();
                        return;
                    }
                    if this.show_tls_errors {
                        this.show_tls_errors = false;
                        cx.notify();
                        return;
                    }
                    if this.show_detail {
                        this.close_detail(window, cx);
                    }
                    return;
                }
                if this.modal.is_some() || this.lightbox.is_some() {
                    return;
                }
                if ks.key == "/" && !ks.modifiers.control && !ks.modifiers.platform && !ks.modifiers.alt {
                    this.search_input.update(cx, |s, cx| s.focus(window, cx));
                    return;
                }
                if ks.modifiers.control || ks.modifiers.platform || ks.modifiers.alt {
                    return;
                }
                if ks.key == "down" || ks.key == "j" {
                    this.move_selection(1, window, cx);
                } else if ks.key == "up" || ks.key == "k" {
                    this.move_selection(-1, window, cx);
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(bg)
            .text_color(fg)
            .child(
                scaled(font_scales.factor(FontArea::Toolbar))
                    .flex()
                    .flex_col()
                    .child(self.render_control_strip(tls_error_total, cx))
                    .when(show_update_banner, |el| {
                        el.child(self.render_update_banner(&update_status, primary, cx))
                    })
                    .when_some(self.error.clone(), |el, err| {
                        el.child(
                            div()
                                .id("app-error-banner")
                                .role(Role::Alert)
                                .aria_label("错误提示")
                                .px(px(12.))
                                .py(px(6.))
                                .bg(danger.opacity(0.15))
                                .border_b_1()
                                .border_color(danger.opacity(0.35))
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_xs()
                                .text_color(danger)
                                .child(a11y_text("app-error-text", err))
                                .child(
                                    Button::new("err-dismiss")
                                        .xsmall()
                                        .ghost()
                                        .label("×")
                                        .accessibility_label("关闭错误提示")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.error = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                    })
                    .when(ca_missing && !self.ca_warning_dismissed, |el| {
                        el.child(
                            div()
                                .id("ca-warning-banner")
                                .role(Role::Alert)
                                .aria_label("MITM CA 未配置警告")
                                .px(px(12.))
                                .py(px(6.))
                                .bg(warn_bg)
                                .border_b_1()
                                .border_color(warning.opacity(0.35))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .text_xs()
                                .text_color(warn_fg)
                                .child(div().flex_1().min_w_0().child(a11y_text(
                                    "ca-warning-text",
                                    if is_local {
                                        "⚠ 当前内置代理未配置 MITM CA，无法进行 HTTPS MITM 解密和明文抓取。请前往「连接 → 内置代理」生成并配置 CA 后重启。"
                                    } else {
                                        "⚠ 当前远程代理未配置 MITM CA，无法进行 HTTPS MITM 解密和明文抓取（仅按普通隧道转发）。请在远程服务端启动参数中添加 --mitm-ca-cert <证书.pem> --mitm-ca-key <私钥.pem> 后重启。"
                                    },
                                )))
                                .child(
                                    div()
                                        .flex()
                                        .flex_none()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(if is_local {
                                            Button::new("ca-warn-open-local")
                                                .xsmall()
                                                .outline()
                                                .label("配置 CA")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.open_connection_modal_impl(true, window, cx);
                                                }))
                                        } else {
                                            Button::new("ca-warn-copy-flags")
                                                .xsmall()
                                                .outline()
                                                .label("复制参数示例")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if copy_text_to_clipboard(
                                                        "--mitm-ca-cert mitm-ca-cert.pem --mitm-ca-key mitm-ca-key.pem",
                                                    )
                                                    .is_ok()
                                                    {
                                                        this.show_toast("已复制服务端 CA 启动参数示例".to_owned(), cx);
                                                    }
                                                }))
                                        })
                                        .child(
                                            Button::new("ca-warn-dismiss")
                                                .xsmall()
                                                .ghost()
                                                .label("×")
                                                .accessibility_label("关闭 CA 未配置警告")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.ca_warning_dismissed = true;
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        )
                    })
                    .when(self.show_tls_errors && tls_error_total > 0, |el| {
                        el.child(
                            div()
                                .id("tls-errors-panel")
                                .role(Role::Region)
                                .aria_label("CA 未信任错误详情")
                                .px(px(12.))
                                .py(px(8.))
                                .bg(warning.opacity(0.12))
                                .border_b_1()
                                .border_color(border)
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            a11y_heading(
                                                "tls-err-heading",
                                                2,
                                                "CA 未信任错误 · 按域名 + 客户端 IP 聚合",
                                            )
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::SEMIBOLD),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.))
                                                .when(ca_available, |d| {
                                                    d.child(
                                                        Button::new("tls-err-trust-ca")
                                                            .xsmall()
                                                            .primary()
                                                            .loading(self.trusting_ca)
                                                            .disabled(self.trusting_ca)
                                                            .label(if self.trusting_ca { "信任中…" } else { "一键信任 CA" })
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                this.trust_active_ca(cx);
                                                            })),
                                                    )
                                                })
                                                .child(
                                                    Button::new("tls-err-clear")
                                                        .xsmall()
                                                        .outline()
                                                        .loading(self.clearing_tls_errors)
                                                        .disabled(self.clearing_tls_errors)
                                                        .label(if self.clearing_tls_errors { "清空中…" } else { "清空统计" })
                                                        .on_click(cx.listener(|this, _, window, cx| {
                                                            this.clear_tls_errors(window, cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new("tls-err-close")
                                                        .xsmall()
                                                        .ghost()
                                                        .label("×")
                                                        .accessibility_label("关闭 CA 未信任错误面板")
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.show_tls_errors = false;
                                                            cx.notify();
                                                        })),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("tls-err-list")
                                        .role(Role::List)
                                        .aria_label("CA 未信任错误列表")
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.))
                                        .children(self.tls_errors.iter().enumerate().map(|(i, g)| {
                                            div()
                                                .id(SharedString::from(format!("tls-err-row-{i}")))
                                                .role(Role::ListItem)
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .text_xs()
                                                .child(a11y_text("host", format!("{} · {}", g.authority, g.client_ip)))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .gap(px(10.))
                                                        .child(
                                                            div()
                                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                                .child(a11y_text("cnt", format!("{} 次", g.count))),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_color(muted)
                                                                .child(a11y_text("time", format_time(g.last_seen_ms))),
                                                        ),
                                                )
                                        })),
                                ),
                        )
                    })
                    .when(self.show_body_limit_menu, |el| {
                        let current_limit = self.settings.as_ref().map(|s| s.body_limit_bytes).unwrap_or(1_048_576);
                        el.child(
                            div()
                                .id("body-limit-menu")
                                .role(Role::Group)
                                .aria_label("选择单条 Body 抓取上限")
                                .px(px(12.))
                                .py(px(6.))
                                .bg(secondary.opacity(0.6))
                                .border_b_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(a11y_text("blim-prompt", "选择单条 Body 抓取上限：")),
                                )
                                .children(BODY_LIMITS.iter().map(|&(bytes, label)| {
                                    let active = current_limit == bytes;
                                    Button::new(SharedString::from(format!("blim-{bytes}")))
                                        .xsmall()
                                        .label(label)
                                        .toggled(active)
                                        .accessibility_label(format!("单条 Body 抓取上限 {label}"))
                                        .when(active, |b| b.primary())
                                        .when(!active, |b| b.outline())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.show_body_limit_menu = false;
                                            this.patch_settings(
                                                SettingsPatch {
                                                    body_limit_bytes: Some(bytes),
                                                    ..Default::default()
                                                },
                                                window,
                                                cx,
                                            );
                                        }))
                                })),
                        )
                    }),
            )
            .child(
                // Main three-pane resizable workspace
                div().flex_1().overflow_hidden().child(
                    h_resizable("mitm-workspace")
                        .child(
                            resizable_panel()
                                .size(px(260.))
                                .size_range(SIDEBAR_MIN_WIDTH..px(460.))
                                .child(
                                    scaled(font_scales.factor(FontArea::Sidebar))
                                        .size_full()
                                        .child(self.render_sidebar(cx)),
                                ),
                        )
                        .child(
                            resizable_panel().size_range(RECORDS_MIN_WIDTH..px(2400.)).child(
                                scaled(font_scales.factor(FontArea::Records))
                                    .size_full()
                                    .child(self.render_records_panel(cx)),
                            ),
                        )
                        .when(self.show_detail, |group| {
                            let width = detail_width_range(window, font_scales.factor(FontArea::Detail));
                            group.child(
                                resizable_panel().size(width.start).size_range(width).child(
                                    scaled(font_scales.factor(FontArea::Detail))
                                        .size_full()
                                        .child(self.detail_view.clone()),
                                ),
                            )
                        }),
                ),
            )
            .when_some(self.toast.clone(), |el, msg| {
                el.child(
                    scaled(font_scales.factor(FontArea::Dialogs))
                        .absolute()
                        .bottom(px(16.))
                        .right(px(16.))
                        .child(
                            div()
                                .id("app-toast")
                                .role(Role::Status)
                                .px(px(12.))
                                .py(px(8.))
                                .rounded(px(6.))
                                .bg(primary)
                                .text_color(primary_fg)
                                .text_xs()
                                .shadow_md()
                                .child(a11y_text("app-toast-text", msg)),
                        ),
                )
            })
            .when_some(self.render_active_modal(window, cx), |el, modal_el| el.child(modal_el))
            .when_some(self.render_lightbox(cx), |el, lb| el.child(lb))
    }
}

impl MitmDesktopApp {
    fn render_control_strip(&self, tls_error_total: i64, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let capture_enabled = self.settings.as_ref().map(|s| s.capture_enabled).unwrap_or(false);
        let capture_locked = self.settings.as_ref().map(|s| s.capture_cli_managed).unwrap_or(false);
        let ca_state = self.settings.as_ref().map(|s| s.ca_available);
        let db_bytes = self.settings.as_ref().map(|s| s.db_bytes).unwrap_or(0);
        let is_local = self.client.as_ref().is_some_and(MitmClient::is_local);
        let live_label = if !self.live {
            "○ 重连中"
        } else if is_local {
            "● 本地直连"
        } else {
            "● 实时"
        };
        let body_limit_label = self
            .settings
            .as_ref()
            .and_then(|s| {
                BODY_LIMITS
                    .iter()
                    .find(|(b, _)| *b == s.body_limit_bytes)
                    .map(|(_, l)| *l)
            })
            .unwrap_or("1 MiB");

        let records_stats = format!("{} 条 · {}", self.records_total, format_bytes(db_bytes));

        div()
            .id("mitm-toolbar")
            .role(Role::Toolbar)
            .aria_label("主工具栏")
            .px(px(12.))
            .py(px(8.))
            .border_b_1()
            .border_color(border)
            .bg(theme.title_bar)
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                // Left controls: Connection + Capture + Retention + Body Limit + Modals
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Button::new("btn-connection")
                            .small()
                            .outline()
                            .label(format!("🔌 {}", self.connection.name))
                            .accessibility_id("btn-connection")
                            .accessibility_label(if self.connection.origin.is_empty() {
                                format!("当前连接：{}，点击管理连接", self.connection.name)
                            } else {
                                format!(
                                    "当前连接：{}（{}），点击管理连接",
                                    self.connection.name, self.connection.origin
                                )
                            })
                            .tooltip(format!("当前连接：{}（点击切换或管理连接）", self.connection.origin))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_connection_modal(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .pl(px(4.))
                            .child(div().text_xs().child(if capture_locked {
                                "明文抓取(参数锁定)"
                            } else {
                                "明文抓取"
                            }))
                            .child(
                                Switch::new("sw-capture")
                                    .small()
                                    .checked(capture_enabled)
                                    .disabled(capture_locked || self.settings.is_none())
                                    .accessibility_label(if capture_locked {
                                        "明文抓取（参数锁定）"
                                    } else {
                                        "明文抓取"
                                    })
                                    .on_change(cx.listener(|this, checked, window, cx| {
                                        this.patch_settings(
                                            SettingsPatch {
                                                capture_enabled: Some(*checked),
                                                ..Default::default()
                                            },
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(div().text_xs().text_color(muted).child("留存"))
                            .child(
                                div().w(rpx(72.)).child(
                                    Input::new(&self.max_records_input)
                                        .xsmall()
                                        .aria_label("最大留存记录数")
                                        .accessibility_id("input-max-records"),
                                ),
                            )
                            .when(self.max_records_dirty, |d| {
                                d.child(
                                    Button::new("btn-apply-max")
                                        .xsmall()
                                        .primary()
                                        .label("应用")
                                        .accessibility_id("btn-apply-max")
                                        .accessibility_label("应用最大留存记录数")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.commit_max_records(cx);
                                        })),
                                )
                            }),
                    )
                    .child(
                        Button::new("btn-body-limit")
                            .xsmall()
                            .outline()
                            .aria_expanded(self.show_body_limit_menu)
                            .label(format!("Body 上限: {body_limit_label} ▾"))
                            .accessibility_id("btn-body-limit")
                            .accessibility_label(format!("单条 Body 抓取上限：{body_limit_label}"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_body_limit_menu = !this.show_body_limit_menu;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-recent")
                            .small()
                            .outline()
                            .label("最近请求")
                            .accessibility_id("btn-recent")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_recent_requests_modal(window, cx);
                            })),
                    )
                    .child(
                        Button::new("btn-stubs")
                            .small()
                            .outline()
                            .label("Stub 规则")
                            .accessibility_id("btn-stubs")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_stub_modal(None, window, cx);
                            })),
                    ),
            )
            .child(
                // Right status strip
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .when_some(ca_state, |d, ca_available| {
                        if ca_available {
                            let trust_btn = match self.ca_trusted {
                                Some(true) => Button::new("btn-trust-ca")
                                    .xsmall()
                                    .outline()
                                    .loading(self.checking_ca_trust)
                                    .disabled(self.trusting_ca || self.checking_ca_trust)
                                    .label("✓ CA 已信任")
                                    .accessibility_id("btn-trust-ca")
                                    .accessibility_label("CA 已信任，点击重新检查")
                                    .tooltip("当前代理的 MITM CA 已被本机系统信任（点击重新检查）")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.check_active_ca_trust(true, cx);
                                    })),
                                Some(false) => Button::new("btn-trust-ca")
                                    .xsmall()
                                    .warning()
                                    .loading(self.trusting_ca)
                                    .disabled(self.trusting_ca)
                                    .label(if self.trusting_ca {
                                        "信任中…"
                                    } else {
                                        "⚠ 信任 CA"
                                    })
                                    .accessibility_id("btn-trust-ca")
                                    .accessibility_label("未信任 CA，点击安装并信任")
                                    .tooltip("检测到本机系统尚未信任当前代理的 MITM CA，点击一键安装并信任")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.trust_active_ca(cx);
                                    })),
                                None => Button::new("btn-trust-ca")
                                    .xsmall()
                                    .outline()
                                    .loading(self.trusting_ca)
                                    .disabled(self.trusting_ca)
                                    .label(if self.trusting_ca { "信任中…" } else { "信任 CA" })
                                    .accessibility_id("btn-trust-ca")
                                    .tooltip("将当前代理的 MITM CA 证书一键安装到当前用户的系统信任库")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.trust_active_ca(cx);
                                    })),
                            };
                            d.child(trust_btn).child(
                                Button::new("btn-dl-ca")
                                    .xsmall()
                                    .outline()
                                    .label("下载 CA")
                                    .accessibility_id("btn-dl-ca")
                                    .tooltip("导出服务端 MITM CA 证书到本地")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.download_ca_dialog(cx);
                                    })),
                            )
                        } else {
                            d.child(
                                Button::new("btn-ca-missing")
                                    .xsmall()
                                    .warning()
                                    .aria_expanded(!self.ca_warning_dismissed)
                                    .label("⚠ 未配置 CA")
                                    .accessibility_id("btn-ca-missing")
                                    .tooltip("当前代理未配置 MITM CA，无法进行 HTTPS MITM 解密（点击展开或收起说明）")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ca_warning_dismissed = !this.ca_warning_dismissed;
                                        cx.notify();
                                    })),
                            )
                        }
                    })
                    .when(tls_error_total > 0, |d| {
                        d.child(
                            Button::new("btn-tls-err")
                                .xsmall()
                                .warning()
                                .aria_expanded(self.show_tls_errors)
                                .label(format!("⚠ CA 未信任 {tls_error_total}"))
                                .accessibility_id("btn-tls-err")
                                .accessibility_label(format!("CA 未信任错误 {tls_error_total} 次，点击展开详情"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_tls_errors = !this.show_tls_errors;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("status-live")
                            .role(Role::Status)
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(if self.live {
                                theme.success.opacity(0.18)
                            } else {
                                theme.warning.opacity(0.18)
                            })
                            .text_color(if self.live { theme.success } else { theme.warning })
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .whitespace_nowrap()
                            .child(a11y_text("status-live-text", live_label)),
                    )
                    .child(
                        div()
                            .id("status-records")
                            .role(Role::Status)
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(theme.secondary)
                            .text_color(theme.foreground)
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .whitespace_nowrap()
                            .child(a11y_text("status-records-text", records_stats)),
                    )
                    .child(
                        Button::new("btn-clear-records")
                            .xsmall()
                            .danger()
                            .ghost()
                            .disabled(self.records_total == 0)
                            .label("清空记录")
                            .accessibility_id("btn-clear-records")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.modal = Some(ActiveModal::ConfirmClear);
                                this.focus_root(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("btn-theme")
                            .xsmall()
                            .ghost()
                            .label(if self.config.dark_mode { "☀" } else { "☾" })
                            .accessibility_id("btn-theme")
                            .accessibility_label(if self.config.dark_mode {
                                "切换为浅色主题"
                            } else {
                                "切换为深色主题"
                            })
                            .tooltip("切换明暗主题")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_theme(window, cx);
                            })),
                    )
                    .child({
                        let update_status = shell::current_update_status(cx);
                        let (ver_label, has_update) = match &update_status {
                            UpdateStatus::Available(rel) => (format!("↑ v{}", rel.version), true),
                            UpdateStatus::Downloading { downloaded, total, .. } => match total {
                                Some(t) if *t > 0 => {
                                    let pct = ((*downloaded as f64 / *t as f64) * 100.0).clamp(0.0, 100.0);
                                    (format!("更新 {pct:.0}%"), true)
                                }
                                _ => ("下载更新中…".to_owned(), true),
                            },
                            UpdateStatus::Installing { .. } => ("安装更新中…".to_owned(), true),
                            _ => (version::display_tag(), false),
                        };
                        let tooltip = if has_update {
                            format!("发现更新 · 当前 {}（点击查看更新）", version::long_version())
                        } else {
                            format!("当前版本：{}（点击检查更新）", version::long_version())
                        };
                        let btn = Button::new("btn-version")
                            .xsmall()
                            .label(ver_label)
                            .accessibility_id("btn-version")
                            .accessibility_label(tooltip.clone())
                            .tooltip(tooltip)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_preferences_modal(window, cx);
                            }));
                        if has_update { btn.primary() } else { btn.ghost() }
                    })
                    .child(
                        Button::new("btn-preferences")
                            .xsmall()
                            .ghost()
                            .label("⚙")
                            .accessibility_id("btn-preferences")
                            .accessibility_label("打开设置")
                            .tooltip("设置")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_preferences_modal(window, cx);
                            })),
                    ),
            )
    }

    fn render_update_banner(
        &self, status: &UpdateStatus, primary: gpui::Hsla, cx: &mut Context<Self>,
    ) -> Stateful<gpui::Div> {
        let mut bar = div()
            .id("update-banner")
            .role(Role::Status)
            .aria_label("应用更新通知")
            .px(px(12.))
            .py(px(6.))
            .bg(primary.opacity(0.12))
            .border_b_1()
            .border_color(primary.opacity(0.30))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .text_xs()
            .text_color(primary);

        match status {
            UpdateStatus::Available(rel) => {
                let rel_install = rel.clone();
                let rel_url = rel.html_url.clone();
                let skip_ver = rel.version.clone();
                let has_asset = rel.asset.is_some();
                bar = bar
                    .child(div().flex_1().min_w_0().child(a11y_text(
                        "upd-banner-text",
                        format!("发现新版本 v{}（当前 {}）", rel.version, version::display_tag()),
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .when(has_asset, |d| {
                                d.child(
                                    Button::new("upd-banner-install")
                                        .xsmall()
                                        .primary()
                                        .label("立即更新")
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            shell::trigger_update_install(rel_install.clone(), cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("upd-banner-notes")
                                    .xsmall()
                                    .outline()
                                    .label("查看说明")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Err(err) = updater::open_url_in_browser(&rel_url) {
                                            this.error = Some(err.to_string());
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("upd-banner-skip")
                                    .xsmall()
                                    .ghost()
                                    .label("忽略此版本")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.config.skipped_update_version = skip_ver.clone();
                                        let _ = profiles::save_config(&this.config);
                                        this.update_banner_dismissed = true;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("upd-banner-dismiss")
                                    .xsmall()
                                    .ghost()
                                    .label("×")
                                    .accessibility_label("关闭更新提示")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.update_banner_dismissed = true;
                                        cx.notify();
                                    })),
                            ),
                    );
            }
            UpdateStatus::Downloading {
                release,
                downloaded,
                total,
            } => {
                let text = match total {
                    Some(t) if *t > 0 => format!(
                        "正在下载 MITM Desktop v{}：{} / {} ({:.0}%)…",
                        release.version,
                        format_bytes(*downloaded),
                        format_bytes(*t),
                        (*downloaded as f64 / *t as f64 * 100.0).clamp(0.0, 100.0)
                    ),
                    _ => format!("正在下载 MITM Desktop v{}：{}…", release.version, format_bytes(*downloaded)),
                };
                bar = bar.child(div().flex_1().min_w_0().child(a11y_text("upd-banner-text", text)));
            }
            UpdateStatus::Installing { version: ver } => {
                bar = bar.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(a11y_text("upd-banner-text", format!("正在安装 v{ver} 并准备重启应用…"))),
                );
            }
            UpdateStatus::ManualReady {
                version: ver,
                downloaded_path,
                message,
            } => {
                let dir = downloaded_path.parent().unwrap_or(downloaded_path).to_path_buf();
                bar = bar
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(a11y_text("upd-banner-text", format!("v{ver} 安装包已就绪：{message}"))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Button::new("upd-banner-open-dir")
                                    .xsmall()
                                    .outline()
                                    .label("打开目录")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Err(err) = updater::open_path_in_os(&dir) {
                                            this.error = Some(err.to_string());
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new("upd-banner-manual-dismiss")
                                    .xsmall()
                                    .ghost()
                                    .label("×")
                                    .accessibility_label("关闭更新提示")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.update_banner_dismissed = true;
                                        cx.notify();
                                    })),
                            ),
                    );
            }
            _ => {}
        }

        bar
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let active_bg = theme.accent;

        let enabled_targets = self.targets.iter().filter(|t| t.enabled).count();
        let group_query = self.group_search_input.read(cx).value().trim().to_owned();
        let filtered_groups = filter_url_groups(&self.groups, &group_query, &self.target_suffix_filter);
        let group_filtered = !group_query.is_empty() || !self.target_suffix_filter.is_empty();

        div()
            .id("mitm-sidebar")
            .role(Role::Navigation)
            .aria_label("侧边栏导航")
            .size_full()
            .bg(theme.sidebar)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                // Targets section
                div()
                    .id("targets-section")
                    .role(Role::Region)
                    .aria_label("解密域名后缀")
                    .p(px(10.))
                    .border_b_1()
                    .border_color(border)
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                a11y_heading("targets-heading", 2, "解密域名后缀")
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD),
                            )
                            .child(div().text_xs().text_color(muted).child(a11y_text(
                                "targets-count",
                                if !self.targets.is_empty() && enabled_targets < self.targets.len() {
                                    format!("{enabled_targets}/{}", self.targets.len())
                                } else {
                                    self.targets.len().to_string()
                                },
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(4.))
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.new_target_input)
                                        .xsmall()
                                        .cleanable(true)
                                        .aria_label("添加解密域名后缀")
                                        .accessibility_id("input-new-target"),
                                ),
                            )
                            .child(
                                Button::new("btn-add-target")
                                    .xsmall()
                                    .primary()
                                    .label("添加")
                                    .accessibility_id("btn-add-target")
                                    .accessibility_label("添加解密域名后缀")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit_new_target(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("targets-scroll")
                            .role(Role::List)
                            .aria_label("解密域名后缀列表")
                            .max_h(rpx(180.))
                            .overflow_y_scrollbar()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .when(self.targets.is_empty(), |d| {
                                d.child(
                                    div()
                                        .py(px(6.))
                                        .text_xs()
                                        .text_color(muted)
                                        .child(a11y_text("targets-empty", "尚未配置目标后缀")),
                                )
                            })
                            .children(self.targets.iter().map(|target| {
                                let is_active = self.target_suffix_filter == target.suffix;
                                let suf_click = target.suffix.clone();
                                let tid = target.id;
                                let next_en = !target.enabled;
                                let filter_label = format!(
                                    "按域名后缀 {} 筛选{}",
                                    target.suffix,
                                    if target.cli_managed { "（参数管理）" } else { "" }
                                );
                                div()
                                    .id(SharedString::from(format!("tgt-{}", target.id)))
                                    .role(Role::ListItem)
                                    .px(px(6.))
                                    .py(px(4.))
                                    .rounded(px(5.))
                                    .when(is_active, |d| d.bg(active_bg))
                                    .when(!target.enabled, |d| d.opacity(0.55))
                                    .hover(|s| s.bg(active_bg.opacity(0.6)))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("tgt-flt-{tid}")))
                                            .role(Role::Button)
                                            .aria_toggled(if is_active { Toggled::True } else { Toggled::False })
                                            .aria_label(filter_label)
                                            .flex_1()
                                            .overflow_hidden()
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if this.target_suffix_filter == suf_click {
                                                    this.target_suffix_filter.clear();
                                                } else {
                                                    this.target_suffix_filter = suf_click.clone();
                                                }
                                                this.expanded_host.clear();
                                                cx.notify();
                                            }))
                                            .flex()
                                            .items_center()
                                            .gap(px(4.))
                                            .child(div().text_xs().truncate().child(target.suffix.clone()))
                                            .when(target.cli_managed, |d| {
                                                d.child(badge_pill("参数", theme.secondary, muted))
                                            }),
                                    )
                                    .child(
                                        Switch::new(SharedString::from(format!("tgt-sw-{tid}")))
                                            .xsmall()
                                            .checked(target.enabled)
                                            .accessibility_label(format!("启用解密域名后缀 {}", target.suffix))
                                            .on_change(cx.listener(move |this, _, window, cx| {
                                                this.toggle_target(tid, next_en, window, cx);
                                            })),
                                    )
                                    .when(!target.cli_managed, |d| {
                                        let suf_delete = target.suffix.clone();
                                        d.child(
                                            Button::new(SharedString::from(format!("tgt-del-{tid}")))
                                                .xsmall()
                                                .ghost()
                                                .danger()
                                                .label("×")
                                                .accessibility_label(format!("删除解密域名后缀 {}", target.suffix))
                                                .tooltip(format!("删除 {}", target.suffix))
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.confirm_delete_target(tid, suf_delete.clone(), window, cx);
                                                })),
                                        )
                                    })
                            })),
                    ),
            )
            .child(
                // URL Groups tree
                div()
                    .id("url-groups-section")
                    .role(Role::Region)
                    .aria_label("URL 分类")
                    .flex_1()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .p(px(10.))
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                a11y_heading("url-groups-heading", 2, "URL 分类")
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD),
                            )
                            .child(div().text_xs().text_color(muted).child(a11y_text(
                                "url-groups-count",
                                if group_filtered {
                                    format!("{}/{}", filtered_groups.len(), self.groups.len())
                                } else {
                                    self.groups.len().to_string()
                                },
                            ))),
                    )
                    .when(!self.target_suffix_filter.is_empty(), |el| {
                        el.child(
                            Button::new("clear-suf-filter")
                                .xsmall()
                                .outline()
                                .label(format!("仅看后缀 {} ×", self.target_suffix_filter))
                                .accessibility_label(format!("清除域名后缀 {} 筛选", self.target_suffix_filter))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.target_suffix_filter.clear();
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Input::new(&self.group_search_input)
                            .xsmall()
                            .cleanable(true)
                            .aria_label("搜索 URL 分类")
                            .accessibility_id("input-group-search"),
                    )
                    .child(
                        div()
                            .id("groups-scroll")
                            .role(Role::Tree)
                            .aria_label("URL 分类树")
                            .flex_1()
                            .overflow_y_scrollbar()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .id("grp-all")
                                    .role(Role::TreeItem)
                                    .aria_label("全部请求")
                                    .aria_selected(self.filter.host.is_empty())
                                    .aria_level(1)
                                    .px(px(8.))
                                    .py(px(5.))
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .when(self.filter.host.is_empty(), |d| d.bg(active_bg))
                                    .hover(|s| s.bg(active_bg.opacity(0.6)))
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.filter.host.clear();
                                        this.filter.path.clear();
                                        this.expanded_host.clear();
                                        this.reset_and_reload_records(cx);
                                    }))
                                    .child("全部请求"),
                            )
                            .children(filtered_groups.into_iter().map(|group| {
                                let expanded = !group_query.is_empty() || self.expanded_host == group.host;
                                let is_host_active = self.filter.host == group.host && self.filter.path.is_empty();
                                let host_name = group.host.clone();
                                let host_for_paths = group.host.clone();
                                let host_aria = format!("{}（{} 条请求）", group.host, group.count);

                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("grp-h-{}", group.host)))
                                            .role(Role::TreeItem)
                                            .aria_label(host_aria)
                                            .aria_expanded(expanded)
                                            .aria_selected(is_host_active)
                                            .aria_level(1)
                                            .px(px(8.))
                                            .py(px(5.))
                                            .rounded(px(5.))
                                            .cursor_pointer()
                                            .when(is_host_active, |d| d.bg(active_bg))
                                            .hover(|s| s.bg(active_bg.opacity(0.6)))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(4.))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.filter.host = host_name.clone();
                                                this.filter.path.clear();
                                                if this.expanded_host == host_name {
                                                    this.expanded_host.clear();
                                                } else {
                                                    this.expanded_host = host_name.clone();
                                                }
                                                this.reset_and_reload_records(cx);
                                            }))
                                            .child(div().text_xs().truncate().child(format!(
                                                "{} {}",
                                                if expanded { "▾" } else { "▸" },
                                                group.host
                                            )))
                                            .child(div().text_xs().text_color(muted).child(group.count.to_string())),
                                    )
                                    .when(expanded, |d| {
                                        d.children(group.paths.into_iter().enumerate().map(|(pidx, pitem)| {
                                            let active_path =
                                                self.filter.host == host_for_paths && self.filter.path == pitem.path;
                                            let h_click = host_for_paths.clone();
                                            let p_click = pitem.path.clone();
                                            let path_aria = format!("{}（{} 条请求）", pitem.path, pitem.count);
                                            div()
                                                .id(SharedString::from(format!("grp-p-{}-{pidx}", host_for_paths)))
                                                .role(Role::TreeItem)
                                                .aria_label(path_aria)
                                                .aria_selected(active_path)
                                                .aria_level(2)
                                                .pl(px(20.))
                                                .pr(px(8.))
                                                .py(px(4.))
                                                .rounded(px(5.))
                                                .cursor_pointer()
                                                .when(active_path, |d| d.bg(active_bg))
                                                .hover(|s| s.bg(active_bg.opacity(0.6)))
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(4.))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if active_path {
                                                        this.filter.path.clear();
                                                    } else {
                                                        this.filter.host = h_click.clone();
                                                        this.expanded_host = h_click.clone();
                                                        this.filter.path = p_click.clone();
                                                    }
                                                    this.reset_and_reload_records(cx);
                                                }))
                                                .child(div().text_xs().text_color(muted).truncate().child(pitem.path))
                                                .child(div().text_xs().text_color(muted).child(pitem.count.to_string()))
                                        }))
                                    })
                            })),
                    ),
            )
    }

    fn render_records_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let has_filters = !self.filter.is_empty();
        let record_count = self.records.len();

        div()
            .id("mitm-records-panel")
            .role(Role::Main)
            .aria_label("MITM 请求记录")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                // Filters bar
                div()
                    .id("records-filter-bar")
                    .role(Role::Search)
                    .aria_label("请求筛选栏")
                    .px(px(10.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(border)
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div().flex_1().min_w(rpx(160.)).child(
                                    Input::new(&self.search_input)
                                        .xsmall()
                                        .cleanable(true)
                                        .aria_label("搜索 URL 或路径")
                                        .accessibility_id("input-search-url"),
                                ),
                            )
                            .child(
                                div().w(rpx(115.)).child(
                                    Input::new(&self.client_ip_input)
                                        .xsmall()
                                        .cleanable(true)
                                        .aria_label("按客户端 IP 筛选")
                                        .accessibility_id("input-filter-ip"),
                                ),
                            )
                            .child(
                                div().w(rpx(74.)).child(
                                    Input::new(&self.status_input)
                                        .xsmall()
                                        .cleanable(true)
                                        .aria_label("按状态码筛选")
                                        .accessibility_id("input-filter-status"),
                                ),
                            )
                            .child(
                                div()
                                    .id("records-method-filters")
                                    .role(Role::Group)
                                    .aria_label("按 HTTP 方法筛选")
                                    .flex()
                                    .gap(px(2.))
                                    .children(METHODS.iter().map(|&m| {
                                        let active = self.filter.method == m;
                                        let label = if m.is_empty() { "全部" } else { m };
                                        let m_val = m.to_owned();
                                        Button::new(SharedString::from(format!("flt-m-{label}")))
                                            .xsmall()
                                            .label(label)
                                            .toggled(active)
                                            .accessibility_label(format!("筛选方法：{label}"))
                                            .when(active, |b| b.primary())
                                            .when(!active, |b| b.outline())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.filter.method = m_val.clone();
                                                this.reset_and_reload_records(cx);
                                            }))
                                    })),
                            ),
                    )
                    .when(has_filters, |el| {
                        el.child(
                            div()
                                .id("records-active-chips")
                                .role(Role::Group)
                                .aria_label("当前筛选条件")
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(4.))
                                .when(!self.filter.host.is_empty(), |d| {
                                    d.child(
                                        Button::new("chip-host")
                                            .xsmall()
                                            .outline()
                                            .label(format!("host: {} ×", self.filter.host))
                                            .accessibility_label(format!("移除 host {} 筛选", self.filter.host))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.filter.host.clear();
                                                this.filter.path.clear();
                                                this.expanded_host.clear();
                                                this.reset_and_reload_records(cx);
                                            })),
                                    )
                                })
                                .when(!self.filter.path.is_empty(), |d| {
                                    d.child(
                                        Button::new("chip-path")
                                            .xsmall()
                                            .outline()
                                            .label(format!("path: {} ×", self.filter.path))
                                            .accessibility_label(format!("移除 path {} 筛选", self.filter.path))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.filter.path.clear();
                                                this.reset_and_reload_records(cx);
                                            })),
                                    )
                                })
                                .when(!self.filter.method.is_empty(), |d| {
                                    d.child(
                                        Button::new("chip-method")
                                            .xsmall()
                                            .outline()
                                            .label(format!("{} ×", self.filter.method))
                                            .accessibility_label(format!("移除方法 {} 筛选", self.filter.method))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.filter.method.clear();
                                                this.reset_and_reload_records(cx);
                                            })),
                                    )
                                })
                                .when(!self.filter.status.is_empty(), |d| {
                                    d.child(
                                        Button::new("chip-status")
                                            .xsmall()
                                            .outline()
                                            .label(format!("状态 {} ×", self.filter.status))
                                            .accessibility_label(format!("移除状态码 {} 筛选", self.filter.status))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.filter.status.clear();
                                                this.status_input.update(cx, |s, cx| s.set_value("", window, cx));
                                                this.reset_and_reload_records(cx);
                                            })),
                                    )
                                })
                                .when(!self.filter.client_ip.is_empty(), |d| {
                                    d.child(
                                        Button::new("chip-ip")
                                            .xsmall()
                                            .outline()
                                            .label(format!("客户端 {} ×", self.filter.client_ip))
                                            .accessibility_label(format!("移除客户端 IP {} 筛选", self.filter.client_ip))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.filter.client_ip.clear();
                                                this.client_ip_input.update(cx, |s, cx| s.set_value("", window, cx));
                                                this.reset_and_reload_records(cx);
                                            })),
                                    )
                                })
                                .when(!self.filter.q.is_empty(), |d| {
                                    d.child(
                                        Button::new("chip-q")
                                            .xsmall()
                                            .outline()
                                            .label(format!("搜索 “{}” ×", self.filter.q))
                                            .accessibility_label(format!("移除关键词 {} 筛选", self.filter.q))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.filter.q.clear();
                                                this.search_input.update(cx, |s, cx| s.set_value("", window, cx));
                                                this.reset_and_reload_records(cx);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("chip-reset-all")
                                        .xsmall()
                                        .ghost()
                                        .label("清除筛选")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.reset_filters(window, cx);
                                        })),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .id("records-table")
                    .role(Role::Table)
                    .aria_label(format!("MITM 请求记录表，已加载 {} / 共 {} 条", record_count, self.records_total))
                    .aria_row_count(record_count + 1)
                    .aria_column_count(7)
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(
                        // Table header
                        div()
                            .id("records-table-header")
                            .role(Role::Row)
                            .aria_row_index(1)
                            .px(px(10.))
                            .py(px(6.))
                            .border_b_1()
                            .border_color(border)
                            .bg(theme.table_head)
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.table_head_foreground)
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("col-time")
                                    .role(Role::ColumnHeader)
                                    .aria_column_index(1)
                                    .aria_label("时间")
                                    .w(COL_TIME)
                                    .flex_shrink_0()
                                    .child("时间"),
                            )
                            .child(
                                div()
                                    .id("col-client")
                                    .role(Role::ColumnHeader)
                                    .aria_column_index(2)
                                    .aria_label("客户端")
                                    .w(COL_CLIENT)
                                    .flex_shrink_0()
                                    .child("客户端"),
                            )
                            .child(
                                div()
                                    .id("col-method")
                                    .role(Role::ColumnHeader)
                                    .aria_column_index(3)
                                    .aria_label("方法")
                                    .w(COL_METHOD)
                                    .flex_shrink_0()
                                    .child("方法"),
                            )
                            .child(
                                div()
                                    .id("col-url")
                                    .role(Role::ColumnHeader)
                                    .aria_column_index(4)
                                    .aria_label("URL")
                                    .flex_1()
                                    .min_w_0()
                                    .child("URL"),
                            )
                            .child(
                                div()
                                    .id("col-status")
                                    .role(Role::ColumnHeader)
                                    .aria_column_index(5)
                                    .aria_label("状态")
                                    .w(COL_STATUS)
                                    .flex_shrink_0()
                                    .child("状态"),
                            )
                            .child(
                                div()
                                    .id("col-duration")
                                    .role(Role::ColumnHeader)
                                    .aria_column_index(6)
                                    .aria_label("耗时")
                                    .w(COL_DURATION)
                                    .flex_shrink_0()
                                    .child("耗时"),
                            )
                            .child(
                                div()
                                    .id("col-capture")
                                    .role(Role::ColumnHeader)
                                    .aria_column_index(7)
                                    .aria_label("抓取")
                                    .w(COL_CAPTURE)
                                    .flex_shrink_0()
                                    .child("抓取"),
                            ),
                    )
                    .child(if record_count == 0 {
                        let ca_missing = self.settings.as_ref().is_some_and(|s| !s.ca_available);
                        let is_local = self.client.as_ref().is_some_and(MitmClient::is_local);
                        div()
                            .id("records-empty")
                            .role(Role::Status)
                            .flex_1()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap(px(6.))
                            .text_color(muted)
                            .child(div().text_sm().child(a11y_text(
                                "records-empty-title",
                                if has_filters {
                                    "没有匹配的记录"
                                } else if ca_missing {
                                    "未配置 MITM CA，无法解密 HTTPS 流量"
                                } else {
                                    "等待 MITM 流量"
                                },
                            )))
                            .child(div().text_xs().child(a11y_text(
                                "records-empty-hint",
                                if has_filters {
                                    "试试放宽筛选条件"
                                } else if ca_missing {
                                    if is_local {
                                        "请前往「连接 → 内置代理」生成或配置 CA 证书并重启内置代理"
                                    } else {
                                        "远程服务端需通过 --mitm-ca-cert 与 --mitm-ca-key 配置 CA 后重启，MITM 解密与明文抓取才会生效"
                                    }
                                } else if cfg!(target_os = "macos") {
                                    "命中目标的 HTTPS 请求会实时出现在这里（可在左上角连接按钮或菜单栏「连接…」管理本地与远程代理）"
                                } else {
                                    "命中目标的 HTTPS 请求会实时出现在这里（可在左上角连接按钮或系统托盘「连接…」管理本地与远程代理）"
                                },
                            )))
                            .into_any_element()
                    } else {
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .child(
                                uniform_list(
                                    "mitm-records-list",
                                    record_count,
                                    cx.processor(|this, range: std::ops::Range<usize>, _w, cx| {
                                        let theme = cx.theme();
                                        let border = theme.border;
                                        let muted = theme.muted_foreground;
                                        let active_bg = theme.table_active;
                                        let hover_bg = theme.table_hover;

                                        range
                                            .map(|idx| {
                                                let rec = &this.records[idx];
                                                let rec_id = rec.id.clone();
                                                let selected = this.active_record_id.as_deref() == Some(&rec.id);
                                                let ip_copy = rec.client_ip.clone();
                                                let ip_copy_a11y = rec.client_ip.clone();
                                                let app_weak = cx.entity().downgrade();
                                                let path_query = match &rec.query {
                                                    Some(q) if !q.is_empty() => format!("{}?{q}", rec.path),
                                                    _ => rec.path.clone(),
                                                };
                                                let time_str = format_time(rec.started_at_ms);
                                                let client_str = format_client_addr(&rec.client_ip, rec.client_port);
                                                let status_str = rec
                                                    .status
                                                    .map(|s| s.to_string())
                                                    .unwrap_or_else(|| "进行中".to_owned());
                                                let duration_str = format_duration(rec.duration_ms);
                                                let capture_str = format_capture_state(&rec.capture_state);
                                                let row_label = format!(
                                                    "{} {} {}{} · {} · {} · {} · {}",
                                                    rec.method,
                                                    status_str,
                                                    rec.host,
                                                    path_query,
                                                    duration_str,
                                                    capture_str,
                                                    time_str,
                                                    client_str
                                                );

                                                div()
                                                    .id(SharedString::from(format!("rec-row-{}", rec.id)))
                                                    .role(Role::Row)
                                                    .aria_row_index(idx + 2)
                                                    .aria_selected(selected)
                                                    .aria_label(row_label)
                                                    .w_full()
                                                    .h(RECORD_ROW_HEIGHT)
                                                    .px(px(10.))
                                                    .border_b_1()
                                                    .border_color(border.opacity(0.45))
                                                    .when(selected, |d| d.bg(active_bg))
                                                    .hover(|s| s.bg(hover_bg))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(move |this, _, window, cx| {
                                                        if this.active_record_id.as_deref() == Some(&rec_id) {
                                                            this.close_detail(window, cx);
                                                        } else {
                                                            this.select_record(rec_id.clone(), window, cx);
                                                        }
                                                    }))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(8.))
                                                    .text_xs()
                                                    .child(
                                                        div()
                                                            .w(COL_TIME)
                                                            .flex_shrink_0()
                                                            .text_color(muted)
                                                            .truncate()
                                                            .child(time_str),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("rec-ip-{}", rec.id)))
                                                            .role(Role::Button)
                                                            .aria_label(format!("复制客户端 IP {}", rec.client_ip))
                                                            .w(COL_CLIENT)
                                                            .flex_shrink_0()
                                                            .truncate()
                                                            .text_color(muted)
                                                            .on_mouse_down(
                                                                gpui::MouseButton::Left,
                                                                cx.listener(move |this, _, _, cx| {
                                                                    cx.stop_propagation();
                                                                    if copy_text_to_clipboard(&ip_copy).is_ok() {
                                                                        this.show_toast("IP 已复制".to_owned(), cx);
                                                                    }
                                                                }),
                                                            )
                                                            .on_a11y_action(
                                                                AccessibleAction::Click,
                                                                move |_, _, cx| {
                                                                    if copy_text_to_clipboard(&ip_copy_a11y).is_ok()
                                                                        && let Some(app) = app_weak.upgrade()
                                                                    {
                                                                        app.update(cx, |this, cx| {
                                                                            this.show_toast("IP 已复制".to_owned(), cx);
                                                                        });
                                                                    }
                                                                },
                                                            )
                                                            .child(client_str),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(COL_METHOD)
                                                            .flex_shrink_0()
                                                            .child(method_badge(&rec.method, cx)),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(2.))
                                                            .child(
                                                                div()
                                                                    .min_w_0()
                                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                                    .truncate()
                                                                    .child(rec.host.clone()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .text_color(muted)
                                                                    .truncate()
                                                                    .child(path_query),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(COL_STATUS)
                                                            .flex_shrink_0()
                                                            .child(status_badge(rec.status, cx)),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(COL_DURATION)
                                                            .flex_shrink_0()
                                                            .text_color(muted)
                                                            .truncate()
                                                            .child(duration_str),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(COL_CAPTURE)
                                                            .flex_shrink_0()
                                                            .child(capture_state_badge(&rec.capture_state, cx)),
                                                    )
                                            })
                                            .collect()
                                    }),
                                )
                                .size_full()
                                .track_scroll(&self.records_scroll),
                            )
                            .into_any_element()
                    }),
            )
            .child(
                // Table footer: pin-to-latest / history dirty / load more pagination
                div()
                    .id("records-footer")
                    .role(Role::Status)
                    .px(px(10.))
                    .py(px(6.))
                    .border_t_1()
                    .border_color(border)
                    .bg(theme.table_foot)
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(muted)
                    .child(a11y_text(
                        "records-footer-summary",
                        format!(
                            "已加载 {} / 共 {} 条{}",
                            self.records.len(),
                            self.records_total,
                            if self.pin_to_latest {
                                " · 跟随最新"
                            } else {
                                " · 历史快照已暂停更新"
                            }
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .when(!self.pin_to_latest || self.history_dirty, |d| {
                                d.child(
                                    Button::new("btn-jump-latest")
                                        .xsmall()
                                        .when(self.history_dirty, |b| b.primary())
                                        .when(!self.history_dirty, |b| b.outline())
                                        .label(if self.history_dirty {
                                            "● 请求有更新，回到最新"
                                        } else {
                                            "↑ 回到最新"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.jump_to_latest(cx);
                                        })),
                                )
                            })
                            .when(self.next_before.is_some(), |d| {
                                d.child(
                                    Button::new("btn-load-more")
                                        .xsmall()
                                        .outline()
                                        .loading(self.loading_more)
                                        .label(if self.loading_more {
                                            "加载中…"
                                        } else {
                                            "加载更早 100 条"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.load_more_records(cx);
                                        })),
                                )
                            })
                            .when(self.next_before.is_none() && !self.records.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(a11y_text("records-footer-oldest", "已到最早记录")),
                                )
                            }),
                    ),
            )
    }

    fn render_active_modal(&self, _window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let modal = self.modal.as_ref()?;
        let theme = cx.theme();
        let overlay_bg = theme.overlay;

        let inner = match modal {
            ActiveModal::Connection { view, .. } => view.clone().into_any_element(),
            ActiveModal::Preferences { view, .. } => view.clone().into_any_element(),
            ActiveModal::RecentRequests { view, .. } => view.clone().into_any_element(),
            ActiveModal::StubRules { view, .. } => view.clone().into_any_element(),
            ActiveModal::Replay { view, .. } => view.clone().into_any_element(),
            ActiveModal::ConfirmClear => self.render_confirm_card(
                "清空所有 MITM 明文记录？",
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(a11y_text(
                        "clr-body",
                        format!(
                            "将删除数据库中的全部 {} 条明文抓取记录，此操作不可撤销。已配置的解密域名后缀与 Stub 规则会保留。",
                            self.records_total
                        ),
                    ))
                    .into_any_element(),
                "clr",
                if self.clearing_records {
                    "清空中…"
                } else {
                    "确认清空"
                },
                self.clearing_records,
                |this, window, cx| this.clear_all_records(window, cx),
                cx,
            ),
            ActiveModal::ConfirmDeleteTarget { id, suffix } => {
                let id = *id;
                self.render_confirm_card(
                    "删除解密域名后缀？",
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(a11y_text("tgt-del-suffix", suffix.clone())),
                        )
                        .child(
                            div().text_sm().text_color(theme.muted_foreground).child(a11y_text(
                                "tgt-del-hint",
                                "删除后，此后缀不再用于新连接的解密匹配。已建立的连接和 Stub 规则保留。",
                            )),
                        )
                        .into_any_element(),
                    "tgt-del",
                    if self.deleting_target {
                        "删除中…"
                    } else {
                        "确认删除"
                    },
                    self.deleting_target,
                    move |this, window, cx| this.delete_target(id, window, cx),
                    cx,
                )
            }
        };

        Some(
            div()
                .id("modal-backdrop")
                .absolute()
                .inset_0()
                .bg(overlay_bg)
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        // Close confirm/recent/connection/replay on backdrop click; keep StubRules guarded.
                        if !matches!(this.modal, Some(ActiveModal::StubRules { .. })) {
                            this.modal = None;
                            this.focus_root(window, cx);
                            cx.notify();
                        }
                    }),
                )
                .child(
                    div()
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .child(scaled(self.config.font_scales.factor(FontArea::Dialogs)).child(inner)),
                )
                .into_any_element(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_confirm_card(
        &self, title: &'static str, body: gpui::AnyElement, id_prefix: &'static str, ok_label: &'static str,
        busy: bool, on_ok: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static, cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme();
        div()
            .id(SharedString::from(format!("{id_prefix}-dialog")))
            .role(Role::AlertDialog)
            .aria_label(title)
            .w(rpx(440.))
            .bg(theme.background)
            .border_1()
            .border_color(theme.border)
            .rounded(px(10.))
            .shadow_lg()
            .p(px(18.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                a11y_heading(format!("{id_prefix}-title"), 1, title)
                    .text_base()
                    .font_weight(gpui::FontWeight::SEMIBOLD),
            )
            .child(body)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new(SharedString::from(format!("{id_prefix}-cancel")))
                            .small()
                            .outline()
                            .disabled(busy)
                            .label("取消")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.modal = None;
                                this.focus_root(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("{id_prefix}-ok")))
                            .small()
                            .danger()
                            .loading(busy)
                            .label(ok_label)
                            .on_click(cx.listener(move |this, _, window, cx| on_ok(this, window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn open_lightbox(
        &mut self, raw_base64: String, placeholder: Option<Arc<RenderImage>>, width: u32, height: u32,
        window: &mut Window, cx: &mut Context<Self>,
    ) {
        self.close_lightbox(window, cx);
        let seq = self.lightbox_seq;
        let task = cx.spawn(async move |this, cx| {
            let result = decode_image_in_background(raw_base64, render_image_full_from_base64).await;
            let _ = this.update(cx, |this, cx| {
                let Some(lb) = this.lightbox.as_mut().filter(|lb| lb.decode_seq == seq) else {
                    return;
                };
                lb.loading_full = false;
                match result {
                    Ok(decoded) => {
                        lb.full_image = Some(decoded.image);
                        lb.width = decoded.render_width;
                        lb.height = decoded.render_height;
                        lb.placeholder = None;
                    }
                    Err(err) => this.error = Some(format!("解码原图失败：{err}")),
                }
                cx.notify();
            });
        });
        self.lightbox = Some(LightboxState {
            placeholder,
            full_image: None,
            loading_full: true,
            width,
            height,
            zoom: 1.0,
            decode_seq: seq,
            _decode_task: task,
        });
        self.focus_root(window, cx);
        cx.notify();
    }

    fn close_lightbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lightbox_seq += 1;
        if let Some(lb) = self.lightbox.take() {
            if let Some(image) = lb.full_image {
                cx.drop_image(image, Some(window));
            }
            cx.notify();
        }
    }

    fn render_lightbox(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let lb = self.lightbox.as_ref()?;
        let theme = cx.theme();
        let display_w = (lb.width as f32 * lb.zoom).max(40.0);
        let image = lb.full_image.as_ref().or(lb.placeholder.as_ref());

        Some(
            div()
                .id("image-lightbox")
                .role(Role::Dialog)
                .aria_label("图片大图预览")
                .absolute()
                .inset_0()
                .bg(gpui::hsla(0.0, 0.0, 0.0, 0.85))
                .flex()
                .flex_col()
                .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                    if let Some(lb) = &mut this.lightbox {
                        let dy = ev.delta.pixel_delta(px(16.)).y;
                        let factor = if dy > px(0.) { 1.15 } else { 1.0 / 1.15 };
                        lb.zoom = (lb.zoom * factor).clamp(0.1, 10.0);
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .id("lb-toolbar")
                        .role(Role::Toolbar)
                        .aria_label("图片缩放工具栏")
                        .px(px(16.))
                        .py(px(10.))
                        .bg(theme.background)
                        .border_b_1()
                        .border_color(theme.border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    Button::new("lb-zoom-out")
                                        .small()
                                        .outline()
                                        .label("－")
                                        .accessibility_label("缩小图片")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(lb) = &mut this.lightbox {
                                                lb.zoom = (lb.zoom / 1.2).clamp(0.1, 10.0);
                                                cx.notify();
                                            }
                                        })),
                                )
                                .child(
                                    div().text_xs().child(a11y_text(
                                        "lb-zoom-pct",
                                        format!("{}%", (lb.zoom * 100.0).round() as i32),
                                    )),
                                )
                                .child(
                                    Button::new("lb-zoom-in")
                                        .small()
                                        .outline()
                                        .label("＋")
                                        .accessibility_label("放大图片")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(lb) = &mut this.lightbox {
                                                lb.zoom = (lb.zoom * 1.2).clamp(0.1, 10.0);
                                                cx.notify();
                                            }
                                        })),
                                )
                                .child(
                                    Button::new("lb-reset")
                                        .small()
                                        .outline()
                                        .label("100%")
                                        .accessibility_label("重置图片缩放为 100%")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(lb) = &mut this.lightbox {
                                                lb.zoom = 1.0;
                                                cx.notify();
                                            }
                                        })),
                                )
                                .child(div().text_xs().text_color(theme.muted_foreground).child(a11y_text(
                                    "lb-meta",
                                    format!("{} × {} · 滚轮缩放 · 点击空白或 Esc 关闭", lb.width, lb.height),
                                )))
                                .when(lb.loading_full, |d| {
                                    d.child(
                                        div()
                                            .id("lb-loading")
                                            .role(Role::Status)
                                            .text_xs()
                                            .child(a11y_text("lb-loading-text", "正在解码原图…")),
                                    )
                                })
                                .when(!lb.loading_full && lb.full_image.is_none(), |d| {
                                    d.child(
                                        div()
                                            .id("lb-error")
                                            .role(Role::Alert)
                                            .text_xs()
                                            .text_color(theme.danger)
                                            .child(a11y_text("lb-error-text", "解码原图失败")),
                                    )
                                }),
                        )
                        .child(
                            Button::new("lb-close")
                                .small()
                                .ghost()
                                .label("×")
                                .accessibility_label("关闭图片预览")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_lightbox(window, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .id("lb-body")
                        .flex_1()
                        .overflow_scroll()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_lightbox(window, cx);
                        }))
                        .when_some(image, |d, image| {
                            d.child(
                                div()
                                    .id("lb-image")
                                    .role(Role::Image)
                                    .aria_label(format!("预览图片 {} × {}", lb.width, lb.height))
                                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .child(img(ImageSource::Render(image.clone())).w(px(display_w))),
                            )
                        }),
                )
                .into_any_element(),
        )
    }
}
