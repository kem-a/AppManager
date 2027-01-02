//! One installer window per file, across processes: a lock file with the process id.

use std::cell::Cell;

use app_manager_core::{debug, util, warning};
use gtk::glib;
use gtk::prelude::*;

pub struct WindowLock {
    path: String,
}

impl WindowLock {
    /// None while a window for this file is open.
    pub fn acquire(file: &str) -> Option<Self> {
        let runtime_dir = glib::user_runtime_dir().to_string_lossy().into_owned();
        let dir = util::build_filename(&[&runtime_dir, "app-manager-locks"]);
        util::mkdir_with_parents(&dir, 0o755);
        let name = util::checksum(glib::ChecksumType::Md5, file.as_bytes());
        let path = util::build_filename(&[&dir, &format!("drop-window-{name}.lock")]);
        let owner = std::fs::read_to_string(&path).unwrap_or_default();
        if let Ok(pid) = util::strip(&owner).parse::<libc::pid_t>() {
            // SAFETY: signal 0 only asks whether the process exists.
            if pid > 0 && unsafe { libc::kill(pid, 0) } == 0 {
                return None;
            }
            debug!("Stale lock file found for {file} (pid {pid} is dead), taking over");
        }
        match std::fs::write(&path, std::process::id().to_string()) {
            Ok(()) => Some(WindowLock { path }),
            Err(e) => {
                warning!("Failed to create lock file {path}: {e}");
                None
            }
        }
    }

    /// Holds the lock until the window closes.
    pub fn release_with(self, window: &impl IsA<gtk::Window>) {
        let lock = Cell::new(Some(self));
        window.connect_close_request(move |_| {
            drop(lock.take());
            glib::Propagation::Proceed
        });
    }
}

impl Drop for WindowLock {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_file(&self.path) {
            debug!("Failed to delete lock file {}: {e}", self.path);
        }
    }
}
