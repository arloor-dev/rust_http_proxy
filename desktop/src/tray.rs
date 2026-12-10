//! Cross-platform native menu bar (macOS) / system tray (Windows & Linux) icon and menu.

use std::cell::Cell;

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tray_icon::menu::accelerator::Accelerator;
#[cfg(target_os = "macos")]
use tray_icon::menu::accelerator::{Code, Modifiers};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::system_proxy::SystemProxyState;

#[derive(Clone, Debug)]
pub enum TrayAction {
    ShowWindow,
    OpenStubRules,
    ToggleCapture,
    ToggleSystemProxy,
    OpenConnections,
    OpenPreferences,
    CheckForUpdates,
    ToggleAutostart,
    Quit,
}

#[derive(Clone, Debug, Default)]
pub struct TraySnapshot {
    pub status_line: String,
    pub capture_enabled: bool,
    pub capture_locked: bool,
    pub system_proxy_state: SystemProxyState,
    pub autostart_enabled: bool,
    pub update_label: String,
}

pub struct TrayController {
    tray: TrayIcon,
    #[cfg(target_os = "macos")]
    menu: Menu,
    #[cfg(target_os = "macos")]
    system_proxy_menu_index: isize,
    #[cfg(not(target_os = "macos"))]
    active_icon: Icon,
    #[cfg(not(target_os = "macos"))]
    inactive_icon: Icon,
    icon_active: Cell<Option<bool>>,
    status_item: MenuItem,
    capture_item: CheckMenuItem,
    system_proxy_item: CheckMenuItem,
    autostart_item: CheckMenuItem,
    update_item: MenuItem,
}

impl TrayController {
    pub fn new(initial: &TraySnapshot) -> Result<(Self, mpsc::UnboundedReceiver<TrayAction>)> {
        let id_open = MenuId::new("mitm.open");
        let id_stub_rules = MenuId::new("mitm.stub_rules");
        let id_capture = MenuId::new("mitm.capture");
        let id_sys_proxy = MenuId::new("mitm.sys_proxy");
        let id_connections = MenuId::new("mitm.connections");
        let id_preferences = MenuId::new("mitm.preferences");
        let id_autostart = MenuId::new("mitm.autostart");
        let id_update = MenuId::new("mitm.update");
        let id_quit = MenuId::new("mitm.quit");

        let status_item = MenuItem::with_id("mitm.status", &initial.status_line, false, None);
        let open_item = MenuItem::with_id(id_open.clone(), "打开主窗口", true, open_window_accelerator());
        let stub_rules_item = MenuItem::with_id(id_stub_rules.clone(), "Stub 规则…", true, stub_rules_accelerator());
        let capture_item = CheckMenuItem::with_id(
            id_capture.clone(),
            "明文抓取",
            !initial.capture_locked,
            initial.capture_enabled,
            capture_accelerator(),
        );
        let system_proxy_item = CheckMenuItem::with_id(
            id_sys_proxy.clone(),
            system_proxy_label(initial.system_proxy_state),
            true,
            initial.system_proxy_state == SystemProxyState::Active,
            system_proxy_accelerator(),
        );
        let connections_item = MenuItem::with_id(id_connections.clone(), "连接…", true, None);
        let preferences_item = MenuItem::with_id(id_preferences.clone(), "设置…", true, settings_accelerator());
        let autostart_item =
            CheckMenuItem::with_id(id_autostart.clone(), "自动启动", true, initial.autostart_enabled, None);
        let update_label = if initial.update_label.is_empty() {
            "检查更新…"
        } else {
            &initial.update_label
        };
        let update_item = MenuItem::with_id(id_update.clone(), update_label, true, None);

        let quit_item = MenuItem::with_id(id_quit.clone(), "退出 MITM Desktop", true, quit_accelerator());

        let menu = Menu::new();
        menu.append(&status_item)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&open_item)?;
        menu.append(&stub_rules_item)?;
        menu.append(&capture_item)?;
        #[cfg(target_os = "macos")]
        let system_proxy_menu_index = menu.items().len() as isize;
        menu.append(&system_proxy_item)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&connections_item)?;
        menu.append(&preferences_item)?;
        menu.append(&autostart_item)?;
        menu.append(&update_item)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&quit_item)?;

        #[cfg(target_os = "macos")]
        let menu_handle = menu.clone();

        let initial_icon_active = is_tray_icon_active(initial.system_proxy_state);
        #[cfg(not(target_os = "macos"))]
        let active_icon = build_tray_icon(true)?;
        #[cfg(not(target_os = "macos"))]
        let inactive_icon = build_tray_icon(false)?;

        let mut builder = TrayIconBuilder::new()
            .with_id("mitm-desktop-tray")
            .with_menu(Box::new(menu))
            .with_tooltip("MITM Desktop · rust_http_proxy");

        #[cfg(target_os = "macos")]
        {
            let icon = build_tray_icon(initial_icon_active)?;
            builder = builder.with_icon_templated(icon).with_menu_on_left_click(true);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let initial_icon = if initial_icon_active {
                active_icon.clone()
            } else {
                inactive_icon.clone()
            };
            builder = builder.with_icon(initial_icon).with_menu_on_left_click(false);
        }

        let tray = builder.build().context("创建系统菜单栏/托盘图标失败")?;

        let (tx, rx) = mpsc::unbounded_channel();
        let tx_menu = tx.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let action = if event.id == id_open {
                Some(TrayAction::ShowWindow)
            } else if event.id == id_stub_rules {
                Some(TrayAction::OpenStubRules)
            } else if event.id == id_capture {
                Some(TrayAction::ToggleCapture)
            } else if event.id == id_sys_proxy {
                Some(TrayAction::ToggleSystemProxy)
            } else if event.id == id_connections {
                Some(TrayAction::OpenConnections)
            } else if event.id == id_preferences {
                Some(TrayAction::OpenPreferences)
            } else if event.id == id_autostart {
                Some(TrayAction::ToggleAutostart)
            } else if event.id == id_update {
                Some(TrayAction::CheckForUpdates)
            } else if event.id == id_quit {
                Some(TrayAction::Quit)
            } else {
                None
            };
            if let Some(act) = action {
                let _ = tx_menu.send(act);
            }
        }));

        // On Windows/Linux, left-clicking the tray icon brings up the main window directly.
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            #[cfg(not(target_os = "macos"))]
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = tx.send(TrayAction::ShowWindow);
            }
            #[cfg(target_os = "macos")]
            {
                let _ = (event, MouseButton::Left, MouseButtonState::Up, &tx);
            }
        }));

        let controller = Self {
            tray,
            #[cfg(target_os = "macos")]
            menu: menu_handle,
            #[cfg(target_os = "macos")]
            system_proxy_menu_index,
            #[cfg(not(target_os = "macos"))]
            active_icon,
            #[cfg(not(target_os = "macos"))]
            inactive_icon,
            #[cfg(target_os = "macos")]
            icon_active: Cell::new(None),
            #[cfg(not(target_os = "macos"))]
            icon_active: Cell::new(Some(initial_icon_active)),
            status_item,
            capture_item,
            system_proxy_item,
            autostart_item,
            update_item,
        };
        controller.apply_system_proxy_state(initial.system_proxy_state);
        Ok((controller, rx))
    }

    pub fn sync_state(&self, snapshot: &TraySnapshot) {
        self.status_item.set_text(&snapshot.status_line);
        self.capture_item.set_checked(snapshot.capture_enabled);
        self.capture_item.set_enabled(!snapshot.capture_locked);
        self.apply_system_proxy_state(snapshot.system_proxy_state);
        self.autostart_item.set_checked(snapshot.autostart_enabled);
        if !snapshot.update_label.is_empty() {
            self.update_item.set_text(&snapshot.update_label);
        }
        let _ = self.tray.set_tooltip(Some(&snapshot.status_line));
    }

    fn apply_system_proxy_state(&self, state: SystemProxyState) {
        self.system_proxy_item.set_text(system_proxy_label(state));
        self.system_proxy_item.set_checked(state == SystemProxyState::Active);
        #[cfg(target_os = "macos")]
        set_macos_menu_item_state(&self.menu, self.system_proxy_menu_index, state);
        self.apply_tray_icon_state(is_tray_icon_active(state));
    }

    fn apply_tray_icon_state(&self, active: bool) {
        if self.icon_active.get() == Some(active) {
            return;
        }
        #[cfg(target_os = "macos")]
        set_macos_tray_appears_disabled(&self.tray, !active);
        #[cfg(not(target_os = "macos"))]
        {
            let icon = if active { &self.active_icon } else { &self.inactive_icon };
            let _ = self.tray.set_icon(Some(icon.clone()));
        }
        self.icon_active.set(Some(active));
    }
}

fn is_tray_icon_active(state: SystemProxyState) -> bool {
    state == SystemProxyState::Active
}

fn system_proxy_label(state: SystemProxyState) -> &'static str {
    #[cfg(target_os = "macos")]
    {
        let _ = state;
        "接管系统代理"
    }
    #[cfg(not(target_os = "macos"))]
    {
        match state {
            SystemProxyState::Inactive => "接管系统代理（未生效）",
            SystemProxyState::Off | SystemProxyState::Active => "接管系统代理",
        }
    }
}

#[cfg(target_os = "macos")]
fn set_macos_menu_item_state(menu: &Menu, index: isize, state: SystemProxyState) {
    use objc2_app_kit::{NSControlStateValueMixed, NSControlStateValueOff, NSControlStateValueOn, NSMenu};
    use tray_icon::menu::ContextMenu as _;

    let ns_menu_ptr = menu.ns_menu().cast::<NSMenu>();
    if ns_menu_ptr.is_null() {
        return;
    }
    // SAFETY: `TrayController` lives on the macOS main thread and retains `menu` for its lifetime.
    let ns_menu = unsafe { &*ns_menu_ptr };
    if let Some(item) = ns_menu.itemAtIndex(index) {
        let value = match state {
            SystemProxyState::Off => NSControlStateValueOff,
            SystemProxyState::Inactive => NSControlStateValueMixed,
            SystemProxyState::Active => NSControlStateValueOn,
        };
        item.setState(value);
    }
}

/// Mirror Surge's menu bar visual semantics: dim the template status icon to light gray
/// via AppKit's `NSStatusBarButton.appearsDisabled` whenever system proxy takeover is not
/// effectively active, while keeping clicks and the menu fully responsive.
#[cfg(target_os = "macos")]
fn set_macos_tray_appears_disabled(tray: &TrayIcon, appears_disabled: bool) {
    use objc2_foundation::MainThreadMarker;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if let Some(status_item) = tray.ns_status_item()
        && let Some(button) = status_item.button(mtm)
    {
        button.setAppearsDisabled(appears_disabled);
    }
}

fn open_window_accelerator() -> Option<Accelerator> {
    #[cfg(target_os = "macos")]
    {
        Some(Accelerator::new(Modifiers::META, Code::KeyM))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

fn stub_rules_accelerator() -> Option<Accelerator> {
    #[cfg(target_os = "macos")]
    {
        Some(Accelerator::new(Modifiers::META, Code::KeyS))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

fn capture_accelerator() -> Option<Accelerator> {
    #[cfg(target_os = "macos")]
    {
        Some(Accelerator::new(Modifiers::META, Code::KeyE))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

fn system_proxy_accelerator() -> Option<Accelerator> {
    #[cfg(target_os = "macos")]
    {
        Some(Accelerator::new(Modifiers::META, Code::KeyP))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

fn settings_accelerator() -> Option<Accelerator> {
    #[cfg(target_os = "macos")]
    {
        Some(Accelerator::new(Modifiers::META, Code::Comma))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

fn quit_accelerator() -> Option<Accelerator> {
    #[cfg(target_os = "macos")]
    {
        Some(Accelerator::new(Modifiers::META, Code::KeyQ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

const TRAY_ICON_SIZE: usize = 36;

/// Generate a crisp 36x36 tray emblem in RGBA:
/// - macOS: monochrome black template glyph (macOS automatically tints light/dark, and
///   `NSStatusBarButton.appearsDisabled` dims it to light gray when system proxy is inactive).
/// - Windows/Linux: teal rounded badge when actively taking over system proxy, or light gray
///   muted badge when inactive/off.
fn build_tray_icon(active: bool) -> Result<Icon> {
    let rgba = build_tray_icon_rgba(cfg!(target_os = "macos"), active);
    Icon::from_rgba(rgba, TRAY_ICON_SIZE as u32, TRAY_ICON_SIZE as u32).context("生成托盘图标失败")
}

fn build_tray_icon_rgba(is_macos: bool, active: bool) -> Vec<u8> {
    let size = TRAY_ICON_SIZE;
    let mut rgba = vec![0u8; size * size * 4];

    let mut set_px = |x: usize, y: usize, r: u8, g: u8, b: u8, a: u8| {
        if x < size && y < size {
            let idx = (y * size + x) * 4;
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = a;
        }
    };

    let (bg_r, bg_g, bg_b) = if active {
        // Teal/emerald rounded pill for active Windows/Linux tray
        (15u8, 118u8, 110u8)
    } else {
        // Light gray muted pill when not actively taking over the system proxy
        (148u8, 163u8, 184u8)
    };

    // Draw rounded badge background on non-macOS, or rounded outline frame on macOS template.
    let center = (size as f32 - 1.0) / 2.0;
    let half = 15.0f32;
    let radius = 5.0f32;
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 - center).abs() - (half - radius);
            let dy = (y as f32 - center).abs() - (half - radius);
            let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
            if is_macos {
                // Crisp 2.4px rounded border ring
                if (-2.5..=0.0).contains(&dist) {
                    let alpha = ((0.5 - dist).clamp(0.0, 1.0) * 255.0) as u8;
                    set_px(x, y, 0, 0, 0, alpha);
                }
            } else if dist <= 0.0 {
                set_px(x, y, bg_r, bg_g, bg_b, 255);
            }
        }
    }

    // Draw bold geometric "M" glyph inside the icon.
    let (fr, fg, fb) = if is_macos {
        (0u8, 0u8, 0u8)
    } else if active {
        (255u8, 255u8, 255u8)
    } else {
        (241u8, 245u8, 249u8)
    };
    let top = 9usize;
    let bottom = 27usize;
    let left = 9usize;
    let right = 26usize;
    let stroke = 3usize;

    // Left and right vertical stems
    for y in top..bottom {
        for s in 0..stroke {
            set_px(left + s, y, fr, fg, fb, 255);
            set_px(right - s, y, fr, fg, fb, 255);
        }
    }
    // Two inward diagonals meeting at the center
    let mid_x = (left + right) as f32 / 2.0;
    let mid_y = 20.0f32;
    for step in 0..=40 {
        let t = step as f32 / 40.0;
        let lx = (left as f32 + 1.0) + (mid_x - (left as f32 + 1.0)) * t;
        let rx = (right as f32 - 1.0) - ((right as f32 - 1.0) - mid_x) * t;
        let y = (top as f32 + 1.0) + (mid_y - (top as f32 + 1.0)) * t;
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                let py = (y.round() as i32 + dy) as usize;
                set_px((lx.round() as i32 + dx) as usize, py, fr, fg, fb, 255);
                set_px((rx.round() as i32 + dx) as usize, py, fr, fg, fb, 255);
            }
        }
    }

    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_tray_icon_pixels() {
        let _ = build_tray_icon(true).unwrap();
        let _ = build_tray_icon(false).unwrap();
    }

    #[test]
    fn tray_icon_active_only_when_system_proxy_is_effective() {
        assert!(is_tray_icon_active(SystemProxyState::Active));
        assert!(!is_tray_icon_active(SystemProxyState::Inactive));
        assert!(!is_tray_icon_active(SystemProxyState::Off));
    }

    #[test]
    fn non_macos_inactive_tray_icon_uses_muted_gray_badge() {
        let active = build_tray_icon_rgba(false, true);
        let inactive = build_tray_icon_rgba(false, false);
        assert_ne!(active, inactive);

        // Background corner inside the rounded badge (x=6, y=6) is teal when active and gray when inactive.
        let idx = (6 * TRAY_ICON_SIZE + 6) * 4;
        assert_eq!(&active[idx..idx + 4], &[15, 118, 110, 255]);
        assert_eq!(&inactive[idx..idx + 4], &[148, 163, 184, 255]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_open_window_tray_item_uses_cmd_m() {
        let accel = open_window_accelerator().expect("expected macOS Cmd+M accelerator");
        assert_eq!(accel.modifiers(), Modifiers::META);
        assert_eq!(accel.key(), Code::KeyM);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_stub_rules_tray_item_uses_cmd_s() {
        let accel = stub_rules_accelerator().expect("expected macOS Cmd+S accelerator");
        assert_eq!(accel.modifiers(), Modifiers::META);
        assert_eq!(accel.key(), Code::KeyS);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_tray_items_use_expected_cmd_accelerators() {
        for (accel, expected_key) in [
            (capture_accelerator(), Code::KeyE),
            (system_proxy_accelerator(), Code::KeyP),
            (settings_accelerator(), Code::Comma),
            (quit_accelerator(), Code::KeyQ),
        ] {
            let accel = accel.expect("expected macOS Cmd accelerator");
            assert_eq!(accel.modifiers(), Modifiers::META);
            assert_eq!(accel.key(), expected_key);
        }
    }
}
