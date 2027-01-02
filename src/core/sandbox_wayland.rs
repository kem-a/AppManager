//! The Wayland side of the sandbox: a socket the compositor knows belongs to a sandboxed
//! client.
//!
//! The compositor is the only thing that can govern what a *Wayland connection* itself may
//! do, and it can only do so when it is told which connections are sandboxed. Without a
//! security context, an app with Wayland access can bind screen-capture, input-inhibiting
//! and virtual-input protocols directly: neither the bwrap nor the D-Bus boundary ever sees
//! those.
//!
//! The lifetime is a pipe: the compositor watches the read end and stops accepting new
//! connections when it signals hangup. The supervisor holds the write end and nothing else
//! does, so hangup happens exactly when the launch ends.

use std::io::PipeWriter;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixListener;

use wayland_client::globals::{BindError, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};

use crate::app_constants::SANDBOX_ENGINE_NAME;
use crate::app_paths;
use crate::error::{Error, Result};
use crate::util;
use crate::{debug, warning, wayland};

pub struct SandboxWaylandContext {
    pub socket_path: String,
    /// The compositor offered to sandbox the connection and the handshake then failed. The
    /// caller must refuse Wayland rather than fall back: falling back would quietly hand
    /// over the privileged protocols this exists to deny.
    pub failed: bool,
    keepalive: Option<PipeWriter>,
}

impl SandboxWaylandContext {
    /// A tagged socket for this launch, or None when the compositor has no security-context
    /// support and its own socket should be bound as before. With `failed` set it means the
    /// opposite: support exists and could not be used.
    pub fn create(app_id: &str, instance_id: &str) -> Option<Self> {
        let app_id = util::strip(app_id);
        if app_id.is_empty() {
            // Nothing to tag the connection with. An empty app id would make every
            // sandboxed app look like the same one.
            return None;
        }
        if util::getenv("WAYLAND_DISPLAY").is_none()
            && !util::exists(&util::build_filename(&[
                &app_paths::sandbox_runtime_base(),
                "wayland-0",
            ]))
        {
            return None;
        }
        let dir = util::build_filename(&[&app_paths::sandbox_runtime_dir(), "wayland"]);
        if util::mkdir_with_parents(&dir, 0o700) != 0 {
            warning!("Sandbox: cannot create {dir}: {}", util::errno_text());
            return None;
        }
        // The write end stays with this process only: an inherited copy in the app would
        // keep the compositor accepting connections after the app was gone.
        let (reader, writer) = match std::io::pipe() {
            Ok(ends) => ends,
            Err(e) => {
                warning!("Sandbox: cannot create the Wayland keepalive pipe: {e}");
                return None;
            }
        };

        let mut context = SandboxWaylandContext {
            socket_path: util::build_filename(&[&dir, instance_id]),
            failed: false,
            keepalive: Some(writer),
        };
        let result = create_context(
            &context.socket_path,
            SANDBOX_ENGINE_NAME,
            app_id,
            instance_id,
            reader.into(),
        );
        match result {
            WaylandContext::Created => {
                debug!("Sandbox: Wayland security context created for {app_id}");
                Some(context)
            }
            WaylandContext::Unsupported => {
                context.keepalive = None;
                debug!(
                    "Sandbox: compositor has no security-context support; binding its socket directly"
                );
                None
            }
            WaylandContext::Failed => {
                context.keepalive = None;
                warning!("Sandbox: could not create a Wayland security context for {app_id}");
                context.failed = true;
                Some(context)
            }
        }
    }

    /// Closes the keepalive pipe, which tells the compositor to stop accepting connections,
    /// and removes the socket.
    pub fn cleanup(&mut self) {
        self.keepalive = None;
        if !self.socket_path.is_empty() {
            util::remove(&self.socket_path);
        }
    }
}

impl Drop for SandboxWaylandContext {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaylandContext {
    Created,
    /// The compositor does not offer the protocol, or there is none: bind its socket as before.
    Unsupported,
    /// Offered, but setup failed. Never fall back to the raw socket then.
    Failed,
}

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

delegate_noop!(State: WpSecurityContextManagerV1);
delegate_noop!(State: WpSecurityContextV1);

/// Creates a socket at `socket_path` that the compositor treats as a sandboxed client's, tagged
/// with the engine, app and instance. It refuses the privileged protocols (screen capture, input
/// inhibiting, virtual input) to whatever connects through it.
///
/// The compositor stops accepting connections there once `close_fd` signals hangup: pass the
/// read end of a pipe whose write end lives as long as the app may connect.
pub fn create_context(
    socket_path: &str,
    engine: &str,
    app_id: &str,
    instance_id: &str,
    close_fd: OwnedFd,
) -> WaylandContext {
    let result = match wayland::connect() {
        // No compositor to talk to: there is no Wayland access to protect.
        None => WaylandContext::Unsupported,
        Some(connection) => {
            let names = [engine, app_id, instance_id];
            match tag_socket(&connection, socket_path, names, &close_fd) {
                Ok(true) => WaylandContext::Created,
                Ok(false) => WaylandContext::Unsupported,
                Err(e) => {
                    debug!("Sandbox: Wayland security context: {e}");
                    WaylandContext::Failed
                }
            }
        }
    };
    if result != WaylandContext::Created {
        util::remove(socket_path);
    }
    result
}

/// False when the compositor does not offer the protocol.
fn tag_socket(
    connection: &Connection,
    socket_path: &str,
    [engine, app_id, instance_id]: [&str; 3],
    close_fd: &OwnedFd,
) -> Result<bool> {
    let failed = |e: &dyn std::fmt::Display| Error::failed(e.to_string());
    let (globals, mut queue) = registry_queue_init::<State>(connection).map_err(|e| failed(&e))?;
    let handle = queue.handle();
    let manager: WpSecurityContextManagerV1 = match globals.bind(&handle, 1..=1, ()) {
        Ok(manager) => manager,
        Err(BindError::NotPresent) => return Ok(false),
        Err(e) => return Err(failed(&e)),
    };
    // A socket left behind by a supervisor that was killed would make bind fail.
    util::remove(socket_path);
    let listener = UnixListener::bind(socket_path).map_err(|e| failed(&e))?;
    // Both descriptors must stay open until they are sent, in the round trip below.
    let context = manager.create_listener(listener.as_fd(), close_fd.as_fd(), &handle, ());
    context.set_sandbox_engine(engine.to_owned());
    context.set_app_id(app_id.to_owned());
    context.set_instance_id(instance_id.to_owned());
    context.commit();
    // The round trip is what turns a protocol error (an engine name the compositor refuses, a
    // duplicate identity) into a failure here rather than a silently untagged socket.
    queue.roundtrip(&mut State).map_err(|e| failed(&e))?;
    context.destroy();
    manager.destroy();
    let _ = connection.flush();
    Ok(true)
}
