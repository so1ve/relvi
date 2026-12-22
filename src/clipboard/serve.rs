use std::collections::hash_map::{Entry as MapEntry, HashMap};
use std::error::Error;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;

use gtk::glib;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::{Errno, read, write};
use rustix::pipe::{PipeFlags, pipe_with};
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop, event_created_child,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_device_v1::{
    self as ext_device, ExtDataControlDeviceV1,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1;
use wayland_protocols::ext::data_control::v1::client::ext_data_control_offer_v1::ExtDataControlOfferV1;
use wayland_protocols::ext::data_control::v1::client::ext_data_control_source_v1::{
    self as ext_source, ExtDataControlSourceV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_device_v1::{
    self as wlr_device, ZwlrDataControlDeviceV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::ZwlrDataControlOfferV1;
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_source_v1::{
    self as wlr_source, ZwlrDataControlSourceV1,
};

pub enum Outcome {
    Applied,
    Unavailable(Vec<(String, glib::Bytes)>),
}

type SourceData = Arc<HashMap<String, glib::Bytes>>;

struct Request {
    offers: Vec<(String, glib::Bytes)>,
    reply: mpsc::SyncSender<Result<(), String>>,
}

struct ServerHandle {
    requests: mpsc::Sender<Request>,
    wakeup: OwnedFd,
}

static SERVER: OnceLock<Mutex<Option<ServerHandle>>> = OnceLock::new();

enum Backend {
    Ext {
        manager: ExtDataControlManagerV1,
        device: ExtDataControlDeviceV1,
    },
    Wlr {
        manager: ZwlrDataControlManagerV1,
        device: ZwlrDataControlDeviceV1,
    },
}

impl Backend {
    fn bind(globals: &GlobalList, seat: &WlSeat, handle: &QueueHandle<State>) -> Option<Self> {
        if let Ok(manager) = globals.bind::<ExtDataControlManagerV1, _, _>(handle, 1..=1, ()) {
            let device = manager.get_data_device(seat, handle, ());

            return Some(Self::Ext { manager, device });
        }

        if let Ok(manager) = globals.bind::<ZwlrDataControlManagerV1, _, _>(handle, 1..=2, ()) {
            let device = manager.get_data_device(seat, handle, ());

            return Some(Self::Wlr { manager, device });
        }

        None
    }

    fn set_selection(&self, offers: Vec<(String, glib::Bytes)>, handle: &QueueHandle<State>) {
        let mut map = HashMap::with_capacity(offers.len());
        let mut mime_types = Vec::with_capacity(offers.len());
        for (mime_type, bytes) in offers {
            if let MapEntry::Vacant(slot) = map.entry(mime_type) {
                mime_types.push(slot.key().clone());
                slot.insert(bytes);
            }
        }
        let data = Arc::new(map);

        macro_rules! publish {
            ($manager:expr, $device:expr) => {{
                let source = $manager.create_data_source(handle, data);
                for mime_type in mime_types {
                    source.offer(mime_type);
                }
                $device.set_selection(Some(&source));
            }};
        }

        match self {
            Self::Ext { manager, device } => publish!(manager, device),
            Self::Wlr { manager, device } => publish!(manager, device),
        }
    }
}

#[derive(Default)]
struct State {
    finished: bool,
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

macro_rules! impl_data_control {
    ($device:ty, $device_mod:ident, $offer:ty, $source:ty, $source_mod:ident) => {
        impl Dispatch<$device, ()> for State {
            fn event(
                state: &mut Self,
                _: &$device,
                event: $device_mod::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $device_mod::Event::Selection { id: Some(offer) }
                    | $device_mod::Event::PrimarySelection { id: Some(offer) } => offer.destroy(),
                    $device_mod::Event::Finished => state.finished = true,
                    _ => {}
                }
            }

            event_created_child!(State, $device, [
                $device_mod::EVT_DATA_OFFER_OPCODE => ($offer, ()),
            ]);
        }

        impl Dispatch<$source, SourceData> for State {
            fn event(
                _: &mut Self,
                source: &$source,
                event: $source_mod::Event,
                data: &SourceData,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $source_mod::Event::Send { mime_type, fd } => send_data(data, &mime_type, fd),
                    $source_mod::Event::Cancelled => source.destroy(),
                    _ => {}
                }
            }
        }
    };
}

impl_data_control!(
    ExtDataControlDeviceV1,
    ext_device,
    ExtDataControlOfferV1,
    ExtDataControlSourceV1,
    ext_source
);
impl_data_control!(
    ZwlrDataControlDeviceV1,
    wlr_device,
    ZwlrDataControlOfferV1,
    ZwlrDataControlSourceV1,
    wlr_source
);

delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ExtDataControlManagerV1);
delegate_noop!(State: ignore ExtDataControlOfferV1);
delegate_noop!(State: ZwlrDataControlManagerV1);
delegate_noop!(State: ignore ZwlrDataControlOfferV1);

fn send_data(data: &SourceData, mime_type: &str, fd: OwnedFd) {
    let Some(bytes) = data.get(mime_type).cloned() else {
        return;
    };

    thread::spawn(move || {
        let mut file = File::from(fd);
        let _ = file.write_all(&bytes);
    });
}

fn drain_pipe(fd: &OwnedFd) -> bool {
    let mut buffer = [0u8; 64];
    loop {
        match read(fd, &mut buffer) {
            Ok(0) => return false,
            Ok(_) | Err(Errno::INTR) => {}
            Err(Errno::AGAIN) => return true,
            Err(_) => return false,
        }
    }
}

fn run_loop(
    connection: &Connection,
    mut queue: EventQueue<State>,
    backend: &Backend,
    mut state: State,
    receiver: &mpsc::Receiver<Request>,
    read_fd: &OwnedFd,
) {
    let handle = queue.handle();

    while !state.finished {
        if !drain_pipe(read_fd) {
            break;
        }

        while let Ok(request) = receiver.try_recv() {
            backend.set_selection(request.offers, &handle);
            let result = queue
                .roundtrip(&mut state)
                .map(|_| ())
                .map_err(|error| error.to_string());
            let failed = result.is_err();
            let _ = request.reply.send(result);
            if failed {
                return;
            }
        }

        if queue.dispatch_pending(&mut state).is_err() || connection.flush().is_err() {
            break;
        }
        if state.finished {
            break;
        }

        let Some(guard) = queue.prepare_read() else {
            continue;
        };

        let wl_fd = guard.connection_fd();
        let mut fds = [
            PollFd::new(&wl_fd, PollFlags::IN),
            PollFd::new(read_fd, PollFlags::IN),
        ];
        let ready = poll(&mut fds, None);
        let wl_readable = fds[0]
            .revents()
            .intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR);
        match ready {
            Ok(_) if wl_readable => match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                Err(_) => break,
            },
            Ok(_) | Err(Errno::INTR) => drop(guard),
            Err(_) => break,
        }
    }
}

fn spawn_server() -> Result<Option<ServerHandle>, Box<dyn Error>> {
    let Ok(connection) = Connection::connect_to_env() else {
        return Ok(None);
    };
    let Ok((globals, mut queue)) = registry_queue_init::<State>(&connection) else {
        return Ok(None);
    };
    let handle = queue.handle();
    let Ok(seat) = globals.bind::<WlSeat, _, _>(&handle, 1..=9, ()) else {
        return Ok(None);
    };
    let Some(backend) = Backend::bind(&globals, &seat, &handle) else {
        return Ok(None);
    };

    let mut state = State::default();
    queue.roundtrip(&mut state)?;

    let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)?;
    let (requests, receiver) = mpsc::channel();

    thread::spawn(move || run_loop(&connection, queue, &backend, state, &receiver, &read_fd));

    Ok(Some(ServerHandle {
        requests,
        wakeup: write_fd,
    }))
}

fn send_request(
    handle: &ServerHandle,
    offers: Vec<(String, glib::Bytes)>,
) -> Result<(), Box<dyn Error>> {
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    handle
        .requests
        .send(Request {
            offers,
            reply: reply_tx,
        })
        .map_err(|_| "Clipboard writer thread stopped")?;
    let _ = write(&handle.wakeup, &[0]);

    reply_rx
        .recv()
        .map_err(|_| "Clipboard writer thread stopped")?
        .map_err(Into::into)
}

pub fn set_selection(offers: Vec<(String, glib::Bytes)>) -> Result<Outcome, Box<dyn Error>> {
    let slot = SERVER.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap();
    if guard.is_none() {
        let Some(handle) = spawn_server()? else {
            return Ok(Outcome::Unavailable(offers));
        };
        *guard = Some(handle);
    }

    let result = send_request(guard.as_ref().unwrap(), offers);
    if result.is_err() {
        *guard = None;
    }

    result.map(|()| Outcome::Applied)
}
