//! Connections of our own to the compositor, apart from GTK's.

use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use wayland_client::Connection;

/// The compositor libwayland would pick: $WAYLAND_SOCKET, then $WAYLAND_DISPLAY, then
/// "wayland-0". The crate leaves out the last one, and without it a sandboxed app would get
/// that compositor's own socket.
pub fn connect() -> Option<Connection> {
    let set = |name| std::env::var_os(name).is_some();
    if set("WAYLAND_SOCKET") || set("WAYLAND_DISPLAY") {
        return Connection::connect_to_env().ok();
    }
    let runtime_dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let stream = UnixStream::connect(runtime_dir.join("wayland-0")).ok()?;
    Connection::from_socket(stream).ok()
}
