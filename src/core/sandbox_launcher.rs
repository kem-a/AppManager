//! Implements the "sandbox-run" CLI verb that generated .desktop Exec lines and ~/.local/bin
//! wrappers use to launch a sandboxed app:
//!
//!   app-manager sandbox-run --id=<record-id> --target=<path> [--env=NAME=VALUE] [-- <app args>]
//!
//! Routing every launch through one verb keeps the Exec lines short and means a permission change
//! rewrites a single manifest instead of the primary Exec, every desktop action and every
//! sub-entry.
//!
//! --target is the path the Exec would have held without the sandbox: the AppImage for the main
//! entry, or the ~/.local/bin symlink for a sub-entry of a multi-component AppImage. It is never
//! resolved: it is passed on as argv[0] and $ARGV0, which is what the AppImage runtime dispatches
//! components on, so the component a sub-entry asked for is the one that starts.
//!
//! This is a supervisor, not a one-shot exec: it owns the AppImage's FUSE mount for the app's
//! lifetime and, once a bus proxy is involved, a second child process whose life has to be tied to
//! the app's. Staying in the middle also means the app's stdio descriptors are the ones this
//! process was given, so a command-line app in a pipeline behaves normally.
//!
//! This runs before GApplication is constructed (see main.rs): AppManager registers as a single
//! instance, so a normal command line would be forwarded to the already-running GUI and this
//! process would exit immediately, leaving the app it launched with no parent to be tied to.
//!
//! Exit codes: 2 for a malformed invocation, 3 when the app is configured to be sandboxed but
//! cannot be, 127 when exec itself fails; otherwise the app's own status, or 128+signal when it
//! was killed.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use crate::app_autostart;
use crate::app_constants::SANDBOX_RUN_VERB;
use crate::app_paths;
use crate::json;
use crate::sandbox_bwrap::{self, SandboxBwrap};
use crate::sandbox_dbus_proxy::{self, SandboxDbusProxy};
use crate::sandbox_manifest::{self, SandboxManifest};
use crate::sandbox_mount::SandboxMount;
use crate::sandbox_portal::SandboxPortal;
use crate::sandbox_runtime_dir::SandboxRuntimeDir;
use crate::sandbox_suspend_guard::SandboxSuspendGuard;
use crate::sandbox_wayland::SandboxWaylandContext;
use crate::spawn;
use crate::startup_notification;
use crate::util::{self, build_filename};
use crate::{debug, printerr, warning};

static SUPERVISED_PID: AtomicI32 = AtomicI32::new(0);
// bwrap's pid 1 once it is this process's child, see wait_for_init ().
static SANDBOX_INIT: AtomicI32 = AtomicI32::new(0);
static SIGNAL_FORWARDED: AtomicBool = AtomicBool::new(false);

/// Parses the sandbox-run argument list (without the binary and the verb), starts the app and
/// waits for it.
pub fn run(args: &[OsString]) -> i32 {
    restore_launch_environment();
    let status = run_internal(args);
    // Reopening a background app can hand off to its existing instance and exit without completing
    // desktop startup feedback (Convey does this). Finish only once the launched process has
    // exited, never on spawn or a timer: a cold-starting app still owns its normal readiness
    // notification.
    startup_notification::complete(
        util::getenv("DESKTOP_STARTUP_ID").as_deref(),
        util::getenv("XDG_ACTIVATION_TOKEN").as_deref(),
    );
    status
}

fn run_internal(args: &[OsString]) -> i32 {
    let mut record_id = String::new();
    let mut target = OsString::new();
    let mut app_args: Vec<OsString> = Vec::new();
    let mut env_vars: Vec<String> = Vec::new();

    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let bytes = arg.as_bytes();
        if bytes == b"--" {
            app_args.extend(args.by_ref().cloned());
        } else if let Some(id) = bytes.strip_prefix(b"--id=") {
            record_id = util::strip(&util::text(id)).to_owned();
        } else if let Some(path) = bytes.strip_prefix(b"--target=") {
            target = OsStr::from_bytes(path.trim_ascii()).to_owned();
        } else if let Some(variable) = bytes.strip_prefix(b"--env=") {
            let variable = util::text(variable);
            if variable.find('=').is_none_or(|at| at == 0) {
                printerr!("{SANDBOX_RUN_VERB}: --env requires NAME=VALUE");
                return 2;
            }
            env_vars.push(variable);
        } else {
            // Tolerate a caller that forgot the separator.
            app_args.push(arg.clone());
        }
    }

    if target.is_empty() {
        printerr!("{SANDBOX_RUN_VERB}: --target is required");
        return 2;
    }
    let target_name = target.to_string_lossy().into_owned();
    if !valid_record_id(&record_id) {
        printerr!("{SANDBOX_RUN_VERB}: refusing suspicious record id \"{record_id}\"");
        return 2;
    }

    // The id is the file's checksum and changes with every update. A launcher copied before one (a
    // desktop shortcut, a panel entry) still names the old id, so follow the file: it is sandboxed
    // if a manifest covers the target.
    if !record_id.is_empty()
        && !sandbox_manifest::exists(&record_id)
        && let Some(id) = sandbox_manifest::find_id_for_target(&target_name)
    {
        record_id = id;
    }

    // No manifest on disk means this app is not sandboxed any more and only its Exec line is stale:
    // launching it plainly is what the user asked for. An unreadable one is a different story: the
    // user believes this app is contained, so refuse rather than quietly running it unconfined.
    let manifest = if record_id.is_empty() {
        None
    } else {
        SandboxManifest::read(&record_id)
    };
    let Some(mut manifest) = manifest else {
        if !record_id.is_empty() && sandbox_manifest::exists(&record_id) {
            printerr!(
                "{SANDBOX_RUN_VERB}: {target_name} has an unreadable sandbox manifest; refusing to launch it unconfined."
            );
            return 3;
        }
        for (name, value) in env_vars
            .iter()
            .filter_map(|variable| variable.split_once('='))
        {
            set_env(name, OsStr::new(value));
        }
        return exec_plain(target, app_args);
    };

    if app_paths::bwrap_path().is_none() {
        printerr!(
            "{SANDBOX_RUN_VERB}: {target_name} is configured to run sandboxed, but bubblewrap (bwrap) was not found."
        );
        printerr!(
            "{SANDBOX_RUN_VERB}: install the bubblewrap package, or turn the sandbox off for this app."
        );
        return 3;
    }

    // Desktop actions and sub-entries can carry their own bundled env prefix. Pass those values
    // across bubblewrap's --clearenv, after the registry defaults.
    manifest.env.extend(env_vars);
    // Before too, for an entry no watch saw (an older build, a power loss), and after, for events
    // still queued when the watch stops.
    let sync = || app_autostart::sync(&record_id, &manifest.home, &manifest.desktop_file);
    sync();
    let watch = app_autostart::watch(&record_id, &manifest.home, &manifest.desktop_file);
    let status = launch(&manifest, &record_id, &target_name, &app_args);
    if let Some(watch) = watch {
        watch.quit();
    }
    sync();
    status
}

fn set_env(name: &str, value: &OsStr) {
    // SAFETY: only called before this process starts its first thread.
    unsafe { std::env::set_var(name, value) };
}

/// GTK's library constructor stashes and unsets these before main (), even though sandbox-run
/// never initializes GTK. They belong to the child app, not this supervisor. Linux keeps the
/// original exec-time environment in /proc/self/environ, including values since unset. Recover
/// only the launch tokens, also for the stale-manifest fallback.
fn restore_launch_environment() {
    let contents = match util::get_data("/proc/self/environ") {
        Ok(contents) => contents,
        Err(e) => {
            debug!("Sandbox: cannot recover startup notification tokens: {e}");
            return;
        }
    };
    for name in ["DESKTOP_STARTUP_ID", "XDG_ACTIVATION_TOKEN"] {
        let prefix = format!("{name}=");
        let value = contents
            .split(|byte| *byte == 0)
            .find_map(|e| e.strip_prefix(prefix.as_bytes()));
        if let Some(value) = value
            && std::env::var_os(name).is_none()
        {
            set_env(name, OsStr::from_bytes(value));
        }
    }
}

/// Mounts the AppImage, builds the sandbox and supervises it. Everything acquired here is released
/// before returning, whichever way it goes: each part cleans up when dropped, the last one taken
/// first and the mount at the end.
fn launch(manifest: &SandboxManifest, record_id: &str, target: &str, app_args: &[OsString]) -> i32 {
    let appimage = util::strip(&manifest.appimage);
    if appimage.is_empty() {
        printerr!("{SANDBOX_RUN_VERB}: sandbox manifest for {target} names no AppImage");
        return 3;
    }

    // Names the bus proxy's sockets and the Wayland security-context socket, so it only has to be
    // unique among concurrent launches.
    let instance_id = glib::random_int().to_string();

    let Some(mount) = SandboxMount::acquire(appimage, record_id) else {
        printerr!(
            "{SANDBOX_RUN_VERB}: {appimage} is configured to run sandboxed, but its payload could not be mounted."
        );
        printerr!(
            "{SANDBOX_RUN_VERB}: install squashfuse (or the dwarfs FUSE driver), or turn the sandbox off for this app."
        );
        return 3;
    };

    let bus_refused = || {
        printerr!(
            "{SANDBOX_RUN_VERB}: could not start the filtered bus for {target}; refusing to launch it with an open bus."
        );
        3
    };
    // An app sharing the host's pids claims tray names with its real pid, which exists only once
    // bwrap has forked. Its proxy starts while bwrap waits.
    let deferred = manifest.needs_bus_proxy() && manifest.share_processes;
    let mut proxy = None;
    if manifest.needs_bus_proxy() {
        if app_paths::xdg_dbus_proxy_path().is_none() {
            printerr!(
                "{SANDBOX_RUN_VERB}: {target} is configured to reach desktop services through a filtered bus, but xdg-dbus-proxy was not found."
            );
            printerr!(
                "{SANDBOX_RUN_VERB}: install the xdg-dbus-proxy package, or turn the sandbox off for this app."
            );
            return 3;
        }
        proxy = if deferred {
            SandboxDbusProxy::prepare(manifest, &instance_id, true)
        } else {
            SandboxDbusProxy::start(manifest, &instance_id)
        };
        if proxy.is_none() {
            return bus_refused();
        }
    }

    // The app's session socket is the portal's when there is one, with the proxy behind it. It goes
    // before the proxy, which removes the directory both sockets may be in.
    let session_socket = proxy
        .as_ref()
        .and_then(|proxy| proxy.session_socket.clone());
    let portal = session_socket
        .as_ref()
        .and_then(|s| SandboxPortal::start(s, record_id, manifest));

    let mut builder = SandboxBwrap::new(manifest, &mount.mount_dir);
    if let Some(proxy) = &proxy {
        builder.session_bus_socket = portal
            .as_ref()
            .map(|portal| portal.socket_path.clone())
            .or(session_socket);
        builder.system_bus_socket = proxy.system_socket.clone();
        builder.a11y_bus_socket = proxy.a11y_socket.clone();
        // Deferred: --sync-fd makes bwrap fork a holder after --block-fd, so its child-pid is not
        // the app's pid. This process holds the pipe instead.
        if !deferred {
            builder.sync_fd = proxy.sync_read_fd;
        }
        builder.bus_socket_dir = proxy.socket_dir.clone();
    }
    if manifest.full_session_bus && manifest.accessibility {
        // No proxy to filter it, so the real accessibility socket, consistent with the session bus
        // the user has already opened up here.
        builder.a11y_bus_socket = sandbox_dbus_proxy::host_a11y_socket();
    }

    // Ask the compositor to treat this client as sandboxed. Its own socket is bound only when the
    // compositor has no such notion; when it does and the handshake fails, Wayland is refused
    // rather than handed over unrestricted.
    let wayland = if sandbox_bwrap::use_wayland(manifest) {
        SandboxWaylandContext::create(&manifest.app_id, &instance_id)
    } else {
        None
    };
    if let Some(wayland) = &wayland {
        if wayland.failed {
            printerr!(
                "{SANDBOX_RUN_VERB}: the compositor offers to sandbox this app's display connection, but setting that up failed; refusing to hand it an unrestricted one."
            );
            return 3;
        }
        builder.wayland_socket = Some(wayland.socket_path.clone());
    }

    // Opening a link in the host browser sends data out. An app without network access does not get
    // that channel either.
    let link_opener = if manifest.network {
        LinkOpener::start(&instance_id)
    } else {
        None
    };
    builder.link_pipe = link_opener.as_ref().map(|opener| opener.path.clone());

    let mut info = Pipe::closed();
    let mut block = Pipe::closed();
    if deferred {
        // A deferred proxy needs bwrap to report the app's pid, then wait.
        info = Pipe::open();
        block = Pipe::open();
        if info.write < 0 || block.read < 0 {
            printerr!("{SANDBOX_RUN_VERB}: could not build the sandbox for {target}");
            return 3;
        }
        builder.info_fd = info.write;
        builder.block_fd = block.read;
    } else if !manifest.share_processes {
        // In its own pid namespace the sandbox lasts until its last process exits, not its first:
        // VS Code's launcher starts the editor in the background and exits. bwrap names its pid 1
        // on --info-fd, and as a subreaper this process inherits it when the outer bwrap exits.
        info = Pipe::open();
        if info.write >= 0 {
            builder.info_fd = info.write;
            unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1 as libc::c_ulong) };
        }
    }
    // Running instances share $XDG_RUNTIME_DIR, so a second launch finds the first one's
    // single-instance socket there (VS Code). With shared pids the session bus is a per-launch link
    // in it, which a shared dir would keep.
    let runtime = if manifest.share_processes {
        None
    } else {
        SandboxRuntimeDir::acquire(&manifest.app_id)
    };
    builder.shared_runtime_dir = runtime.as_ref().map(|runtime| runtime.path.clone());

    let Some(argv) = builder.compose(target, app_args) else {
        builder.close_fds();
        printerr!("{SANDBOX_RUN_VERB}: could not build the sandbox for {target}");
        return 3;
    };
    let (pid, mut gate) = spawn_gated(&argv, &builder.preserved_fds());
    // Everything the child needed by descriptor number is now the child's. The sync pipe
    // especially: while this process still holds a copy, the proxy cannot notice the app exiting.
    builder.close_fds();
    // The app goes into a scope of its own while bwrap is still held at the gate, so every process
    // it forks lands there too.
    let guard = if pid > 0 && gate >= 0 {
        SandboxSuspendGuard::start(pid, &manifest.app_id)
    } else {
        None
    };
    util::close_fd(&mut gate);
    let mut released = true;
    let mut init = -1;
    util::close_fd(&mut info.write);
    util::close_fd(&mut block.read);
    if deferred {
        released = pid > 0
            && proxy.as_mut().is_some_and(|proxy| {
                release_with_proxy(proxy, manifest, pid, info.read, block.write)
            });
    } else {
        if pid > 0 && info.read >= 0 {
            init = read_child_pid(info.read);
        }
        if let Some(proxy) = &mut proxy {
            proxy.detach_sync_fd();
        }
    }
    let (status, killed) = if pid > 0 { wait_for(pid) } else { (3, false) };
    // The mount, bus and guard stay up for whatever is still running.
    if init > 0 {
        wait_for_init(init, killed);
    }
    drop(guard);
    if released { status } else { bus_refused() }
}

/// A pipe that closes when dropped.
struct Pipe {
    read: i32,
    write: i32,
}

impl Pipe {
    fn closed() -> Self {
        Pipe {
            read: -1,
            write: -1,
        }
    }

    fn open() -> Self {
        let [read, write] = spawn::open_pipe().unwrap_or([-1, -1]);
        Pipe { read, write }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        util::close_fd(&mut self.read);
        util::close_fd(&mut self.write);
    }
}

// A longer URL is refused rather than truncated into a different one.
const MAX_LINK_LENGTH: usize = 8192;

/// Map links, opened in the host's maps application.
pub const MAP_SCHEMES: [&str; 2] = ["maps", "geo"];

/// Opens the web links a sandboxed app asks for in the host's default browser, which the sandbox
/// cannot reach. The app writes one URL per line to a FIFO bound into the sandbox
/// (SandboxBwrap::add_link_opener) and a thread here reads them. Only http(s) and map links are
/// opened, and the check runs out here, where the app cannot change it.
struct LinkOpener {
    path: String,
}

impl LinkOpener {
    fn start(instance_id: &str) -> Option<Self> {
        let dir = build_filename(&[&app_paths::sandbox_runtime_dir(), "open-uri"]);
        util::mkdir_with_parents(&dir, 0o700);
        let path = build_filename(&[&dir, instance_id]);
        let name = util::cstr(&path);
        if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
            warning!("Sandbox: cannot create {path}: {}", util::errno_text());
            return None;
        }
        let opener = LinkOpener { path };
        // Read-write, so reads block instead of hitting EOF while no writer is open.
        let fd = unsafe { libc::open(name.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            warning!(
                "Sandbox: cannot open {}: {}",
                opener.path,
                util::errno_text()
            );
            return None;
        }
        std::thread::Builder::new()
            .name("open-uri".into())
            .spawn(move || read_links(fd))
            .ok()?;
        Some(opener)
    }
}

impl Drop for LinkOpener {
    fn drop(&mut self) {
        util::remove(&self.path);
    }
}

fn read_some(fd: i32, buffer: &mut [u8]) -> isize {
    loop {
        let got = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if got >= 0 || util::errno() != libc::EINTR {
            return got;
        }
    }
}

fn read_links(fd: i32) {
    let mut line: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let got = read_some(fd, &mut buffer);
        if got <= 0 {
            return;
        }
        for byte in &buffer[..got as usize] {
            if *byte == b'\n' {
                open_link(&util::text(&line));
                line.clear();
            } else if line.len() <= MAX_LINK_LENGTH {
                line.push(*byte);
            }
        }
    }
}

fn open_link(text: &str) {
    let open = || {
        if text.len() > MAX_LINK_LENGTH {
            return Err("too long".to_owned());
        }
        let uri = glib::Uri::parse(text, glib::UriFlags::NONE).map_err(|e| e.to_string())?;
        let scheme = uri.scheme().to_ascii_lowercase();
        let web = matches!(scheme.as_str(), "http" | "https")
            && uri.host().is_some_and(|host| !host.is_empty());
        if !web && !MAP_SCHEMES.contains(&scheme.as_str()) {
            return Err("only http, https, maps and geo links are opened".to_owned());
        }
        gio::AppInfo::launch_default_for_uri(&uri.to_str(), None::<&gio::AppLaunchContext>)
            .map_err(|e| e.to_string())
    };
    if let Err(e) = open() {
        warning!("Sandbox: not opening link {text}: {e}");
    }
}

/// Forks and execs `argv` with `keep_fds` surviving the exec. Returns the child pid, -1 on failure,
/// and the gate: the child execs only once the caller closes it (-1 when there is none).
fn spawn_gated(argv: &[OsString], keep_fds: &[i32]) -> (i32, i32) {
    let gate_pipe = spawn::open_pipe();
    let pid = spawn::fork_exec(argv, keep_fds, gate_pipe);
    if pid < 0 {
        printerr!("{SANDBOX_RUN_VERB}: fork failed: {}", util::errno_text());
    }
    let [mut read, gate] = gate_pipe.unwrap_or([-1, -1]);
    util::close_fd(&mut read);
    if pid > 0 {
        SUPERVISED_PID.store(pid, Ordering::SeqCst);
        // Pass on the signals a session manager or a shell would send, so that logging out or
        // Ctrl-C in a terminal closes the app rather than orphaning it behind a supervisor that
        // ignored the request.
        let handler = forward_signal as extern "C" fn(i32) as libc::sighandler_t;
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            unsafe { libc::signal(signal, handler) };
        }
    }
    (pid, gate)
}

/// Reads the app's host pid from the waiting bwrap, starts the proxy with it and lets the app run.
/// On failure the sandbox is killed rather than released: bwrap starts the app on a closed block
/// pipe too, and it would find no bus.
fn release_with_proxy(
    proxy: &mut SandboxDbusProxy,
    manifest: &SandboxManifest,
    bwrap: i32,
    info_read: i32,
    block_write: i32,
) -> bool {
    let app_pid = read_child_pid(info_read);
    if app_pid > 0 && proxy.launch(manifest, app_pid) {
        let go = [1u8];
        if unsafe { libc::write(block_write, go.as_ptr().cast(), 1) } == 1 {
            return true;
        }
    }
    unsafe {
        if app_pid > 0 {
            libc::kill(app_pid, libc::SIGKILL);
        }
        libc::kill(bwrap, libc::SIGKILL);
    }
    false
}

// bwrap's --info-fd output: a JSON object with "child-pid", then EOF. -1 when it failed before
// reporting.
fn read_child_pid(fd: i32) -> i32 {
    let mut data = Vec::new();
    let mut buffer = [0u8; 512];
    loop {
        let got = read_some(fd, &mut buffer);
        if got <= 0 {
            break;
        }
        data.extend_from_slice(&buffer[..got as usize]);
    }
    if data.is_empty() {
        return -1;
    }
    match json::parse(&data) {
        Ok(info) => info
            .and_then(|info| info.get("child-pid")?.as_i64())
            .and_then(|pid| pid.try_into().ok())
            .unwrap_or(-1),
        Err(e) => {
            warning!("Sandbox: unreadable bwrap info: {e}");
            -1
        }
    }
}

/// Waits for the sandbox. Returns the status to exit with and whether a signal ended it.
fn wait_for(pid: i32) -> (i32, bool) {
    let mut status = 0;
    while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
        if util::errno() != libc::EINTR {
            printerr!(
                "{SANDBOX_RUN_VERB}: waiting for the sandbox failed: {}",
                util::errno_text()
            );
            return (3, false);
        }
    }
    SUPERVISED_PID.store(0, Ordering::SeqCst);
    if libc::WIFSIGNALED(status) {
        return (128 + libc::WTERMSIG(status), true);
    }
    (libc::WEXITSTATUS(status), false)
}

/// Waits for bwrap's pid 1, which exits with the last process in the sandbox. The outer bwrap is
/// gone by now, so pid 1 is this process's child unless the outer bwrap reaped it first. When the
/// outer bwrap was killed or a signal was forwarded, the rest of the sandbox goes too, as before
/// pid 1 outlived the first process.
fn wait_for_init(init: i32, kill_rest: bool) {
    let mut status = 0;
    unsafe {
        // Only a child is safe to signal: its pid is not reused before it is reaped.
        if libc::waitpid(init, &mut status, libc::WNOHANG) != 0 {
            return;
        }
        SANDBOX_INIT.store(init, Ordering::SeqCst);
        if kill_rest || SIGNAL_FORWARDED.load(Ordering::SeqCst) {
            // pid 1 of a pid namespace drops unhandled signals from outside; SIGKILL ends the
            // namespace with it.
            libc::kill(init, libc::SIGKILL);
        }
        while libc::waitpid(init, &mut status, 0) < 0 && util::errno() == libc::EINTR {}
    }
    SANDBOX_INIT.store(0, Ordering::SeqCst);
}

extern "C" fn forward_signal(signal: i32) {
    SIGNAL_FORWARDED.store(true, Ordering::SeqCst);
    let supervised = SUPERVISED_PID.load(Ordering::SeqCst);
    let init = SANDBOX_INIT.load(Ordering::SeqCst);
    unsafe {
        if supervised > 0 {
            libc::kill(supervised, signal);
        } else if init > 0 {
            libc::kill(init, libc::SIGKILL);
        }
    }
}

/// Replaces this process with the app itself, unsandboxed. Only reached when the record has no
/// manifest, i.e. the sandbox was turned off.
fn exec_plain(target: OsString, app_args: Vec<OsString>) -> i32 {
    let name = target.to_string_lossy().into_owned();
    let mut argv = vec![target];
    argv.extend(app_args);
    spawn::exec(&argv);
    printerr!(
        "{SANDBOX_RUN_VERB}: failed to exec {name}: {}",
        util::errno_text()
    );
    127
}

/// Record ids are checksums, optionally with a "-N" side-by-side suffix. Anything else is refused
/// rather than turned into a path: the id becomes a filename.
fn valid_record_id(id: &str) -> bool {
    id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}
