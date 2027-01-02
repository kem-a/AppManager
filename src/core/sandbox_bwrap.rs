//! Turns a manifest plus launch-time state into a bubblewrap command line.
//!
//! bwrap applies its mount options in argv order and later mounts land on top of earlier ones,
//! so the order things are appended here is part of the meaning, not a style choice. The
//! sequence is: namespaces, read-only host root, runtime dir, home, environment, then one block
//! per permission.
//!
//! Two hard-won rules govern every bind below:
//!
//!  - Device nodes need --dev-bind, never --bind. bwrap's --dev mounts a tmpfs with MS_NODEV and
//!    only clears that flag for --dev-bind, so a plainly bound device node is visible,
//!    mode-correct and impossible to open. `test -w` passes on such a node, which is why device
//!    access must be verified with a real open().
//!
//!  - Never bind a symlink path. bwrap resolves the bind *source* to its target but creates the
//!    *destination* literally, so mounting onto a symlink that sits inside an already-bound
//!    read-only parent fails and the launch dies outright. Sources go through
//!    sandbox_config::canonicalize; "-try" variants tolerate a missing source but not a failed
//!    mount.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::MetadataExt;
use std::sync::OnceLock;

use crate::app_autostart;
use crate::app_constants::{DATA_DIRNAME, SANDBOX_RUN_VERB};
use crate::app_paths;
use crate::sandbox_config::{self, BaseDir, canonicalize, is_within, split_mode};
use crate::sandbox_dbus_proxy::system_bus_address;
use crate::sandbox_launcher::MAP_SCHEMES;
use crate::sandbox_manifest::SandboxManifest;
use crate::sandbox_settings;
use crate::seccomp_filter;
use crate::spawn;
use crate::util::{self, build_filename};
use crate::{debug, printerr, warning};

// A folder grant bound so far; broad ones are the home and removable media.
struct FolderBind {
    flag: &'static str,
    source: String,
    dest: String,
    broad: bool,
}

/// The public fields are launch-time state, filled in by the supervisor before compose () is
/// called. All of it is optional: with none of it set, the sandbox gets no bus and no seccomp
/// filter.
pub struct SandboxBwrap<'a> {
    /// Held open for the bus proxy's lifetime.
    pub sync_fd: i32,
    /// Compiled BPF filter.
    pub seccomp_fd: i32,
    /// Proxied session and system bus sockets, and the accessibility bus socket.
    pub session_bus_socket: Option<String>,
    pub system_bus_socket: Option<String>,
    pub a11y_bus_socket: Option<String>,
    /// Security-context socket, if any.
    pub wayland_socket: Option<String>,
    /// Host FIFO of the link opener.
    pub link_pipe: Option<String>,
    /// Proxy sockets created after bwrap starts.
    pub bus_socket_dir: Option<String>,
    /// bwrap reports the app's pid here.
    pub info_fd: i32,
    /// bwrap waits on this before the app runs.
    pub block_fd: i32,
    /// $XDG_RUNTIME_DIR shared by running instances.
    pub shared_runtime_dir: Option<String>,
    /// None: probed when an app wants its own sandbox.
    pub nested_userns: Option<bool>,

    manifest: &'a SandboxManifest,
    mount_dir: String,
    home: String,
    runtime_base: String,
    chromium_compat: bool,
    own_sandbox: bool,
    args: Vec<OsString>,
    // Read ends of pipes carrying generated file content. They must stay open until bwrap has
    // been started, and are closed by close_fds () afterwards.
    data_fds: Vec<i32>,
    folder_binds: Vec<FolderBind>,
}

impl<'a> SandboxBwrap<'a> {
    pub fn new(manifest: &'a SandboxManifest, mount_dir: &str) -> Self {
        SandboxBwrap {
            sync_fd: -1,
            seccomp_fd: -1,
            session_bus_socket: None,
            system_bus_socket: None,
            a11y_bus_socket: None,
            wayland_socket: None,
            link_pipe: None,
            bus_socket_dir: None,
            info_fd: -1,
            block_fd: -1,
            shared_runtime_dir: None,
            nested_userns: None,
            manifest,
            mount_dir: mount_dir.to_owned(),
            home: util::home_dir(),
            runtime_base: app_paths::sandbox_runtime_base(),
            chromium_compat: false,
            own_sandbox: false,
            args: Vec::new(),
            data_fds: Vec::new(),
            folder_binds: Vec::new(),
        }
    }

    /// Composes the full argv, bwrap first and the app's own arguments last. None when something
    /// the sandbox cannot do without is missing.
    ///
    /// `target` is the path the .desktop Exec would have named without the sandbox. Only its file
    /// name is used: a multi-call AppImage picks which component to start from that name, so a
    /// sub-entry launched through its ~/.local/bin symlink must keep the symlink's name. See
    /// argv0_for ().
    pub fn compose(&mut self, target: &str, app_args: &[OsString]) -> Option<Vec<OsString>> {
        let bwrap = app_paths::bwrap_path()?;
        let manifest = self.manifest;
        if manifest.display != "legacy" && manifest.display != "none" {
            let wayland = use_wayland(manifest);
            let x11 = util::getenv("DISPLAY").is_some();
            let available = match manifest.display.as_str() {
                "wayland" => wayland,
                "x11" => x11,
                "wayland-or-x11" => wayland || x11,
                _ => true,
            };
            if !available {
                warning!(
                    "Sandbox: requested display {} is unavailable",
                    manifest.display
                );
                return None;
            }
        }
        if manifest.imported_policy
            && manifest.full_session_bus
            && host_session_bus_socket().is_none()
        {
            warning!("Sandbox: requested full session bus has no bindable socket");
            return None;
        }
        if manifest.system_bus_access == "full" && socket_path_in(&system_bus_address()).is_none() {
            warning!("Sandbox: requested full system bus has no bindable socket");
            return None;
        }
        self.add(&[&bwrap]);
        let argv0 = self.argv0_for(target);
        self.chromium_compat = has_chromium_file(&self.mount_dir, 4);
        self.own_sandbox = self.wants_own_sandbox();
        self.add_seccomp();
        // The filter is what keeps mounts closed once user namespaces are open.
        if self.seccomp_fd < 0 {
            self.own_sandbox = false;
        }

        self.add_namespaces();
        self.add_host_root();
        self.add_runtime_dir();
        self.add_tmp_dir();
        self.add_link_opener();
        if !self.add_home() {
            return None;
        }
        self.add_environment(&argv0);
        self.add_wayland();
        self.add_x11();
        self.add_audio();
        self.add_gpu();
        self.add_camera();
        self.add_input();
        self.add_security_keys();
        self.add_extra_devices();
        self.add_folders();
        self.add_ssh_config();
        self.add_buses();
        self.add_a11y_bus();

        if self.seccomp_fd >= 0 {
            self.add(&["--seccomp", &self.seccomp_fd.to_string()]);
            self.data_fds.push(self.seccomp_fd);
        }
        // sync_fd belongs to the bus proxy; it is passed through and must survive the exec, but
        // closing it is the proxy's job: a double close could land on an unrelated descriptor.
        for (flag, fd) in [
            ("--sync-fd", self.sync_fd),
            ("--info-fd", self.info_fd),
            ("--block-fd", self.block_fd),
        ] {
            if fd >= 0 {
                self.add(&[flag, &fd.to_string()]);
            }
        }

        // bubblewrap 0.9.0 added --argv0. Older ones still launch, with AppRun as argv[0]: a
        // multi-component sub-entry then starts the main component.
        if supports_flag("--argv0") {
            self.add(&["--argv0", &argv0]);
        }
        self.add(&["--", &build_filename(&[&self.mount_dir, "AppRun"])]);
        // Before the app's own arguments: a Chromium command line takes switches anywhere, but an
        // argument list ending in a URL reads better this way.
        if self.chromium_compat && !self.own_sandbox {
            self.add(&["--no-sandbox"]);
        }
        // Many Electron Exec lines carry it. It would switch the app's sandbox off while user
        // namespaces are open.
        let own_sandbox = self.own_sandbox;
        let app_args = app_args
            .iter()
            .filter(|arg| !own_sandbox || *arg != "--no-sandbox");
        self.args.extend(app_args.cloned());
        Some(std::mem::take(&mut self.args))
    }

    /// File descriptors that must survive the exec into bwrap.
    pub fn preserved_fds(&self) -> Vec<i32> {
        let own = [self.sync_fd, self.info_fd, self.block_fd]
            .into_iter()
            .filter(|fd| *fd >= 0);
        self.data_fds.iter().copied().chain(own).collect()
    }

    /// Closes this side of every generated-content pipe. Called once bwrap has been spawned; the
    /// descriptor owned by the bus proxy is left for it to close.
    pub fn close_fds(&mut self) {
        for mut fd in std::mem::take(&mut self.data_fds) {
            util::close_fd(&mut fd);
        }
    }

    /// What the app sees as argv[0] and $ARGV0: the target's file name, but inside the mounted
    /// AppDir.
    ///
    /// The file name has to survive, because a multi-call AppImage chooses which component to run
    /// from it. The *directory* cannot be the real one: sharun, the launcher pkgforge builds
    /// AppImages with and so the AppRun of a large share of them, resolves argv[0] to a directory
    /// and aborts with "Failed to find ARG0 dir!" when that path does not exist. The launch
    /// target is either the AppImage in ~/Applications or a symlink in ~/.local/bin, and neither
    /// exists inside a sandbox whose home is private.
    ///
    /// Rooting the name at the mount point instead gives an argv[0] whose directory is the
    /// AppDir, which is what an AppRun resolving it is looking for anyway, and reproduces the
    /// unsandboxed behaviour: the file name decides the component, and a name with no matching
    /// component falls back the same way.
    fn argv0_for(&self, target: &str) -> String {
        build_filename(&[&self.mount_dir, &util::basename(target)])
    }

    /// Whether the app builds a sandbox of its own inside this one: no --disable-userns, and a
    /// filter that lets unshare, chroot and clone(CLONE_NEWUSER) through. That is all Chromium's
    /// namespace layer calls (measured 2026-12-23); its renderers then run under both filters.
    /// Mount calls stay filtered. The price is kernel code that only a namespace's own root
    /// reaches, such as netfilter.
    fn wants_own_sandbox(&mut self) -> bool {
        match self.manifest.own_sandbox.as_str() {
            "on" => {}
            "auto" if self.chromium_compat => {}
            _ => return false,
        }
        *self.nested_userns.get_or_insert_with(probe_nested_userns)
    }

    // ── composition ─────────────────────────────────────────────────────────

    fn add_namespaces(&mut self) {
        let manifest = self.manifest;
        if !manifest.share_processes && !manifest.share_ipc {
            self.add(&["--unshare-all"]);
            if manifest.network {
                self.add(&["--share-net"]);
            }
        } else {
            // bwrap has no --share-pid/--share-ipc undo for --unshare-all.
            self.add(&["--unshare-uts", "--unshare-cgroup-try"]);
            if !manifest.share_processes {
                self.add(&["--unshare-pid"]);
            }
            if !manifest.share_ipc {
                self.add(&["--unshare-ipc"]);
            }
            if !manifest.network {
                self.add(&["--unshare-net"]);
            }
        }
        // No further user namespaces: inside one the app is root over kernel code it cannot reach
        // otherwise. Left open only for an app's own sandbox.
        self.add(&["--unshare-user"]);
        if !self.own_sandbox && supports_flag("--disable-userns") {
            self.add(&["--disable-userns"]);
        }
        // In its own pid namespace bwrap's pid 1 stays until the last process exits, which a
        // launcher that backgrounds the app and exits (VS Code's cli.js) needs.
        // --die-with-parent would kill it once the first process exits; the supervisor waits for
        // pid 1 instead (sandbox_launcher).
        if manifest.share_processes {
            self.add(&["--die-with-parent"]);
        }
        // A new session detaches the app from the launching terminal's controlling tty, which is
        // what stops TIOCSTI-style keystroke injection back into it. It also breaks job control,
        // so a command-line app keeps its tty: the seccomp filter blocks those ioctls, which
        // covers the same ground without taking Ctrl-Z away from a terminal app.
        if !manifest.terminal {
            self.add(&["--new-session"]);
        }
        // Mandatory, not decorative: --setenv without --clearenv silently inherits the whole host
        // environment.
        self.add(&[
            "--clearenv",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
        ]);
    }

    fn add_host_root(&mut self) {
        self.add(&["--ro-bind", "/usr", "/usr"]);
        // On merged-usr hosts these are symlinks into /usr; bwrap resolves the source, so they
        // arrive as directories, which is all anything needs.
        for dir in ["/bin", "/lib", "/lib64", "/lib32", "/sbin", "/opt", "/etc"] {
            self.ro_bind_try(dir, dir);
        }
        // Device enumeration for SDL and libinput, and the two /sys paths Mesa and libdrm need to
        // map a device node to its driver. Never all of /sys.
        for dir in ["/run/udev/data", "/sys/dev/char", "/sys/devices"] {
            self.ro_bind_try(dir, dir);
        }
        self.add_resolv_conf();
    }

    /// Makes /etc/resolv.conf resolvable, or the app has no DNS at all even with the network
    /// shared.
    ///
    /// On most distributions that file is a symlink into /run (systemd-resolved's stub, or
    /// NetworkManager's copy) and /run is not otherwise carried into the sandbox, so the link
    /// dangles. Binding *onto* the symlink is not an option: bwrap creates a bind destination
    /// literally, and creating a file inside the read-only /etc bind fails with ENOENT. So the
    /// link's target is bound at its own path, where the symlink already sitting inside /etc
    /// finds it.
    fn add_resolv_conf(&mut self) {
        let target = canonicalize("/etc/resolv.conf");
        // A plain file arrives with the /etc bind and needs nothing.
        if self.manifest.network && util::is_absolute(&target) && !target.starts_with("/etc/") {
            self.ro_bind_try(&target, &target);
        }
    }

    /// ssh refuses an included config file that neither root nor the user owns ("Bad owner or
    /// permissions"), and with only the user mapped into the user namespace, root's files show up
    /// as nobody's. Fedora's ssh_config includes ssh_config.d, which includes the crypto policy,
    /// so ssh failed outright and git could not push. Every file the system config includes is
    /// replaced by a copy the user owns, at the path its links lead to. The system config itself
    /// is not checked by ssh. The copies are taken at launch.
    fn add_ssh_config(&mut self) {
        self.add_ssh_includes("/etc/ssh/ssh_config", &mut HashSet::new(), 0);
    }

    fn add_ssh_includes(&mut self, config: &str, seen: &mut HashSet<String>, depth: u32) {
        let Ok(text) = util::get_contents(config) else {
            return;
        };
        for word in text
            .lines()
            .filter_map(ssh_include)
            .flat_map(str::split_ascii_whitespace)
        {
            let mut pattern = word.replace('"', "");
            // The user's own files pass the check already.
            if pattern.is_empty() || pattern.starts_with('~') {
                continue;
            }
            if !util::is_absolute(&pattern) {
                pattern = build_filename(&["/etc/ssh", &pattern]);
            }
            for path in util::glob(&pattern) {
                self.add_ssh_copy(&path, seen, depth);
            }
        }
    }

    fn add_ssh_copy(&mut self, path: &str, seen: &mut HashSet<String>, depth: u32) {
        // ssh's limit for nested Include. content_fd writes before bwrap reads, and a pipe holds
        // at least one page, so a larger file keeps its original instead.
        const INCLUDE_DEPTH: u32 = 16;
        const MAX_SIZE: u64 = 4096;
        // /etc and /usr come from the host as they are, so the file is there to cover.
        let Some(real) = util::realpath(path)
            .filter(|real| real.starts_with("/etc/") || real.starts_with("/usr/"))
        else {
            return;
        };
        if !seen.insert(real.clone()) {
            return;
        }
        let Ok(info) = std::fs::metadata(&real) else {
            return;
        };
        if !info.is_file() || info.size() > MAX_SIZE {
            return;
        }
        // A group- or world-writable file fails on the host too, so it stays as it is.
        if info.uid() != unsafe { libc::getuid() } && info.mode() & 0o022 == 0 {
            let Ok(bytes) = util::get_data(&real) else {
                return;
            };
            self.bind_data(&bytes, &real);
        }
        if depth + 1 < INCLUDE_DEPTH {
            self.add_ssh_includes(&real, seen, depth + 1);
        }
    }

    fn add_runtime_dir(&mut self) {
        let runtime_base = self.runtime_base.clone();
        if let Some(shared) = self.shared_runtime_dir.clone() {
            self.add(&["--bind", &shared, &runtime_base]);
            // AppManager's corner stays this launch's own, so the payload mount, the link FIFO
            // and the helper files never land in the shared directory.
            self.add(&["--perms", "0700", "--tmpfs", &self.helper_dir()]);
        } else {
            self.add(&["--perms", "0700", "--tmpfs", &runtime_base]);
        }
        // The AppImage payload, mounted outside and bound at the identical path so $APPDIR means
        // the same thing on both sides.
        let mount_dir = self.mount_dir.clone();
        self.add(&["--ro-bind", &mount_dir, &mount_dir]);
    }

    /// $TMPDIR at a path that means the same thing inside the sandbox and out, like the cache dir
    /// below. Chromium on GNOME gives the tray host an IconThemePath under $TMPDIR, which a
    /// private /tmp turns into a dead path: the tray item shows no icon. Flatpak's Electron apps
    /// use $XDG_RUNTIME_DIR/app/<id> for the same reason. The id is hashed to keep the path short:
    /// Chromium also puts its single-instance socket here, and a socket path must fit in 107
    /// bytes.
    ///
    /// Chromium-based apps only. Any $TMPDIR longer than /tmp leaves less room for socket names,
    /// and WPS Office's 74-byte IPC socket no longer fit: its web helper could not connect and
    /// aborted on every launch. Others keep /tmp.
    fn add_tmp_dir(&mut self) {
        let id = util::strip(&self.manifest.app_id);
        if id.is_empty() || !self.chromium_compat {
            return;
        }
        let dir = build_filename(&[
            &app_paths::sandbox_runtime_dir(),
            "tmp",
            &util::sha256(id.as_bytes())[..16],
        ]);
        if create_dir(&dir, 0o700) {
            self.add(&["--bind", &dir, &dir]);
            self.setenv("TMPDIR", &dir);
        }
    }

    /// Web links leave through sandbox-run, which checks them and opens them in the host browser
    /// (sandbox_launcher::start_link_opener). Two ways in, both writing the URL to the bound FIFO:
    /// an xdg-open first on PATH for Electron, Chromium and Qt, and a GIO default handler for
    /// http(s) for GTK. Any other xdg-open call goes to the real one and still resolves inside
    /// the sandbox. Map links (maps:, geo:) leave the same way while the host has an application
    /// for them. The app cannot see a link fail out there, so without one it keeps its own error
    /// and can fall back.
    fn add_link_opener(&mut self) {
        let Some(link_pipe) = self.link_pipe.clone() else {
            return;
        };
        let dir = self.helper_dir();
        let pipe = build_filename(&[&dir, "open-uri"]);
        let opener = build_filename(&[&dir, "bin", "xdg-open"]);
        let mut patterns = "http://*|https://*".to_owned();
        let mut schemes = vec!["http", "https"];
        for scheme in MAP_SCHEMES {
            if gio::AppInfo::default_for_uri_scheme(scheme).is_some() {
                patterns += &format!("|{scheme}:*");
                schemes.push(scheme);
            }
        }
        let types: String = schemes
            .iter()
            .map(|scheme| format!("x-scheme-handler/{scheme};"))
            .collect();
        let defaults: String = schemes
            .iter()
            .map(|scheme| format!("x-scheme-handler/{scheme}=app-manager-open-uri.desktop\n"))
            .collect();
        let script = format!(
            r#"#!/bin/sh
case "$1" in
    {patterns}) printf '%s\n' "$1" > '{pipe}'; exit $? ;;
esac
exec /usr/bin/xdg-open "$@"
"#
        );
        let desktop = format!(
            "[Desktop Entry]
Type=Application
Name=Host browser
Exec={opener} %u
NoDisplay=true
MimeType={types}
"
        );
        let mimeapps = format!("[Default Applications]\n{defaults}");
        let fds = [&script, &desktop, &mimeapps].map(|content| self.data_fd(content.as_bytes()));
        if fds.iter().any(|fd| *fd < 0) {
            self.link_pipe = None;
            return;
        }
        let [script, desktop, mimeapps] = fds.map(|fd| fd.to_string());
        self.add(&["--bind", &link_pipe, &pipe]);
        self.add(&["--perms", "0755", "--ro-bind-data", &script, &opener]);
        let entry = build_filename(&[
            &dir,
            "share",
            "applications",
            "app-manager-open-uri.desktop",
        ]);
        self.add(&["--ro-bind-data", &desktop, &entry]);
        self.add(&[
            "--ro-bind-data",
            &mimeapps,
            &build_filename(&[&dir, "xdg", "mimeapps.list"]),
        ]);
    }

    // The host's GTK 4 settings as a settings.ini, in a config dir of its own.
    fn add_gtk_settings(&mut self) -> Option<String> {
        let ini = sandbox_settings::host_gtk_settings()?;
        let dir = build_filename(&[&self.helper_dir(), "gtk"]);
        self.bind_data(
            ini.as_bytes(),
            &build_filename(&[&dir, "gtk-4.0", "settings.ini"]),
        )
        .then_some(dir)
    }

    // AppManager's own corner of the sandbox's private runtime dir.
    fn helper_dir(&self) -> String {
        build_filename(&[&self.runtime_base, DATA_DIRNAME])
    }

    fn add_home(&mut self) -> bool {
        let manifest = self.manifest;
        if util::strip(&manifest.home).is_empty() {
            warning!("Sandbox: manifest has no home path");
            return false;
        }
        if !create_dir(&manifest.home, 0o700) {
            return false;
        }
        let home = self.home.clone();
        self.add(&["--bind", &manifest.home, &home]);
        self.add_host_appearance(&home);
        self.add_cache_dir()
    }

    /// Theming, read-only, on top of the private home: without these the app renders with the
    /// default GTK/Qt theme, fonts and cursor while everything around it does not. Legacy dotfile
    /// locations are included because plenty of apps still read them, the GNOME extensions tree
    /// because a user gtk.css commonly @imports from it, and KDE color schemes and Plasma theme
    /// packages because KDE apps and theme tools look them up by name. Only those two Plasma
    /// folders: the rest of ~/.local/share/plasma holds widget code. Sources follow the host's
    /// XDG homes; inside they land at the defaults, since the sandbox does not set those.
    fn add_host_appearance(&mut self, destination_home: &str) {
        let inside = appearance_paths(
            &build_filename(&[destination_home, ".config"]),
            &build_filename(&[destination_home, ".local", "share"]),
            destination_home,
        );
        for (source, dest) in host_appearance_paths().iter().zip(inside) {
            self.ro_bind_try(&canonicalize(source), &dest);
        }
    }

    /// A cache directory whose path means the same thing inside the sandbox and out.
    ///
    /// The private home is bound *over* $HOME, so every absolute path the app derives from $HOME
    /// is a lie from the host's point of view: the app writes to what it calls ~/.cache/<x>, the
    /// bytes land in <app>.sandbox/.cache/<x>, and anything on the host told to open the first
    /// path finds nothing there. That matters because apps hand such paths to the desktop over
    /// D-Bus and expect them to be opened by something outside the sandbox. MPRIS "mpris:artUrl"
    /// is the case that bites first, since GNOME Shell resolves it with a plain Gio.File in its
    /// own namespace, so a music player's album art silently never appears.
    ///
    /// So the cache gets a real host path, bound at that same path here. Flatpak's answer to the
    /// same problem, and for the same reason: ~/.var/app/<id> is bound at its own path and
    /// XDG_CACHE_HOME points straight at it.
    ///
    /// Only the cache is moved. XDG_DATA_HOME and XDG_CONFIG_HOME would have to move with the
    /// theming binds above, which are layered onto the private home at $HOME, and a cache is
    /// disposable, so nothing has to be migrated when this changes. Apps that put such files
    /// anywhere else (the data dir, $XDG_RUNTIME_DIR, /tmp) are not helped by this; the real cure
    /// is not shadowing $HOME at all.
    fn add_cache_dir(&mut self) -> bool {
        let cache = host_cache_dir(&self.manifest.app_id);
        if let Some(cache) = &cache {
            if !create_dir(cache, 0o700) {
                return !self.chromium_compat;
            }
            self.add(&["--bind", cache, cache]);
            self.setenv("XDG_CACHE_HOME", cache);
        }
        if !self.chromium_compat {
            return true;
        }
        // Custom XDG_CACHE_HOME under the private home refers to its host backing.
        let custom = self
            .manifest
            .env
            .iter()
            .rev()
            .find_map(|e| e.strip_prefix("XDG_CACHE_HOME="));
        let effective = match (custom, &cache) {
            (Some(custom), _) => custom.to_owned(),
            (None, Some(cache)) => cache.clone(),
            (None, None) => build_filename(&[&self.home, ".cache"]),
        };
        if !util::is_absolute(&effective) {
            warning!("Sandbox: Chromium requires an absolute XDG_CACHE_HOME override");
            return false;
        }
        let effective = util::canonicalize_filename(&effective);
        if cache.as_ref() == Some(&effective) {
            return create_namespace_marker(&effective, "");
        }
        if let Some(relative) = effective.strip_prefix(&format!("{}/", self.home)) {
            return create_namespace_marker(&self.manifest.home, relative);
        }
        warning!(
            "Sandbox: Chromium cache override {effective} is outside the private home and app cache"
        );
        false
    }

    fn add_environment(&mut self, argv0: &str) {
        let manifest = self.manifest;
        // A minimal PATH: the app's own bundled binaries come from $APPDIR, which its AppRun
        // prepends itself.
        let mut path = "/usr/local/bin:/usr/bin:/bin".to_owned();
        if self.link_pipe.is_some() {
            path = format!("{}:{path}", build_filename(&[&self.helper_dir(), "bin"]));
        }
        self.setenv("PATH", &path);
        self.setenv("HOME", self.home.clone());
        self.setenv("SHELL", "/bin/sh");
        self.setenv("XDG_RUNTIME_DIR", self.runtime_base.clone());

        let mut gtk_settings_dir = None;
        if !manifest.full_session_bus {
            // gvfs cannot work behind the filtered bus: its peer-to-peer route needs a writable
            // $XDG_RUNTIME_DIR/gvfsd, which the runtime tmpfs does not have, and the session-bus
            // fallback has no org.gtk.vfs.* rules. Left enabled it warns once per file operation,
            // so GIO is told to use its local backend instead.
            self.setenv("GIO_USE_VFS", "local");
            // dconf refuses writes behind the filtered bus; see sandbox_settings.
            self.setenv("GSETTINGS_BACKEND", "keyfile");
            sandbox_settings::seed(&manifest.home);
            // GTK 4 reaches the Settings portal only through sandbox_portal; see
            // sandbox_settings::host_gtk_settings.
            gtk_settings_dir = self.add_gtk_settings();
            // libadwaita takes the color scheme from GSettings only with this set. With a session
            // proxy it uses the Settings portal instead, which follows changes.
            if !manifest.needs_session_bus() {
                self.setenv("ADW_DISABLE_PORTAL", "1");
            }
        }

        // WebKitGTK sandboxes its network, web and GPU processes with bwrap, which cannot create a
        // nested user namespace inside this sandbox. Without this it aborts as soon as a page
        // needs the network process. Its helpers then run unsandboxed within this sandbox, as
        // Chromium's renderers do. The variable is ignored by non-WebKit apps.
        self.setenv("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS", "1");

        for name in [
            "USER",
            "LOGNAME",
            "LANG",
            "LANGUAGE",
            "TERM",
            "COLORTERM",
            "XDG_SESSION_TYPE",
            "XDG_CURRENT_DESKTOP",
            // Let the app acknowledge this launch to the desktop. Dropping these across
            // --clearenv leaves startup feedback (the busy cursor) running until it times out,
            // even after the app has shown its window.
            "DESKTOP_STARTUP_ID",
            "XDG_ACTIVATION_TOKEN",
        ] {
            self.copy_env(name);
        }
        // An unset or empty search path means the XDG spec default.
        let mut config_dirs = util::getenv("XDG_CONFIG_DIRS").filter(|dirs| !dirs.is_empty());
        if self.link_pipe.is_some() {
            // The link opener's GIO handler has to win the default-app lookup.
            let data_dirs = util::getenv("XDG_DATA_DIRS")
                .filter(|dirs| !dirs.is_empty())
                .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
            let share = build_filename(&[&self.helper_dir(), "share"]);
            self.setenv("XDG_DATA_DIRS", format!("{share}:{data_dirs}"));
            let xdg = build_filename(&[&self.helper_dir(), "xdg"]);
            config_dirs = Some(format!(
                "{xdg}:{}",
                config_dirs.as_deref().unwrap_or("/etc/xdg")
            ));
        } else {
            self.copy_env("XDG_DATA_DIRS");
        }
        if let Some(dir) = gtk_settings_dir {
            // GTK lets a later config dir's settings.ini override an earlier one's.
            config_dirs = Some(format!(
                "{}:{dir}",
                config_dirs.as_deref().unwrap_or("/etc/xdg")
            ));
        }
        if let Some(dirs) = config_dirs {
            self.setenv("XDG_CONFIG_DIRS", &dirs);
        }
        for name in [
            "XCURSOR_THEME",
            "XCURSOR_SIZE",
            "GTK_THEME",
            "QT_QPA_PLATFORMTHEME",
        ] {
            self.copy_env(name);
        }
        // Font rendering tweaks, such as FreeType stem darkening.
        for name in ["FREETYPE_PROPERTIES", "QT_NO_SYNTHESIZED_BOLD"] {
            self.copy_env(name);
        }
        for (name, value) in std::env::vars_os() {
            if let Some(name) = name.to_str().filter(|name| name.starts_with("LC_")) {
                self.setenv(name, value);
            }
        }

        // How the AppImage runtime finds itself and, for a multi-call AppImage, which component to
        // dispatch to.
        self.setenv("APPIMAGE", &manifest.appimage);
        self.setenv("APPDIR", self.mount_dir.clone());
        self.setenv("ARGV0", argv0);

        // The record's own environment variables, which the .desktop Exec line set for this
        // process and --clearenv has just thrown away.
        for (name, value) in manifest
            .env
            .iter()
            .filter_map(|entry| entry.split_once('='))
        {
            if !name.is_empty() {
                self.setenv(name, value);
            }
        }
    }

    fn add_wayland(&mut self) {
        if !use_wayland(self.manifest) {
            return;
        }
        if let Some(socket) = self.wayland_socket.clone() {
            // A security-context socket stands in for the compositor's own, so the compositor can
            // tell this client is sandboxed.
            self.add(&[
                "--ro-bind",
                &socket,
                &build_filename(&[&self.runtime_base, "wayland-0"]),
            ]);
            self.setenv("WAYLAND_DISPLAY", "wayland-0");
            return;
        }
        let name = wayland_display();
        let socket = build_filename(&[&self.runtime_base, &name]);
        if util::exists(&socket) {
            self.add(&["--ro-bind", &socket, &socket]);
            self.setenv("WAYLAND_DISPLAY", &name);
        }
    }

    fn add_x11(&mut self) {
        // Always, and before any specific socket bind: a tmpfs here closes the
        // symlink-substitution race on the shared /tmp/.X11-unix directory.
        self.add(&["--tmpfs", "/tmp/.X11-unix"]);

        let manifest = self.manifest;
        if !manifest.x11
            || manifest.display == "none"
            || manifest.display == "wayland"
            || (manifest.display == "wayland-or-x11" && use_wayland(manifest))
        {
            // Stated in both directions on purpose. Leaving DISPLAY and XAUTHORITY inherited but
            // unbound is what made Electron apps pinned to X11 with --ozone-platform=x11 fail with
            // "Authorization required" and no display instead of falling back to Wayland.
            return;
        }
        let Some(display) = util::getenv_stripped("DISPLAY") else {
            return;
        };
        self.setenv("DISPLAY", &display);

        // "host:N.S" and ":N.S" both split on the last colon; the screen suffix is not part of the
        // socket name.
        let number = display.rsplit_once(':').map_or("", |(_, number)| number);
        let mut number = number.split('.').next().unwrap_or_default();
        if starts_with_digit(number) {
            let socket = format!("/tmp/.X11-unix/X{number}");
            self.ro_bind_try(&socket, &socket);
        } else {
            number = "";
        }
        self.add_xauthority(number);
    }

    /// Gives the app the X11 cookie for its own display and nothing else.
    ///
    /// The whole file is the wrong thing to hand over: it accumulates cookies for every display
    /// and every host the user has connected to, and an X11 cookie is complete control of that
    /// display. So it is parsed, filtered and passed in as generated content.
    ///
    /// If filtering leaves nothing, the original file is bound instead. That happens on a setup
    /// whose entries are written in a form this filter does not recognise, and an app that cannot
    /// open its display at all is a worse outcome than one that sees the other cookies.
    fn add_xauthority(&mut self, display_number: &str) {
        let Some(xauthority) = util::getenv_stripped("XAUTHORITY") else {
            return;
        };
        let source = canonicalize(&xauthority);
        if !util::exists(&source) {
            return;
        }
        let dest = build_filename(&[&self.runtime_base, "Xauthority"]);
        let filtered = util::get_data(&source)
            .inspect_err(|e| debug!("Sandbox: cannot read {source}: {e}"))
            .ok()
            .and_then(|contents| filter_xauth(&contents, display_number));
        let fd = filtered.map_or(-1, |content| self.data_fd(&content));
        if fd >= 0 {
            self.add(&["--perms", "0600", "--ro-bind-data", &fd.to_string(), &dest]);
        } else {
            debug!("Sandbox: could not filter {source}, binding it whole");
            self.add(&["--ro-bind", &source, &dest]);
        }
        self.setenv("XAUTHORITY", &dest);
    }

    fn add_audio(&mut self) {
        if !self.manifest.audio {
            return;
        }
        let pipewire = build_filename(&[&self.runtime_base, "pipewire-0"]);
        self.ro_bind_try(&pipewire, &pipewire);
        let pulse = build_filename(&[&self.runtime_base, "pulse", "native"]);
        self.ro_bind_try(&pulse, &pulse);

        // A read-only bind of a socket is still connectable, so this costs nothing.
        //
        // enable-shm=no matters twice: shared memory would carry data straight across the IPC
        // namespace the sandbox just created, and it is the surface behind CVE-2026-5674, where
        // PipeWire's PulseAudio compatibility socket could be talked into loading a module and
        // running code outside the sandbox. The config lives in the runtime tmpfs rather than at
        // /etc/pulse/client.conf: /etc is bound read-only, so creating a file there fails outright
        // on any host without that file already present.
        let client_conf = build_filename(&[&self.runtime_base, "pulse-client.conf"]);
        if self.bind_data(b"enable-shm=no\n", &client_conf) {
            self.setenv("PULSE_CLIENTCONFIG", &client_conf);
        }
        self.dev_bind_try("/dev/snd");
    }

    fn add_gpu(&mut self) {
        if !self.manifest.gpu {
            return;
        }
        // The node list flatpak grants for --device=dri, which is the only set known to cover
        // Intel, AMD, NVIDIA, Mali and ROCm without also handing over unrelated hardware.
        for node in [
            "/dev/dri",
            "/dev/udmabuf",
            "/dev/mali",
            "/dev/mali0",
            "/dev/umplock",
            "/dev/nvidiactl",
            "/dev/nvidia-modeset",
            "/dev/nvidia-uvm",
            "/dev/nvidia-uvm-tools",
            "/dev/kfd",
            "/dev/ntsync",
        ] {
            self.dev_bind_try(node);
        }
        // Per-GPU NVIDIA nodes, enumerated rather than spelled out 0..19. "nvidia-modeset" and
        // friends are handled above; only nvidiaN here.
        for name in list_names("/dev", |name| numbered(name, "nvidia")) {
            self.dev_bind_try(&format!("/dev/{name}"));
        }
        // NVIDIA 560+ treats its kernel module as not loaded unless /sys/module/<name>/initstate
        // is readable. Likely cause of #217.
        for name in list_names("/sys/module", |name| name.starts_with("nvidia")) {
            let module = format!("/sys/module/{name}");
            self.ro_bind_try(&module, &module);
        }
    }

    fn add_camera(&mut self) {
        if !self.manifest.camera {
            return;
        }
        self.dev_bind_try("/dev/v4l");
        for prefix in ["video", "media"] {
            for name in list_names("/dev", |name| name.starts_with(prefix)) {
                self.dev_bind_try(&format!("/dev/{name}"));
            }
        }
        self.ro_bind_try("/sys/class/video4linux", "/sys/class/video4linux");
        self.ro_bind_try("/sys/bus/media", "/sys/bus/media");
    }

    fn add_input(&mut self) {
        if !self.manifest.input {
            return;
        }
        // /dev/input carries every input device, keyboards and mice included, so this is a
        // keylogger grant and is off by default. /dev/hidraw* is left out entirely for the same
        // reason with none of the gamepad benefit.
        self.dev_bind_try("/dev/input");
        self.ro_bind_try("/sys/class/input", "/sys/class/input");
    }

    fn add_security_keys(&mut self) {
        if !self.manifest.security_keys {
            return;
        }
        // Bound per node at launch, so a key plugged in later is not seen.
        for name in list_names("/dev", |name| name.starts_with("hidraw")) {
            let descriptor = format!("/sys/class/hidraw/{name}/device/report_descriptor");
            match util::get_data(&descriptor) {
                Ok(data) if is_fido_descriptor(&data) => self.dev_bind_try(&format!("/dev/{name}")),
                Ok(_) => {}
                Err(e) => debug!("Sandbox: cannot read {descriptor}: {e}"),
            }
        }
        // udev enumerates hidraw devices here; the nodes it names are bound above.
        self.ro_bind_try("/sys/class/hidraw", "/sys/class/hidraw");
    }

    fn add_extra_devices(&mut self) {
        let manifest = self.manifest;
        for category in &manifest.extra_devices {
            let names = match category.as_str() {
                "usb" => vec!["bus/usb".to_owned()],
                "kvm" => vec!["kvm".to_owned()],
                "serial" => list_names("/dev", |name| {
                    ["ttyUSB", "ttyACM", "ttyS", "ttyAMA", "ttyTHS"]
                        .iter()
                        .any(|prefix| numbered(name, prefix))
                }),
                // SCSI type 5 is an optical drive.
                "optical" => list_names("/dev", |name| {
                    let kind = format!("/sys/class/scsi_generic/{name}/device/type");
                    numbered(name, "sr")
                        || (numbered(name, "sg")
                            && util::get_contents(&kind)
                                .is_ok_and(|kind| util::strip(&kind) == "5"))
                }),
                _ => Vec::new(),
            };
            for name in names {
                self.dev_bind_try(&format!("/dev/{name}"));
            }
        }
        if manifest.gpu
            && manifest.camera
            && manifest.input
            && manifest.security_keys
            && manifest.extra_devices.len() == 4
        {
            self.add_other_devices();
        }
    }

    /// With every device permission on, the app gets every device, as with Flatpak's
    /// --device=all: raw HID (hardware wallets, controllers), uinput, FUSE, tun. Bound one by one
    /// rather than as /dev, which would also expose the user's other terminals and every app's
    /// shared memory. A top-level node plugged in later is not seen.
    fn add_other_devices(&mut self) {
        // Terminals, shared memory, and the basic nodes --dev already makes.
        const SKIPPED: [&str; 12] = [
            "pts",
            "ptmx",
            "tty",
            "console",
            "shm",
            "mqueue",
            "hugepages",
            "null",
            "zero",
            "full",
            "random",
            "urandom",
        ];
        for name in list_names("/dev", |name| {
            !SKIPPED.contains(&name) && !numbered(name, "tty")
        }) {
            // Sound has its own switch, which covers the microphone too.
            if name == "snd" && !self.manifest.audio {
                continue;
            }
            let path = format!("/dev/{name}");
            // Links (fd, stdin, log) point at what is above or at host sockets.
            if !util::is_symlink(&path) {
                self.dev_bind_try(&path);
            }
        }
    }

    fn add_folders(&mut self) {
        let manifest = self.manifest;
        let home = self.home.clone();
        let home_access = manifest
            .xdg_dirs
            .iter()
            .rev()
            .find_map(|name| match name.as_str() {
                "home:ro" => Some("--ro-bind"),
                "home:rw" => Some("--bind"),
                _ => None,
            });
        let home_shared = home_access.is_some();
        if let Some(flag) = home_access {
            self.bind_folder(flag, &home, &home, true);
        }
        for name in &manifest.xdg_dirs {
            if let Some((path, mode)) = sandbox_config::runtime_grant(name) {
                self.add_runtime_grant(path, mode);
                continue;
            }
            // Bound below, once the theming they may widen is in place.
            if sandbox_config::base_dir_grant(name).is_some() {
                continue;
            }
            let (location, flag) = match name.strip_suffix(":ro") {
                Some(location) => (location, "--ro-bind-try"),
                None => (name.strip_suffix(":rw").unwrap_or(name), "--bind-try"),
            };
            match location {
                "home" => {}
                SSH_AGENT_TOKEN => self.add_ssh_agent(),
                "removable-media" => {
                    for base in ["/media", "/mnt", "/run/media"] {
                        self.bind_folder(flag, base, base, true);
                    }
                }
                _ => {
                    if let Some((dir, requested)) = xdg_dir_path(util::strip(location)) {
                        self.bind_folder(flag, &dir, &dir, false);
                        self.add_folder_alias(flag, &requested, &dir);
                    }
                }
            }
        }

        for entry in &manifest.extra_dirs {
            let entry = util::strip(entry);
            if entry.is_empty() {
                continue;
            }
            let (requested, mode) = split_mode(entry, "ro");
            // Flatpak's "create" makes a missing folder at every launch.
            if mode == "create" {
                util::mkdir_with_parents(requested, 0o755);
            }
            let path = canonicalize(requested);
            // "-try" so a folder the user has since deleted degrades to "the app cannot see it"
            // rather than "the app will not start".
            let flag = try_flag(mode);
            self.bind_folder(flag, &path, &path, false);
            self.add_folder_alias(flag, requested, &path);
        }
        self.hide_host_state(home_shared);
        self.add_own_appimage(home_shared);
        // Host-home access must not remove the app's private writable storage.
        const STORAGE: &str = "/run/app-manager-home";
        if home_shared {
            self.add(&["--bind", &manifest.home, STORAGE]);
            self.add_host_appearance(STORAGE);
            self.setenv("XDG_CONFIG_HOME", "/run/app-manager-home/.config");
            self.setenv("XDG_DATA_HOME", "/run/app-manager-home/.local/share");
            self.setenv("XDG_STATE_HOME", "/run/app-manager-home/.local/state");
            match host_cache_dir(&manifest.app_id) {
                Some(cache) => self.add(&["--bind", &cache, &cache]),
                None => self.setenv("XDG_CACHE_HOME", "/run/app-manager-home/.cache"),
            }
        }
        let inside_home = if home_shared { STORAGE } else { home.as_str() };
        for name in &manifest.xdg_dirs {
            if let Some((relative, base, mode)) = sandbox_config::base_dir_grant(name) {
                self.add_base_dir_grant(relative, base, mode, inside_home);
            }
        }
        self.add_login_entries();
    }

    /// Login entries stay private even when the real home or ~/.config is granted: apps that
    /// ignore XDG_CONFIG_HOME would plant an unconfined one. app_autostart mirrors them to the
    /// host.
    fn add_login_entries(&mut self) {
        let autostart = app_autostart::private_dir(&self.manifest.home);
        let inside = build_filename(&[&self.home, ".config", "autostart"]);
        // The app owns its private home and may have swapped this folder for a link to a host
        // folder, which bwrap would follow and bind writable. It is the app's own entry: drop the
        // link and start from an empty folder.
        if util::is_symlink(&autostart) {
            util::remove(&autostart);
        }
        util::mkdir_with_parents(&autostart, 0o700);
        // bwrap cannot create the mount point under a read-only bind.
        util::mkdir_with_parents(&inside, 0o755);
        // Still reached through a link (.config itself): never bind what it points to.
        let expected =
            build_filename(&[&canonicalize(&self.manifest.home), ".config", "autostart"]);
        if canonicalize(&autostart) == expected {
            self.add(&["--bind", &autostart, &inside]);
        } else {
            printerr!(
                "{SANDBOX_RUN_VERB}: {autostart} is reached through a link, using an empty login-entry folder instead"
            );
            self.add(&["--tmpfs", &inside]);
        }
    }

    /// The user's ssh agent: the app can sign with the loaded keys, not read them.
    fn add_ssh_agent(&mut self) {
        let Some(socket) = util::getenv("SSH_AUTH_SOCK").filter(|socket| util::exists(socket))
        else {
            return;
        };
        let inside = build_filename(&[&self.helper_dir(), SSH_AGENT_TOKEN]);
        self.add(&["--ro-bind", &socket, &inside]);
        self.setenv("SSH_AUTH_SOCK", &inside);
    }

    /// A host folder under $XDG_RUNTIME_DIR, bound at its own path: Nextcloud's file-manager
    /// socket, Discord's IPC folder. The runtime dir is wiped at logout, so "create" makes the
    /// folder again at every launch, as flatpak does.
    fn add_runtime_grant(&mut self, relative: &str, mode: &str) {
        let path = build_filename(&[&self.runtime_base, relative]);
        if (mode == "create" && !create_dir(&path, 0o700)) || !util::exists(&path) {
            return;
        }
        // A symlink must not lead the grant onto what runtime_grant refuses.
        let source = canonicalize(&path);
        let allowed = source
            .strip_prefix(&format!("{}/", canonicalize(&self.runtime_base)))
            .is_some_and(|below| {
                sandbox_config::runtime_grant(&format!("xdg-run/{below}")).is_some()
            });
        if !allowed {
            warning!("Sandbox: refusing runtime grant {relative}, it resolves to {source}");
            return;
        }
        self.add(&[try_flag(mode), &source, &path]);
    }

    /// Binds a granted folder a second time, at the path it was named by, when that name reached
    /// it through a symlink.
    ///
    /// A grant is always mounted at its canonicalized path, because that is the only form bwrap
    /// can mount at all. But it is not the form anything asks for: with ~/Music a symlink to
    /// ~/Nextcloud/Music (a Nextcloud, Syncthing or separate-partition setup, so not a rare one)
    /// the app asks GLib for the music directory, gets /home/<user>/Music, and finds nothing
    /// there, because the private home contains no such symlink. The folder is mounted and
    /// unreachable.
    ///
    /// A --symlink would reproduce the host exactly, but bwrap creates it inside the real private
    /// home and dies outright if anything already occupies the name, which an app that made the
    /// directory itself before the grant existed will have. A second bind has neither problem: it
    /// mounts over an existing directory and creates a missing one.
    fn add_folder_alias(&mut self, flag: &'static str, requested: &str, resolved: &str) {
        if requested == resolved || !util::is_absolute(requested) {
            return;
        }
        if self
            .manifest
            .xdg_dirs
            .iter()
            .any(|name| name == "home:ro" || name == "home:rw")
        {
            return;
        }
        // Never over the private home itself, which would undo it entirely.
        if requested != self.home {
            self.bind_folder(flag, resolved, requested, false);
        }
    }

    fn bind_folder(&mut self, flag: &'static str, source: &str, dest: &str, broad: bool) {
        self.add(&[flag, source, dest]);
        self.folder_binds.push(FolderBind {
            flag,
            source: source.to_owned(),
            dest: dest.to_owned(),
            broad,
        });
    }

    // AppManager's own folders: the apps folder, its data and its cache.
    fn host_state_dirs(&self) -> Vec<String> {
        let mut dirs = Vec::new();
        if !util::strip(&self.manifest.appimage).is_empty() {
            dirs.push(util::dirname(&self.manifest.appimage));
        }
        dirs.push(build_filename(&[&util::user_data_dir(), DATA_DIRNAME]));
        dirs.push(build_filename(&[&util::user_cache_dir(), DATA_DIRNAME]));
        dirs
    }

    /// Hides what a folder grant exposes of AppManager itself, as flatpak hides ~/.var/app and its
    /// own folder from apps with host or home access: the apps folder (other apps' AppImages and
    /// private homes, AppManager's own binary), the data folder (app list and sandbox manifests,
    /// so an app cannot widen its own sandbox) and the cache (every sandbox's cache). A sandbox
    /// without home access sees none of them either. A folder granted inside one of them is bound
    /// again on top: an explicit grant still wins.
    fn hide_host_state(&mut self, home_shared: bool) {
        let mut hidden: Vec<String> = Vec::new();
        for path in self.host_state_dirs() {
            // bwrap would have to create a missing mount point, which fails under a read-only
            // grant and litters the host under a writable one.
            if !util::is_dir(&path) {
                continue;
            }
            let resolved = canonicalize(&path);
            if self
                .folder_binds
                .iter()
                .any(|b| !b.broad && canonicalize(&b.source) == resolved)
            {
                continue;
            }
            for bind in &self.folder_binds {
                let source = canonicalize(&bind.source);
                let Some(below) = resolved
                    .strip_prefix(&source)
                    .filter(|r| r.starts_with('/'))
                else {
                    continue;
                };
                let dest = format!("{}{below}", bind.dest);
                // Never the home itself or above it (an apps folder set to ~).
                if !is_within(&self.home, &dest) && !hidden.contains(&dest) {
                    hidden.push(dest);
                }
            }
        }
        for dest in &hidden {
            self.add(&["--tmpfs", dest]);
        }
        let below_hidden = |path: &str| {
            hidden
                .iter()
                .any(|dest| path != dest && is_within(path, dest))
        };
        let again: Vec<_> = self
            .folder_binds
            .iter()
            .filter(|bind| !bind.broad && below_hidden(&bind.dest))
            .map(|bind| (bind.flag, bind.source.clone(), bind.dest.clone()))
            .collect();
        for (flag, source, dest) in again {
            self.add(&[flag, &source, &dest]);
        }
        // The app's own cache sits in AppManager's. With the home shared it is bound again right
        // after this anyway.
        if let Some(cache) = host_cache_dir(&self.manifest.app_id)
            && !home_shared
            && below_hidden(&cache)
        {
            self.add(&["--bind", &cache, &cache]);
        }
    }

    /// The app's own file, read-only where $APPIMAGE names it: apps read it, or run it again for a
    /// new instance. The folder around it stays hidden or is not in the sandbox at all, so the
    /// file is bound alone, after the hiding.
    fn add_own_appimage(&mut self, home_shared: bool) {
        let appimage = &self.manifest.appimage;
        if !util::is_regular(appimage) {
            return;
        }
        let file = canonicalize(appimage);
        let dir = util::dirname(&file);
        let mut dests: Vec<String> = Vec::new();
        // A private home has none of the host's links: there the path as named.
        let mut as_named = !home_shared && appimage.starts_with(&format!("{}/", self.home));
        for bind in &self.folder_binds {
            let source = canonicalize(&bind.source);
            // A grant of the apps folder itself shows the file, as that grant allows.
            if !bind.broad && source == dir {
                return;
            }
            // Wherever a grant shows the folder: emptied above, or the home itself.
            if is_within(&dir, &source) {
                dests.push(format!("{}{}", bind.dest, &file[source.len()..]));
            }
            // A granted folder is on the way, and a link in it would stop bwrap.
            if appimage.starts_with(&format!("{}/", bind.dest)) {
                as_named = false;
            }
        }
        let dest = if as_named { appimage } else { &file };
        if !dests.contains(dest) && self.private_home_mount_point(dest, home_shared) {
            dests.push(dest.clone());
        }
        for path in dests {
            self.ro_bind_try(&file, &path);
        }
    }

    /// Whether bwrap can make a file's mount point at `dest`. In the private home the app owns the
    /// way there, and bwrap does not start when a link or a folder sits on it: the app then goes
    /// without the file. Nothing is made here, since a link on the way could lead out of the
    /// private home.
    fn private_home_mount_point(&self, dest: &str, home_shared: bool) -> bool {
        let Some(below) = dest
            .strip_prefix(&format!("{}/", self.home))
            .filter(|_| !home_shared)
        else {
            return true;
        };
        let mut point = self.manifest.home.clone();
        let mut names = below.split('/').peekable();
        while let Some(name) = names.next() {
            point = build_filename(&[&point, name]);
            if util::is_symlink(&point) {
                return false;
            }
            // bwrap makes what is missing from here on.
            if !util::exists(&point) {
                return true;
            }
            // Folders on the way, a file at the end.
            if util::is_dir(&point) == names.peek().is_none() {
                return false;
            }
        }
        true
    }

    /// A folder of the host's XDG config or data home, bound where the app reads it, under its own
    /// XDG home, as flatpak binds it into ~/.var/app/<id>. It comes after the read-only theming
    /// bind it may widen: Inkscape asks for ~/.config/gtk-3.0 writable to keep GTK bookmarks.
    fn add_base_dir_grant(&mut self, relative: &str, base: BaseDir, mode: &str, home: &str) {
        let inside = match base {
            BaseDir::Config => build_filename(&[home, ".config"]),
            BaseDir::Data => build_filename(&[home, ".local", "share"]),
        };
        let path = build_filename(&[&base.host_dir(), relative]);
        if (mode == "create" && !create_dir(&path, 0o700)) || !util::exists(&path) {
            return;
        }
        // A symlink must not lead the grant out of what the theming bind already shows or, for any
        // other folder, out of the XDG home, nor onto the home, the login entries or AppManager's
        // own folders.
        let source = canonicalize(&path);
        let root = sandbox_config::shared_appearance_root(&path);
        let shown = canonicalize(root.as_ref().unwrap_or(&base.host_dir()));
        let mut refused = self.host_state_dirs();
        refused.push(build_filename(&[&util::user_config_dir(), "autostart"]));
        let inside_shown = is_within(&source, &shown) && (root.is_some() || source != shown);
        if !inside_shown
            || is_within(&canonicalize(&self.home), &source)
            || refused
                .iter()
                .any(|dir| is_within(&source, &canonicalize(dir)))
        {
            warning!(
                "Sandbox: refusing xdg-{} grant {relative}, it resolves to {source}",
                base.name()
            );
            return;
        }
        self.add(&[
            try_flag(mode),
            &source,
            &build_filename(&[&inside, relative]),
        ]);
    }

    fn add_buses(&mut self) {
        if let Some(dir) = self.bus_socket_dir.clone() {
            // bwrap mounts before the proxy listens, so the directory is bound and its sockets
            // linked to where the app looks for them.
            self.add(&["--ro-bind", &dir, &dir]);
        }
        let session = build_filename(&[&self.runtime_base, "bus"]);
        if self.manifest.full_session_bus {
            // No proxy: the real socket, and with it every desktop service. The user asked for
            // this explicitly and the UI says what it costs.
            if let Some(socket) = host_session_bus_socket() {
                self.add(&["--ro-bind", &socket, &session]);
                self.setenv("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={session}"));
            }
            // GSettings uses dconf here. dconf flags a rewritten database in
            // $XDG_RUNTIME_DIR/dconf; behind the private runtime dir the app never sees the flag
            // and keeps reading the copy it opened at start, so even its own writes revert.
            // Nothing new: the full bus reaches dconf anyway.
            let dconf = build_filename(&[&self.runtime_base, "dconf"]);
            self.add(&["--bind-try", &dconf, &dconf]);
        } else if let Some(socket) = self.session_bus_socket.clone() {
            self.bind_bus_socket(&socket, &session);
            self.setenv("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={session}"));
        }
        // Both spellings: some apps have /var/run baked in.
        const SYSTEM: [&str; 2] = [
            "/run/dbus/system_bus_socket",
            "/var/run/dbus/system_bus_socket",
        ];
        if let Some(socket) = self.system_bus_socket.clone() {
            for dest in SYSTEM {
                self.bind_bus_socket(&socket, dest);
            }
        } else if self.manifest.system_bus_access == "full"
            && let Some(socket) = socket_path_in(&system_bus_address())
        {
            for dest in SYSTEM {
                self.add(&["--ro-bind", &socket, dest]);
            }
            self.setenv(
                "DBUS_SYSTEM_BUS_ADDRESS",
                "unix:path=/run/dbus/system_bus_socket",
            );
        }
    }

    /// The accessibility bus, which is a bus of its own and needs a socket and an address of its
    /// own.
    ///
    /// A toolkit finds it by asking the session bus for the address and connecting to whatever
    /// path comes back: a host path, which is not the sandbox's to reach. Both ways of failing at
    /// that were reported: on a filtered bus the lookup is refused outright ("ServiceUnknown",
    /// because org.a11y.Bus is not in the rules), and on a full session bus the lookup succeeds
    /// and hands back a path with nothing bound behind it ("Could not connect: No such file or
    /// directory").
    ///
    /// So the address is resolved outside, the socket bound at a fixed path, and
    /// AT_SPI_BUS_ADDRESS set, which every toolkit checks before doing the lookup, so the lookup
    /// never happens. --clearenv means it has to be set explicitly.
    fn add_a11y_bus(&mut self) {
        // Flatpak's path, so that anything already taught to expect it finds it.
        const PATH: &str = "/run/flatpak/at-spi-bus";
        if let Some(socket) = self.a11y_bus_socket.clone() {
            self.bind_bus_socket(&socket, PATH);
            self.setenv("AT_SPI_BUS_ADDRESS", format!("unix:path={PATH}"));
        }
    }

    // A proxy socket in bus_socket_dir may not exist yet, so it is linked from the bound
    // directory. Anything else is bound as before.
    fn bind_bus_socket(&mut self, socket: &str, dest: &str) {
        let linked = self.bus_socket_dir.as_ref() == Some(&util::dirname(socket));
        self.add(&[if linked { "--symlink" } else { "--ro-bind" }, socket, dest]);
    }

    /// Installs the seccomp filter, unless the caller supplied one already.
    ///
    /// A build without libseccomp gets no filter. That is a weaker sandbox, not a broken one: the
    /// mount and user-namespace routes are already closed by --unshare-user and --disable-userns,
    /// so it is logged rather than refused. compose () keeps --disable-userns then, whatever the
    /// app wants.
    fn add_seccomp(&mut self) {
        if self.seccomp_fd >= 0 {
            return;
        }
        let manifest = self.manifest;
        // Tracing stays off with host pids shared: the app could attach to any of the user's
        // programs, not only its own.
        let devel = manifest.devel && !manifest.share_processes;
        self.seccomp_fd = seccomp_filter::build_fd(manifest.bluetooth, devel, self.own_sandbox);
        if self.seccomp_fd < 0 {
            debug!("Sandbox: no seccomp filter available; syscall filtering is off");
        }
    }

    // ── helpers ─────────────────────────────────────────────────────────────

    fn add(&mut self, args: &[&str]) {
        self.args.extend(args.iter().map(OsString::from));
    }

    fn ro_bind_try(&mut self, source: &str, dest: &str) {
        self.add(&["--ro-bind-try", source, dest]);
    }

    fn dev_bind_try(&mut self, node: &str) {
        self.add(&["--dev-bind-try", node, node]);
    }

    fn setenv(&mut self, name: &str, value: impl AsRef<OsStr>) {
        self.add(&["--setenv", name]);
        self.args.push(value.as_ref().to_owned());
    }

    fn copy_env(&mut self, name: &str) {
        if let Some(value) = glib::getenv(name) {
            self.setenv(name, value);
        }
    }

    /// Hands `content` to bwrap through a pipe and returns the read end's number, remembering it
    /// so close_fds () can clean up.
    fn data_fd(&mut self, content: &[u8]) -> i32 {
        let fd = spawn::content_fd(content);
        if fd >= 0 {
            self.data_fds.push(fd);
        }
        fd
    }

    fn bind_data(&mut self, content: &[u8], dest: &str) -> bool {
        let fd = self.data_fd(content);
        if fd >= 0 {
            self.add(&["--ro-bind-data", &fd.to_string(), dest]);
        }
        fd >= 0
    }
}

/// The template token for the ssh agent; its socket has no fixed path.
pub const SSH_AGENT_TOKEN: &str = "ssh-agent";

fn try_flag(mode: &str) -> &'static str {
    if mode == "ro" {
        "--ro-bind-try"
    } else {
        "--bind-try"
    }
}

fn create_dir(path: &str, mode: i32) -> bool {
    if util::mkdir_with_parents(path, mode) != 0 {
        warning!("Sandbox: cannot create {path}: {}", util::errno_text());
        return false;
    }
    true
}

/// Whether this is a Chromium-based app (Chromium, Electron, CEF).
///
/// Chromium sandboxes its own renderers by creating a user namespace, and falls back to a setuid
/// helper binary when it cannot. The helper never works here: bwrap mounts nosuid and the
/// AppImage's copy is not root-owned. So the app either gets user namespaces (wants_own_sandbox)
/// or is told --no-sandbox. With neither it aborts with "No usable sandbox!" or "The SUID sandbox
/// helper binary was found, but is not configured correctly".
///
/// With --no-sandbox the renderers run unsandboxed *within* this sandbox: one renderer bug then
/// reaches everything the app can.
///
/// Where the helper sits depends on who built the AppImage: electron-builder leaves it at the
/// AppDir root, sharun puts it in bin/, and CEF apps (Karere) nest it in usr/lib/cef/, so the
/// AppDir is searched rather than one path probed. Some builds ship no helper at all (Helium,
/// ChatGPT, Spotify), and Helium then aborts with "No usable sandbox!", so the resource pack
/// counts as well.
fn has_chromium_file(dir: &str, depth: u32) -> bool {
    if ["chrome-sandbox", "chrome_100_percent.pak"]
        .iter()
        .any(|marker| util::exists(&build_filename(&[dir, marker])))
    {
        return true;
    }
    depth > 1
        && util::read_dir_names(dir)
            .unwrap_or_default()
            .iter()
            .any(|name| {
                let child = build_filename(&[dir, name]);
                !util::is_symlink(&child)
                    && util::is_dir(&child)
                    && has_chromium_file(&child, depth - 1)
            })
}

/// Not every host lets bwrap's children use a new user namespace: Ubuntu's AppArmor profile for
/// bwrap is expected to deny them every capability in one (not tested there), and Chromium aborts
/// when its sandbox cannot start. So try it the way electron-builder's AppRun does.
fn probe_nested_userns() -> bool {
    let Some(bwrap) = app_paths::bwrap_path() else {
        return false;
    };
    let argv = [
        bwrap.as_str(),
        "--unshare-user",
        "--unshare-pid",
        "--ro-bind",
        "/",
        "/",
        "--proc",
        "/proc",
        "unshare",
        "-Ur",
        "true",
    ];
    spawn::spawn_sync(None, &argv, None, glib::SpawnFlags::DEFAULT)
        .is_ok_and(|output| output.status == 0)
}

// The value of an Include line in an ssh config.
fn ssh_include(line: &str) -> Option<&str> {
    let line = line.trim_ascii();
    let (word, rest) = line.split_at_checked("include".len())?;
    if !word.eq_ignore_ascii_case("include") {
        return None;
    }
    let value = rest.trim_ascii_start();
    match value.strip_prefix('=') {
        Some(value) => Some(value),
        None => (value.len() < rest.len()).then_some(value),
    }
}

// Theming folders, named under the host's XDG config and data homes, and under $HOME for the
// legacy dotfiles.
const APPEARANCE_CONFIG: [&str; 8] = [
    "gtk-3.0",
    "gtk-4.0",
    "dconf",
    "fontconfig",
    "Kvantum",
    "qt5ct",
    "qt6ct",
    "kdeglobals",
];
const APPEARANCE_DATA: [&str; 7] = [
    "icons",
    "themes",
    "fonts",
    "gnome-shell/extensions",
    "color-schemes",
    "plasma/look-and-feel",
    "plasma/desktoptheme",
];
const APPEARANCE_HOME: [&str; 4] = [".gtkrc-2.0", ".themes", ".icons", ".fonts"];

fn appearance_paths(config: &str, data: &str, home: &str) -> Vec<String> {
    let config = APPEARANCE_CONFIG
        .iter()
        .map(|name| build_filename(&[config, name]));
    let data = APPEARANCE_DATA
        .iter()
        .map(|name| build_filename(&[data, name]));
    let home = APPEARANCE_HOME
        .iter()
        .map(|name| build_filename(&[home, name]));
    config.chain(data).chain(home).collect()
}

/// Host paths every sandbox reads its theming from, in bind order.
pub fn host_appearance_paths() -> Vec<String> {
    appearance_paths(
        &util::user_config_dir(),
        &util::user_data_dir(),
        &util::home_dir(),
    )
}

fn create_namespace_marker(root: &str, relative_cache: &str) -> bool {
    // App-writable cache paths must not redirect this host-side write through a symlink. Anchor
    // traversal to directory fds, including custom caches.
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let marker_flags =
        libc::O_CREAT | libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: plain calls on descriptors and strings that live here.
    let error = unsafe {
        let mut dir = libc::open(util::cstr(root).as_ptr(), flags);
        for part in relative_cache.split('/').filter(|part| !part.is_empty()) {
            if dir < 0 {
                break;
            }
            let part = util::cstr(part);
            let mut next = -1;
            if libc::mkdirat(dir, part.as_ptr(), 0o700) == 0 || util::errno() == libc::EEXIST {
                next = libc::openat(dir, part.as_ptr(), flags);
            }
            let errno = util::errno();
            libc::close(dir);
            *libc::__errno_location() = errno;
            dir = next;
        }
        let mut marker = -1;
        if dir >= 0 {
            // pkgforge's 05-fix-namespaces.hook checks this before probing unshare.
            let name = c".disable-namespaces-check".as_ptr();
            marker = libc::openat(dir, name, marker_flags, 0o600);
        }
        let mut info: libc::stat = std::mem::zeroed();
        let ok = marker >= 0
            && libc::fstat(marker, &mut info) == 0
            && info.st_mode & libc::S_IFMT == libc::S_IFREG;
        let error = (!ok).then(util::errno_text);
        util::close_fd(&mut marker);
        util::close_fd(&mut dir);
        error
    };
    if let Some(error) = &error {
        warning!(
            "Sandbox: cannot create Chromium namespace marker in {root}/{relative_cache}: {error}"
        );
    }
    error.is_none()
}

/// Where a sandboxed app's cache lives on the host, or None when the record has no app id to key
/// it by, in which case the app keeps the cache inside its private home and only loses the path
/// agreement of add_cache_dir ().
///
/// Keyed on the app id rather than the record id because it is the same identity the Wayland
/// security context already uses, and sandbox_identity guarantees no two records share one.
pub fn host_cache_dir(app_id: &str) -> Option<String> {
    let id = util::non_blank(Some(app_id))?;
    Some(build_filename(&[
        &util::user_cache_dir(),
        DATA_DIRNAME,
        "sandbox",
        id,
    ]))
}

// Anything that is not a plain "wayland-N" name, or that contains a path separator, would let the
// variable name a socket outside the runtime directory.
fn wayland_display() -> String {
    util::getenv_stripped("WAYLAND_DISPLAY")
        .filter(|name| name.starts_with("wayland-") && !name.contains('/'))
        .unwrap_or_else(|| "wayland-0".into())
}

pub fn use_wayland(manifest: &SandboxManifest) -> bool {
    manifest.display != "none"
        && manifest.display != "x11"
        && util::exists(&build_filename(&[
            &app_paths::sandbox_runtime_base(),
            &wayland_display(),
        ]))
}

/// Rewrites an Xauthority file down to the entries that belong to this display on this machine.
/// None when nothing survives.
///
/// The format is a sequence of records, each five big-endian 16-bit lengths with their bytes:
/// family, address, display number, authorization name, and the cookie itself.
///
/// An entry with an empty display number is kept whatever display was asked for. That is not
/// laxness: mutter's Xwayland cookie file, the file in front of most users of this program,
/// writes its entries with no number at all, and insisting on a match would leave every GNOME
/// Wayland session unable to start an X11 app.
fn filter_xauth(contents: &[u8], display_number: &str) -> Option<Vec<u8>> {
    // FamilyLocal covers a local connection, FamilyWild an entry that applies to any host.
    const FAMILY_LOCAL: u16 = 256;
    const FAMILY_WILD: u16 = 65535;

    fn read_u16(rest: &mut &[u8]) -> Option<u16> {
        let (value, tail) = rest.split_first_chunk()?;
        *rest = tail;
        Some(u16::from_be_bytes(*value))
    }
    fn read_block<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
        let length = read_u16(rest)?;
        let (block, tail) = rest.split_at_checked(length.into())?;
        *rest = tail;
        Some(block)
    }
    fn read_entry<'a>(rest: &mut &'a [u8]) -> Option<(u16, [&'a [u8]; 4])> {
        let family = read_u16(rest)?;
        Some((
            family,
            [
                read_block(rest)?,
                read_block(rest)?,
                read_block(rest)?,
                read_block(rest)?,
            ],
        ))
    }

    let host = glib::host_name();
    let mut output = Vec::new();
    let mut rest = contents;
    while let Some((family, mut blocks)) = read_entry(&mut rest) {
        if family != FAMILY_LOCAL && family != FAMILY_WILD {
            continue; // another host's cookie
        }
        if !blocks[1].is_empty() && blocks[1] != display_number.as_bytes() {
            continue; // another display's cookie
        }
        // FamilyLocal addresses are rewritten to this host's name, so an entry recorded under an
        // older hostname still matches inside the sandbox.
        if family == FAMILY_LOCAL {
            blocks[0] = host.as_bytes();
        }
        output.extend(family.to_be_bytes());
        for block in blocks {
            output.extend((block.len() as u16).to_be_bytes());
            output.extend(block);
        }
    }
    (!output.is_empty()).then_some(output)
}

/// Whether a HID report descriptor declares the FIDO Alliance usage page (0xF1D0), the same test
/// libfido2 makes. Walks the items rather than searching bytes, which could match inside another
/// item's data.
pub fn is_fido_descriptor(descriptor: &[u8]) -> bool {
    let mut rest = descriptor;
    while let Some((prefix, tail)) = rest.split_first() {
        if *prefix == 0xFE {
            // Long item: size byte, tag byte, then data.
            let Some(size) = tail.first() else {
                break;
            };
            rest = tail.get(2 + usize::from(*size)..).unwrap_or_default();
            continue;
        }
        let size = [0, 1, 2, 4][usize::from(prefix & 0x03)].min(tail.len());
        let (data, tail) = tail.split_at(size);
        let value = data
            .iter()
            .rev()
            .fold(0u32, |value, byte| value << 8 | u32::from(*byte));
        // Usage Page: global item, tag 0.
        if prefix & 0xFC == 0x04 && value == 0xF1D0 {
            return true;
        }
        rest = tail;
    }
    false
}

fn starts_with_digit(text: &str) -> bool {
    text.bytes().next().is_some_and(|c| c.is_ascii_digit())
}

// "video0" for "video", not "videodev".
fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(starts_with_digit)
}

/// Existing entries of `dir`. Enumerated rather than guessed at so the command line only names
/// hardware that is actually present.
fn list_names(dir: &str, wanted: impl Fn(&str) -> bool) -> Vec<String> {
    let mut names = util::read_dir_names(dir).unwrap_or_default();
    names.retain(|name| wanted(name));
    names
}

/// The real path of one of the offered XDG user directories with the path it was named by, which
/// is what the app will ask for (see add_folder_alias). None when it is unset, missing, or
/// resolves to the home directory itself: binding $HOME would undo the private home the sandbox
/// exists to provide.
pub fn xdg_dir_path(name: &str) -> Option<(String, String)> {
    use glib::UserDirectory;
    let which = match name {
        "downloads" => UserDirectory::Downloads,
        "documents" => UserDirectory::Documents,
        "desktop" => UserDirectory::Desktop,
        "pictures" => UserDirectory::Pictures,
        "videos" => UserDirectory::Videos,
        "music" => UserDirectory::Music,
        "public-share" => UserDirectory::PublicShare,
        "templates" => UserDirectory::Templates,
        _ => {
            debug!("Sandbox: unknown XDG directory \"{name}\"");
            return None;
        }
    };
    let requested = glib::user_special_dir(which)?
        .to_string_lossy()
        .into_owned();
    if util::strip(&requested).is_empty() {
        return None;
    }
    let resolved = canonicalize(&requested);
    (resolved != util::home_dir() && util::is_dir(&resolved)).then_some((resolved, requested))
}

/// The host session bus socket, from DBUS_SESSION_BUS_ADDRESS. None for an abstract-socket
/// address, which cannot be bind-mounted at all: those are reached through the network namespace
/// instead, and there is nothing to do.
pub fn host_session_bus_socket() -> Option<String> {
    let Some(address) = util::getenv_stripped("DBUS_SESSION_BUS_ADDRESS") else {
        let fallback = build_filename(&[&app_paths::sandbox_runtime_base(), "bus"]);
        return util::exists(&fallback).then_some(fallback);
    };
    let socket = socket_path_in(&address);
    if socket.is_none() {
        debug!("Sandbox: no bindable session bus socket in DBUS_SESSION_BUS_ADDRESS");
    }
    socket
}

/// The socket path named by a D-Bus address, or None when it names none. An abstract socket has
/// no path and cannot be bind-mounted at all.
pub fn socket_path_in(address: &str) -> Option<String> {
    // "unix:path=/run/user/1000/bus" is the only form that can be bound.
    address
        .split(',')
        .filter_map(|field| util::strip(field).split_once("path=").map(|(_, path)| path))
        .find(|path| !path.is_empty() && util::exists(path))
        .map(str::to_owned)
}

/// Whether the installed bwrap understands `flag`. Only used for options added after the oldest
/// bwrap still in wide use, so that an older one degrades to a slightly weaker sandbox instead of
/// refusing to start the app.
fn supports_flag(flag: &str) -> bool {
    static HELP: OnceLock<String> = OnceLock::new();
    HELP.get_or_init(|| {
        let Some(bwrap) = app_paths::bwrap_path() else {
            return String::new();
        };
        match spawn::spawn_sync(
            None,
            &[&bwrap, "--help"],
            None,
            glib::SpawnFlags::SEARCH_PATH,
        ) {
            Ok(output) => output.stdout + &output.stderr,
            Err(e) => {
                debug!("Sandbox: cannot query bwrap options: {e}");
                String::new()
            }
        }
    })
    .contains(flag)
}
