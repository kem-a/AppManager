//! Answers portal calls for a sandboxed app, in front of its session bus proxy.
//!
//! The app's bus socket is this one. Every connection is passed on to xdg-dbus-proxy byte for
//! byte, descriptors included, except the calls answered here, which never reach the host.
//! xdg-dbus-proxy can only allow or refuse a call, and the host portal is no place for these: it
//! sees the proxy, a host process, and for a host app it writes any command line into a login
//! entry.
//!
//! Answered: Background.RequestBackground, and reads of that interface's version. The request
//! becomes an entry in the app's private autostart folder, which app_autostart mirrors to the
//! host with only its arguments. That is no more than the app can do by writing the entry itself;
//! apps built for Flatpak ask the portal and write nothing.
//!
//! Also answered: reads of the Settings portal's version, with the host's. The proxy passes the
//! Settings calls but no property read, and Chromium 158+ and GTK 4 use the portal only after
//! reading its version. Without it Chromium takes dark or light from the GTK theme name only,
//! never the dark style, and GTK 4 on Wayland keeps the settings it started with. Chromium up to
//! 156 reads only the FileChooser version and takes it for every portal, so that one gets a 1.
//!
//! With Screen Sharing on, also reads of the ScreenCast portal's properties, with the host's
//! answer. Without them WebRTC apps share the screen with no cursor.
//!
//! Renamed: "<own name>-<pid>", KDBusService's name for an app that may run more than once
//! (Kdenlive). Every sandbox numbers its pids from 1, so a second instance would ask the host bus
//! for the first one's name and quit. The bus gets "<own name>.kdbus-<unique name>" instead, the
//! name KDBusService picks under Flatpak, and the app sees its own name in what comes back.
//!
//! Everything else goes on unchanged, so a call that is not answered here is still the proxy's to
//! refuse. No fake Flatpak identity is involved.

use std::collections::HashMap;
use std::io;
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use gio::{
    Cancellable, DBusCallFlags, DBusCapabilityFlags, DBusConnection, DBusMessage, DBusMessageFlags,
    DBusMessageType,
};
use glib::Variant;
use glib::variant::{ObjectPath, ToVariant};

use crate::app_autostart;
use crate::sandbox_manifest::SandboxManifest;
use crate::util;
use crate::{debug, warning};

const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const BACKGROUND: &str = "org.freedesktop.portal.Background";
// What is answered here is version 1; SetStatus came with 2.
const BACKGROUND_VERSION: u32 = 1;
const SETTINGS: &str = "org.freedesktop.portal.Settings";
const FILE_CHOOSER: &str = "org.freedesktop.portal.FileChooser";
// Enough for Chromium to use the Settings portal. Chromium, GTK 4 and Godot want 3 for a portal
// file dialog, whose calls the proxy refuses. Can go once no app is on Electron 45 or older.
const FILE_CHOOSER_VERSION: u32 = 1;
const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";
const BUS_NAME: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const KDBUS_INFIX: &str = ".kdbus-";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Host {
    bus: Option<DBusConnection>,
    /// The host's Settings portal version once read.
    settings_version: u32,
}

struct Portal {
    upstream: String,
    record_id: String,
    home: String,
    desktop_file: String,
    host: Mutex<Host>,
    answers_file_chooser: bool,
    answers_screen_cast: bool,
    /// Own names whose pid-suffixed forms are renamed. None when the app shares the host's pids,
    /// which keep those names unique.
    own_names: Vec<String>,
    /// The name on the bus by the app's pid-suffixed name.
    bus_names: Mutex<HashMap<String, String>>,
}

pub struct SandboxPortal {
    pub socket_path: String,
    listener: Arc<UnixListener>,
}

impl SandboxPortal {
    /// Listens next to `proxy_socket`, which need not exist yet: it is connected to when the app
    /// connects. None when the socket cannot be set up; the app then gets the proxy's socket and
    /// no portal answers, as before.
    pub fn start(proxy_socket: &str, record_id: &str, manifest: &SandboxManifest) -> Option<Self> {
        let own_names = if manifest.share_processes {
            Vec::new()
        } else {
            manifest.own_names.clone()
        };
        let portal = Arc::new(Portal {
            upstream: proxy_socket.to_owned(),
            record_id: record_id.to_owned(),
            home: manifest.home.clone(),
            desktop_file: manifest.desktop_file.clone(),
            host: Mutex::default(),
            answers_file_chooser: !uses_qt_portal_theme(manifest),
            answers_screen_cast: manifest.screen_sharing,
            own_names,
            bus_names: Mutex::default(),
        });
        let socket_path = format!("{proxy_socket}-app");
        util::remove(&socket_path);
        let listener = match UnixListener::bind(&socket_path) {
            Ok(listener) => Arc::new(listener),
            Err(e) => {
                warning!("Sandbox: cannot listen on {socket_path}: {e}");
                return None;
            }
        };
        let incoming = listener.clone();
        thread::Builder::new()
            .name("portal".into())
            .spawn(move || {
                loop {
                    match incoming.accept() {
                        Ok((client, _)) => {
                            if let Err(e) = Connection::start(&portal, client) {
                                // The client is dropped with its socket; the next one may fare
                                // better.
                                debug!("Sandbox: no bus for a portal connection: {e}");
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::ConnectionAborted => {}
                        // stop () ends the wait this way.
                        Err(_) => return,
                    }
                }
            })
            .ok()?;
        Some(SandboxPortal {
            socket_path,
            listener,
        })
    }

    pub fn stop(&self) {
        // SAFETY: the listener is open for as long as `self` holds it.
        unsafe { libc::shutdown(self.listener.as_raw_fd(), libc::SHUT_RDWR) };
        util::remove(&self.socket_path);
    }
}

impl Drop for SandboxPortal {
    fn drop(&mut self) {
        self.stop();
    }
}

// Qt's portal theme, under any of its names, moves file dialogs to the portal whatever the
// version.
fn uses_qt_portal_theme(manifest: &SandboxManifest) -> bool {
    let own = manifest
        .env
        .iter()
        .rev()
        .find(|entry| entry.starts_with("QT_QPA_PLATFORMTHEME="));
    let theme = own
        .cloned()
        .or_else(|| util::getenv("QT_QPA_PLATFORMTHEME"))
        .unwrap_or_default();
    ["xdgdesktopportal", "flatpak", "snap"]
        .iter()
        .any(|name| theme.contains(name))
}

impl Portal {
    /// Calls the host session bus.
    fn call(
        &self,
        host: &mut Host,
        (name, path, interface): (&str, &str, &str),
        member: &str,
        parameters: &Variant,
    ) -> Result<Variant, glib::Error> {
        if host.bus.is_none() {
            host.bus = Some(util::session_bus()?);
        }
        host.bus.as_ref().expect("connected above").call_sync(
            Some(name),
            path,
            interface,
            member,
            Some(parameters),
            None,
            DBusCallFlags::NONE,
            2000,
            Cancellable::NONE,
        )
    }

    // The real portal's unique name. Clients drop a signal from anyone else, and without a portal
    // on the host they never ask, so nothing is answered then.
    fn portal_owner(&self) -> Option<String> {
        let bus = (BUS_NAME, BUS_PATH, BUS_NAME);
        self.call(
            &mut lock(&self.host),
            bus,
            "GetNameOwner",
            &(PORTAL_NAME,).to_variant(),
        )
        .inspect_err(|e| debug!("Sandbox: no portal on the session bus: {e}"))
        .ok()
        .and_then(|reply| reply.child_value(0).get())
    }

    fn portal_property(
        &self,
        host: &mut Host,
        member: &str,
        body: &Variant,
    ) -> Result<Variant, glib::Error> {
        self.call(host, (PORTAL_NAME, PORTAL_PATH, PROPERTIES), member, body)
    }

    // The host's Settings portal version, 0 when there is none to pass on.
    fn host_settings_version(&self) -> u32 {
        let mut host = lock(&self.host);
        if host.settings_version == 0 {
            match self.portal_property(&mut host, "Get", &(SETTINGS, "version").to_variant()) {
                Ok(reply) => {
                    let version = reply.child_value(0).as_variant();
                    host.settings_version = version.and_then(|v| v.get()).unwrap_or_default();
                }
                Err(e) => debug!("Sandbox: no Settings portal version: {e}"),
            }
        }
        host.settings_version
    }

    /// Handles `call` if it is one of ours. Returns the messages to send back to the app, or None
    /// when the call is to go on to the proxy.
    fn answer(&self, call: &DBusMessage, client_name: &str) -> Option<Vec<DBusMessage>> {
        if call.message_type() != DBusMessageType::MethodCall
            || call.destination().as_deref() != Some(PORTAL_NAME)
            || call.path().as_deref() != Some(PORTAL_PATH)
        {
            return None;
        }
        let body = call.body()?;
        let (interface, member) = (call.interface()?, call.member()?);
        let text = |index: usize| body.child_value(index).get::<String>().unwrap_or_default();
        let mut response = None;
        let result = match (interface.as_str(), member.as_str(), body.type_().as_str()) {
            (BACKGROUND, "RequestBackground", "(sa{sv})") => {
                let (result, signal) = self.request_background(&body.child_value(1), client_name);
                response = Some(signal);
                result
            }
            (PROPERTIES, "GetAll", "(s)") | (PROPERTIES, "Get", "(ss)")
                if self.answers_screen_cast && text(0) == SCREEN_CAST =>
            {
                self.portal_property(&mut lock(&self.host), &member, &body)
                    .inspect_err(|e| debug!("Sandbox: no ScreenCast portal properties: {e}"))
                    .ok()?
            }
            // Clients read the version before the first call (zbus reads them all) and give up when
            // refused. Only for these interfaces: GTK 4 switches to every portal whose version it
            // can read.
            (PROPERTIES, "GetAll", "(s)") => {
                let version = self.version(&text(0), true)?.to_variant();
                (HashMap::from([("version", version)]),).to_variant()
            }
            (PROPERTIES, "Get", "(ss)") if text(1) == "version" => {
                (self.version(&text(0), false)?.to_variant(),).to_variant()
            }
            _ => return None,
        };
        let portal = self.portal_owner()?;

        let mut messages = Vec::new();
        if !call.flags().contains(DBusMessageFlags::NO_REPLY_EXPECTED) {
            let reply = call.new_method_reply();
            reply.set_body(&result);
            messages.push(reply);
        }
        messages.extend(response);
        for message in &messages {
            message.set_sender(Some(&portal));
            message.set_destination(Some(client_name));
        }
        Some(messages)
    }

    fn version(&self, interface: &str, all: bool) -> Option<u32> {
        let version = match interface {
            BACKGROUND => BACKGROUND_VERSION,
            SETTINGS => self.host_settings_version(),
            FILE_CHOOSER if !all && self.answers_file_chooser => FILE_CHOOSER_VERSION,
            _ => 0,
        };
        (version > 0).then_some(version)
    }

    // Writes or removes the app's login entry. Returns the reply, the request handle, and the
    // signal that carries the outcome.
    fn request_background(&self, options: &Variant, client_name: &str) -> (Variant, DBusMessage) {
        let option = |key: &str| util::variant_lookup(options, key);
        let autostart = option("autostart")
            .and_then(|value| value.get())
            .unwrap_or(false);
        let command: Vec<String> = option("commandline")
            .and_then(|value| value.get())
            .unwrap_or_default();
        let token = option("handle_token")
            .and_then(|value| value.get::<String>())
            .filter(|token| is_path_element(token))
            .unwrap_or_else(|| format!("appmanager{}", glib::random_int()));
        let client = client_name.trim_start_matches(':').replace('.', "_");
        let handle = format!("{PORTAL_PATH}/request/{client}/{token}");

        let entry = autostart.then_some(command.as_slice());
        let written = app_autostart::set_portal_entry(&self.home, entry);
        let enabled = app_autostart::sync(&self.record_id, &self.home, &self.desktop_file)
            && autostart
            && written;

        let results = HashMap::from([
            ("background", true.to_variant()),
            ("autostart", enabled.to_variant()),
        ]);
        let response =
            DBusMessage::new_signal(&handle, "org.freedesktop.portal.Request", "Response");
        // 0 is success, 2 "ended in some other way": what the portal itself answers.
        response.set_body(&(if written { 0u32 } else { 2 }, results).to_variant());
        let handle = ObjectPath::try_from(handle).expect("built from path elements");
        ((handle,).to_variant(), response)
    }

    // "<own name>-<digits>" for one of the app's own names.
    fn pid_suffixed(&self, name: &str) -> bool {
        name.rsplit_once('-').is_some_and(|(own, pid)| {
            !pid.is_empty()
                && pid.bytes().all(|c| c.is_ascii_digit())
                && self.own_names.iter().any(|known| known == own)
        })
    }

    // The name `name` has on the bus when it is one of the app's pid-suffixed names. `owner`, the
    // unique name of a connection asking to own it, gives it a new one.
    fn bus_name_for(&self, name: &str, owner: Option<&str>) -> Option<String> {
        if !self.pid_suffixed(name) {
            return None;
        }
        let mut names = lock(&self.bus_names);
        if let (Some(owner), Some((own, _))) = (owner, name.rsplit_once('-')) {
            let suffix = owner.replace([':', '.'], "_");
            names.insert(name.to_owned(), format!("{own}{KDBUS_INFIX}{suffix}"));
        }
        names.get(name).cloned()
    }

    // The app's name for a bus name given by bus_name_for.
    fn app_name_for(&self, bus_name: &str) -> Option<String> {
        let names = lock(&self.bus_names);
        names
            .iter()
            .find(|(_, given)| *given == bus_name)
            .map(|(name, _)| name.clone())
    }

    fn renames(&self) -> bool {
        !lock(&self.bus_names).is_empty()
    }
}

fn is_path_element(value: &str) -> bool {
    (1..=255).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

// A call answered here is small. Anything bigger passes uninspected.
const MAX_INSPECTED: usize = 65536;
const HEADER: usize = 16;

// The second byte of a message is its type.
const METHOD_CALL: u8 = 1;
const METHOD_RETURN: u8 = 2;
const ERROR: u8 = 3;
const SIGNAL: u8 = 4;

struct ConnectionState {
    /// The first message from the bus answers Hello with the app's bus name.
    greeted: bool,
    client_name: Option<String>,
    /// Answers by the serial of the call they replace.
    held: HashMap<u32, Vec<u8>>,
    serial: u32,
}

/// One client connection and its connection to the proxy, a thread for each direction. Both
/// streams are followed message by message.
///
/// A call answered here is not simply dropped: a GetId call to the bus goes on in its place, under
/// the same serial, and the answer replaces the reply to it. The answer is then in order with
/// everything the app asked the bus before, as the real portal's would be. Sent at once, a Response
/// reaches a client that subscribed by name before it knows who owns the name, and is dropped
/// (libportal).
struct Connection {
    portal: Arc<Portal>,
    client: UnixStream,
    bus: UnixStream,
    state: Mutex<ConnectionState>,
}

type Fds = Vec<OwnedFd>;

// SCM_MAX_FD: the kernel passes no more in one message.
const MAX_FDS: usize = 253;

#[repr(C)]
union ControlBuffer {
    _align: libc::cmsghdr,
    bytes: [u8; 1040],
}

fn retried(mut call: impl FnMut() -> isize) -> io::Result<usize> {
    loop {
        let done = call();
        if done >= 0 {
            return Ok(done as usize);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn receive(from: &UnixStream, buffer: &mut [u8]) -> io::Result<(usize, Fds)> {
    let mut control = ControlBuffer { bytes: [0; 1040] };
    let mut vector = libc::iovec {
        iov_base: buffer.as_mut_ptr().cast(),
        iov_len: buffer.len(),
    };
    // SAFETY: the header points at buffers that outlive the call, and the descriptors read out of
    // it are new ones nobody else owns.
    unsafe {
        let mut header: libc::msghdr = std::mem::zeroed();
        header.msg_iov = &mut vector;
        header.msg_iovlen = 1;
        header.msg_control = (&raw mut control).cast();
        header.msg_controllen = size_of::<ControlBuffer>() as _;
        let got = retried(|| libc::recvmsg(from.as_raw_fd(), &mut header, libc::MSG_CMSG_CLOEXEC))?;
        let mut fds = Fds::new();
        let mut part = libc::CMSG_FIRSTHDR(&header);
        while !part.is_null() {
            if (*part).cmsg_level == libc::SOL_SOCKET && (*part).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(part).cast::<i32>();
                let length = (*part).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                for i in 0..length / size_of::<i32>() {
                    fds.push(OwnedFd::from_raw_fd(data.add(i).read_unaligned()));
                }
            }
            part = libc::CMSG_NXTHDR(&header, part);
        }
        Ok((got, fds))
    }
}

fn send(to: &UnixStream, mut data: &[u8], mut fds: &[OwnedFd]) -> io::Result<()> {
    while !data.is_empty() {
        let mut control = ControlBuffer { bytes: [0; 1040] };
        let mut vector = libc::iovec {
            iov_base: data.as_ptr().cast_mut().cast(),
            iov_len: data.len(),
        };
        // SAFETY: the header points at buffers that outlive the call, and at most MAX_FDS
        // descriptors are written, which the control buffer holds.
        let sent = unsafe {
            let mut header: libc::msghdr = std::mem::zeroed();
            header.msg_iov = &mut vector;
            header.msg_iovlen = 1;
            if !fds.is_empty() {
                let fds = &fds[..fds.len().min(MAX_FDS)];
                let size = size_of_val(fds) as u32;
                header.msg_control = (&raw mut control).cast();
                header.msg_controllen = libc::CMSG_SPACE(size) as _;
                let part = libc::CMSG_FIRSTHDR(&header);
                (*part).cmsg_level = libc::SOL_SOCKET;
                (*part).cmsg_type = libc::SCM_RIGHTS;
                (*part).cmsg_len = libc::CMSG_LEN(size) as _;
                let target = libc::CMSG_DATA(part).cast::<i32>();
                for (i, fd) in fds.iter().enumerate() {
                    target.add(i).write_unaligned(fd.as_raw_fd());
                }
            }
            retried(|| libc::sendmsg(to.as_raw_fd(), &header, libc::MSG_NOSIGNAL))?
        };
        data = &data[sent..];
        fds = &[];
    }
    Ok(())
}

// Collects plain bytes. Descriptors travel with the message they belong to, so everything before
// it is flushed first.
struct Output<'a> {
    to: &'a UnixStream,
    plain: Vec<u8>,
}

impl Output<'_> {
    fn forward(&mut self, data: &[u8], fds: &[OwnedFd]) -> io::Result<()> {
        if fds.is_empty() {
            self.plain.extend_from_slice(data);
            return Ok(());
        }
        self.flush()?;
        send(self.to, data, fds)
    }

    fn flush(&mut self) -> io::Result<()> {
        send(self.to, &std::mem::take(&mut self.plain), &[])
    }
}

impl Connection {
    fn start(portal: &Arc<Portal>, client: UnixStream) -> io::Result<()> {
        let bus = UnixStream::connect(&portal.upstream)?;
        let connection = Arc::new(Connection {
            portal: portal.clone(),
            client,
            bus,
            state: Mutex::new(ConnectionState {
                greeted: false,
                client_name: None,
                held: HashMap::new(),
                serial: 0x7f00_0000,
            }),
        });
        for (name, from_client) in [("portal-in", true), ("portal-out", false)] {
            let connection = connection.clone();
            let run = move || {
                if let Err(e) = connection.relay(from_client) {
                    debug!("Sandbox: portal connection closed: {e}");
                }
                // Wakes the other direction, which then ends too.
                let _ = connection.client.shutdown(Shutdown::Both);
                let _ = connection.bus.shutdown(Shutdown::Both);
            };
            thread::Builder::new().name(name.into()).spawn(run)?;
        }
        Ok(())
    }

    fn relay(&self, from_client: bool) -> Result<(), Box<dyn std::error::Error>> {
        let (from, to) = if from_client {
            (&self.client, &self.bus)
        } else {
            (&self.bus, &self.client)
        };
        let mut buffer = vec![0u8; 65536];
        // The text handshake comes first. The client ends it with a BEGIN line; none of the
        // server's lines starts with a message's first byte.
        let mut handshake = true;
        let mut line: Vec<u8> = Vec::new();
        // The message being collected, its length once the header is in, and the descriptors that
        // came with its first part.
        let mut message: Vec<u8> = Vec::new();
        let mut total = 0;
        let mut message_fds = Fds::new();
        // What is left of a message that passes uninspected.
        let mut passing = 0;

        loop {
            let (got, mut fds) = receive(from, &mut buffer)?;
            if got == 0 {
                return Ok(());
            }
            let mut data = &buffer[..got];
            let mut output = Output {
                to,
                plain: Vec::new(),
            };

            while handshake && let Some((byte, rest)) = data.split_first() {
                if !from_client && line.is_empty() && matches!(byte, b'l' | b'B') {
                    handshake = false;
                    break;
                }
                if line.len() < 16 {
                    line.push(*byte);
                }
                if *byte == b'\n' {
                    handshake = !(from_client && line == b"BEGIN\r\n");
                    line.clear();
                }
                output.plain.push(*byte);
                data = rest;
            }

            while !data.is_empty() {
                if passing > 0 {
                    let (part, rest) = data.split_at(passing.min(data.len()));
                    // Descriptors belong to the message the read ended in.
                    let part_fds = if rest.is_empty() {
                        std::mem::take(&mut fds)
                    } else {
                        Fds::new()
                    };
                    output.forward(part, &part_fds)?;
                    passing -= part.len();
                    data = rest;
                    continue;
                }
                if message.len() < HEADER {
                    let (part, rest) = data.split_at((HEADER - message.len()).min(data.len()));
                    message.extend_from_slice(part);
                    data = rest;
                    if message.len() < HEADER {
                        break;
                    }
                    total = DBusMessage::bytes_needed(&message)? as usize;
                    if total > MAX_INSPECTED || !(from_client || self.awaited(message[1])) {
                        if data.is_empty() {
                            message_fds.append(&mut fds);
                        }
                        output.forward(&message, &std::mem::take(&mut message_fds))?;
                        passing = total - HEADER;
                        message.clear();
                        continue;
                    }
                }
                let (part, rest) = data.split_at((total - message.len()).min(data.len()));
                message.extend_from_slice(part);
                data = rest;
                if message.len() == total {
                    if data.is_empty() {
                        message_fds.append(&mut fds);
                    }
                    let other = if from_client {
                        self.instead_of_call(&message)
                    } else {
                        self.instead_of_reply(&message)
                    };
                    match other {
                        None => output.forward(&message, &message_fds)?,
                        Some(other) => output.plain.extend(other),
                    }
                    message_fds.clear();
                    message.clear();
                }
            }
            // The read ended inside a message still being collected.
            message_fds.append(&mut fds);
            output.flush()?;
        }
    }

    // What to send the bus in place of `blob`, one whole message from the app, when it is answered
    // here. None sends it on as it is.
    fn instead_of_call(&self, blob: &[u8]) -> Option<Vec<u8>> {
        if blob[1] != METHOD_CALL {
            return None;
        }
        if ![BACKGROUND, SETTINGS, FILE_CHOOSER, SCREEN_CAST]
            .iter()
            .any(|name| contains(blob, name))
        {
            return self.renamed_call(blob);
        }
        let name = lock(&self.state).client_name.clone()?;
        let answer = || {
            let call = DBusMessage::from_blob(blob, DBusCapabilityFlags::UNIX_FD_PASSING)?;
            let Some(messages) = self.portal.answer(&call, &name) else {
                return Ok(None);
            };
            let mut answer = Vec::new();
            let mut state = lock(&self.state);
            for message in messages {
                message.set_serial(state.serial);
                state.serial += 1;
                answer.extend(message.to_blob(DBusCapabilityFlags::NONE)?);
            }
            state.held.insert(call.serial(), answer);
            let ping =
                DBusMessage::new_method_call(Some(BUS_NAME), BUS_PATH, Some(BUS_NAME), "GetId");
            ping.set_serial(call.serial());
            ping.to_blob(DBusCapabilityFlags::NONE).map(Some)
        };
        answer().unwrap_or_else(|e: glib::Error| {
            debug!("Sandbox: portal call not answered: {e}");
            None
        })
    }

    // Whether a message of this type from the bus has to be looked at whole.
    fn awaited(&self, kind: u8) -> bool {
        let state = lock(&self.state);
        let wanted =
            !state.greeted || (!state.held.is_empty() && matches!(kind, METHOD_RETURN | ERROR));
        drop(state);
        // Calls and signals may name a renamed name once there is one.
        wanted || (matches!(kind, METHOD_CALL | SIGNAL) && self.portal.renames())
    }

    // The answer held for the call `blob` replies to, or None to send it on.
    fn instead_of_reply(&self, blob: &[u8]) -> Option<Vec<u8>> {
        let greeted = lock(&self.state).greeted;
        if greeted && matches!(blob[1], METHOD_CALL | SIGNAL) {
            return self.renamed_back(blob);
        }
        let reply = DBusMessage::from_blob(blob, DBusCapabilityFlags::NONE).ok()?;
        let mut state = lock(&self.state);
        if !state.greeted {
            state.greeted = true;
            if reply.message_type() == DBusMessageType::MethodReturn {
                state.client_name = first_string(&reply).filter(|name| name.starts_with(':'));
            }
            return None;
        }
        state.held.remove(&reply.reply_serial())
    }

    // The call with the app's pid-suffixed names replaced by their bus names, or None when it names
    // none. A call carrying descriptors fails to_blob and goes on unchanged.
    fn renamed_call(&self, blob: &[u8]) -> Option<Vec<u8>> {
        let own_names = &self.portal.own_names;
        if !own_names
            .iter()
            .any(|own| contains(blob, &format!("{own}-")))
        {
            return None;
        }
        let name = lock(&self.state).client_name.clone()?;
        rewritten(blob, |call| {
            let destination = call.destination()?;
            if destination == BUS_NAME
                && let Some(first) = first_string(call)
            {
                // RequestName, ReleaseName, GetNameOwner and the like name it first.
                let owner = (call.member()? == "RequestName").then_some(name.as_str());
                set_first_string(call, &self.portal.bus_name_for(&first, owner)?);
            } else {
                let bus_name = self.portal.bus_name_for(&destination, None)?;
                call.set_destination(Some(&bus_name));
            }
            Some(())
        })
    }

    // A call or signal from the bus with bus names turned back into the app's.
    fn renamed_back(&self, blob: &[u8]) -> Option<Vec<u8>> {
        if !contains(blob, KDBUS_INFIX) {
            return None;
        }
        rewritten(blob, |message| {
            let app_name = |bus_name: &str| self.portal.app_name_for(bus_name);
            let destination = message.destination().and_then(|name| app_name(&name));
            if let Some(name) = &destination {
                message.set_destination(Some(name));
            }
            // NameAcquired, NameLost and NameOwnerChanged name it first.
            let first = first_string(message)
                .filter(|_| message.sender().as_deref() == Some(BUS_NAME))
                .and_then(|name| app_name(&name));
            if let Some(name) = &first {
                set_first_string(message, name);
            }
            destination.or(first).map(|_| ())
        })
    }
}

// The message after `rename`, or None when that changed nothing.
fn rewritten(blob: &[u8], rename: impl FnOnce(&DBusMessage) -> Option<()>) -> Option<Vec<u8>> {
    let message = DBusMessage::from_blob(blob, DBusCapabilityFlags::UNIX_FD_PASSING);
    message
        .and_then(|message| match rename(&message) {
            Some(()) => message
                .to_blob(DBusCapabilityFlags::UNIX_FD_PASSING)
                .map(Some),
            None => Ok(None),
        })
        .unwrap_or_else(|e| {
            debug!("Sandbox: bus name not renamed: {e}");
            None
        })
}

fn first_string(message: &DBusMessage) -> Option<String> {
    let body = message.body().filter(|body| body.n_children() > 0)?;
    let first = body.child_value(0);
    if first.type_() == glib::VariantTy::STRING {
        first.get()
    } else {
        None
    }
}

fn set_first_string(message: &DBusMessage, value: &str) {
    let Some(body) = message.body() else {
        return;
    };
    let rest = (1..body.n_children()).map(|i| body.child_value(i));
    let children: Vec<_> = std::iter::once(value.to_variant()).chain(rest).collect();
    message.set_body(&Variant::tuple_from_iter(children));
}

fn contains(blob: &[u8], text: &str) -> bool {
    blob.windows(text.len())
        .any(|window| window == text.as_bytes())
}
