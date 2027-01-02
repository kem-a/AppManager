//! An xdg-dbus-proxy instance standing between a sandboxed app and the message buses, plus
//! the rule set it enforces.
//!
//! The app never gets the real bus socket. It gets a socket this proxy listens on, and the
//! proxy forwards only what the rules allow. One process serves both buses: the session bus
//! for desktop services, the system bus for BlueZ and GeoClue2.
//!
//! Two descriptors do the coordination, both copied from what flatpak does:
//!
//!  - The **sync pipe**. The proxy holds the write end (--fd) and writes a single byte once it
//!    is listening; the supervisor blocks on the read end before starting the app, so the app
//!    can never race ahead of its own bus. The read end is then handed to the app's bwrap
//!    (--sync-fd), which holds it open for the sandbox's lifetime, so when the app dies the
//!    pipe closes and the proxy exits on its own. No supervision of the proxy is needed beyond
//!    that.
//!
//!  - The **args pipe** (--args), carrying the addresses and rules NUL-separated. Passing them
//!    this way keeps a long, revealing rule list out of /proc/<pid>/cmdline, where every
//!    process on the machine can read it.

use crate::app_paths;
use crate::sandbox_bwrap::socket_path_in;
use crate::sandbox_manifest::SandboxManifest;
use crate::spawn;
use crate::util;
use crate::{debug, warning};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

pub struct SandboxDbusProxy {
    pub session_socket: Option<String>,
    pub system_socket: Option<String>,
    pub a11y_socket: Option<String>,
    /// Set when the sockets live in a directory of this launch's own. See prepare ().
    pub socket_dir: Option<String>,
    /// The end to hand to the app's bwrap as --sync-fd.
    pub sync_read_fd: i32,

    pid: libc::pid_t,
    proxy_path: String,
    session_address: Option<String>,
    a11y_address: Option<String>,
    sync_write_fd: i32,
}

impl SandboxDbusProxy {
    /// Starts a proxy for `manifest`. None when the proxy cannot be started, which the
    /// supervisor turns into a fail-closed refusal: an app expecting a filtered bus must not
    /// silently get none.
    ///
    /// `instance_id` names the sockets, so that concurrent launches of the same app do not
    /// collide.
    pub fn start(manifest: &SandboxManifest, instance_id: &str) -> Option<Self> {
        let mut proxy = Self::prepare(manifest, instance_id, false)?;
        proxy.launch(manifest, 0).then_some(proxy)
    }

    /// Everything short of forking the proxy: socket paths, bus addresses and the sync pipe.
    /// With `own_dir` the sockets go in a directory of their own, which bwrap can bind before
    /// the proxy has created them. That lets a launch whose app shares the host's pids start
    /// bwrap first and call launch () with the pid.
    pub fn prepare(manifest: &SandboxManifest, instance_id: &str, own_dir: bool) -> Option<Self> {
        let proxy_path = app_paths::xdg_dbus_proxy_path()?;
        let mut dir = util::build_filename(&[&app_paths::sandbox_runtime_dir(), "dbusproxy"]);
        let mut prefix = format!("{instance_id}-");
        if own_dir {
            dir = util::build_filename(&[&dir, instance_id]);
            prefix.clear();
        }
        if util::mkdir_with_parents(&dir, 0o700) != 0 {
            warning!("Sandbox: cannot create {dir}: {}", util::errno_text());
            return None;
        }

        let socket = |bus: &str| util::build_filename(&[&dir, &format!("{prefix}{bus}")]);
        let mut proxy = SandboxDbusProxy {
            session_socket: None,
            system_socket: manifest.needs_system_bus().then(|| socket("system")),
            a11y_socket: None,
            socket_dir: own_dir.then(|| dir.clone()),
            sync_read_fd: -1,
            pid: 0,
            proxy_path,
            session_address: None,
            a11y_address: None,
            sync_write_fd: -1,
        };
        if manifest.needs_session_bus() {
            proxy.session_address = host_session_bus_address();
            if proxy.session_address.is_none() {
                warning!("Sandbox: no session bus address to proxy");
                return None;
            }
            proxy.session_socket = Some(socket("session"));
        }
        if manifest.accessibility && !manifest.full_session_bus {
            proxy.a11y_address = a11y_bus_address();
            proxy.a11y_socket = proxy.a11y_address.is_some().then(|| socket("a11y"));
        }

        // A leftover socket from a supervisor that was killed would make bind fail.
        proxy.unlink_sockets();

        // Only the proxy may hold the write end, and only bwrap the read end: both close on
        // exec, so nothing else spawned meanwhile inherits either.
        [proxy.sync_read_fd, proxy.sync_write_fd] = spawn::open_pipe()?;
        Some(proxy)
    }

    /// Forks the proxy and waits until it listens. `app_pid` is the app's host pid when it
    /// shares the host's pids, else 0. Stops and cleans up on failure.
    pub fn launch(&mut self, manifest: &SandboxManifest, app_pid: i32) -> bool {
        let mut args: Vec<String> = Vec::new();
        let mut add_bus = |address: &str, socket: &str, rules: Vec<String>| {
            args.extend([address.to_owned(), socket.to_owned(), "--filter".to_owned()]);
            args.extend(rules);
        };
        if let (Some(address), Some(socket)) = (&self.session_address, &self.session_socket) {
            add_bus(address, socket, session_rules(manifest, app_pid));
        }
        if let Some(socket) = &self.system_socket {
            add_bus(&system_bus_address(), socket, system_rules(manifest));
        }
        if let (Some(address), Some(socket)) = (&self.a11y_address, &self.a11y_socket) {
            // Required, not cosmetic: at-spi addresses the registry by its unique name, and
            // without this the proxy never reports those name changes, so none of the rules
            // can match.
            let mut rules = vec!["--sloppy-names".to_owned()];
            rules.extend(A11Y_RULES.map(str::to_owned));
            add_bus(address, socket, rules);
        }

        // The proxy's --args format: every argument followed by a NUL byte.
        let mut content = Vec::new();
        for arg in &args {
            content.extend_from_slice(arg.as_bytes());
            content.push(0);
        }
        let mut args_fd = spawn::content_fd(&content);
        if args_fd < 0 {
            self.stop();
            return false;
        }

        // Nothing wraps the proxy: it is our own code doing our own filtering, and it needs the
        // host's own view of the buses it stands in front of.
        let argv = [
            self.proxy_path.clone().into(),
            format!("--fd={}", self.sync_write_fd).into(),
            format!("--args={args_fd}").into(),
        ];
        let child = spawn::fork_exec(&argv, &[self.sync_write_fd, args_fd], None);
        if child < 0 {
            warning!("Sandbox: cannot fork the bus proxy: {}", util::errno_text());
        }
        util::close_fd(&mut args_fd);
        // Our own copy of the write end has to go before the read below, or a proxy that dies on
        // startup would leave the read blocking on a pipe this process is itself holding open.
        util::close_fd(&mut self.sync_write_fd);
        if child < 0 {
            self.stop();
            return false;
        }
        self.pid = child;

        let mut ready = 0u8;
        let got = loop {
            // Retried when a signal arrives during startup, which is not a failure.
            let got = unsafe { libc::read(self.sync_read_fd, (&raw mut ready).cast(), 1) };
            if got >= 0 || util::errno() != libc::EINTR {
                break got;
            }
        };
        if got != 1 {
            warning!("Sandbox: the bus proxy did not come up");
            self.stop();
            return false;
        }
        true
    }

    /// Closes this process's copy of the sync pipe's read end. Must be called once the app's
    /// bwrap has been forked and inherited it: while the supervisor still holds a copy, the
    /// proxy cannot notice the app going away.
    pub fn detach_sync_fd(&mut self) {
        util::close_fd(&mut self.sync_read_fd);
    }

    /// Reaps the proxy. It normally exits by itself when the app's sandbox drops the sync pipe,
    /// so this mostly just collects the corpse; a proxy still running after the app is gone is
    /// asked to leave. Also undoes a prepare () that was never launched.
    pub fn stop(&mut self) {
        if self.pid > 0 {
            let mut status = 0;
            // SAFETY: a child of this process that nobody else reaps.
            unsafe {
                if libc::waitpid(self.pid, &mut status, libc::WNOHANG) == 0 {
                    libc::kill(self.pid, libc::SIGTERM);
                    while libc::waitpid(self.pid, &mut status, 0) < 0
                        && util::errno() == libc::EINTR
                    {}
                }
            }
            self.pid = 0;
        }
        self.detach_sync_fd();
        util::close_fd(&mut self.sync_write_fd);
        self.unlink_sockets();
        if let Some(dir) = &self.socket_dir {
            util::rmdir(dir);
        }
    }

    fn unlink_sockets(&self) {
        for socket in [&self.session_socket, &self.system_socket, &self.a11y_socket]
            .into_iter()
            .flatten()
        {
            util::remove(socket);
        }
    }
}

impl Drop for SandboxDbusProxy {
    fn drop(&mut self) {
        self.stop();
    }
}

fn call(service: &str, member: &str, path: &str) -> String {
    format!("--call={service}={member}@{path}")
}

fn broadcast(service: &str, member: &str, path: &str) -> String {
    format!("--broadcast={service}={member}@{path}")
}

// A method of the interface named like its service.
fn own_call(service: &str, member: &str, path: &str) -> String {
    call(service, &format!("{service}.{member}"), path)
}

/// Session-bus rules. Everything not listed is refused, including the services that make
/// sandbox escape trivial, systemd's StartTransientUnit above all.
pub fn session_rules(manifest: &SandboxManifest, app_pid: i32) -> Vec<String> {
    let mut rules = exact_rules(&manifest.session_rules);

    // The app has to be able to claim its own bus name: a GApplication whose name request is
    // refused decides it is a secondary instance and quits. Both the exact name and its
    // namespace are granted: the wildcard alone does not match the exact name, and the exact
    // name alone refuses helpers that publish under a sub-name.
    for name in &manifest.own_names {
        rules.push(format!("--own={name}"));
        rules.push(format!("--own={name}.*"));
        rules.extend(app_pids(app_pid).map(|pid| pid_suffixed_name(name, pid)));
    }
    if manifest.notifications {
        rules.push("--talk=org.freedesktop.Notifications".into());
    }
    if manifest.tray {
        rules.push("--talk=org.kde.StatusNotifierWatcher".into());
        rules.extend(app_pids(app_pid).flat_map(status_notifier_item_names));
    }
    if manifest.media_controls {
        for name in &manifest.media_names {
            rules.push(format!("--own={name}"));
            if !name.ends_with(".*") {
                rules.push(format!("--own={name}.*"));
            }
        }
    }
    if manifest.keyring {
        rules.extend(KEYRING_NAMES.map(|name| format!("--talk={name}")));
    }
    if manifest.online_accounts {
        rules.extend(ONLINE_ACCOUNTS_NAMES.map(|name| format!("--talk={name}")));
        rules.push(format!("--talk={EVOLUTION_DATASERVER_NAMESPACE}.*"));
    }
    if manifest.screenshots {
        rules.extend(screenshot_rules());
    }
    if manifest.screen_sharing {
        rules.extend(screen_sharing_rules());
    }
    if manifest.location {
        rules.extend(location_portal_rules());
    }
    rules.extend(settings_portal_rules());
    rules.extend(screen_lock_rules());
    rules.extend(idle_inhibit_rules());
    rules.extend(app_menu_rules());
    rules.extend(file_manager_rules());
    rules
}

/// "Show in folder" for every app (GIMP, Chromium and Electron apps): the file manager opens a
/// window or properties dialog at a path the app names, and nothing comes back. Files in the
/// private home have other host paths, so only granted folders show the right place.
pub fn file_manager_rules() -> Vec<String> {
    ["ShowItems", "ShowFolders", "ShowItemProperties"]
        .map(|member| {
            own_call(
                "org.freedesktop.FileManager1",
                member,
                "/org/freedesktop/FileManager1",
            )
        })
        .into()
}

/// Screen-lock state for every app: password managers such as Bitwarden lock their vault when
/// the screen locks. Reading the state and hearing it change, plus GNOME's WakeUpScreen notice
/// (Planify refreshes its day on it), never Lock or SetActive.
pub fn screen_lock_rules() -> Vec<String> {
    let mut rules = Vec::new();
    for name in ["org.gnome.ScreenSaver", "org.freedesktop.ScreenSaver"] {
        let path = format!("/{}", name.replace('.', "/"));
        rules.push(own_call(name, "GetActive", &path));
        rules.push(broadcast(name, &format!("{name}.ActiveChanged"), &path));
    }
    rules.push(broadcast(
        "org.gnome.ScreenSaver",
        "org.gnome.ScreenSaver.WakeUpScreen",
        "/org/gnome/ScreenSaver",
    ));
    rules
}

fn close_request() -> String {
    let path = format!("{PORTAL_PATH}/request/*");
    call(PORTAL, "org.freedesktop.portal.Request.Close", &path)
}

fn close_session() -> String {
    let path = format!("{PORTAL_PATH}/session/*");
    call(PORTAL, "org.freedesktop.portal.Session.Close", &path)
}

/// Idle inhibition for every app: without it the screen blanks and the laptop suspends during
/// video playback (Plex tries both). Flatpak opens the Inhibit portal to every app as well. A
/// portal lock ends with Request.Close on its handle or when the app leaves the bus.
pub fn idle_inhibit_rules() -> Vec<String> {
    let screensaver = |member| {
        own_call(
            "org.freedesktop.ScreenSaver",
            member,
            "/org/freedesktop/ScreenSaver",
        )
    };
    vec![
        screensaver("Inhibit"),
        screensaver("UnInhibit"),
        call(
            PORTAL,
            "org.freedesktop.portal.Inhibit.Inhibit",
            PORTAL_PATH,
        ),
        close_request(),
    ]
}

/// Global menu registration (KDE Plasma, Unity) for every app. Only the app's own windows:
/// GetMenuForWindow would reveal other apps' menus. The host then calls the app's exported
/// menu, which the proxy lets through like the tray's.
pub fn app_menu_rules() -> Vec<String> {
    ["RegisterWindow", "UnregisterWindow"]
        .map(|member| {
            own_call(
                "com.canonical.AppMenu.Registrar",
                member,
                "/com/canonical/AppMenu/Registrar",
            )
        })
        .into()
}

/// The Settings portal alone, for every app: apps following Granite's pattern (Planify) read
/// the color scheme only here, and libadwaita gets live changes through it. It exposes nothing
/// the ro-bound dconf does not. As with screenshot_rules, properties stay refused;
/// sandbox_portal answers the version read.
pub fn settings_portal_rules() -> Vec<String> {
    vec![
        call(PORTAL, "org.freedesktop.portal.Settings.*", PORTAL_PATH),
        broadcast(
            PORTAL,
            "org.freedesktop.portal.Settings.SettingChanged",
            PORTAL_PATH,
        ),
    ]
}

/// The Screenshot portal alone. The portal sees this proxy, a host process, so it returns the
/// plain file path rather than a document-portal one. Properties stay refused: GTK reads the
/// FileChooser and OpenURI versions from them and would switch to portals this proxy refuses,
/// with no fallback.
pub fn screenshot_rules() -> Vec<String> {
    vec![
        call(PORTAL, "org.freedesktop.portal.Screenshot.*", PORTAL_PATH),
        close_request(),
    ]
}

/// The ScreenCast portal alone, for sharing the screen in calls and recordings. Never
/// RemoteDesktop, which also controls the mouse and keyboard. As with screenshot_rules,
/// properties stay refused; sandbox_portal answers the interface's own.
pub fn screen_sharing_rules() -> Vec<String> {
    vec![
        call(PORTAL, "org.freedesktop.portal.ScreenCast.*", PORTAL_PATH),
        close_request(),
        close_session(),
    ]
}

/// The Location portal, for apps that ask it instead of GeoClue2 (Kiwi Weather, ashpd and
/// libportal apps). The portal sees the host-side proxy and treats the app as unsandboxed:
/// exact accuracy and no dialog, so the switch is the only gate, as with GEOCLUE_RULES.
/// LocationUpdated is addressed to the app and passes without a rule.
pub fn location_portal_rules() -> Vec<String> {
    vec![
        call(PORTAL, "org.freedesktop.portal.Location.*", PORTAL_PATH),
        close_request(),
        close_session(),
    ]
}

/// Secret Service (GNOME Keyring, KeePassXC, recent KWallet), the KWallet names Chromium and
/// Electron call directly, and the GNOME Keyring prompter for unlock and passphrase dialogs
/// (Convey does not start without it). Whole-service grants: the proxy cannot filter on call
/// arguments, so per-item access is not expressible.
pub const KEYRING_NAMES: [&str; 4] = [
    "org.freedesktop.secrets",
    "org.kde.kwalletd5",
    "org.kde.kwalletd6",
    "org.gnome.keyring.SystemPrompter",
];

/// GNOME Online Accounts plus the services Convey (and other GOA-backed mail and calendar apps)
/// use: Contacts for contact cards and Settings to open the Online Accounts panel. Evolution
/// Data Server is a namespace because its versioned service names change between releases. Whole
/// services: the proxy cannot filter on call arguments, and GOA returns credentials for every
/// configured account.
pub const ONLINE_ACCOUNTS_NAMES: [&str; 3] = [
    "org.gnome.OnlineAccounts",
    "org.gnome.Contacts",
    "org.gnome.Settings",
];
pub const EVOLUTION_DATASERVER_NAMESPACE: &str = "org.gnome.evolution.dataserver";

// How far to enumerate pid-suffixed names from the app's own pid. A few pids cover an Electron
// app whose tray lives in a forked helper, and a couple of item ids cover an app with more than
// one indicator.
const APP_PID_SPAN: i32 = 15;
const SNI_MAX_ITEM: i32 = 4;

// The pid namespace makes pids small and predictable: bwrap is pid 1 and the app is pid 2. An
// app sharing the host's pids gets the same span from its real pid, which the launcher reads
// from bwrap before starting the proxy.
fn app_pids(app_pid: i32) -> std::ops::Range<i32> {
    let first = if app_pid > 0 { app_pid } else { 2 };
    first..first + APP_PID_SPAN
}

/// KDBusService in Multiple mode claims "<name>-<pid>" and exits when refused (Kdenlive). Only
/// with /.flatpak-info present does it claim a "name.kdbus-" sub-name, which "name.*" covers;
/// this sandbox has none. In a pid namespace sandbox_portal renames it to that sub-name, so
/// these rules serve an app sharing the host's pids and a launch whose portal did not start.
fn pid_suffixed_name(name: &str, pid: i32) -> String {
    format!("--own={name}-{pid}")
}

/// The bus names a StatusNotifierItem tray icon can claim.
///
/// Two tray flavours exist. The object-path one hands the watcher a path on a name the app
/// already owns and so needs no rule of its own. The named one registers
/// org.kde.StatusNotifierItem-<pid>-<n> (libappindicator, Qt) or
/// org.freedesktop.StatusNotifierItem-<pid>-<n> (Chromium, so Electron). Electron 43 drops its
/// tray when that name is refused. The proxy's only wildcard is a trailing ".*", which cannot
/// match a name that varies before the last dot.
///
/// "--own=org.kde.*" would match, but it would also let the app claim
/// org.kde.StatusNotifierWatcher itself, or a KDE wallet name. Enumerating the handful of names
/// actually reachable is uglier and strictly safer.
fn status_notifier_item_names(pid: i32) -> impl Iterator<Item = String> {
    (1..=SNI_MAX_ITEM).flat_map(move |item| {
        ["org.kde", "org.freedesktop"]
            .map(|vendor| format!("--own={vendor}.StatusNotifierItem-{pid}-{item}"))
    })
}

/// System-bus rules. Spawned for every app unless a store template asks for no system bus, see
/// SandboxManifest::needs_system_bus. NetworkManager has an information-only permission; UPower
/// is not exposed.
pub fn system_rules(manifest: &SandboxManifest) -> Vec<String> {
    let mut rules = exact_rules(&manifest.system_rules);
    if manifest.system_bus_access != "none" {
        rules.extend(logind_rules());
    }
    if manifest.bluetooth {
        rules.push("--talk=org.bluez".into());
    }
    if manifest.location {
        rules.extend(GEOCLUE_RULES.map(str::to_owned));
    }
    if manifest.network_info {
        rules.extend(network_info_rules());
    }
    if manifest.polkit {
        rules.extend(polkit_rules());
    }
    rules
}

/// Polkit, narrowed to a client checking its own authorization. Registering an authentication
/// agent stays refused: an agent is handed the password prompts of whichever process it names.
pub fn polkit_rules() -> Vec<String> {
    const SERVICE: &str = "org.freedesktop.PolicyKit1";
    const PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
    let mut rules = Vec::new();
    for member in [
        "CheckAuthorization",
        "CancelCheckAuthorization",
        "EnumerateActions",
    ] {
        rules.push(own_call(SERVICE, &format!("Authority.{member}"), PATH));
    }
    for member in ["Get", "GetAll"] {
        rules.push(call(
            SERVICE,
            &format!("org.freedesktop.DBus.Properties.{member}"),
            PATH,
        ));
    }
    rules
}

/// Sleep and shutdown notices from logind. Electron emits its "suspend" event only after
/// PrepareForSleep, and gives up for good when logind is not on the bus, so Bitwarden's "lock on
/// system sleep" never fires without this.
///
/// Inhibit lets the app take the delay lock that holds suspend until it has locked. The proxy
/// cannot filter arguments, so a "block" lock is possible too; flatpak grants all of logind for
/// the same purpose.
pub fn logind_rules() -> Vec<String> {
    const SERVICE: &str = "org.freedesktop.login1";
    const PATH: &str = "/org/freedesktop/login1";
    vec![
        own_call(SERVICE, "Manager.Inhibit", PATH),
        broadcast(
            SERVICE,
            "org.freedesktop.login1.Manager.PrepareForSleep",
            PATH,
        ),
        broadcast(
            SERVICE,
            "org.freedesktop.login1.Manager.PrepareForShutdown",
            PATH,
        ),
    ]
}

fn exact_rules(rules: &[String]) -> Vec<String> {
    rules
        .iter()
        .filter_map(|rule| rule.split_once(':'))
        .filter(|(access, _)| matches!(*access, "see" | "talk" | "own"))
        .map(|(access, name)| format!("--{access}={name}"))
        .collect()
}

pub fn network_info_rules() -> Vec<String> {
    const SERVICE: &str = "org.freedesktop.NetworkManager";
    const ROOT: &str = "/org/freedesktop/NetworkManager";
    let manager = |member: &str| format!("org.freedesktop.DBus.ObjectManager.{member}");
    let properties = |member: &str| format!("org.freedesktop.DBus.Properties.{member}");
    // nm.dart initializes from the object manager, not GetDevices alone.
    let mut rules = vec![call(
        SERVICE,
        &manager("GetManagedObjects"),
        "/org/freedesktop",
    )];
    for member in ["InterfacesAdded", "InterfacesRemoved"] {
        rules.push(broadcast(SERVICE, &manager(member), "/org/freedesktop"));
    }
    for path in [ROOT, "/org/freedesktop/NetworkManager/*"] {
        for member in ["Get", "GetAll"] {
            rules.push(call(SERVICE, &properties(member), path));
        }
        rules.push(broadcast(SERVICE, &properties("PropertiesChanged"), path));
    }
    for member in ["GetDevices", "GetAllDevices", "GetDeviceByIpIface"] {
        rules.push(own_call(SERVICE, member, ROOT));
    }
    // No Set, activation, Settings methods, secrets or wireless scans.
    rules
}

/// GeoClue2, narrowed to the objects a client actually uses: the manager it asks for a client
/// object, and the client object itself, whose path is handed out at runtime as
/// /org/freedesktop/GeoClue2/Client/<n> with the fix hanging below it. The trailing "/*" is a
/// subtree match, so one rule covers a client and its Location children.
///
/// Deliberately not a bare --talk=org.freedesktop.GeoClue2: a rule with no path or interface
/// permits the whole service. --call already implies talk, which is what lets the
/// D-Bus-activated daemon start on the first call.
///
/// LocationUpdated needs no rule of its own: geoclue emits it addressed to the client rather
/// than broadcast, and the proxy only filters signals with no destination. PropertiesChanged is
/// a real broadcast and does need one, or an app relying on property caching never sees the fix
/// arrive.
const GEOCLUE_RULES: [&str; 5] = [
    "--call=org.freedesktop.GeoClue2=org.freedesktop.GeoClue2.Manager.*@/org/freedesktop/GeoClue2/Manager",
    "--call=org.freedesktop.GeoClue2=org.freedesktop.DBus.Properties.*@/org/freedesktop/GeoClue2/Manager",
    "--call=org.freedesktop.GeoClue2=org.freedesktop.GeoClue2.Client.*@/org/freedesktop/GeoClue2/Client/*",
    "--call=org.freedesktop.GeoClue2=org.freedesktop.DBus.Properties.*@/org/freedesktop/GeoClue2/Client/*",
    "--broadcast=org.freedesktop.GeoClue2=org.freedesktop.DBus.Properties.PropertiesChanged@/org/freedesktop/GeoClue2/*",
];

/// Accessibility-bus rules, taken from flatpak's own a11y proxy: enough for a toolkit to publish
/// its accessible tree and to hear which events something is listening for, and nothing else.
///
/// The a11y bus needs filtering as much as the session bus does. It is how a screen reader reads
/// every window on the desktop, so an app with a free run of it can read other apps' contents
/// and watch their keystrokes, which is why the app is not simply handed the real socket.
const A11Y_RULES: [&str; 9] = [
    "--broadcast=org.a11y.atspi.Registry=org.a11y.atspi.Registry.EventListenerRegistered@/org/a11y/atspi/registry",
    "--broadcast=org.a11y.atspi.Registry=org.a11y.atspi.Registry.EventListenerDeregistered@/org/a11y/atspi/registry",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.Socket.Embed@/org/a11y/atspi/accessible/root",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.Socket.Unembed@/org/a11y/atspi/accessible/root",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.Registry.GetRegisteredEvents@/org/a11y/atspi/registry",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.DeviceEventController.GetKeystrokeListeners@/org/a11y/atspi/registry/deviceeventcontroller",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.DeviceEventController.GetDeviceEventListeners@/org/a11y/atspi/registry/deviceeventcontroller",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.DeviceEventController.NotifyListenersSync@/org/a11y/atspi/registry/deviceeventcontroller",
    "--call=org.a11y.atspi.Registry=org.a11y.atspi.DeviceEventController.NotifyListenersAsync@/org/a11y/atspi/registry/deviceeventcontroller",
];

/// The accessibility bus's address. It is a bus of its own, not a service on the session bus, so
/// it has an address of its own: whatever the session already put in the environment, or else
/// the answer to org.a11y.Bus.GetAddress, which starts at-spi-bus-launcher on the way if it is
/// not running yet.
///
/// None when the session has no accessibility bus at all. That is not an error: the app then
/// starts without one, which is what happens outside a sandbox too.
pub fn a11y_bus_address() -> Option<String> {
    if let Some(address) = util::getenv_stripped("AT_SPI_BUS_ADDRESS") {
        return Some(address);
    }
    let reply = util::session_bus().and_then(|bus| {
        bus.call_sync(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            "org.a11y.Bus",
            "GetAddress",
            None,
            Some(glib::VariantTy::new("(s)").unwrap()),
            gio::DBusCallFlags::NONE,
            5000,
            gio::Cancellable::NONE,
        )
    });
    match reply {
        Ok(reply) => util::non_blank(reply.child_value(0).str()).map(str::to_owned),
        Err(e) => {
            debug!("Sandbox: no accessibility bus: {e}");
            None
        }
    }
}

/// The real accessibility bus socket, for the full-session-bus case where no proxy runs and
/// there is nothing to filter with.
pub fn host_a11y_socket() -> Option<String> {
    socket_path_in(&a11y_bus_address()?)
}

/// The address of the session bus to proxy. Uses DBUS_SESSION_BUS_ADDRESS as given: it is an
/// address, not a path, so abstract sockets work here even though they could not be bind-mounted
/// into the sandbox.
fn host_session_bus_address() -> Option<String> {
    util::getenv_stripped("DBUS_SESSION_BUS_ADDRESS").or_else(|| {
        let fallback = util::build_filename(&[&app_paths::sandbox_runtime_base(), "bus"]);
        util::exists(&fallback).then(|| format!("unix:path={fallback}"))
    })
}

pub fn system_bus_address() -> String {
    util::getenv("DBUS_SYSTEM_BUS_ADDRESS")
        .unwrap_or_else(|| "unix:path=/run/dbus/system_bus_socket".into())
}
