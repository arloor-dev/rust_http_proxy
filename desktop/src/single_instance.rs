//! Per-user single-instance guard.
//!
//! macOS LaunchServices already keeps one `.app` instance and forwards re-launches to
//! `on_reopen`. Windows has no such mechanism, so a second launch would start another
//! embedded proxy (port conflict) and a duplicate tray icon. A named mutex detects the
//! running instance and named events forward "show window" / "quit" requests to it.

use tokio::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstanceRequest {
    ShowWindow,
    Quit,
}

pub enum Startup {
    /// This process owns the instance; requests from later launches arrive on the receiver.
    Primary(Option<mpsc::UnboundedReceiver<InstanceRequest>>),
    /// Another instance is running and has been notified; this process should exit.
    Secondary,
}

#[cfg(target_os = "windows")]
pub fn acquire(request: Option<InstanceRequest>) -> Startup {
    windows::acquire(request)
}

#[cfg(not(target_os = "windows"))]
pub fn acquire(request: Option<InstanceRequest>) -> Startup {
    if request == Some(InstanceRequest::Quit) {
        return Startup::Secondary;
    }
    Startup::Primary(None)
}

#[cfg(target_os = "windows")]
mod windows {
    use tokio::sync::mpsc;
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForMultipleObjects,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

    use super::{InstanceRequest, Startup};

    const MUTEX_NAME: &str = r"Local\dev.arloor.rust-http-proxy.mitm-desktop.instance";
    const SHOW_EVENT_NAME: &str = r"Local\dev.arloor.rust-http-proxy.mitm-desktop.show";
    const QUIT_EVENT_NAME: &str = r"Local\dev.arloor.rust-http-proxy.mitm-desktop.quit";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn acquire(request: Option<InstanceRequest>) -> Startup {
        let mutex_name = wide(MUTEX_NAME);
        // The mutex handle is intentionally leaked so it lives for the whole process.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
        let already_running = mutex.is_null() || unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;

        if already_running {
            if let Some(req) = request {
                signal_existing(req);
            }
            return Startup::Secondary;
        }
        if request == Some(InstanceRequest::Quit) {
            return Startup::Secondary;
        }

        let show = create_event(SHOW_EVENT_NAME);
        let quit = create_event(QUIT_EVENT_NAME);
        let (Some(show), Some(quit)) = (show, quit) else {
            log::warn!("failed to create single-instance events; re-launch activation disabled");
            return Startup::Primary(None);
        };

        let (tx, rx) = mpsc::unbounded_channel();
        // HANDLE is a raw pointer (not Send); pass the numeric values into the waiter thread.
        let (show_raw, quit_raw) = (show as usize, quit as usize);
        let spawned = std::thread::Builder::new()
            .name("mitm-desktop-single-instance".to_owned())
            .spawn(move || {
                let handles = [show_raw as HANDLE, quit_raw as HANDLE];
                loop {
                    let res = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    let req = match res {
                        r if r == WAIT_OBJECT_0 => InstanceRequest::ShowWindow,
                        r if r == WAIT_OBJECT_0 + 1 => InstanceRequest::Quit,
                        _ => break,
                    };
                    if tx.send(req).is_err() {
                        break;
                    }
                }
            });
        if let Err(err) = spawned {
            log::warn!("failed to spawn single-instance listener: {err}");
            return Startup::Primary(None);
        }
        Startup::Primary(Some(rx))
    }

    fn create_event(name: &str) -> Option<HANDLE> {
        let name = wide(name);
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
        (!handle.is_null()).then_some(handle)
    }

    fn signal_existing(req: InstanceRequest) {
        let name = match req {
            InstanceRequest::ShowWindow => SHOW_EVENT_NAME,
            InstanceRequest::Quit => QUIT_EVENT_NAME,
        };
        let name = wide(name);
        unsafe {
            // The newly launched process holds foreground rights; hand them to the running
            // instance so its window can actually come to the front.
            AllowSetForegroundWindow(ASFW_ANY);
            let event = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
            if !event.is_null() {
                SetEvent(event);
            }
        }
    }
}
