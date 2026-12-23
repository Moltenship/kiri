//! The Wayland clipboard, set without a focused window through wlr-data-control. wlroots and
//! Hyprland offer it, and won't pass XWayland's clipboard on while no X window has focus, as none
//! has when Kiri's windows are Wayland windows. GNOME and KDE lack it but do pass XWayland's
//! clipboard on, so there the X owner stays.

use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Mutex, OnceLock};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry::WlRegistry, wl_seat::WlSeat};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop, event_created_child};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_device_v1::{self as device, ZwlrDataControlDeviceV1};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::ZwlrDataControlOfferV1;
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_source_v1::{self as source, ZwlrDataControlSourceV1};

use super::clipboard::Offer;

struct Owner {
    conn: Connection,
    qh: QueueHandle<State>,
    manager: ZwlrDataControlManagerV1,
    device: ZwlrDataControlDeviceV1,
}

struct State;

/// The source on the clipboard, until another one replaces it.
static HELD: Mutex<Option<ZwlrDataControlSourceV1>> = Mutex::new(None);

/// False when the compositor has no data-control.
pub fn offer(offered: Offer) -> bool {
    let Some(owner) = owner() else { return false };
    let kinds: Vec<_> = offered.iter().map(|(kind, _)| kind.to_string()).collect();
    let source = owner.manager.create_data_source(&owner.qh, offered);
    for kind in kinds {
        source.offer(kind);
    }
    // Held before it is set, so a cancel that comes at once finds it.
    *HELD.lock().unwrap() = Some(source.clone());
    owner.device.set_selection(Some(&source));
    let _ = owner.conn.flush();
    true
}

pub fn held() -> bool {
    HELD.lock().unwrap().is_some()
}

fn owner() -> Option<&'static Owner> {
    static OWNER: OnceLock<Option<Owner>> = OnceLock::new();
    OWNER
        .get_or_init(|| {
            let (owner, mut queue) = start().ok()?;
            std::thread::spawn(move || {
                while queue.blocking_dispatch(&mut State).is_ok() {}
                *HELD.lock().unwrap() = None;
            });
            Some(owner)
        })
        .as_ref()
}

fn start() -> Result<(Owner, wayland_client::EventQueue<State>), Box<dyn std::error::Error>> {
    let conn = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=1, ())?;
    let manager: ZwlrDataControlManagerV1 = globals.bind(&qh, 1..=1, ())?;
    let device = manager.get_data_device(&seat, &qh, ());
    Ok((Owner { conn, qh, manager, device }, queue))
}

fn send(fd: OwnedFd, data: &[u8]) -> std::io::Result<()> {
    // Some pasters, wl-clip-persist among them, pass a non-blocking pipe, which would cut the data off once full.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, 0) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    File::from(fd).write_all(data)
}

impl Dispatch<ZwlrDataControlSourceV1, Offer> for State {
    fn event(_: &mut Self, source: &ZwlrDataControlSourceV1, event: source::Event, offered: &Offer, _: &Connection, _: &QueueHandle<Self>) {
        match event {
            source::Event::Send { mime_type, fd } => {
                let Some((_, data)) = offered.iter().find(|(kind, _)| *kind == mime_type) else { return };
                let data = data.clone();
                // A slow paster must not hold up the next one.
                std::thread::spawn(move || {
                    let _ = send(fd, &data);
                });
            }
            source::Event::Cancelled => {
                let mut held = HELD.lock().unwrap();
                if held.as_ref() == Some(source) {
                    *held = None;
                }
                source.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, ()> for State {
    fn event(_: &mut Self, _: &ZwlrDataControlDeviceV1, event: device::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            // Kiri reads the clipboard through GPUI, so what others offer is let go.
            device::Event::Selection { id: Some(offer) } => offer.destroy(),
            device::Event::Finished => *HELD.lock().unwrap() = None,
            _ => {}
        }
    }

    event_created_child!(State, ZwlrDataControlDeviceV1, [device::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ())]);
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &WlRegistry, _: wayland_client::protocol::wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ZwlrDataControlManagerV1);
delegate_noop!(State: ignore ZwlrDataControlOfferV1);

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::fd::{AsRawFd, OwnedFd};

    #[test]
    fn a_non_blocking_pipe_gets_all_the_data() {
        let (mut read, write) = std::io::pipe().unwrap();
        assert_ne!(unsafe { libc::fcntl(write.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) }, -1);
        let data = vec![7; 1 << 20];
        let sent = data.clone();
        let sending = std::thread::spawn(move || super::send(OwnedFd::from(write), &sent));
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut got = Vec::new();
        read.read_to_end(&mut got).unwrap();
        sending.join().unwrap().unwrap();
        assert!(got == data);
    }
}
