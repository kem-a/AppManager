//! Every path and helper binary lookup.

use gio::prelude::*;

use crate::app_constants::*;
use crate::file_utils;
use crate::util::{self, build_filename};
use crate::warning;

/// The AppImage path when running as an AppImage.
pub fn appimage_path() -> Option<String> {
    util::getenv("APPIMAGE").filter(|path| !util::strip(path).is_empty())
}

pub fn is_running_as_appimage() -> bool {
    appimage_path().is_some()
}

fn made(path: String, mode: i32) -> String {
    util::mkdir_with_parents(&path, mode);
    path
}

pub fn data_dir() -> String {
    made(
        build_filename(&[&util::user_data_dir(), DATA_DIRNAME]),
        0o755,
    )
}

pub fn registry_file() -> String {
    build_filename(&[&data_dir(), REGISTRY_FILENAME])
}

pub fn custom_values_file() -> String {
    build_filename(&[&data_dir(), CUSTOM_VALUES_FILENAME])
}

pub fn updates_log_file() -> String {
    build_filename(&[&data_dir(), UPDATES_LOG_FILENAME])
}

pub fn staged_updates_file() -> String {
    build_filename(&[&data_dir(), STAGED_UPDATES_FILENAME])
}

/// ~/Applications, used while no custom folder is set.
pub fn default_applications_dir() -> String {
    build_filename(&[&util::home_dir(), APPLICATIONS_DIRNAME])
}

/// The custom folder from GSettings, else ~/Applications. Not created here: see
/// ensure_applications_dir.
pub fn applications_dir() -> String {
    let custom = gio::Settings::new(APPLICATION_ID).string("applications-dir");
    match util::strip(&custom) {
        "" => default_applications_dir(),
        custom => custom.to_owned(),
    }
}

pub fn ensure_applications_dir() -> String {
    made(applications_dir(), 0o755)
}

/// Whether `path` is the applications folder or anything below it. Installs from there
/// are refused (accidental re-drags of installed AppImages).
pub fn is_inside_applications_dir(path: &str) -> bool {
    // Resolved on both sides: the install folder may be reached through a link.
    let source = gio::File::for_path(util::resolve(path));
    let apps = gio::File::for_path(util::resolve(&applications_dir()));
    apps.equal(&source) || source.has_prefix(&apps)
}

/// False when the applications folder is not there, typically a custom folder on storage
/// that is not mounted. Its apps are then not deleted, only out of reach, and must not be
/// reconciled away.
pub fn applications_dir_available() -> bool {
    util::is_dir(&applications_dir())
}

pub fn extracted_root() -> String {
    let apps = applications_dir();
    let dir = build_filename(&[&apps, EXTRACTED_DIRNAME]);
    // The default folder is created on demand. A missing custom one may be an unmounted
    // disk: creating it would hide that from reconcile.
    if apps == default_applications_dir() || util::is_dir(&apps) {
        util::mkdir_with_parents(&dir, 0o755);
    }
    dir
}

pub fn desktop_dir() -> String {
    made(
        build_filename(&[&util::user_data_dir(), "applications"]),
        0o755,
    )
}

pub fn icons_dir() -> String {
    made(build_filename(&[&util::user_data_dir(), "icons"]), 0o755)
}

/// AppManager's own icon in the hicolor theme.
pub fn main_icon_path() -> String {
    build_filename(&[
        &util::user_data_dir(),
        "icons/hicolor/scalable/apps/com.github.AppManager.svg",
    ])
}

pub fn symbolic_icon_path() -> String {
    build_filename(&[
        &util::user_data_dir(),
        "icons/hicolor/symbolic/apps/com.github.AppManager-symbolic.svg",
    ])
}

/// $XDG_BIN_HOME when it is set and absolute, else ~/.local/bin.
pub fn local_bin_dir() -> String {
    let dir = util::getenv_stripped("XDG_BIN_HOME")
        .filter(|dir| util::is_absolute(dir))
        .unwrap_or_else(|| build_filename(&[&util::home_dir(), LOCAL_BIN_DEFAULT_DIRNAME]));
    made(dir, 0o755)
}

/// The bundled zsync-rs. Other zsync clients are not used: only zsync-rs reports
/// progress, and stock zsync cannot fetch https URLs.
pub fn zsync_path() -> Option<String> {
    resolve_tool("APP_MANAGER_ZSYNC_PATH", "zsync-rs")
}

pub fn zsync_available() -> bool {
    zsync_path().is_some()
}

/// Holds one <record-id>.sandbox manifest per sandboxed app, written by the installer
/// and read by sandbox-run on every launch.
pub fn sandbox_dir() -> String {
    made(build_filename(&[&data_dir(), SANDBOX_DIRNAME]), 0o700)
}

pub fn sandbox_manifest_file(record_id: &str) -> String {
    build_filename(&[
        &sandbox_dir(),
        &format!("{record_id}{SANDBOX_MANIFEST_SUFFIX}"),
    ])
}

/// The value $XDG_RUNTIME_DIR has, or should have. The sandbox reproduces this path inside
/// itself (the app's shared runtime dir, or a tmpfs), so it has to be a single answer that
/// holds on both sides. The fallback only happens outside a normal login session.
pub fn sandbox_runtime_base() -> String {
    if let Some(runtime) =
        util::getenv_stripped("XDG_RUNTIME_DIR").filter(|dir| util::is_absolute(dir))
    {
        return runtime;
    }
    let uid = unsafe { libc::getuid() };
    made(
        build_filename(&[&util::tmp_dir(), &format!("{DATA_DIRNAME}-runtime-{uid}")]),
        0o700,
    )
}

/// FUSE mounts, D-Bus proxy sockets and per-launch state live here, so all of it
/// disappears at logout even if a supervisor was killed mid-flight.
pub fn sandbox_runtime_dir() -> String {
    made(
        build_filename(&[&sandbox_runtime_base(), DATA_DIRNAME]),
        0o700,
    )
}

/// Not bundled on purpose: bwrap may be setuid on some distros, and a bundled copy would
/// lose that.
pub fn bwrap_path() -> Option<String> {
    resolve_tool("APP_MANAGER_BWRAP_PATH", "bwrap")
}

/// Needed by any sandbox that filters the bus rather than binding the real socket, which
/// is every sandbox that is not given the open session bus.
pub fn xdg_dbus_proxy_path() -> Option<String> {
    resolve_tool("APP_MANAGER_DBUS_PROXY_PATH", "xdg-dbus-proxy")
}

/// Whether sandboxing can be offered at all. AppManager inside a Flatpak has no usable
/// bwrap of its own, so the feature is hidden there.
pub fn sandbox_available() -> bool {
    !util::exists("/.flatpak-info") && bwrap_path().is_some()
}

/// The squashfuse FUSE *driver*, a different binary from the unsquashfs extractor.
pub fn squashfuse_path() -> Option<String> {
    resolve_bundled_tool("APP_MANAGER_SQUASHFUSE_PATH", None, "squashfuse")
}

/// The dwarfs FUSE driver. It ships in the same tarball as dwarfsextract, hence the
/// shared APP_MANAGER_DWARFS_DIR override.
pub fn dwarfs_fuse_path() -> Option<String> {
    resolve_bundled_tool(
        "APP_MANAGER_DWARFS_PATH",
        Some("APP_MANAGER_DWARFS_DIR"),
        "dwarfs",
    )
}

/// The explicit override first, then PATH, which covers a native install and the bundled
/// copy an AppImage's AppRun puts there.
fn resolve_tool(env_var: &str, program: &str) -> Option<String> {
    util::getenv_stripped(env_var)
        .filter(|path| util::is_executable(path))
        .or_else(|| util::find_program(program))
}

/// The same, plus the places a bundled helper is unpacked to. The search order is the one
/// app_image_assets uses for its extractors, so the driver and the extractor of one format
/// are always found the same way.
pub fn resolve_bundled_tool(
    env_path_var: &str,
    env_dir_var: Option<&str>,
    program: &str,
) -> Option<String> {
    if let Some(path) = util::getenv_stripped(env_path_var).filter(|path| util::is_executable(path))
    {
        return Some(path);
    }
    if let Some(dir) = env_dir_var.and_then(util::getenv_stripped) {
        let path = build_filename(&[&dir, program]);
        if util::is_executable(&path) {
            return Some(path);
        }
    }
    let home_data = build_filename(&[&util::home_dir(), ".local", "share"]);
    let data = util::getenv("XDG_DATA_HOME")
        .filter(|dir| !util::strip(dir).is_empty())
        .unwrap_or_else(|| home_data.clone());
    let mut candidates = vec![
        build_filename(&[&data, DATA_DIRNAME, "dwarfs", program]),
        build_filename(&[&home_data, DATA_DIRNAME, "dwarfs", program]),
    ];
    candidates.extend(
        system_tool_dirs()
            .iter()
            .map(|dir| build_filename(&[dir, program])),
    );
    candidates
        .into_iter()
        .find(|path| util::is_executable(path))
        .or_else(|| util::find_program(program))
}

/// Folders a system package may keep the helper tools in. None in an AppImage:
/// quick-sharun rewrites "/usr/lib" in the AnyLinux binary to a /tmp name any local user
/// can create, so a program planted there would run as this user. The bundled tools are in
/// $APPDIR/bin, on PATH.
pub fn system_tool_dirs() -> &'static [&'static str] {
    if util::getenv_stripped("APPDIR").is_some() {
        return &[];
    }
    &["/usr/lib/appimage-thumbnailer", "/usr/lib/app-manager"]
}

/// What Exec lines and child processes name to start AppManager.
pub fn current_executable_path() -> Option<String> {
    if let Some(path) = appimage_path() {
        return Some(path);
    }
    let path = match util::read_link("/proc/self/exe") {
        Ok(path) => path,
        Err(e) => {
            warning!("Failed to resolve self executable: {}", e.message());
            return None;
        }
    };
    // A package may wrap the binary as `.<name>-wrapped` and install the real launcher next
    // to it. Exec lines and child processes must name the wrapper, or they run without the
    // environment it sets.
    let name = util::basename(&path);
    if let Some(wrapped) = name
        .strip_prefix('.')
        .and_then(|name| name.strip_suffix("-wrapped"))
    {
        let launcher = build_filename(&[&util::dirname(&path), wrapped]);
        if util::is_executable(&launcher) {
            // A /nix/store path dies with the next upgrade: prefer the profile link on PATH
            // when it is this launcher.
            let linked = util::find_program(&util::basename(&launcher));
            if file_utils::same_file(linked.as_deref(), Some(&launcher)) {
                return linked;
            }
            return Some(launcher);
        }
    }
    Some(path)
}
