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
mod sse;
mod system_proxy;
mod tray;
mod ui;
mod url_groups;

use gpui::{ActivationPolicy, App, QuitMode};
use gpui_kit_assets::Assets;

use crate::shell::AppShellGlobal;
use crate::tray::TrayController;

fn main() {
    let background_launch = std::env::args().any(|arg| arg == "--background");
    if let Err(err) = native_os::sync_autostart_path_if_enabled() {
        log::warn!("failed to sync login autostart executable path: {err}");
    }
    let config = profiles::load_config();

    if config.auto_start_local_proxy
        && local_proxy::start_local_proxy(&config.local_proxy).is_ok()
        && config.auto_enable_system_proxy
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

        if let Some(mut rx) = tray_rx {
            cx.spawn(async move |cx| {
                loop {
                    let next_act = crate::runtime::spawn(async move {
                        let item = rx.recv().await;
                        (item, rx)
                    })
                    .await;
                    let Ok((Some(action), returned_rx)) = next_act else {
                        break;
                    };
                    rx = returned_rx;
                    cx.update(|cx| {
                        shell::handle_tray_action(action, cx);
                    });
                }
            })
            .detach();
        }

        if background_launch {
            #[cfg(target_os = "macos")]
            if config.hide_dock_when_closed {
                cx.set_activation_policy(ActivationPolicy::Accessory);
            }
            shell::sync_tray(cx);
        } else {
            shell::show_main_window(cx);
        }
    });
}
