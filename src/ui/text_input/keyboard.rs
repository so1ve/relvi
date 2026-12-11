use std::collections::HashMap;
use std::error::Error;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::os::fd::AsFd;
use std::sync::{Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gio_unix::DesktopAppInfo;
use gtk::gio;
use gtk::gio::prelude::*;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{MemfdFlags, memfd_create};
use rustix::time::{ClockId, Timespec, clock_gettime};
use tracing::debug;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_keyboard::{KeyState, KeymapFormat};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop, event_created_child,
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::{
    self, ZwlrForeignToplevelHandleV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::{
    self, ZwlrForeignToplevelManagerV1,
};

const KEYMAP: &str = concat!(include_str!("keymap.xkb"), "\0");
const KEY_LEFTCTRL: u32 = 29;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_V: u32 = 47;
const SHIFT: u32 = 1 << 0;
const CONTROL: u32 = 1 << 2;

const ACTIVATION_TIMEOUT: Duration = Duration::from_millis(150);
const SETTLE_DELAY: Duration = Duration::from_millis(20);
const MIN_KEYMAP_DELAY: Duration = Duration::from_millis(5);
const KEY_HOLD_DELAY: Duration = Duration::from_millis(10);
const DESTROY_DELAY: Duration = Duration::from_millis(30);

static TERMINAL_CACHE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
static PENDING_TEARDOWN: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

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

    fn has_activated_toplevel(&self) -> bool {
        self.toplevels.iter().any(|toplevel| toplevel.activated)
    }

    fn activated_app_id(&self) -> Option<&str> {
        self.toplevels
            .iter()
            .find(|toplevel| toplevel.activated)
            .and_then(|toplevel| toplevel.app_id.as_deref())
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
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

delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ZwpVirtualKeyboardV1);

fn timestamp() -> u32 {
    let now = clock_gettime(ClockId::Monotonic);

    (now.tv_sec * 1000 + now.tv_nsec / 1_000_000) as u32
}

fn wait_for_activation(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    timeout: Duration,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let deadline = Instant::now() + timeout;

    while !state.has_activated_toplevel() {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };

        queue.dispatch_pending(state)?;
        if state.has_activated_toplevel() {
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
        let ready = poll(&mut fds, Some(&timespec));
        match ready {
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

fn has_terminal_category(app: &DesktopAppInfo) -> bool {
    app.categories()
        .as_deref()
        .is_some_and(|categories| categories.split(';').any(|cat| cat == "TerminalEmulator"))
}

fn lookup_terminal_app(app_id: &str) -> bool {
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

fn is_terminal_app(app_id: &str) -> bool {
    if app_id.is_empty() {
        return false;
    }

    let cache = TERMINAL_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(&terminal) = cache.lock().unwrap().get(app_id) {
        return terminal;
    }

    let terminal = lookup_terminal_app(app_id);
    cache.lock().unwrap().insert(app_id.to_owned(), terminal);

    terminal
}

pub fn paste() -> Result<(), Box<dyn Error + Send + Sync>> {
    if let Some(handle) = PENDING_TEARDOWN.lock().unwrap().take() {
        let _ = handle.join();
    }

    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let handle = queue.handle();
    let manager: ZwpVirtualKeyboardManagerV1 = globals
        .bind(&handle, 1..=1, ())
        .map_err(|error| format!("Cannot bind Wayland virtual keyboard: {error}"))?;
    let seat: wl_seat::WlSeat = globals.bind(&handle, 1..=1, ())?;

    let mut state = State::default();
    let toplevel_manager = globals
        .bind::<ZwlrForeignToplevelManagerV1, _, _>(&handle, 1..=3, ())
        .ok();
    let app_id = if toplevel_manager.is_some() {
        queue.roundtrip(&mut state)?;
        wait_for_activation(&connection, &mut queue, &mut state, ACTIVATION_TIMEOUT)?;
        state.activated_app_id().map(str::to_owned)
    } else {
        None
    };
    let focused_at = Instant::now();

    for toplevel in state.toplevels.drain(..) {
        toplevel.handle.destroy();
    }
    if let Some(toplevel_manager) = toplevel_manager {
        toplevel_manager.stop();
    }

    let keyboard = manager.create_virtual_keyboard(&seat, &handle, ());

    let mut keymap = File::from(memfd_create(c"relvi-keymap", MemfdFlags::CLOEXEC)?);
    keymap.write_all(KEYMAP.as_bytes())?;
    keyboard.keymap(
        KeymapFormat::XkbV1.into(),
        keymap.as_fd(),
        KEYMAP.len() as u32,
    );
    queue.roundtrip(&mut state)?;
    let keymap_at = Instant::now();

    let terminal = app_id.as_deref().is_some_and(is_terminal_app);
    debug!(?app_id, terminal, "Sending virtual paste shortcut");

    // Overlap focus settling, keymap propagation, and first-time desktop lookup
    // into a single short wait.
    let settle = SETTLE_DELAY
        .saturating_sub(focused_at.elapsed())
        .max(MIN_KEYMAP_DELAY.saturating_sub(keymap_at.elapsed()));
    if !settle.is_zero() {
        thread::sleep(settle);
    }

    let press_time = timestamp();
    keyboard.key(press_time, KEY_LEFTCTRL, KeyState::Pressed.into());
    if terminal {
        keyboard.key(press_time, KEY_LEFTSHIFT, KeyState::Pressed.into());
        keyboard.modifiers(CONTROL | SHIFT, 0, 0, 0);
    } else {
        keyboard.modifiers(CONTROL, 0, 0, 0);
    }
    keyboard.key(press_time, KEY_V, KeyState::Pressed.into());
    queue.roundtrip(&mut state)?;

    thread::sleep(KEY_HOLD_DELAY);

    let release_time = timestamp();
    keyboard.key(release_time, KEY_V, KeyState::Released.into());
    if terminal {
        keyboard.key(release_time, KEY_LEFTSHIFT, KeyState::Released.into());
    }
    keyboard.key(release_time, KEY_LEFTCTRL, KeyState::Released.into());
    keyboard.modifiers(0, 0, 0, 0);
    queue.roundtrip(&mut state)?;

    // Teardown off the critical path so the picker hides immediately while the
    // target client finishes processing the shortcut under this keymap.
    let teardown = thread::spawn(move || {
        thread::sleep(DESTROY_DELAY);
        keyboard.destroy();
        let _ = queue.roundtrip(&mut state);
        drop(connection);
    });
    *PENDING_TEARDOWN.lock().unwrap() = Some(teardown);

    Ok(())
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
