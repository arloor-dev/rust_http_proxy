//! Cross-platform native menu bar (macOS) / system tray (Windows & Linux) icon and menu.

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tray_icon::menu::accelerator::Accelerator;
#[cfg(target_os = "macos")]
use tray_icon::menu::accelerator::{Code, Modifiers};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::system_proxy::SystemProxyState;

#[derive(Clone, Debug)]
pub enum TrayAction {
    ShowWindow,
    OpenStubRules,
    ToggleCapture,
    ToggleSystemProxy,
    ToggleLocalProxy,
    OpenConnections,
    OpenPreferences,
    ToggleAutostart,
    ToggleAutoStartLocalProxy,
    Quit,
}

#[derive(Clone, Debug, Default)]
pub struct TraySnapshot {
    pub status_line: String,
    pub capture_enabled: bool,
    pub capture_locked: bool,
    pub system_proxy_state: SystemProxyState,
    pub local_proxy_running: bool,
    pub autostart_enabled: bool,
    pub auto_start_local_proxy: bool,
}

pub struct TrayController {
    _tray: TrayIcon,
    #[cfg(target_os = "macos")]
    menu: Menu,
    #[cfg(target_os = "macos")]
    system_proxy_menu_index: isize,
    status_item: MenuItem,
    capture_item: CheckMenuItem,
    system_proxy_item: CheckMenuItem,
    local_proxy_item: CheckMenuItem,
    autostart_item: CheckMenuItem,
    auto_start_local_proxy_item: CheckMenuItem,
}

impl TrayController {
    pub fn new(initial: &TraySnapshot) -> Result<(Self, mpsc::UnboundedReceiver<TrayAction>)> {
        let id_open = MenuId::new("mitm.open");
        let id_stub_rules = MenuId::new("mitm.stub_rules");
        let id_capture = MenuId::new("mitm.capture");
        let id_sys_proxy = MenuId::new("mitm.sys_proxy");
        let id_local_proxy = MenuId::new("mitm.local_proxy");
        let id_connections = MenuId::new("mitm.connections");
        let id_preferences = MenuId::new("mitm.preferences");
        let id_autostart = MenuId::new("mitm.autostart");
        let id_auto_local_proxy = MenuId::new("mitm.auto_local_proxy");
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
        let local_proxy_item =
            CheckMenuItem::with_id(id_local_proxy.clone(), "内置代理", true, initial.local_proxy_running, None);
        let connections_item = MenuItem::with_id(id_connections.clone(), "连接…", true, None);
        let preferences_item = MenuItem::with_id(id_preferences.clone(), "设置…", true, settings_accelerator());
        let autostart_item = CheckMenuItem::with_id(
            id_autostart.clone(),
            "登录系统时自动启动（静默驻留）",
            true,
            initial.autostart_enabled,
            None,
        );
        let auto_start_local_proxy_item = CheckMenuItem::with_id(
            id_auto_local_proxy.clone(),
            "打开应用时自动启动内置代理",
            true,
            initial.auto_start_local_proxy,
            None,
        );
        let auto_submenu = Submenu::with_id("mitm.auto_menu", "自动启动", true);
        auto_submenu.append(&autostart_item)?;
        auto_submenu.append(&auto_start_local_proxy_item)?;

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
        menu.append(&local_proxy_item)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&auto_submenu)?;
        menu.append(&connections_item)?;
        menu.append(&preferences_item)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&quit_item)?;

        #[cfg(target_os = "macos")]
        let menu_handle = menu.clone();

        let (icon, _is_template) = build_tray_icon()?;
        let mut builder = TrayIconBuilder::new()
            .with_id("mitm-desktop-tray")
            .with_menu(Box::new(menu))
            .with_tooltip("MITM Desktop · rust_http_proxy");

        #[cfg(target_os = "macos")]
        {
            builder = builder.with_icon_templated(icon).with_menu_on_left_click(true);
        }
        #[cfg(not(target_os = "macos"))]
        {
            builder = builder.with_icon(icon).with_menu_on_left_click(false);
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
            } else if event.id == id_local_proxy {
                Some(TrayAction::ToggleLocalProxy)
            } else if event.id == id_connections {
                Some(TrayAction::OpenConnections)
            } else if event.id == id_preferences {
                Some(TrayAction::OpenPreferences)
            } else if event.id == id_autostart {
                Some(TrayAction::ToggleAutostart)
            } else if event.id == id_auto_local_proxy {
                Some(TrayAction::ToggleAutoStartLocalProxy)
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
            _tray: tray,
            #[cfg(target_os = "macos")]
            menu: menu_handle,
            #[cfg(target_os = "macos")]
            system_proxy_menu_index,
            status_item,
            capture_item,
            system_proxy_item,
            local_proxy_item,
            autostart_item,
            auto_start_local_proxy_item,
        };
        controller.apply_system_proxy_state(initial.system_proxy_state);
        Ok((controller, rx))
    }

    pub fn sync_state(&self, snapshot: &TraySnapshot) {
        self.status_item.set_text(&snapshot.status_line);
        self.capture_item.set_checked(snapshot.capture_enabled);
        self.capture_item.set_enabled(!snapshot.capture_locked);
        self.apply_system_proxy_state(snapshot.system_proxy_state);
        self.local_proxy_item.set_checked(snapshot.local_proxy_running);
        self.autostart_item.set_checked(snapshot.autostart_enabled);
        self.auto_start_local_proxy_item
            .set_checked(snapshot.auto_start_local_proxy);
        let _ = self._tray.set_tooltip(Some(&snapshot.status_line));
    }

    fn apply_system_proxy_state(&self, state: SystemProxyState) {
        self.system_proxy_item.set_text(system_proxy_label(state));
        self.system_proxy_item.set_checked(state == SystemProxyState::Active);
        #[cfg(target_os = "macos")]
        set_macos_menu_item_state(&self.menu, self.system_proxy_menu_index, state);
    }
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

/// Generate a crisp 36x36 tray emblem in RGBA:
/// - macOS: monochrome black template glyph (macOS automatically tints light/dark).
/// - Windows/Linux: teal rounded badge with white "M" node glyph matching the extension icon.
fn build_tray_icon() -> Result<(Icon, bool)> {
    const SIZE: usize = 36;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let is_macos = cfg!(target_os = "macos");

    let mut set_px = |x: usize, y: usize, r: u8, g: u8, b: u8, a: u8| {
        if x < SIZE && y < SIZE {
            let idx = (y * SIZE + x) * 4;
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = a;
        }
    };

    // Draw rounded badge background on non-macOS, or rounded outline frame on macOS template.
    let center = (SIZE as f32 - 1.0) / 2.0;
    let half = 15.0f32;
    let radius = 5.0f32;
    for y in 0..SIZE {
        for x in 0..SIZE {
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
                // Teal/emerald rounded pill for Windows/Linux tray
                set_px(x, y, 15, 118, 110, 255);
            }
        }
    }

    // Draw bold geometric "M" glyph inside the icon.
    let (fr, fg, fb) = if is_macos {
        (0u8, 0u8, 0u8)
    } else {
        (255u8, 255u8, 255u8)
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

    let icon = Icon::from_rgba(rgba, SIZE as u32, SIZE as u32).context("生成托盘图标失败")?;
    Ok((icon, is_macos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_tray_icon_pixels() {
        let (_, _) = build_tray_icon().unwrap();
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
