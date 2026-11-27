//! Desktop shell lifecycle coordinator:
//! - Single-process menu bar (macOS) / system tray (Windows & Linux) residency
//! - Native application menus and keyboard shortcuts (Cmd/Ctrl+W hide, Cmd/Ctrl+, settings)
//! - Bridging tray actions to the live GPUI window or directly to the in-process proxy when hidden

#[cfg(target_os = "macos")]
use gpui::ActivationPolicy;
use gpui::{
    App, AppContext as _, Bounds, Global, KeyBinding, Menu, MenuItem, OsAction, Pixels, Size, WeakEntity, Window,
    WindowBounds, WindowHandle, WindowOptions, actions, px,
};
use gpui_component::Root;
use rust_http_proxy::mitm_embedded::MitmSettingsPatch;

use crate::local_proxy;
use crate::native_os;
use crate::profiles::{self, AppConfig};
use crate::system_proxy::{self, SystemProxyState};
use crate::tray::{TrayAction, TrayController, TraySnapshot};
use crate::ui::app::MitmDesktopApp;
use crate::updater::{self, CheckOutcome, InstallOutcome, ReleaseInfo, UpdateStatus};
use crate::version;

actions!(
    mitm_desktop,
    [
        HideApp,
        HideToTray,
        MinimizeWindow,
        ToggleFullscreen,
        OpenConnections,
        OpenPreferences,
        CheckForUpdates,
        ShowMainWindow,
        RefreshView,
        FocusSearch,
        OpenClearConfirm,
        OpenStubRules,
        OpenRecentRequests,
        ToggleCapture,
        ToggleSystemProxy,
    ]
);

#[cfg(target_os = "macos")]
fn default_keybindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-h", HideApp, None),
        KeyBinding::new("cmd-w", HideToTray, None),
        // Map Cmd+Q to the same hide-to-tray behavior as Cmd+W on macOS so accidental presses
        // never stop the resident proxy; quitting is done explicitly from the menu bar tray icon.
        KeyBinding::new("cmd-q", HideToTray, None),
        KeyBinding::new("cmd-m", MinimizeWindow, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullscreen, None),
        KeyBinding::new("cmd-,", OpenPreferences, None),
        KeyBinding::new("cmd-r", RefreshView, None),
        KeyBinding::new("f5", RefreshView, None),
        KeyBinding::new("cmd-f", FocusSearch, None),
        KeyBinding::new("cmd-k", OpenClearConfirm, None),
        KeyBinding::new("cmd-s", OpenStubRules, None),
        KeyBinding::new("cmd-l", OpenRecentRequests, None),
        KeyBinding::new("cmd-e", ToggleCapture, None),
        KeyBinding::new("cmd-p", ToggleSystemProxy, None),
    ]
}

#[cfg(not(target_os = "macos"))]
fn default_keybindings() -> Vec<KeyBinding> {
    vec![
        // Do not bind Ctrl+Q to quit so accidental presses never stop the resident proxy;
        // quitting is done explicitly from the system tray icon (or `--quit`).
        KeyBinding::new("ctrl-w", HideToTray, None),
        KeyBinding::new("f11", ToggleFullscreen, None),
        KeyBinding::new("ctrl-,", OpenPreferences, None),
        KeyBinding::new("ctrl-r", RefreshView, None),
        KeyBinding::new("f5", RefreshView, None),
        KeyBinding::new("ctrl-f", FocusSearch, None),
        KeyBinding::new("ctrl-k", OpenClearConfirm, None),
        KeyBinding::new("ctrl-s", OpenStubRules, None),
        KeyBinding::new("ctrl-l", OpenRecentRequests, None),
        KeyBinding::new("ctrl-e", ToggleCapture, None),
        KeyBinding::new("ctrl-p", ToggleSystemProxy, None),
    ]
}

#[derive(Clone, Debug, Default)]
pub struct TrayAppMirror {
    pub capture_enabled: bool,
    pub capture_locked: bool,
    pub origin: String,
}

pub struct AppShellGlobal {
    pub tray: Option<TrayController>,
    pub main_window: Option<WindowHandle<Root>>,
    pub app_entity: Option<WeakEntity<MitmDesktopApp>>,
    pub mirror: TrayAppMirror,
    pub update_status: UpdateStatus,
    pub update_in_flight: bool,
    pub quitting: bool,
}

impl Global for AppShellGlobal {}

fn with_app_deferred(
    cx: &mut App, f: impl FnOnce(&mut MitmDesktopApp, &mut Window, &mut gpui::Context<MitmDesktopApp>) + 'static,
) {
    // Global `cx.on_action` callbacks run while the active window is still leased by
    // `window.update(...)`. Always defer before calling `WindowHandle::update`, otherwise
    // GPUI rejects the re-entrant window borrow and the shortcut silently fails.
    cx.defer(move |cx| {
        if let Some((win, app)) = cx.try_global::<AppShellGlobal>().and_then(|s| {
            let win = s.main_window?;
            let app = s.app_entity.as_ref()?.upgrade()?;
            Some((win, app))
        }) {
            let _ = win.update(cx, |_, window, cx| {
                app.update(cx, |this, cx| f(this, window, cx));
            });
        }
    });
}

pub fn install_native_menus(cx: &mut App) {
    cx.bind_keys(default_keybindings());

    cx.on_action(|_: &HideApp, cx| {
        cx.hide();
    });
    cx.on_action(|_: &HideToTray, cx| {
        cx.defer(handle_close_window_shortcut);
    });
    cx.on_action(|_: &MinimizeWindow, cx| {
        cx.defer(|cx| {
            if let Some(handle) = cx.try_global::<AppShellGlobal>().and_then(|s| s.main_window) {
                let _ = handle.update(cx, |_, window, _| {
                    if !window.is_fullscreen() {
                        window.minimize_window();
                    }
                });
            }
        });
    });
    cx.on_action(|_: &ToggleFullscreen, cx| {
        cx.defer(|cx| {
            if let Some(handle) = cx.try_global::<AppShellGlobal>().and_then(|s| s.main_window) {
                let _ = handle.update(cx, |_, window, _| {
                    window.toggle_fullscreen();
                });
            }
        });
    });
    cx.on_action(|_: &OpenConnections, cx| {
        cx.defer(show_and_open_connections);
    });
    cx.on_action(|_: &OpenPreferences, cx| {
        cx.defer(show_and_open_preferences);
    });
    cx.on_action(|_: &CheckForUpdates, cx| {
        cx.defer(|cx| handle_tray_action(TrayAction::CheckForUpdates, cx));
    });
    cx.on_action(|_: &ShowMainWindow, cx| {
        cx.defer(show_main_window);
    });
    cx.on_action(|_: &RefreshView, cx| {
        with_app_deferred(cx, |this, window, cx| {
            this.refresh_from_shell(window, cx);
        });
    });
    cx.on_action(|_: &FocusSearch, cx| {
        with_app_deferred(cx, |this, window, cx| {
            this.focus_search_from_shell(window, cx);
        });
    });
    cx.on_action(|_: &OpenClearConfirm, cx| {
        with_app_deferred(cx, |this, window, cx| {
            this.open_clear_confirm_from_shell(window, cx);
        });
    });
    cx.on_action(|_: &OpenStubRules, cx| {
        cx.defer(show_and_open_stub_rules);
    });
    cx.on_action(|_: &OpenRecentRequests, cx| {
        with_app_deferred(cx, |this, window, cx| {
            this.open_recent_requests_from_shell(window, cx);
        });
    });
    cx.on_action(|_: &ToggleCapture, cx| {
        cx.defer(|cx| handle_tray_action(TrayAction::ToggleCapture, cx));
    });
    cx.on_action(|_: &ToggleSystemProxy, cx| {
        cx.defer(|cx| handle_tray_action(TrayAction::ToggleSystemProxy, cx));
    });

    cx.set_menus(app_menus());
}

fn app_menus() -> Vec<Menu> {
    vec![
        Menu::new("MITM Desktop").items([
            MenuItem::action("打开主窗口", ShowMainWindow),
            MenuItem::action("连接…", OpenConnections),
            MenuItem::action("设置…", OpenPreferences),
            MenuItem::action("检查更新…", CheckForUpdates),
            #[cfg(target_os = "macos")]
            MenuItem::separator(),
            #[cfg(target_os = "macos")]
            MenuItem::action("隐藏 MITM Desktop", HideApp),
        ]),
        Menu::new("编辑").items([
            MenuItem::os_action("撤销", gpui_component::input::Undo, OsAction::Undo),
            MenuItem::os_action("重做", gpui_component::input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("剪切", gpui_component::input::Cut, OsAction::Cut),
            MenuItem::os_action("复制", gpui_component::input::Copy, OsAction::Copy),
            MenuItem::os_action("粘贴", gpui_component::input::Paste, OsAction::Paste),
            MenuItem::os_action("全选", gpui_component::input::SelectAll, OsAction::SelectAll),
            MenuItem::separator(),
            MenuItem::action("搜索 URL", FocusSearch),
        ]),
        Menu::new("视图").items([
            MenuItem::action("刷新记录", RefreshView),
            MenuItem::action("切换明文抓取", ToggleCapture),
            MenuItem::action("切换系统代理", ToggleSystemProxy),
            MenuItem::separator(),
            MenuItem::action("Stub 规则管理…", OpenStubRules),
            MenuItem::action("最近代理请求…", OpenRecentRequests),
            MenuItem::separator(),
            MenuItem::action("清空记录…", OpenClearConfirm),
        ]),
        Menu::new("窗口").items([
            #[cfg(target_os = "macos")]
            MenuItem::action("最小化", MinimizeWindow),
            MenuItem::action("进入/退出全屏", ToggleFullscreen),
            MenuItem::action("关闭窗口到菜单栏", HideToTray),
            MenuItem::separator(),
            MenuItem::action("打开主窗口", ShowMainWindow),
        ]),
    ]
}

pub fn system_proxy_state(cfg: &AppConfig) -> SystemProxyState {
    if !cfg.system_proxy_enabled {
        SystemProxyState::Off
    } else if system_proxy::is_effective() {
        SystemProxyState::Active
    } else {
        SystemProxyState::Inactive
    }
}

pub fn build_tray_snapshot(cx: &App) -> TraySnapshot {
    let lp = local_proxy::status();
    let autostart = native_os::is_autostart_enabled();
    let cfg = profiles::load_config();
    let sys_state = system_proxy_state(&cfg);

    // Never call `entity.read(cx)` here: `sync_tray` may be invoked from inside an active
    // `MitmDesktopApp` mutable update, which would trigger GPUI's `double_lease_panic`.
    let (capture_enabled, capture_locked, conn_origin) = if let Some(handle) = local_proxy::active_handle() {
        let s = handle.settings();
        (s.capture_enabled, s.capture_cli_managed, lp.origin.clone())
    } else if let Some(shell) = cx.try_global::<AppShellGlobal>() {
        (shell.mirror.capture_enabled, shell.mirror.capture_locked, shell.mirror.origin.clone())
    } else {
        (false, false, String::new())
    };

    let status_line = if lp.running {
        format!("● 内置代理 {}", lp.listen_addr)
    } else if !conn_origin.is_empty() {
        format!("○ 远程连接 {conn_origin}")
    } else {
        "○ 内置代理未启动".to_owned()
    };

    let update_label = match cx.try_global::<AppShellGlobal>().map(|g| &g.update_status) {
        Some(UpdateStatus::Available(rel)) => format!("发现新版本 v{}…", rel.version),
        Some(UpdateStatus::Downloading { release, .. }) => format!("正在下载 v{}…", release.version),
        Some(UpdateStatus::Installing { version: ver }) => format!("正在安装 v{ver}…"),
        Some(UpdateStatus::Checking) => "正在检查更新…".to_owned(),
        _ => format!("检查更新… ({})", version::display_tag()),
    };

    TraySnapshot {
        status_line,
        capture_enabled,
        capture_locked,
        system_proxy_state: sys_state,
        autostart_enabled: autostart,
        update_label,
    }
}

pub fn update_tray_mirror(capture_enabled: bool, capture_locked: bool, origin: String, cx: &mut App) {
    if cx.has_global::<AppShellGlobal>() {
        let shell = cx.global_mut::<AppShellGlobal>();
        shell.mirror = TrayAppMirror {
            capture_enabled,
            capture_locked,
            origin,
        };
    }
    sync_tray(cx);
}

pub fn sync_tray(cx: &App) {
    let snapshot = build_tray_snapshot(cx);
    if let Some(shell) = cx.try_global::<AppShellGlobal>()
        && let Some(tray) = &shell.tray
    {
        tray.sync_state(&snapshot);
    }
}

const DEFAULT_WINDOW_MIN_WIDTH: f32 = 1680.;
const DEFAULT_WINDOW_MAX_WIDTH: f32 = 2048.;
const DEFAULT_WINDOW_WIDTH_RATIO: f32 = 0.90;
const DEFAULT_WINDOW_MIN_HEIGHT: f32 = 900.;
const DEFAULT_WINDOW_MAX_HEIGHT: f32 = 1080.;
const DEFAULT_WINDOW_HEIGHT_RATIO: f32 = 0.88;

fn default_main_window_size(visible: Option<Size<Pixels>>) -> Size<Pixels> {
    let fallback = Size::new(px(DEFAULT_WINDOW_MIN_WIDTH), px(DEFAULT_WINDOW_MIN_HEIGHT));
    let Some(visible) = visible else {
        return fallback;
    };
    if visible.width <= px(0.) || visible.height <= px(0.) {
        return fallback;
    }
    let width = (visible.width * DEFAULT_WINDOW_WIDTH_RATIO)
        .max(px(DEFAULT_WINDOW_MIN_WIDTH))
        .min(px(DEFAULT_WINDOW_MAX_WIDTH))
        .min(visible.width);
    let height = (visible.height * DEFAULT_WINDOW_HEIGHT_RATIO)
        .max(px(DEFAULT_WINDOW_MIN_HEIGHT))
        .min(px(DEFAULT_WINDOW_MAX_HEIGHT))
        .min(visible.height);
    Size::new(width, height)
}

pub fn show_main_window(cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        cx.set_activation_policy(ActivationPolicy::Regular);
        cx.activate(true);
    }

    if let Some(handle) = cx.try_global::<AppShellGlobal>().and_then(|s| s.main_window) {
        let app_weak = cx.try_global::<AppShellGlobal>().and_then(|s| s.app_entity.clone());
        if handle
            .update(cx, |_, window, cx| {
                window.activate_window();
                if window.focused(cx).is_none()
                    && let Some(app) = app_weak.as_ref().and_then(WeakEntity::upgrade)
                {
                    app.update(cx, |this, cx| this.focus_root(window, cx));
                }
            })
            .is_ok()
        {
            return;
        }
        // Stale window handle; clear before opening a new one.
        if cx.has_global::<AppShellGlobal>() {
            let shell = cx.global_mut::<AppShellGlobal>();
            shell.main_window = None;
            shell.app_entity = None;
        }
    }

    let visible_size = cx.primary_display().map(|display| display.visible_bounds().size);
    let bounds = Bounds::centered(None, default_main_window_size(visible_size), cx);
    #[cfg(target_os = "windows")]
    let window_bounds = WindowBounds::Maximized(bounds);
    #[cfg(not(target_os = "windows"))]
    let window_bounds = WindowBounds::Windowed(bounds);
    let window_options = WindowOptions {
        window_bounds: Some(window_bounds),
        ..Default::default()
    };

    if let Ok(handle) = cx.open_window(window_options, |window, cx| {
        window.set_window_title("rust_http_proxy · MITM Desktop");
        window.on_window_should_close(cx, |window, cx| {
            let quitting = cx.try_global::<AppShellGlobal>().map(|s| s.quitting).unwrap_or(false);
            if quitting {
                return true;
            }
            hide_to_tray(window, cx)
        });
        let view = cx.new(|cx| MitmDesktopApp::new(window, cx));
        let weak = view.downgrade();
        if cx.has_global::<AppShellGlobal>() {
            cx.global_mut::<AppShellGlobal>().app_entity = Some(weak);
        }
        cx.new(|cx| Root::new(view, window, cx))
    }) {
        if cx.has_global::<AppShellGlobal>() {
            cx.global_mut::<AppShellGlobal>().main_window = Some(handle);
        }
        let _ = handle.update(cx, |_, window, _| {
            window.activate_window();
        });
    }
    sync_tray(cx);
}

/// Handle `Cmd+W` / `Ctrl+W` consistently with clicking the window close button.
fn handle_close_window_shortcut(cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        let handle = cx.try_global::<AppShellGlobal>().and_then(|s| s.main_window);
        let is_fullscreen = handle
            .and_then(|h| {
                h.update(cx, |_, window, _| window.is_fullscreen() || window.is_simple_fullscreen())
                    .ok()
            })
            .unwrap_or(false);

        if is_fullscreen {
            // AppKit cannot hide a native full-screen window via `[NSApp hide:]` and switching
            // activation policy while a full-screen Space is active glitches the Space transition.
            // Close the window cleanly so macOS exits the full-screen Space, keeping the in-process
            // proxy and menu bar icon running via `QuitMode::Explicit`.
            close_fullscreen_window_to_tray_macos(handle, cx);
        } else {
            hide_to_tray_macos(cx);
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let handle = cx.try_global::<AppShellGlobal>().and_then(|s| s.main_window);
        if cx.has_global::<AppShellGlobal>() {
            let shell = cx.global_mut::<AppShellGlobal>();
            shell.main_window = None;
            shell.app_entity = None;
        }
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
    }
}

#[cfg(target_os = "macos")]
fn hide_to_tray_macos(cx: &mut App) {
    cx.hide();
    cx.set_activation_policy(ActivationPolicy::Accessory);
}

#[cfg(target_os = "macos")]
fn schedule_hide_dock_after_fullscreen_close(cx: &mut App) {
    cx.spawn(async move |cx| {
        let _ = crate::runtime::spawn(async {
            tokio::time::sleep(std::time::Duration::from_millis(650)).await;
        })
        .await;
        cx.update(|cx| {
            let still_closed = cx
                .try_global::<AppShellGlobal>()
                .is_some_and(|s| s.main_window.is_none() && !s.quitting);
            if still_closed {
                cx.set_activation_policy(ActivationPolicy::Accessory);
            }
        });
    })
    .detach();
}

#[cfg(target_os = "macos")]
fn close_fullscreen_window_to_tray_macos(handle: Option<WindowHandle<Root>>, cx: &mut App) {
    if cx.has_global::<AppShellGlobal>() {
        let shell = cx.global_mut::<AppShellGlobal>();
        shell.main_window = None;
        shell.app_entity = None;
    }
    if let Some(handle) = handle {
        let _ = handle.update(cx, |_, window, _| {
            window.remove_window();
        });
    }
    schedule_hide_dock_after_fullscreen_close(cx);
}

/// Hide the window to menu bar / tray. Returns `true` if the OS should destroy the window
/// (Windows/Linux, or macOS native full-screen), or `false` if we kept it alive while hidden (macOS windowed).
pub fn hide_to_tray(window: &mut Window, cx: &mut App) -> bool {
    #[cfg(target_os = "macos")]
    {
        if window.is_fullscreen() || window.is_simple_fullscreen() {
            if cx.has_global::<AppShellGlobal>() {
                let shell = cx.global_mut::<AppShellGlobal>();
                shell.main_window = None;
                shell.app_entity = None;
            }
            schedule_hide_dock_after_fullscreen_close(cx);
            return true;
        }
        hide_to_tray_macos(cx);
        false
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        if cx.has_global::<AppShellGlobal>() {
            let shell = cx.global_mut::<AppShellGlobal>();
            shell.main_window = None;
            shell.app_entity = None;
        }
        true
    }
}

fn show_and_update_app(
    cx: &mut App, f: impl FnOnce(&mut MitmDesktopApp, &mut Window, &mut gpui::Context<MitmDesktopApp>),
) {
    show_main_window(cx);
    if let Some((win, app)) = cx.try_global::<AppShellGlobal>().and_then(|s| {
        let win = s.main_window?;
        let app = s.app_entity.as_ref()?.upgrade()?;
        Some((win, app))
    }) {
        let _ = win.update(cx, |_, window, cx| {
            app.update(cx, |this, cx| f(this, window, cx));
        });
    }
}

pub fn show_and_open_connections(cx: &mut App) {
    show_and_update_app(cx, |this, window, cx| this.open_connection_from_shell(window, cx));
}

pub fn show_and_open_preferences(cx: &mut App) {
    show_and_update_app(cx, |this, window, cx| this.open_preferences_from_shell(window, cx));
}

pub fn show_and_open_stub_rules(cx: &mut App) {
    show_and_update_app(cx, |this, window, cx| this.open_stub_rules_from_shell(window, cx));
}

fn active_proxy_target(preferred_origin: Option<&str>) -> Option<(String, u16)> {
    if let Some(hp) = local_proxy::active_host_port() {
        return Some(hp);
    }
    preferred_origin.and_then(|origin| {
        let parsed = url::Url::parse(origin).ok()?;
        let h = parsed.host_str()?;
        let p = parsed.port_or_known_default()?;
        Some((h.to_owned(), p))
    })
}

/// Apply or disable the persistent "接管系统代理" setting.
/// - From `Active`: disables the preference and restores OS system proxy -> `Off`.
/// - From `Inactive`: if an active proxy target is running (e.g. OS proxy was overwritten by
///   another app), re-applies takeover -> `Active`; otherwise turns the preference off -> `Off`.
/// - From `Off`: enables the preference and applies immediately if a proxy target is running
///   (`Active`), or keeps it pending (`Inactive`) until the built-in proxy starts.
pub fn toggle_system_proxy(preferred_origin: Option<&str>) -> anyhow::Result<(SystemProxyState, AppConfig)> {
    let _ = system_proxy::refresh_os_effective();
    let mut cfg = profiles::load_config();
    let current = system_proxy_state(&cfg);
    let target = active_proxy_target(preferred_origin);

    match current {
        SystemProxyState::Active => {
            system_proxy::disable()?;
            cfg.system_proxy_enabled = false;
            profiles::save_config(&cfg)?;
            Ok((SystemProxyState::Off, cfg))
        }
        SystemProxyState::Inactive => {
            if let Some((host, port)) = target {
                system_proxy::enable(&host, port)?;
                Ok((SystemProxyState::Active, cfg))
            } else {
                let _ = system_proxy::disable();
                cfg.system_proxy_enabled = false;
                profiles::save_config(&cfg)?;
                Ok((SystemProxyState::Off, cfg))
            }
        }
        SystemProxyState::Off => {
            cfg.system_proxy_enabled = true;
            profiles::save_config(&cfg)?;
            if let Some((host, port)) = target {
                system_proxy::enable(&host, port)?;
                Ok((SystemProxyState::Active, cfg))
            } else {
                Ok((SystemProxyState::Inactive, cfg))
            }
        }
    }
}

/// Explicitly set the persistent "接管系统代理" switch (used by the Preferences toggle).
pub fn set_system_proxy_enabled(
    enabled: bool, preferred_origin: Option<&str>,
) -> anyhow::Result<(SystemProxyState, AppConfig)> {
    let _ = system_proxy::refresh_os_effective();
    let mut cfg = profiles::load_config();
    cfg.system_proxy_enabled = enabled;
    profiles::save_config(&cfg)?;

    if !enabled {
        system_proxy::disable()?;
        return Ok((SystemProxyState::Off, cfg));
    }

    if let Some((host, port)) = active_proxy_target(preferred_origin) {
        system_proxy::enable(&host, port)?;
        Ok((SystemProxyState::Active, cfg))
    } else {
        Ok((SystemProxyState::Inactive, cfg))
    }
}

pub fn notify_system_proxy_drift(cx: &mut App) {
    notify_open_app(cx, |this, _, cx| {
        this.refresh_preferences_from_shell(cx);
    });
    sync_tray(cx);
}

pub fn current_update_status(cx: &App) -> UpdateStatus {
    cx.try_global::<AppShellGlobal>()
        .map(|g| g.update_status.clone())
        .unwrap_or(UpdateStatus::Idle)
}

pub fn set_update_status(status: UpdateStatus, cx: &mut App) {
    if cx.has_global::<AppShellGlobal>() {
        cx.global_mut::<AppShellGlobal>().update_status = status;
    }
    notify_open_app(cx, |this, _, cx| {
        this.refresh_update_status_from_shell(cx);
    });
    sync_tray(cx);
}

pub fn trigger_update_check(manual: bool, cx: &mut App) {
    if cx.try_global::<AppShellGlobal>().is_some_and(|g| g.update_in_flight) {
        return;
    }
    if cx.has_global::<AppShellGlobal>() {
        cx.global_mut::<AppShellGlobal>().update_in_flight = true;
    }
    set_update_status(UpdateStatus::Checking, cx);
    let cfg = profiles::load_config();

    cx.spawn(async move |cx| {
        let result = crate::runtime::spawn(async move { updater::check_for_updates(&cfg).await }).await;
        cx.update(|cx| {
            if cx.has_global::<AppShellGlobal>() {
                cx.global_mut::<AppShellGlobal>().update_in_flight = false;
            }
            match result {
                Ok(Ok(CheckOutcome::UpdateAvailable(info))) => {
                    set_update_status(UpdateStatus::Available(*info), cx);
                }
                Ok(Ok(CheckOutcome::UpToDate { .. })) => {
                    let checked_at = chrono::Local::now().format("%H:%M:%S").to_string();
                    set_update_status(UpdateStatus::UpToDate { checked_at }, cx);
                }
                Ok(Err(err)) => {
                    if manual {
                        set_update_status(
                            UpdateStatus::Error {
                                message: err.to_string(),
                            },
                            cx,
                        );
                    } else {
                        log::warn!("background update check failed: {err}");
                        set_update_status(UpdateStatus::Idle, cx);
                    }
                }
                Err(join_err) => {
                    if manual {
                        set_update_status(
                            UpdateStatus::Error {
                                message: format!("更新检查任务异常中断: {join_err}"),
                            },
                            cx,
                        );
                    } else {
                        set_update_status(UpdateStatus::Idle, cx);
                    }
                }
            }
        });
    })
    .detach();
}

pub fn trigger_update_install(release: ReleaseInfo, cx: &mut App) {
    if cx.try_global::<AppShellGlobal>().is_some_and(|g| g.update_in_flight) {
        return;
    }
    if cx.has_global::<AppShellGlobal>() {
        cx.global_mut::<AppShellGlobal>().update_in_flight = true;
    }
    let initial_total = release.asset.as_ref().map(|a| a.size).filter(|&s| s > 0);
    set_update_status(
        UpdateStatus::Downloading {
            release: release.clone(),
            downloaded: 0,
            total: initial_total,
        },
        cx,
    );

    let cfg = profiles::load_config();
    let (prog_tx, mut prog_rx) = tokio::sync::mpsc::unbounded_channel::<(u64, Option<u64>)>();

    let progress_release = release.clone();
    cx.spawn(async move |cx| {
        loop {
            let next = crate::runtime::spawn(async move {
                let item = prog_rx.recv().await;
                (item, prog_rx)
            })
            .await;
            let Ok((Some((downloaded, total)), returned_rx)) = next else {
                break;
            };
            prog_rx = returned_rx;
            let rel = progress_release.clone();
            cx.update(|cx| {
                set_update_status(
                    UpdateStatus::Downloading {
                        release: rel,
                        downloaded,
                        total,
                    },
                    cx,
                );
            });
        }
    })
    .detach();

    cx.spawn(async move |cx| {
        let result = crate::runtime::spawn(async move {
            let mut last_emit = std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(1))
                .unwrap_or_else(std::time::Instant::now);
            let outcome = updater::download_and_install(&release, &cfg, |downloaded, total| {
                if downloaded == 0
                    || total.is_some_and(|t| downloaded >= t)
                    || last_emit.elapsed() >= std::time::Duration::from_millis(120)
                {
                    last_emit = std::time::Instant::now();
                    let _ = prog_tx.send((downloaded, total));
                }
            })
            .await;
            drop(prog_tx);
            outcome
        })
        .await;

        cx.update(|cx| match result {
            Ok(Ok(InstallOutcome::Restarting { version: ver })) => {
                set_update_status(UpdateStatus::Installing { version: ver }, cx);
                request_quit(cx);
            }
            Ok(Ok(InstallOutcome::ManualRequired {
                version: ver,
                downloaded_path,
                message,
            })) => {
                if cx.has_global::<AppShellGlobal>() {
                    cx.global_mut::<AppShellGlobal>().update_in_flight = false;
                }
                set_update_status(
                    UpdateStatus::ManualReady {
                        version: ver,
                        downloaded_path,
                        message,
                    },
                    cx,
                );
            }
            Ok(Err(err)) => {
                if cx.has_global::<AppShellGlobal>() {
                    cx.global_mut::<AppShellGlobal>().update_in_flight = false;
                }
                set_update_status(
                    UpdateStatus::Error {
                        message: err.to_string(),
                    },
                    cx,
                );
            }
            Err(join_err) => {
                if cx.has_global::<AppShellGlobal>() {
                    cx.global_mut::<AppShellGlobal>().update_in_flight = false;
                }
                set_update_status(
                    UpdateStatus::Error {
                        message: format!("更新安装任务异常中断: {join_err}"),
                    },
                    cx,
                );
            }
        });
    })
    .detach();
}

pub fn request_quit(cx: &mut App) {
    if cx.has_global::<AppShellGlobal>() {
        cx.global_mut::<AppShellGlobal>().quitting = true;
    }
    let _ = system_proxy::disable();
    local_proxy::stop_local_proxy();
    cx.quit();
}

pub fn handle_tray_action(action: TrayAction, cx: &mut App) {
    match action {
        TrayAction::ShowWindow => {
            show_main_window(cx);
        }
        TrayAction::OpenStubRules => {
            show_and_open_stub_rules(cx);
        }
        TrayAction::OpenConnections => {
            show_and_open_connections(cx);
        }
        TrayAction::OpenPreferences => {
            show_and_open_preferences(cx);
        }
        TrayAction::CheckForUpdates => {
            show_and_open_preferences(cx);
            let status = current_update_status(cx);
            if !matches!(
                status,
                UpdateStatus::Available(_)
                    | UpdateStatus::Downloading { .. }
                    | UpdateStatus::Installing { .. }
                    | UpdateStatus::ManualReady { .. }
            ) {
                trigger_update_check(true, cx);
            }
        }
        TrayAction::ToggleCapture => {
            // If window is alive, toggle through UI entity; otherwise directly patch embedded handle.
            if let Some((win, app)) = cx.try_global::<AppShellGlobal>().and_then(|s| {
                let win = s.main_window?;
                let app = s.app_entity.as_ref()?.upgrade()?;
                Some((win, app))
            }) {
                let _ = win.update(cx, |_, window, cx| {
                    app.update(cx, |this, cx| {
                        this.toggle_capture_from_shell(window, cx);
                    });
                });
            } else if let Some(handle) = local_proxy::active_handle() {
                let cur = handle.settings();
                if !cur.capture_cli_managed {
                    let next = !cur.capture_enabled;
                    cx.spawn(async move |cx| {
                        let _ = crate::runtime::spawn(async move {
                            let _ = handle
                                .patch_settings(MitmSettingsPatch {
                                    capture_enabled: Some(next),
                                    max_records: None,
                                    body_limit_bytes: None,
                                })
                                .await;
                        })
                        .await;
                        cx.update(|cx| sync_tray(cx));
                    })
                    .detach();
                }
            }
            sync_tray(cx);
        }
        TrayAction::ToggleSystemProxy => {
            let preferred = cx
                .try_global::<AppShellGlobal>()
                .map(|g| g.mirror.origin.clone())
                .filter(|s| !s.is_empty());
            let result = toggle_system_proxy(preferred.as_deref());
            match result {
                Ok((state, cfg)) => {
                    notify_open_app(cx, move |this, window, cx| {
                        this.sync_config_from_shell(cfg, cx);
                        this.notify_system_proxy_result(Ok(state), window, cx);
                    });
                }
                Err(err) => {
                    notify_open_app(cx, move |this, window, cx| {
                        this.notify_system_proxy_result(Err(err), window, cx);
                    });
                }
            }
            sync_tray(cx);
        }
        TrayAction::ToggleAutostart => {
            let next = !native_os::is_autostart_enabled();
            let _ = native_os::set_autostart(next);
            notify_open_app(cx, |this, _, cx| {
                this.refresh_preferences_from_shell(cx);
            });
            sync_tray(cx);
        }
        TrayAction::Quit => {
            request_quit(cx);
        }
    }
}

fn notify_open_app(cx: &mut App, f: impl FnOnce(&mut MitmDesktopApp, &mut Window, &mut gpui::Context<MitmDesktopApp>)) {
    if let Some((win, app)) = cx.try_global::<AppShellGlobal>().and_then(|s| {
        let win = s.main_window?;
        let app = s.app_entity.as_ref()?.upgrade()?;
        Some((win, app))
    }) {
        let _ = win.update(cx, |_, window, cx| {
            app.update(cx, |this, cx| f(this, window, cx));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keybindings_are_valid_and_include_core_shortcuts() {
        let bindings = default_keybindings();
        assert!(bindings.len() >= 10, "expected desktop shortcut bindings to be populated");
        let keys: Vec<String> = bindings
            .iter()
            .map(|b| b.keystrokes().iter().map(|k| k.key()).collect::<Vec<_>>().join(" "))
            .collect();
        for expected in ["w", ",", "r", "f", "k", "s", "l", "p"] {
            assert!(keys.iter().any(|k| k == expected), "missing expected shortcut key '{expected}' in {keys:?}");
        }
        for key in ["s", "l", "p"] {
            assert!(
                bindings.iter().any(|b| b.keystrokes().len() == 1
                    && b.keystrokes()[0].key() == key
                    && !b.keystrokes()[0].modifiers().shift),
                "expected '{key}' shortcut without Shift modifier"
            );
        }
        let comma = bindings
            .iter()
            .find(|b| b.keystrokes().len() == 1 && b.keystrokes()[0].key() == ",")
            .expect("expected comma shortcut binding");
        assert!(comma.action().partial_eq(&OpenPreferences), "Cmd/Ctrl+, should open Settings (OpenPreferences)");
    }

    #[test]
    fn app_menu_never_exposes_quit() {
        let has_menu_quit = app_menus().into_iter().any(|menu| {
            menu.items.into_iter().any(|item| match item {
                MenuItem::Action { name, .. } => name.starts_with("退出") || name.contains("Quit"),
                _ => false,
            })
        });
        assert!(!has_menu_quit, "app menu should not expose a quit item");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cmd_q_maps_to_hide_to_tray() {
        let bindings = default_keybindings();
        let cmd_q = bindings
            .iter()
            .find(|b| {
                b.keystrokes().len() == 1 && b.keystrokes()[0].key() == "q" && b.keystrokes()[0].modifiers().platform
            })
            .expect("expected cmd-q binding on macOS");
        assert!(cmd_q.action().partial_eq(&HideToTray), "cmd-q should map to HideToTray");

        let hide_keys: Vec<&str> = bindings
            .iter()
            .filter(|b| b.action().partial_eq(&HideToTray))
            .map(|b| b.keystrokes()[0].key())
            .collect();
        assert_eq!(hide_keys, vec!["w", "q"]);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_macos_does_not_bind_ctrl_q() {
        let bindings = default_keybindings();
        let has_q = bindings.iter().any(|b| b.keystrokes().iter().any(|k| k.key() == "q"));
        assert!(!has_q, "non-macOS should not bind Ctrl+Q to quit");
    }

    #[test]
    fn default_main_window_size_scales_width_to_display() {
        assert_eq!(default_main_window_size(None), Size::new(px(1680.), px(900.)));
        assert_eq!(default_main_window_size(Some(Size::new(px(0.), px(0.)))), Size::new(px(1680.), px(900.)));
        // Compact 14" MacBook display: fill visible width instead of leaving a narrow window.
        assert_eq!(default_main_window_size(Some(Size::new(px(1512.), px(900.)))), Size::new(px(1512.), px(900.)));
        // 16" MacBook display: widen to 1680px while leaving a slight horizontal margin.
        assert_eq!(
            default_main_window_size(Some(Size::new(px(1728.), px(1030.)))),
            Size::new(px(1680.), px(1030. * 0.88))
        );
        // 1920px external display: use 90% width.
        assert_eq!(default_main_window_size(Some(Size::new(px(1920.), px(1000.)))), Size::new(px(1728.), px(900.)));
        // 27" / ultrawide display: cap width at 2048px and height at 1080px.
        assert_eq!(default_main_window_size(Some(Size::new(px(2560.), px(1360.)))), Size::new(px(2048.), px(1080.)));
    }
}
