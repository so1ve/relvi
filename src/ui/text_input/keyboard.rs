use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::fs::{MemfdFlags, memfd_create};
use rustix::time::{ClockId, clock_gettime};
use tracing::debug;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_keyboard::{KeyState, KeymapFormat};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;

use super::target;

const KEYMAP: &str = concat!(include_str!("keymap.xkb"), "\0");
const KEY_LEFTCTRL: u32 = 29;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_V: u32 = 47;
const SHIFT: u32 = 1 << 0;
const CONTROL: u32 = 1 << 2;

const SETTLE_DELAY: Duration = Duration::from_millis(20);
const MIN_KEYMAP_DELAY: Duration = Duration::from_millis(5);
const KEY_HOLD_DELAY: Duration = Duration::from_millis(10);
const DESTROY_DELAY: Duration = Duration::from_millis(30);

static PENDING_TEARDOWN: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

struct State;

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

delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ZwpVirtualKeyboardV1);

fn timestamp() -> u32 {
    let now = clock_gettime(ClockId::Monotonic);

    (now.tv_sec * 1000 + now.tv_nsec / 1_000_000) as u32
}

pub fn paste(
    app_id: Option<&str>,
    focused_at: Instant,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    if let Some(handle) = PENDING_TEARDOWN.lock().unwrap().take() {
        let _ = handle.join();
    }

    let connection = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init::<State>(&connection)?;
    let handle = queue.handle();
    let manager: ZwpVirtualKeyboardManagerV1 = globals
        .bind(&handle, 1..=1, ())
        .map_err(|error| format!("Cannot bind Wayland virtual keyboard: {error}"))?;
    let seat: wl_seat::WlSeat = globals.bind(&handle, 1..=1, ())?;
    let keyboard = manager.create_virtual_keyboard(&seat, &handle, ());

    let mut keymap = File::from(memfd_create(c"relvi-keymap", MemfdFlags::CLOEXEC)?);
    keymap.write_all(KEYMAP.as_bytes())?;
    keyboard.keymap(
        KeymapFormat::XkbV1.into(),
        keymap.as_fd(),
        KEYMAP.len() as u32,
    );
    connection.roundtrip()?;
    let keymap_at = Instant::now();

    let terminal = app_id.is_some_and(target::is_terminal);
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
    connection.roundtrip()?;

    thread::sleep(KEY_HOLD_DELAY);

    let release_time = timestamp();
    keyboard.key(release_time, KEY_V, KeyState::Released.into());
    if terminal {
        keyboard.key(release_time, KEY_LEFTSHIFT, KeyState::Released.into());
    }
    keyboard.key(release_time, KEY_LEFTCTRL, KeyState::Released.into());
    keyboard.modifiers(0, 0, 0, 0);
    connection.roundtrip()?;

    let teardown = thread::spawn(move || {
        thread::sleep(DESTROY_DELAY);
        keyboard.destroy();
        let _ = connection.roundtrip();
    });
    *PENDING_TEARDOWN.lock().unwrap() = Some(teardown);

    Ok(())
}
