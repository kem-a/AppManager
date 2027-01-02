//! A FUSE mount of one AppImage's payload, shared between concurrent launches of the same
//! file and unmounted by whichever launch leaves last.
//!
//! The sandbox cannot simply exec the AppImage: its runtime would need to mount itself from
//! inside, which means FUSE inside a user namespace with no user-ns privileges. So the
//! payload is mounted out here, and only the mounted tree is bound into the sandbox: the
//! same approach flatpak takes with its own deployments, and the reason /dev/fuse never has
//! to be exposed.
//!
//! Mount point: $XDG_RUNTIME_DIR/app-manager/m3/<record>/<generation>/mnt, where <record> is
//! 16 hex of sha256(record id) and <generation> 8 hex of the file's mtime, inode and size.
//! It becomes $APPDIR, so it is kept short: apps put it in socket paths, shebangs and
//! fixed-size buffers.
//!
//! The generation means an upgraded AppImage never collides with a stale mount of the file
//! it replaced. Everything lives under $XDG_RUNTIME_DIR, so a mount orphaned by a killed
//! supervisor disappears with the session.
//!
//! Refcounting uses POSIX record locks, coordinated by a stable per-record guard:
//!
//!   guard    never removed; held exclusively before opening generation state, mounting or
//!            unmounting, so a launch starting up can never interleave with one shutting
//!            down.
//!   holders  each live launch holds a shared lock for its whole lifetime. A departing
//!            launch drops its own, then asks for an exclusive lock: getting it proves
//!            nobody else is left, and only then is the mount torn down.
//!
//! Locks are owned by the kernel, not by a file's contents, so a supervisor killed with
//! SIGKILL releases its reference automatically.

use std::os::unix::fs::MetadataExt;

use crate::app_image_assets::{self, AppImageFormat};
use crate::app_paths;
use crate::spawn;
use crate::util::{self, build_filename};
use crate::{debug, warning};

pub struct SandboxMount {
    /// Where the payload is mounted; this exact path is bound into the sandbox and becomes
    /// $APPDIR, so it must be identical inside and out.
    pub mount_dir: String,
    root: String,
    guard_path: String,
    ref_fd: i32,
}

pub fn open(path: &str, flags: i32) -> i32 {
    unsafe { libc::open(util::cstr(path).as_ptr(), flags | libc::O_CLOEXEC, 0o600) }
}

impl SandboxMount {
    /// Mounts `appimage_path` if it is not mounted already and takes a reference. None when
    /// the payload cannot be identified or no FUSE driver for it is available: the launcher
    /// turns that into a fail-closed refusal.
    pub fn acquire(appimage_path: &str, record_id: &str) -> Option<Self> {
        if !util::is_regular(appimage_path) {
            warning!("Sandbox: {appimage_path} is not a file");
            return None;
        }
        let format = app_image_assets::detect_format(appimage_path);
        let offset = app_image_assets::get_payload_offset(appimage_path);
        let (driver, name) = match format {
            Some(AppImageFormat::Dwarfs) => (app_paths::dwarfs_fuse_path(), "dwarfs"),
            _ => (app_paths::squashfuse_path(), "squashfuse"),
        };
        let (Some(format), Some(offset)) = (format, offset) else {
            warning!("Sandbox: {appimage_path} has no recognizable SquashFS or DwarFS payload");
            return None;
        };
        let Some(driver) = driver else {
            warning!("Sandbox: no {name} FUSE driver found");
            return None;
        };
        let Ok(info) = std::fs::metadata(appimage_path) else {
            warning!("Sandbox: cannot stat {appimage_path}");
            return None;
        };

        // Versioned layout prevents old supervisors from sharing this lock protocol.
        let record_root = build_filename(&[
            &app_paths::sandbox_runtime_dir(),
            "m3",
            &util::sha256(record_id.as_bytes())[..16],
        ]);
        let generation = format!("{}-{}-{}", info.mtime(), info.ino(), info.size());
        let root = build_filename(&[&record_root, &util::sha256(generation.as_bytes())[..8]]);
        let mut mount = SandboxMount {
            mount_dir: build_filename(&[&root, "mnt"]),
            guard_path: build_filename(&[&record_root, "guard"]),
            root,
            ref_fd: -1,
        };
        if util::mkdir_with_parents(&record_root, 0o700) != 0 {
            warning!(
                "Sandbox: cannot create mount state {record_root}: {}",
                util::errno_text()
            );
            return None;
        }
        let mut guard = open_guard(&mount.guard_path, true)?;
        cleanup_stale_generations(&record_root, &mount.root);
        // Left alone, a dead mount fails this and every later launch until reboot.
        if is_dead_mount(&mount.mount_dir) {
            unmount(&mount.mount_dir);
        }
        let ok = mount.take_reference()
            && (is_mounted(&mount.mount_dir, &mount.root)
                || mount_payload(&driver, format, appimage_path, &mount.mount_dir, offset));
        if !ok {
            warning!("Sandbox: could not acquire mount state in {}", mount.root);
            if mount.ref_fd >= 0 {
                set_lock(mount.ref_fd, libc::F_UNLCK, false);
                if set_lock(mount.ref_fd, libc::F_WRLCK, false) {
                    cleanup_generation(&mount.root);
                }
                util::close_fd(&mut mount.ref_fd);
            } else if !is_mounted(&mount.mount_dir, &mount.root) {
                // Nothing has opened generation state while we hold the guard.
                remove_empty_generation(&mount.root);
            }
        }
        util::close_fd(&mut guard);
        ok.then_some(mount)
    }

    fn take_reference(&mut self) -> bool {
        if util::mkdir_with_parents(&self.mount_dir, 0o700) != 0 {
            return false;
        }
        let holders = build_filename(&[&self.root, "holders"]);
        self.ref_fd = open(&holders, libc::O_CREAT | libc::O_RDWR);
        self.ref_fd >= 0 && set_lock(self.ref_fd, libc::F_RDLCK, true)
    }

    /// Drops this launch's reference and unmounts if it was the last one. Safe to call more
    /// than once.
    pub fn release(&mut self) {
        if self.ref_fd < 0 {
            return;
        }
        let Some(mut guard) = open_guard(&self.guard_path, false) else {
            util::close_fd(&mut self.ref_fd);
            return;
        };
        // Give up our own reference first: a process holding a shared lock is granted an
        // exclusive one for free, so the test below would always pass.
        set_lock(self.ref_fd, libc::F_UNLCK, false);
        if set_lock(self.ref_fd, libc::F_WRLCK, false) {
            cleanup_generation(&self.root);
        } else {
            debug!(
                "Sandbox: {} still in use, leaving it mounted",
                self.mount_dir
            );
        }
        util::close_fd(&mut self.ref_fd);
        util::close_fd(&mut guard);
    }
}

fn open_guard(path: &str, create: bool) -> Option<i32> {
    let mut fd = open(path, libc::O_RDWR | if create { libc::O_CREAT } else { 0 });
    if fd >= 0 && set_lock(fd, libc::F_WRLCK, true) {
        return Some(fd);
    }
    warning!(
        "Sandbox: cannot lock mount guard {path}: {}",
        util::errno_text()
    );
    util::close_fd(&mut fd);
    None
}

// Called only with the stable guard and exclusive holder lock. Never recurse into a
// payload: a busy or unexpectedly nonempty mount is left intact.
fn cleanup_generation(root: &str) {
    let mount_dir = build_filename(&[root, "mnt"]);
    if is_mounted(&mount_dir, root) && !unmount(&mount_dir) {
        return;
    }
    if !is_mounted(&mount_dir, root) {
        remove_empty_generation(root);
    }
}

fn remove_empty_generation(root: &str) {
    if util::rmdir(&build_filename(&[root, "mnt"])) != 0 && util::errno() != libc::ENOENT {
        return;
    }
    util::remove(&build_filename(&[root, "holders"]));
    util::rmdir(root);
}

fn cleanup_stale_generations(record_root: &str, current: &str) {
    let Ok(entries) = std::fs::read_dir(record_root) else {
        return;
    };
    let stale = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| build_filename(&[record_root, &entry.file_name().to_string_lossy()]))
        .filter(|root| root != current)
        .take(16);
    for root in stale {
        let mut fd = open(&build_filename(&[&root, "holders"]), libc::O_RDWR);
        if fd >= 0 {
            if set_lock(fd, libc::F_WRLCK, false) {
                cleanup_generation(&root);
            }
            util::close_fd(&mut fd);
        } else if util::errno() == libc::ENOENT
            && !is_mounted(&build_filename(&[&root, "mnt"]), &root)
        {
            remove_empty_generation(&root);
        }
    }
}

/// A mount point has a different device number from the directory containing it. Cheaper and
/// less brittle than parsing /proc/self/mountinfo, and it cannot be fooled by a path that
/// merely looks similar.
fn is_mounted(mount_dir: &str, parent: &str) -> bool {
    match (std::fs::metadata(mount_dir), std::fs::metadata(parent)) {
        (Ok(inner), Ok(outer)) => inner.dev() != outer.dev(),
        _ => is_dead_mount(mount_dir),
    }
}

// A FUSE daemon killed without unmounting (logout stops the whole app scope) leaves a mount
// point whose stat fails with ENOTCONN.
fn is_dead_mount(mount_dir: &str) -> bool {
    std::fs::metadata(mount_dir).is_err_and(|e| e.raw_os_error() == Some(libc::ENOTCONN))
}

fn mount_payload(
    driver: &str,
    format: AppImageFormat,
    appimage_path: &str,
    mount_dir: &str,
    offset: i64,
) -> bool {
    // Both drivers take the payload offset the same way, and both daemonize on success, so
    // a zero exit status means the filesystem is up.
    // dwarfs: the default 512M block cache thrashes on big apps (WPS Office takes 12-20s to
    // its window instead of 6.5s) and is never released. uruntime's values: a larger cache,
    // emptied of blocks idle for 10s.
    let options = match format {
        AppImageFormat::Dwarfs => format!(
            "offset={offset},cachesize=1536M,tidy_strategy=time,tidy_interval=2s,tidy_max_age=10s"
        ),
        AppImageFormat::Squashfs => format!("offset={offset}"),
    };
    let argv = match format {
        AppImageFormat::Dwarfs => [driver, appimage_path, mount_dir, "-o", &options],
        AppImageFormat::Squashfs => [driver, "-o", &options, appimage_path, mount_dir],
    };
    let name = util::basename(driver);
    match spawn::spawn_sync(None, &argv, None, glib::SpawnFlags::SEARCH_PATH) {
        Ok(output) if output.status != 0 => {
            let reason = util::non_blank(Some(&output.stderr))
                .unwrap_or_else(|| util::strip(&output.stdout));
            warning!("Sandbox: {name} failed to mount {appimage_path}: {reason}");
            return false;
        }
        Ok(_) => {}
        Err(e) => {
            warning!("Sandbox: cannot run {driver}: {}", e.message());
            return false;
        }
    }
    // A driver can exit 0 and still not have mounted anything (an unsupported compression,
    // say), which would hand the app an empty $APPDIR.
    if !is_mounted(mount_dir, &util::dirname(mount_dir)) {
        warning!("Sandbox: {name} reported success but {mount_dir} is not a mount point");
        return false;
    }
    true
}

fn unmount(mount_dir: &str) -> bool {
    // fusermount3 for libfuse3 (what current squashfuse and dwarfs link), fusermount as the
    // fallback for older installations.
    for tool in ["fusermount3", "fusermount"] {
        let Some(path) = util::find_program(tool) else {
            continue;
        };
        let argv = [path.as_str(), "-u", mount_dir];
        match spawn::spawn_sync(None, &argv, None, glib::SpawnFlags::SEARCH_PATH) {
            Ok(output) if output.status == 0 => {
                debug!("Sandbox: unmounted {mount_dir}");
                return !is_mounted(mount_dir, &util::dirname(mount_dir));
            }
            Ok(output) => {
                // EBUSY here means something outside our refcount is using the mount.
                // Leaving it is harmless: it is in $XDG_RUNTIME_DIR.
                let reason = util::strip(&output.stderr);
                debug!("Sandbox: {tool} -u {mount_dir} failed: {reason}");
                return false;
            }
            Err(e) => debug!("Sandbox: cannot run {tool}: {}", e.message()),
        }
    }
    debug!("Sandbox: no fusermount available, leaving {mount_dir} mounted");
    false
}

/// Places or removes a whole-file POSIX record lock. `blocking` waits for a conflicting
/// holder; otherwise a conflict returns false immediately.
pub fn set_lock(fd: i32, kind: i32, blocking: bool) -> bool {
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = kind as _;
    lock.l_whence = libc::SEEK_SET as _;
    let command = if blocking {
        libc::F_SETLKW
    } else {
        libc::F_SETLK
    };
    // l_start 0 and l_len 0: to end of file, which is the whole file
    while unsafe { libc::fcntl(fd, command, &lock) } != 0 {
        if util::errno() != libc::EINTR {
            return false;
        }
    }
    true
}

impl Drop for SandboxMount {
    fn drop(&mut self) {
        self.release();
    }
}
