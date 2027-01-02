//! GSettings for a sandbox behind the filtered bus. dconf writes go over D-Bus to
//! ca.desrt.dconf, which the proxy refuses, and GLib then reverts the value: preferences
//! never stick and a window size bound to a key snaps back. So the sandbox uses GLib's
//! keyfile backend in its private home, seeded from the host's dconf on every launch.
//! GLib's own read-only defaults layer would fit better, but its path is fixed at
//! /etc/glib-2.0/settings and /etc is the host's, read-only.

use std::ffi::CStr;

use gio::prelude::*;
use glib::{KeyFile, KeyFileFlags, Variant, VariantTy};

use crate::keyfile;
use crate::spawn;
use crate::util;
use crate::{debug, warning};

const KEYFILE: &CStr = c"keyfile";
// The host values the last seed wrote, to tell them from the app's own writes.
const SEED: &CStr = c"host-seed";

pub fn seed(home: &str) {
    // `dconf dump` prints the format the keyfile backend reads.
    let argv = ["dconf", "dump", "/"];
    let dump = match spawn::spawn_sync(None, &argv, None, glib::SpawnFlags::SEARCH_PATH) {
        Ok(output) if output.status == 0 => output.stdout,
        Ok(output) => {
            debug!(
                "Sandbox: dconf dump failed ({}), settings not seeded",
                output.status
            );
            return;
        }
        Err(e) => {
            debug!(
                "Sandbox: no host dconf to seed settings from: {}",
                e.message()
            );
            return;
        }
    };
    match apply(home, &dump) {
        Ok(true) => {}
        Ok(false) => {
            warning!(
                "Sandbox: cannot seed settings under {home}: {}",
                util::errno_text()
            );
        }
        Err(e) => warning!("Sandbox: unreadable dconf dump: {}", e.message()),
    }
}

// Settings portal keys GTK 4 reads on Wayland, with their settings.ini names. Only settings
// every GTK 4 knows, since an unknown key warns on each start. gtk-font-rendering (GTK
// 4.16) is the exception: without "manual" GTK ignores the font settings that
// gtk_settings_ini () converts below. The input method is left out: the host's may be
// unreachable from inside.
const WM: &str = "org.gnome.desktop.wm.preferences";
const INTERFACE: &str = "org.gnome.desktop.interface";
const MOUSE: &str = "org.gnome.desktop.peripherals.mouse";
const SOUND: &str = "org.gnome.desktop.sound";
const PRIVACY: &str = "org.gnome.desktop.privacy";
const GTK_KEYS: [(&str, &str, &str); 25] = [
    (WM, "button-layout", "gtk-decoration-layout"),
    (
        WM,
        "action-double-click-titlebar",
        "gtk-titlebar-double-click",
    ),
    (
        WM,
        "action-middle-click-titlebar",
        "gtk-titlebar-middle-click",
    ),
    (
        WM,
        "action-right-click-titlebar",
        "gtk-titlebar-right-click",
    ),
    (INTERFACE, "gtk-theme", "gtk-theme-name"),
    (INTERFACE, "icon-theme", "gtk-icon-theme-name"),
    (INTERFACE, "cursor-theme", "gtk-cursor-theme-name"),
    (INTERFACE, "cursor-size", "gtk-cursor-theme-size"),
    (INTERFACE, "font-name", "gtk-font-name"),
    (INTERFACE, "font-rendering", "gtk-font-rendering"),
    (INTERFACE, "text-scaling-factor", "gtk-xft-dpi"),
    (INTERFACE, "cursor-blink", "gtk-cursor-blink"),
    (INTERFACE, "cursor-blink-time", "gtk-cursor-blink-time"),
    (
        INTERFACE,
        "cursor-blink-timeout",
        "gtk-cursor-blink-timeout",
    ),
    (INTERFACE, "enable-animations", "gtk-enable-animations"),
    (
        INTERFACE,
        "gtk-enable-primary-paste",
        "gtk-enable-primary-paste",
    ),
    (INTERFACE, "overlay-scrolling", "gtk-overlay-scrolling"),
    (MOUSE, "double-click", "gtk-double-click-time"),
    (MOUSE, "drag-threshold", "gtk-dnd-drag-threshold"),
    (SOUND, "theme-name", "gtk-sound-theme-name"),
    (SOUND, "event-sounds", "gtk-enable-event-sounds"),
    (
        SOUND,
        "input-feedback-sounds",
        "gtk-enable-input-feedback-sounds",
    ),
    (PRIVACY, "recent-files-max-age", "gtk-recent-files-max-age"),
    (PRIVACY, "remember-recent-files", "gtk-recent-files-enabled"),
    (
        "org.gnome.desktop.a11y",
        "always-show-text-caret",
        "gtk-keynav-use-caret",
    ),
];

/// GTK 4 on Wayland takes these settings only from the Settings portal, and uses the portal
/// only after reading its version property, which only sandbox_portal answers. A launch
/// without it (no session bus proxy) falls back to built-in defaults: window buttons on the
/// right, the default icon theme, "Sans 10". So the host portal's values also go in as a
/// settings.ini, read at startup: there later changes reach the app on its next launch.
pub fn host_gtk_settings() -> Option<String> {
    let reply = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).and_then(|bus| {
        bus.call_sync(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "ReadAll",
            Some(&(vec!["org.gnome.desktop.*"],).to_variant()),
            VariantTy::new("(a{sa{sv}})").ok(),
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        )
    });
    match reply {
        Ok(reply) => gtk_settings_ini(&reply.child_value(0)),
        Err(e) => {
            debug!(
                "Sandbox: no host Settings portal for GTK settings: {}",
                e.message()
            );
            None
        }
    }
}

/// A portal ReadAll result as GTK 4 settings.ini contents, None if empty.
pub fn gtk_settings_ini(namespaces: &Variant) -> Option<String> {
    const GROUP: &str = "Settings";
    let ini = KeyFile::new();
    let lookup = |namespace: &str, key: &str| {
        util::variant_lookup(&util::variant_lookup(namespaces, namespace)?, key)
    };
    for (namespace, key, name) in GTK_KEYS {
        let Some(value) = lookup(namespace, key) else {
            continue;
        };
        if let Some(value) = value.str() {
            ini.set_string(GROUP, name, value);
        } else if let Some(value) = value.get::<i32>() {
            ini.set_integer(GROUP, name, value);
        } else if let Some(value) = value.get::<bool>() {
            ini.set_boolean(GROUP, name, value);
        } else if let Some(value) = value.get::<f64>() {
            // text-scaling-factor: Xft counts 1/1024ths of a 96 dpi inch.
            ini.set_integer(GROUP, name, (value * 96.0 * 1024.0) as i32);
        }
    }
    // Hinting, antialiasing and subpixel order, converted as GTK 4 converts them from the
    // portal (gdk/wayland/gdksettings-wayland.c).
    let font = |key: &str| lookup(INTERFACE, key).and_then(|value| value.get::<String>());
    if let Some(hinting) = font("font-hinting") {
        ini.set_integer(GROUP, "gtk-xft-hinting", i32::from(hinting != "none"));
        ini.set_string(GROUP, "gtk-xft-hintstyle", &format!("hint{hinting}"));
    }
    if let Some(mode) = font("font-antialiasing") {
        let order = if mode == "rgba" {
            font("font-rgba-order").unwrap_or_else(|| "rgb".into())
        } else {
            "none".into()
        };
        ini.set_integer(GROUP, "gtk-xft-antialias", i32::from(mode != "none"));
        ini.set_string(GROUP, "gtk-xft-rgba", &order);
    }
    ini.has_group(GROUP).then(|| ini.to_data().to_string())
}

/// False with errno set when the files cannot be written.
pub fn apply(home: &str, host: &str) -> Result<bool, glib::Error> {
    let mut dir = open_settings_dir(home);
    if dir < 0 {
        return Ok(false);
    }
    let merged = merge(&read_at(dir, KEYFILE), &read_at(dir, SEED), host);
    let written = merged.map(|merged| write_at(dir, KEYFILE, &merged) && write_at(dir, SEED, host));
    let errno = util::errno();
    util::close_fd(&mut dir);
    unsafe { *libc::__errno_location() = errno };
    written
}

/// The host's values, except for keys the app wrote since the last seed (absent from it, or
/// different), which are kept.
pub fn merge(current: &str, previous: &str, host: &str) -> Result<String, glib::Error> {
    let result = keyfile::parse(host, KeyFileFlags::NONE)?;
    let app = keyfile::parse(current, KeyFileFlags::NONE).unwrap_or_default();
    let seeded = keyfile::parse(previous, KeyFileFlags::NONE).unwrap_or_default();
    for group in keyfile::groups(&app) {
        for key in keyfile::keys(&app, &group) {
            let value = keyfile::value(&app, &group, &key);
            if let Some(value) = &value
                && keyfile::value(&seeded, &group, &key).as_ref() != Some(value)
            {
                result.set_value(&group, &key, value);
            }
        }
    }
    Ok(result.to_data().to_string())
}

// The home is app-writable: anchor every step to a directory fd and refuse symlinks, so a
// planted link cannot redirect this host-side write.
fn open_settings_dir(home: &str) -> i32 {
    const FLAGS: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    unsafe {
        let mut dir = libc::open(util::cstr(home).as_ptr(), FLAGS);
        for part in [c".config", c"glib-2.0", c"settings"] {
            if dir < 0 {
                break;
            }
            if libc::mkdirat(dir, part.as_ptr(), 0o700) != 0 && util::errno() != libc::EEXIST {
                util::close_fd(&mut dir);
                return -1;
            }
            let next = libc::openat(dir, part.as_ptr(), FLAGS);
            util::close_fd(&mut dir);
            dir = next;
        }
        dir
    }
}

fn read_at(dir: i32, name: &CStr) -> String {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    const FLAGS: i32 = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let fd = unsafe { libc::openat(dir, name.as_ptr(), FLAGS) };
    if fd < 0 {
        return String::new();
    }
    // SAFETY: just opened, nobody else owns it
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut data = Vec::new();
    if file.metadata().is_ok_and(|info| info.is_file()) {
        let _ = file.read_to_end(&mut data);
    }
    util::text(&data)
}

// A fresh file renamed into place: a running instance never reads half of it.
fn write_at(dir: i32, name: &CStr, data: &str) -> bool {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    const FLAGS: i32 =
        libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let tmp = util::cstr(&format!(".{}.new", name.to_string_lossy()));
    unsafe {
        libc::unlinkat(dir, tmp.as_ptr(), 0);
        let fd = libc::openat(dir, tmp.as_ptr(), FLAGS, 0o600);
        if fd < 0 {
            return false;
        }
        let mut file = std::fs::File::from_raw_fd(fd);
        let written = file.write_all(data.as_bytes()).is_ok();
        drop(file);
        written && libc::renameat(dir, tmp.as_ptr(), dir, name.as_ptr()) == 0
    }
}
