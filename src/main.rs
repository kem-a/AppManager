use std::ffi::{CStr, OsStr, OsString};
use std::process::ExitCode;

use app_manager_core::app_constants::SANDBOX_RUN_VERB;
use app_manager_core::{i18n, sandbox_launcher, util, warning};

fn set_env(name: &str, value: impl AsRef<OsStr>) {
    // SAFETY: called before the first thread is started.
    unsafe { std::env::set_var(name, value) };
}

fn unset_env(name: &str) {
    // SAFETY: as set_env ().
    unsafe { std::env::remove_var(name) };
}

/// The AppImage runtime redirects $HOME / $XDG_CONFIG_HOME when a .home / .config folder exists
/// next to the AppImage ("portable mode"). AppManager cannot function that way: all of its state
/// (GSettings, the installation registry, desktop entries) lives under the real $HOME, so a
/// redirected HOME makes it lose track of itself and re-prompt for self-install in an endless loop
/// (issue #140). Undo the redirection before GLib caches any user directory.
fn neutralize_portable_dirs() {
    // Prefer the HOST_ variables (exported by the uruntime/sharun hooks with the exact
    // pre-redirection value).
    let host_value = |name: &str, redirected: &str| {
        util::getenv(name).filter(|v| !util::strip(v).is_empty() && v != redirected)
    };
    let Some(appimage) = util::getenv("APPIMAGE").filter(|path| !util::strip(path).is_empty())
    else {
        return; // not running as an AppImage
    };

    let home = format!("{appimage}.home");
    if util::getenv("HOME").as_ref() == Some(&home) {
        if let Some(host_home) = host_value("HOST_HOME", &home) {
            set_env("HOME", &host_home);
            warning!(
                "Portable .home redirection detected and neutralized; HOME restored to {host_home}"
            );
        } else if let Some(dir) = passwd_home() {
            // Builds using the standard type-2 runtime export no HOST_* variables.
            set_env("HOME", &dir);
            warning!("Portable .home redirection detected and neutralized; HOME reset to {dir}");
        }
    }

    let config = format!("{appimage}.config");
    if util::getenv("XDG_CONFIG_HOME").as_ref() == Some(&config) {
        match host_value("HOST_XDG_CONFIG_HOME", &config) {
            Some(host_config) => set_env("XDG_CONFIG_HOME", host_config),
            None => unset_env("XDG_CONFIG_HOME"),
        }
        warning!("Portable .config redirection detected and neutralized");
    }
}

fn passwd_home() -> Option<String> {
    // SAFETY: read at once, before anything else asks the passwd database.
    let dir = unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() || (*entry).pw_dir.is_null() {
            return None;
        }
        CStr::from_ptr((*entry).pw_dir)
            .to_string_lossy()
            .into_owned()
    };
    (!dir.is_empty()).then_some(dir)
}

fn main() -> ExitCode {
    neutralize_portable_dirs();

    // Initialize translations before anything else
    i18n::i18n_init();

    let args: Vec<OsString> = std::env::args_os().collect();
    // The sandbox launcher must be handled before GApplication exists. AppManager registers as a
    // single instance, so going through the normal command-line path would forward these arguments
    // to the already-running GUI and let this process exit at once, leaving the sandboxed app with
    // no parent process to be bound to.
    if args.get(1).is_some_and(|verb| verb == SANDBOX_RUN_VERB) {
        return exit_code(sandbox_launcher::run(&args[2..]));
    }

    // If DBUS_SESSION_BUS_ADDRESS names a unix socket that doesn't exist, unset it so
    // GLib.Application skips DBus registration gracefully instead of failing. Happens on minimal
    // desktops where the env var is set by a display manager but no session bus is actually
    // running.
    if let Some(address) = util::getenv("DBUS_SESSION_BUS_ADDRESS")
        && let Some(path) = address.strip_prefix("unix:path=").filter(|_| !address.contains(';'))
        // Only the path: "unix:path=/run/x,guid=..." is a valid address too.
        && !util::exists(path.split(',').next().unwrap_or_default())
    {
        unset_env("DBUS_SESSION_BUS_ADDRESS");
    }

    exit_code(app_manager::run())
}

fn exit_code(status: i32) -> ExitCode {
    ExitCode::from(status as u8)
}
