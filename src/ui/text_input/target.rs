use std::collections::HashMap;
use std::error::Error;
use std::io::ErrorKind;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use gio_unix::DesktopAppInfo;
use gtk::gio;
use gtk::gio::prelude::*;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::time::Timespec;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, event_created_child};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::{
    self, ZwlrForeignToplevelHandleV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::{
    self, ZwlrForeignToplevelManagerV1,
};

const ACTIVATION_TIMEOUT: Duration = Duration::from_millis(150);

static TERMINAL_CACHE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();

struct Toplevel {
    handle: ZwlrForeignToplevelHandleV1,
    app_id: Option<String>,
    activated: bool,
    pending_app_id: Option<String>,
    pending_activated: Option<bool>,
}

#[derive(Default)]
struct State {
    toplevels: Vec<Toplevel>,
}

impl State {
    fn toplevel_mut(&mut self, handle: &ZwlrForeignToplevelHandleV1) -> Option<&mut Toplevel> {
        self.toplevels
            .iter_mut()
            .find(|toplevel| toplevel.handle == *handle)
    }

    fn has_activated(&self) -> bool {
        self.toplevels.iter().any(|toplevel| toplevel.activated)
    }

    fn activated_app_id(&self) -> Option<&str> {
        self.toplevels
            .iter()
            .find(|toplevel| toplevel.activated)
            .and_then(|toplevel| toplevel.app_id.as_deref())
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            state.toplevels.push(Toplevel {
                handle: toplevel,
                app_id: None,
                activated: false,
                pending_app_id: None,
                pending_activated: None,
            });
        }
    }

    event_created_child!(State, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                if let Some(toplevel) = state.toplevel_mut(handle) {
                    toplevel.pending_app_id = Some(app_id);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Event::State { state: raw } => {
                let activated = raw.as_chunks::<4>().0.iter().any(|chunk| {
                    u32::from_ne_bytes(*chunk)
                        == zwlr_foreign_toplevel_handle_v1::State::Activated as u32
                });
                if let Some(toplevel) = state.toplevel_mut(handle) {
                    toplevel.pending_activated = Some(activated);
                }
            }
            zwlr_foreign_toplevel_handle_v1::Event::Done => {
                if let Some(toplevel) = state.toplevel_mut(handle) {
                    if let Some(app_id) = toplevel.pending_app_id.take() {
                        toplevel.app_id = Some(app_id);
                    }
                    if let Some(activated) = toplevel.pending_activated.take() {
                        toplevel.activated = activated;
                    }
                }
            }
            zwlr_foreign_toplevel_handle_v1::Event::Closed => {
                state
                    .toplevels
                    .retain(|toplevel| toplevel.handle != *handle);
                handle.destroy();
            }
            _ => {}
        }
    }
}

fn wait_for_activation(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    timeout: Duration,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let deadline = Instant::now() + timeout;

    while !state.has_activated() {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };

        queue.dispatch_pending(state)?;
        if state.has_activated() {
            break;
        }
        connection.flush()?;

        let Some(guard) = queue.prepare_read() else {
            continue;
        };

        let fd = guard.connection_fd();
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        let timespec = Timespec {
            tv_sec: remaining.as_secs() as _,
            tv_nsec: remaining.subsec_nanos() as _,
        };
        match poll(&mut fds, Some(&timespec)) {
            Ok(0) => break,
            Ok(_) => match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            },
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }

    queue.dispatch_pending(state)?;

    Ok(())
}

pub fn wait_for_app_id() -> Result<(Option<String>, Instant), Box<dyn Error + Send + Sync>> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let handle = queue.handle();

    let Ok(manager) = globals.bind::<ZwlrForeignToplevelManagerV1, _, _>(&handle, 1..=3, ()) else {
        return Ok((None, Instant::now()));
    };

    let mut state = State::default();
    queue.roundtrip(&mut state)?;
    wait_for_activation(&connection, &mut queue, &mut state, ACTIVATION_TIMEOUT)?;

    let app_id = state.activated_app_id().map(str::to_owned);
    let focused_at = Instant::now();

    for toplevel in state.toplevels.drain(..) {
        toplevel.handle.destroy();
    }
    manager.stop();
    let _ = connection.flush();

    Ok((app_id, focused_at))
}

fn has_terminal_category(app: &DesktopAppInfo) -> bool {
    app.categories()
        .as_deref()
        .is_some_and(|categories| categories.split(';').any(|cat| cat == "TerminalEmulator"))
}

fn lookup_terminal(app_id: &str) -> bool {
    let desktop_id = if app_id.ends_with(".desktop") {
        app_id.to_owned()
    } else {
        format!("{app_id}.desktop")
    };
    if let Some(app) = DesktopAppInfo::new(&desktop_id) {
        return has_terminal_category(&app);
    }

    let mut exec_match = None;
    for info in gio::AppInfo::all() {
        let Ok(app) = info.downcast::<DesktopAppInfo>() else {
            continue;
        };

        if app
            .id()
            .and_then(|id| id.strip_suffix(".desktop").map(str::to_owned))
            .is_some_and(|id| id.eq_ignore_ascii_case(app_id))
            || app
                .startup_wm_class()
                .is_some_and(|class| class.eq_ignore_ascii_case(app_id))
        {
            return has_terminal_category(&app);
        }

        if exec_match.is_none()
            && app
                .executable()
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(app_id))
        {
            exec_match = Some(app);
        }
    }

    exec_match.is_some_and(|app| has_terminal_category(&app))
}

pub fn is_terminal(app_id: &str) -> bool {
    if app_id.is_empty() {
        return false;
    }

    let cache = TERMINAL_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(&terminal) = cache.lock().unwrap().get(app_id) {
        return terminal;
    }

    let terminal = lookup_terminal(app_id);
    cache.lock().unwrap().insert(app_id.to_owned(), terminal);

    terminal
}

#[cfg(test)]
mod tests {
    use gtk::glib;

    use super::*;

    fn desktop_app(contents: &str) -> DesktopAppInfo {
        let key_file = glib::KeyFile::new();
        key_file
            .load_from_data(contents, glib::KeyFileFlags::NONE)
            .unwrap();

        DesktopAppInfo::from_keyfile(&key_file).unwrap()
    }

    #[test]
    fn detects_terminal_emulator_category() {
        let terminal = desktop_app(concat!(
            "[Desktop Entry]\n",
            "Type=Application\n",
            "Name=Ghostty\n",
            "Exec=sh\n",
            "Categories=System;TerminalEmulator;\n",
        ));
        let browser = desktop_app(concat!(
            "[Desktop Entry]\n",
            "Type=Application\n",
            "Name=Firefox\n",
            "Exec=sh\n",
            "Categories=Network;WebBrowser;\n",
        ));

        assert!(has_terminal_category(&terminal));
        assert!(!has_terminal_category(&browser));
    }
}
