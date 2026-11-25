#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod client;
mod clipboard;
mod format;
mod local_proxy;
mod model;
mod native_os;
mod profiles;
mod rules_util;
mod runtime;
mod shell;
mod single_instance;
mod sse;
mod system_proxy;
mod tray;
mod ui;
mod url_groups;

#[cfg(target_os = "macos")]
use gpui::ActivationPolicy;
use gpui::{App, QuitMode};
use gpui_kit_assets::Assets;

use crate::shell::AppShellGlobal;
use crate::single_instance::{InstanceRequest, Startup};
use crate::tray::{TrayAction, TrayController};

fn main() {
    let background_launch = std::env::args().any(|arg| arg == "--background");
    let quit_request = std::env::args().any(|arg| arg == "--quit");
    let instance_request = if quit_request {
        Some(InstanceRequest::Quit)
    } else if background_launch {
        None
    } else {
        Some(InstanceRequest::ShowWindow)
    };
    let instance_rx = match single_instance::acquire(instance_request) {
        Startup::Primary(rx) => rx,
        Startup::Secondary => return,
    };

    if let Err(err) = system_proxy::recover_stale_snapshot() {
        log::warn!("failed to restore system proxy left over by a previous run: {err}");
    }
    if let Err(err) = native_os::sync_autostart_path_if_enabled() {
        log::warn!("failed to sync login autostart executable path: {err}");
    }
    let config = profiles::load_config();

    if config.auto_start_local_proxy
        && local_proxy::start_local_proxy(&config.local_proxy).is_ok()
        && config.system_proxy_enabled
        && let Some((host, port)) = local_proxy::active_host_port()
    {
        let _ = system_proxy::enable(&host, port);
    }

    let app = gpui_platform::application()
        .with_assets(Assets)
        .with_quit_mode(QuitMode::Explicit);
    app.on_reopen(|cx| {
        shell::show_main_window(cx);
    });
    app.run(move |cx: &mut App| {
        gpui_component::init(cx);
        shell::install_native_menus(cx);

        let initial_snapshot = shell::build_tray_snapshot(cx);
        let (tray, tray_rx) = match TrayController::new(&initial_snapshot) {
            Ok((controller, rx)) => (Some(controller), Some(rx)),
            Err(err) => {
                log::warn!("failed to initialize system tray icon: {err}");
                (None, None)
            }
        };

        cx.set_global(AppShellGlobal {
            tray,
            main_window: None,
            app_entity: None,
            mirror: shell::TrayAppMirror::default(),
            quitting: false,
        });

        cx.on_app_quit(|cx| {
            if cx.has_global::<AppShellGlobal>() {
                cx.global_mut::<AppShellGlobal>().quitting = true;
            }
            let _ = system_proxy::disable();
            local_proxy::stop_local_proxy();
            async {}
        })
        .detach();

        if let Some(rx) = tray_rx {
            forward_to_shell(rx, |action| action, cx);
        }
        if let Some(rx) = instance_rx {
            forward_to_shell(
                rx,
                |req| match req {
                    InstanceRequest::ShowWindow => TrayAction::ShowWindow,
                    InstanceRequest::Quit => TrayAction::Quit,
                },
                cx,
            );
        }

        if background_launch {
            #[cfg(target_os = "macos")]
            cx.set_activation_policy(ActivationPolicy::Accessory);
            shell::sync_tray(cx);
        } else {
            shell::show_main_window(cx);
        }

        start_system_proxy_watcher(cx);
    });
}

/// Periodically checks whether an active OS system proxy takeover was changed externally
/// (e.g. by Surge or System Settings) so the tray `✓`/`−` indicator stays accurate.
fn start_system_proxy_watcher(cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            let _ = crate::runtime::spawn(async {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            })
            .await;
            if !system_proxy::is_enabled() {
                continue;
            }
            let changed = crate::runtime::spawn(async {
                tokio::task::spawn_blocking(system_proxy::refresh_os_effective)
                    .await
                    .unwrap_or(false)
            })
            .await
            .unwrap_or(false);
            if changed {
                cx.update(|cx| {
                    shell::notify_system_proxy_drift(cx);
                });
            }
        }
    })
    .detach();
}

/// Pump requests from a background channel into the GPUI main thread as tray actions.
fn forward_to_shell<T: Send + 'static>(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<T>, map: impl Fn(T) -> TrayAction + 'static, cx: &mut App,
) {
    cx.spawn(async move |cx| {
        loop {
            let next = crate::runtime::spawn(async move {
                let item = rx.recv().await;
                (item, rx)
            })
            .await;
            let Ok((Some(item), returned_rx)) = next else {
                break;
            };
            rx = returned_rx;
            let action = map(item);
            cx.update(|cx| {
                shell::handle_tray_action(action, cx);
            });
        }
    })
    .detach();
}
