//! Shared by the test drivers: a runner that speaks GLib's test protocol (`-l`, `-p <path>`, TAP output),
//! and the fixtures' small file helpers.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;

use app_manager_core::installation_record::InstallationRecord;
use app_manager_core::util;

/// What the cases use.
pub mod prelude {
    pub use std::sync::Arc;

    pub use serde_json::{Value, json};

    pub use app_manager_core::app_constants::*;
    pub use app_manager_core::apphub_policy::AppHubPolicy;
    pub use app_manager_core::appstream_identity::AppStreamIdentity;
    pub use app_manager_core::custom_values_store::CustomValuesStore;
    pub use app_manager_core::desktop_entry::DesktopEntry;
    pub use app_manager_core::flathub_permissions::FlathubPermissions;
    pub use app_manager_core::installation_record::*;
    pub use app_manager_core::installation_registry::InstallationRegistry;
    pub use app_manager_core::installer::Installer;
    pub use app_manager_core::sandbox_manifest::SandboxManifest;
    pub use app_manager_core::util;
    pub use app_manager_core::*;

    pub use crate::*;
}

static SKIPPED: Mutex<Option<String>> = Mutex::new(None);

/// Runs the cases whose path is, or lies below, the one after `-p`, and returns the exit status.
/// As with GLib's own runner, an unexpected warning ends the program.
pub fn run(cases: &[(&str, fn())]) -> i32 {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "-l") {
        for (name, _) in cases {
            println!("{name}");
        }
        return 0;
    }
    let wanted: Vec<&String> = args
        .windows(2)
        .filter(|pair| pair[0] == "-p")
        .map(|pair| &pair[1])
        .collect();
    let selected: Vec<_> = cases
        .iter()
        .filter(|(name, _)| {
            wanted.is_empty()
                || wanted.iter().any(|path| {
                    name.strip_prefix(path.as_str())
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                })
        })
        .collect();
    use glib::ffi;
    // SAFETY: plain setter.
    unsafe {
        ffi::g_log_set_always_fatal(
            ffi::G_LOG_FATAL_MASK as u32 | ffi::G_LOG_LEVEL_CRITICAL | ffi::G_LOG_LEVEL_WARNING,
        );
    }
    println!("TAP version 14\n1..{}", selected.len());
    let mut failed = false;
    for (number, (name, case)) in (1..).zip(selected) {
        let passed = catch_unwind(AssertUnwindSafe(case)).is_ok();
        failed |= !passed;
        let skipped = SKIPPED.lock().unwrap().take();
        let note = skipped
            .map(|reason| format!(" # SKIP {reason}"))
            .unwrap_or_default();
        println!(
            "{} {number} {name}{note}",
            if passed { "ok" } else { "not ok" }
        );
    }
    i32::from(failed)
}

pub fn skip(reason: &str) {
    *SKIPPED.lock().unwrap() = Some(reason.to_owned());
}

/// The next warning must match this glob.
pub fn expect_warning(pattern: &str) {
    let pattern = util::cstr(pattern);
    // SAFETY: GLib copies the pattern.
    unsafe {
        glib::ffi::g_test_expect_message(
            std::ptr::null(),
            glib::ffi::G_LOG_LEVEL_WARNING,
            pattern.as_ptr(),
        );
    }
}

pub fn assert_expected_warnings() {
    // SAFETY: the texts only name this place in a failure.
    unsafe {
        glib::ffi::g_test_assert_expected_messages_internal(
            std::ptr::null(),
            c"tests/lib.rs".as_ptr(),
            0,
            c"assert_expected_warnings".as_ptr(),
        );
    }
}

/// A scratch folder with private XDG folders in it, which this process then uses.
pub fn isolate(prefix: &str) -> String {
    let root = make_tmp(prefix);
    for key in [
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_BIN_HOME",
    ] {
        let path = path!(root, key);
        mkdir(&path);
        // SAFETY: called first in main, before any thread starts.
        unsafe { std::env::set_var(key, path) };
    }
    root
}

#[macro_export]
macro_rules! path {
    ($($part:expr),+ $(,)?) => {
        ::app_manager_core::util::build_filename(&[$(::std::convert::AsRef::<str>::as_ref(&$part)),+])
    };
}

pub fn make_tmp(prefix: &str) -> String {
    let dir = glib::mkdtemp(std::env::temp_dir().join(format!("{prefix}-XXXXXX")));
    dir.expect("a scratch folder")
        .to_str()
        .expect("a UTF-8 path")
        .to_owned()
}

pub fn mkdir(path: &str) {
    assert_eq!(util::mkdir_with_parents(path, 0o700), 0, "mkdir {path}");
}

pub fn symlink(target: &str, path: &str) {
    std::os::unix::fs::symlink(target, path).unwrap();
}

pub fn write_text(path: &str, text: impl AsRef<[u8]>) {
    std::fs::write(path, text).unwrap_or_else(|e| panic!("{path}: {e}"));
}

pub fn read_text(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Follows links, so a dangling one does not exist.
pub fn exists(path: &str) -> bool {
    std::path::Path::new(path).exists()
}

/// A list of owned strings.
#[macro_export]
macro_rules! strings {
    ($($item:expr),* $(,)?) => { vec![$(::std::string::ToString::to_string(&$item)),*] };
}

pub fn chmod(path: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

pub fn has(list: &[String], item: &str) -> bool {
    list.iter().any(|entry| entry == item)
}

/// The record as the registry saves and loads it.
pub fn round_trip(record: &InstallationRecord) -> InstallationRecord {
    InstallationRecord::from_json(record.to_json().as_object().unwrap())
}
