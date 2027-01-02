//! A sandboxed app's $XDG_RUNTIME_DIR, shared by its running instances as flatpak shares
//! $XDG_RUNTIME_DIR/.flatpak/<id>/xdg-run. Single-instance apps keep their socket there: VS
//! Code's second launch hands off through vscode-<hash>-main.sock instead of starting a
//! second editor on the profile.
//!
//! Unlike flatpak's, it starts empty whenever no instance runs, as the per-launch tmpfs it
//! replaces did. A fresh pid namespace hands out the same pids again, so a pid file left by
//! an earlier launch would look alive.
//!
//! Layout: $XDG_RUNTIME_DIR/app-manager/run/<16 hex of sha256(app id)>/ with `holders` and
//! `xdg-run`. Every launch holds a shared lock on `holders` while it runs; one that gets an
//! exclusive lock is alone and empties `xdg-run`.

use std::ffi::{CStr, CString};

use crate::app_paths;
use crate::sandbox_mount::{open, set_lock};
use crate::util::{self, build_filename};
use crate::warning;

pub struct SandboxRuntimeDir {
    pub path: String,
    root: String,
    ref_fd: i32,
}

impl SandboxRuntimeDir {
    /// Takes a reference on the app's runtime dir, emptied first when no other launch holds
    /// one. None when it cannot be set up; the launch then keeps a private runtime dir.
    pub fn acquire(app_id: &str) -> Option<Self> {
        let id = util::non_blank(Some(app_id))?;
        let root = build_filename(&[
            &app_paths::sandbox_runtime_dir(),
            "run",
            &util::sha256(id.as_bytes())[..16],
        ]);
        if util::mkdir_with_parents(&root, 0o700) != 0 {
            warning!("Sandbox: cannot create {root}: {}", util::errno_text());
            return None;
        }
        let ref_fd = open(
            &build_filename(&[&root, "holders"]),
            libc::O_CREAT | libc::O_RDWR,
        );
        if ref_fd < 0 {
            warning!(
                "Sandbox: cannot open {root}/holders: {}",
                util::errno_text()
            );
            return None;
        }
        let mut dir = SandboxRuntimeDir {
            path: build_filename(&[&root, "xdg-run"]),
            root,
            ref_fd,
        };
        if set_lock(ref_fd, libc::F_WRLCK, false) {
            remove_tree(&dir.root, c"xdg-run");
            // A conversion, so no other launch can slip in between.
            set_lock(ref_fd, libc::F_RDLCK, false);
        } else if !set_lock(ref_fd, libc::F_RDLCK, true) {
            warning!(
                "Sandbox: cannot lock {}/holders: {}",
                dir.root,
                util::errno_text()
            );
            dir.release();
            return None;
        }
        if util::mkdir_with_parents(&dir.path, 0o700) != 0 {
            warning!(
                "Sandbox: cannot create {}: {}",
                dir.path,
                util::errno_text()
            );
            dir.release();
            return None;
        }
        Some(dir)
    }

    /// Drops this launch's reference and empties the directory if it was the last one. Safe
    /// to call more than once.
    pub fn release(&mut self) {
        if self.ref_fd < 0 {
            return;
        }
        // Our own shared lock would grant the exclusive one for free.
        set_lock(self.ref_fd, libc::F_UNLCK, false);
        if set_lock(self.ref_fd, libc::F_WRLCK, false) {
            remove_tree(&self.root, c"xdg-run");
        }
        util::close_fd(&mut self.ref_fd);
    }
}

// The app wrote this tree, so no step follows a link: each opens relative to its parent and
// never follows the last component.
fn remove_tree(parent: &str, name: &CStr) {
    let mut fd = open(parent, libc::O_RDONLY | libc::O_DIRECTORY);
    if fd >= 0 {
        remove_at(fd, name);
        util::close_fd(&mut fd);
    }
}

fn remove_at(parent: i32, name: &CStr) {
    // SAFETY: the DIR owns fd from fdopendir on, and names are copied before the next read.
    unsafe {
        // Linux refuses a directory with EISDIR; anything else, a link included, is gone.
        if libc::unlinkat(parent, name.as_ptr(), 0) == 0 || util::errno() != libc::EISDIR {
            return;
        }
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let mut fd = libc::openat(parent, name.as_ptr(), flags);
        if fd < 0 {
            return;
        }
        let dir = libc::fdopendir(fd);
        if dir.is_null() {
            util::close_fd(&mut fd);
            return;
        }
        let mut names: Vec<CString> = Vec::new();
        loop {
            let entry = libc::readdir(dir);
            if entry.is_null() {
                break;
            }
            let child = CStr::from_ptr((*entry).d_name.as_ptr());
            if child != c"." && child != c".." {
                names.push(child.to_owned());
            }
        }
        for child in names {
            remove_at(fd, &child);
        }
        libc::closedir(dir);
        libc::unlinkat(parent, name.as_ptr(), libc::AT_REMOVEDIR);
    }
}

impl Drop for SandboxRuntimeDir {
    fn drop(&mut self) {
        self.release();
    }
}
