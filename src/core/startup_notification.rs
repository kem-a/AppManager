//! Finishes a launch's desktop feedback after its process has exited.
//!
//! gtk_shell1's startup-completion request needs no surface. xdg_activation_v1 cannot complete
//! a launch without one, and GDK's notify_startup_complete is a no-op when that protocol is
//! available. A single-instance command-line relay has no surface.

use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use wayland_client::backend::WaylandError;
use wayland_client::protocol::{wl_callback, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};

use crate::wayland;

mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::{backend as wayland_backend, protocol::__interfaces::*};
        wayland_scanner::generate_interfaces!("../../data/protocols/gtk-shell.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("../../data/protocols/gtk-shell.xml");
}
use protocol::gtk_shell1::GtkShell1;

/// Cosmetic cleanup must never turn an unresponsive compositor into a hung launcher. Both
/// round trips share this time.
const PATIENCE: Duration = Duration::from_millis(250);

#[derive(Default)]
struct State {
    shell: Option<GtkShell1>,
    synced: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "gtk_shell1"
            && state.shell.is_none()
        {
            state.shell = Some(registry.bind(name, 1, queue, ()));
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.synced = true;
    }
}

delegate_noop!(State: ignore GtkShell1);

pub fn complete(startup_id: Option<&str>, activation_token: Option<&str>) {
    let mut ids: Vec<&str> = [startup_id, activation_token]
        .into_iter()
        .flatten()
        .filter(|id| !id.is_empty())
        .collect();
    ids.dedup();
    if ids.is_empty() {
        return;
    }
    let deadline = Instant::now() + PATIENCE;
    let Some(connection) = wayland::connect() else {
        return;
    };
    let mut queue = connection.new_event_queue();
    let mut state = State::default();
    connection.display().get_registry(&queue.handle(), ());
    if !sync_before(deadline, &connection, &mut queue, &mut state) {
        return;
    }
    if let Some(shell) = state.shell.clone() {
        for id in ids {
            shell.set_startup_id(Some(id.to_owned()));
        }
        sync_before(deadline, &connection, &mut queue, &mut state);
    }
}

/// A round trip that gives up at the deadline, which the crate's own does not.
fn sync_before(
    deadline: Instant,
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
) -> bool {
    state.synced = false;
    connection.display().sync(&queue.handle(), ());
    loop {
        if queue.dispatch_pending(state).is_err() {
            return false;
        }
        if state.synced {
            return true;
        }
        let Some(reading) = queue.prepare_read() else {
            continue;
        };
        let mut events = libc::POLLIN;
        match queue.flush() {
            Ok(()) => {}
            Err(error) if would_block(&error) => events |= libc::POLLOUT,
            Err(_) => return false,
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        let mut poll = libc::pollfd {
            fd: reading.connection_fd().as_raw_fd(),
            events,
            revents: 0,
        };
        // SAFETY: one valid entry.
        let ready = unsafe { libc::poll(&mut poll, 1, left.as_micros().div_ceil(1000) as i32) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return false;
            }
        } else if poll.revents & libc::POLLIN != 0 {
            if reading.read().is_err_and(|error| !would_block(&error)) {
                return false;
            }
        } else if ready == 0 || poll.revents & !libc::POLLOUT != 0 {
            return false;
        }
    }
}

fn would_block(error: &WaylandError) -> bool {
    matches!(error, WaylandError::Io(error) if error.kind() == std::io::ErrorKind::WouldBlock)
}
