//! KWin title bars for libadwaita windows on Plasma (docs/kde-look.md, Phase 2).
//!
//! libadwaita windows are always client-decorated. GTK only creates a KDE server-decoration
//! object for windows that are not (GTK 4.24 gdk_wayland_toplevel_set_decorated), so it never
//! creates one for their surface and KWin leaves them unframed. This module creates the object
//! itself and requests server mode. KWin answers with the mode it applies: it drops the frame
//! of maximized windows when BorderlessMaximizedWindows is set.
//!
//! These are plain libwayland calls on GTK's connection. wayland-client would put its objects
//! on a queue of its own, which GTK's main loop never dispatches.

use gdk_wayland::prelude::*;
use gdk_wayland::{WaylandDisplay, WaylandToplevel};
use gtk::glib::translate::ToGlibPtr;
use gtk::prelude::*;
use gtk::{gdk, gio};
use std::cell::Cell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null_mut;
use wayland_client::backend::protocol::wl_interface;
use wayland_client::protocol::__interfaces::wl_registry_interface;

mod protocol {
    use wayland_client::{backend as wayland_backend, protocol::__interfaces::*};
    wayland_scanner::generate_interfaces!("data/protocols/server-decoration.xml");
}
use protocol::{
    org_kde_kwin_server_decoration_interface as DECORATION,
    org_kde_kwin_server_decoration_manager_interface as MANAGER,
};

const MANAGER_NAME: &str = "org_kde_kwin_server_decoration_manager";
const DECORATION_KEY: &str = "am-kwin-decoration";

// Requests, by their place in the protocol
const DISPLAY_GET_REGISTRY: u32 = 1;
const REGISTRY_BIND: u32 = 0;
const MANAGER_CREATE: u32 = 0;
const DECORATION_RELEASE: u32 = 0;
const DECORATION_REQUEST_MODE: u32 = 1;

const MODE_SERVER: u32 = 2;

/// wl_display, wl_registry and the like: libwayland's objects all start with one.
type Proxy = c_void;
type Queue = c_void;

#[link(name = "wayland-client")]
unsafe extern "C" {
    fn wl_display_create_queue(display: *mut Proxy) -> *mut Queue;
    fn wl_display_roundtrip_queue(display: *mut Proxy, queue: *mut Queue) -> c_int;
    fn wl_event_queue_destroy(queue: *mut Queue);
    fn wl_proxy_create_wrapper(proxy: *mut Proxy) -> *mut Proxy;
    fn wl_proxy_wrapper_destroy(wrapper: *mut Proxy);
    fn wl_proxy_set_queue(proxy: *mut Proxy, queue: *mut Queue);
    fn wl_proxy_add_listener(
        proxy: *mut Proxy,
        listener: *const c_void,
        data: *mut c_void,
    ) -> c_int;
    fn wl_proxy_marshal(proxy: *mut Proxy, opcode: u32, ...);
    fn wl_proxy_marshal_constructor(
        proxy: *mut Proxy,
        opcode: u32,
        interface: *const wl_interface,
        ...
    ) -> *mut Proxy;
    fn wl_proxy_marshal_constructor_versioned(
        proxy: *mut Proxy,
        opcode: u32,
        interface: *const wl_interface,
        version: u32,
        ...
    ) -> *mut Proxy;
    fn wl_proxy_destroy(proxy: *mut Proxy);
}

#[repr(C)]
struct RegistryListener {
    global: unsafe extern "C" fn(*mut c_void, *mut Proxy, u32, *const c_char, u32),
    global_remove: unsafe extern "C" fn(*mut c_void, *mut Proxy, u32),
}

#[repr(C)]
struct DecorationListener {
    mode: unsafe extern "C" fn(*mut c_void, *mut Proxy, u32),
}

// libwayland keeps the pointers
static REGISTRY_LISTENER: RegistryListener = RegistryListener {
    global: on_global,
    global_remove: on_global_remove,
};
static DECORATION_LISTENER: DecorationListener = DecorationListener { mode: on_mode };

type ModeFunc = fn(&gtk::Window, bool);

thread_local! {
    // Both last as long as the process
    static MANAGER_PROXY: Cell<*mut Proxy> = const { Cell::new(null_mut()) };
    static MODE_FUNC: Cell<Option<ModeFunc>> = const { Cell::new(None) };
}

/// A window's decoration object, released with its surface.
struct Decoration(*mut Proxy);

impl Drop for Decoration {
    fn drop(&mut self) {
        // SAFETY: made by the manager and owned here alone
        unsafe {
            wl_proxy_marshal(self.0, DECORATION_RELEASE);
            wl_proxy_destroy(self.0);
        }
    }
}

/// False when the compositor is not KWin. `func` hears whether KWin draws a window's frame,
/// each time KWin says so.
pub fn init(display: &gdk::Display, func: ModeFunc) -> bool {
    let Some(display) = display.downcast_ref::<WaylandDisplay>() else {
        return false;
    };
    if !display.query_registry(MANAGER_NAME) {
        return false;
    }
    let mut manager: *mut Proxy = null_mut();
    // SAFETY: GTK's live connection. The registry and the queue do not outlive this block, and
    // `manager` outlives the round trip that writes to it.
    unsafe {
        let display =
            gdk_wayland::ffi::gdk_wayland_display_get_wl_display(display.to_glib_none().0)
                .cast::<Proxy>();
        // A private queue for the round trip, so GTK's events are not dispatched from here
        let queue = wl_display_create_queue(display);
        let wrapper = wl_proxy_create_wrapper(display);
        wl_proxy_set_queue(wrapper, queue);
        let registry = wl_proxy_marshal_constructor(
            wrapper,
            DISPLAY_GET_REGISTRY,
            &raw const wl_registry_interface,
            null_mut::<c_void>(),
        );
        wl_proxy_wrapper_destroy(wrapper);
        wl_proxy_add_listener(
            registry,
            (&raw const REGISTRY_LISTENER).cast(),
            (&raw mut manager).cast(),
        );
        wl_display_roundtrip_queue(display, queue);
        wl_proxy_destroy(registry);
        // GTK dispatches the default queue, so KWin's answers arrive on the main loop
        if !manager.is_null() {
            wl_proxy_set_queue(manager, null_mut());
        }
        wl_event_queue_destroy(queue);
    }
    MANAGER_PROXY.set(manager);
    MODE_FUNC.set(Some(func));
    !manager.is_null()
}

/// Asks KWin to frame the window. For every map: hiding a window drops its role.
pub fn request(window: &gtk::Window) {
    let manager = MANAGER_PROXY.get();
    let Some(surface) = window.surface().and_downcast::<WaylandToplevel>() else {
        return;
    };
    let Some(wl_surface) = surface.wl_surface_raw().filter(|_| !manager.is_null()) else {
        return;
    };
    // SAFETY: the key only ever holds a Decoration, which lives as long as its surface. So the
    // listener's surface pointer is good for as long as it can be called.
    unsafe {
        if surface.data::<Decoration>(DECORATION_KEY).is_none() {
            let decoration = wl_proxy_marshal_constructor(
                manager,
                MANAGER_CREATE,
                &raw const DECORATION,
                null_mut::<c_void>(),
                wl_surface.as_ptr(),
            );
            wl_proxy_add_listener(
                decoration,
                (&raw const DECORATION_LISTENER).cast(),
                surface.as_ptr().cast(),
            );
            surface.set_data(DECORATION_KEY, Decoration(decoration));
        }
        if let Some(decoration) = surface.data::<Decoration>(DECORATION_KEY) {
            wl_proxy_marshal(decoration.as_ref().0, DECORATION_REQUEST_MODE, MODE_SERVER);
        }
    }

    if window.application().is_none()
        && let Some(id) = gio::Application::default().and_then(|app| app.application_id())
    {
        surface.set_application_id(&id);
    }
}

unsafe extern "C" fn on_global(
    manager: *mut c_void,
    registry: *mut Proxy,
    name: u32,
    interface: *const c_char,
    _version: u32,
) {
    // SAFETY: `manager` is the variable init passed, `interface` a string of libwayland's
    unsafe {
        let manager = manager.cast::<*mut Proxy>();
        if (*manager).is_null() && CStr::from_ptr(interface).to_bytes() == MANAGER_NAME.as_bytes() {
            let version = 1u32;
            *manager = wl_proxy_marshal_constructor_versioned(
                registry,
                REGISTRY_BIND,
                &raw const MANAGER,
                version,
                name,
                interface,
                version,
                null_mut::<c_void>(),
            );
        }
    }
}

unsafe extern "C" fn on_global_remove(_: *mut c_void, _: *mut Proxy, _: u32) {}

unsafe extern "C" fn on_mode(surface: *mut c_void, _: *mut Proxy, mode: u32) {
    // SAFETY: the surface owns the decoration this comes from
    let surface: gdk::Surface =
        unsafe { gtk::glib::translate::from_glib_none(surface.cast::<gdk::ffi::GdkSurface>()) };
    if let Some(window) = gtk::Native::for_surface(&surface).and_downcast::<gtk::Window>()
        && let Some(func) = MODE_FUNC.get()
    {
        func(&window, mode == MODE_SERVER);
    }
}
