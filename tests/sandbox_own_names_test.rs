//! Kdenlive's KDBusService claims "org.kde.kdenlive-<pid>" and exits when the session proxy
//! refuses it.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use app_manager_core::sandbox_dbus_proxy::{self, SandboxDbusProxy};
use app_manager_core::sandbox_portal::SandboxPortal;
use app_manager_tests::prelude::*;

const NAME: &str = "org.kde.kdenlive";

fn numbered(number: u32) -> String {
    format!("{NAME}-{number}")
}

fn kdenlive_manifest() -> SandboxManifest {
    SandboxManifest {
        own_names: strings![NAME],
        system_bus_access: "none".into(),
        ..Default::default()
    }
}

fn test_rules() {
    let owned = |rules: &[String], number| has(rules, &format!("--own={}", numbered(number)));
    let rules = sandbox_dbus_proxy::session_rules(&kdenlive_manifest(), 0);
    assert!(owned(&rules, 2)); // the app in its pid namespace
    assert!(owned(&rules, 16));
    assert!(!owned(&rules, 1)); // bwrap
    assert!(!owned(&rules, 17));
    // Shared host pids: the span starts at the app's real pid.
    let rules = sandbox_dbus_proxy::session_rules(&kdenlive_manifest(), 4321);
    assert!(owned(&rules, 4321));
    assert!(!owned(&rules, 2));
}

fn call(
    bus: &gio::DBusConnection,
    method: &str,
    arguments: glib::Variant,
) -> Option<glib::Variant> {
    let reply = bus.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        method,
        Some(&arguments),
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    );
    Some(reply.ok()?.child_value(0))
}

// RequestName with DO_NOT_QUEUE; true only for primary ownership.
fn owns(bus: &gio::DBusConnection, name: &str) -> bool {
    let reply = call(bus, "RequestName", (name, 4u32).into());
    reply.and_then(|reply| reply.get::<u32>()) == Some(1)
}

fn name_owner(bus: &gio::DBusConnection, name: &str) -> Option<String> {
    call(bus, "GetNameOwner", (name,).into())?.get()
}

fn release_name(bus: &gio::DBusConnection, name: &str) -> Option<u32> {
    call(bus, "ReleaseName", (name,).into())?.get()
}

fn connect_to(socket: &str) -> gio::DBusConnection {
    gio::DBusConnection::for_address_sync(
        &format!("unix:path={socket}"),
        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
        None,
        gio::Cancellable::NONE,
    )
    .unwrap()
}

fn unique_name(bus: &gio::DBusConnection) -> String {
    bus.unique_name().unwrap().to_string()
}

// The name KDBusService picks under Flatpak.
fn kdbus_name(bus: &gio::DBusConnection) -> String {
    format!("{NAME}.kdbus-{}", unique_name(bus).replace([':', '.'], "_"))
}

fn has_tools() -> bool {
    app_paths::xdg_dbus_proxy_path().is_some() && util::getenv("DBUS_SESSION_BUS_ADDRESS").is_some()
}

fn test_proxy() {
    let mut proxy = SandboxDbusProxy::start(&kdenlive_manifest(), "own-names-test").unwrap();
    let bus = connect_to(proxy.session_socket.as_deref().unwrap());
    assert!(owns(&bus, NAME));
    assert!(owns(&bus, &numbered(2)));
    assert!(!owns(&bus, &numbered(1)));
    assert!(!owns(&bus, "org.kde.other-2"));
    bus.close_sync(gio::Cancellable::NONE).unwrap();
    proxy.stop();
}

// Two launches, each through its own proxy and portal: two sandboxes whose app is pid 2.
// Both must own their name, as unsandboxed instances would.
fn test_portal() {
    let manifest = kdenlive_manifest();
    let launch = |instance: &str| {
        let proxy = SandboxDbusProxy::start(&manifest, instance).unwrap();
        let socket = proxy.session_socket.clone().unwrap();
        let portal = SandboxPortal::start(&socket, "test", &manifest).unwrap();
        (portal, proxy)
    };
    let (portal_a, mut proxy_a) = launch("own-names-a");
    let (portal_b, mut proxy_b) = launch("own-names-b");
    let a = connect_to(&portal_a.socket_path);
    let b = connect_to(&portal_b.socket_path);
    let acquired = Arc::new(Mutex::new(None));
    let seen = acquired.clone();
    let _subscription = a.subscribe_to_signal(
        Some("org.freedesktop.DBus"),
        Some("org.freedesktop.DBus"),
        Some("NameAcquired"),
        Some("/org/freedesktop/DBus"),
        None,
        gio::DBusSignalFlags::NONE,
        move |signal| {
            let name: Option<String> = signal.parameters.child_value(0).get();
            if let Some(name) = name.filter(|name| name.starts_with(NAME)) {
                *seen.lock().unwrap() = Some(name);
            }
        },
    );

    let name = numbered(2);
    assert!(owns(&a, &name));
    assert!(owns(&b, &name));
    let host = util::session_bus().unwrap();
    assert_eq!(name_owner(&host, &kdbus_name(&a)), Some(unique_name(&a)));
    assert_eq!(name_owner(&host, &kdbus_name(&b)), Some(unique_name(&b)));
    assert_eq!(name_owner(&host, &name), None);
    // Inside each sandbox the app's own name still resolves to itself.
    assert_eq!(name_owner(&a, &name), Some(unique_name(&a)));
    assert_eq!(name_owner(&b, &name), Some(unique_name(&b)));

    // NameAcquired comes back under the name the app asked for.
    let deadline = Instant::now() + Duration::from_secs(2);
    while acquired.lock().unwrap().is_none() && Instant::now() < deadline {
        glib::MainContext::default().iteration(false);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(*acquired.lock().unwrap(), Some(name.clone()));

    assert_eq!(release_name(&a, &name), Some(1));
    assert_eq!(name_owner(&host, &kdbus_name(&a)), None);
    assert_eq!(name_owner(&host, &kdbus_name(&b)), Some(unique_name(&b)));
    a.close_sync(gio::Cancellable::NONE).unwrap();
    b.close_sync(gio::Cancellable::NONE).unwrap();
    portal_a.stop();
    portal_b.stop();
    proxy_a.stop();
    proxy_b.stop();
}

fn main() {
    test_rules();
    println!("PASS rules");
    if !has_tools() {
        println!("SKIP proxy, portal: needs xdg-dbus-proxy and a session bus");
        std::process::exit(77);
    }
    test_proxy();
    println!("PASS proxy");
    test_portal();
    println!("PASS portal");
}
