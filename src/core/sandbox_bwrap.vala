namespace AppManager.Core {
    /**
     * Turns a manifest plus launch-time state into a bubblewrap command line.
     *
     * bwrap applies its mount options in argv order and later mounts land on top of
     * earlier ones, so the order things are appended here is part of the meaning, not
     * a style choice. The sequence is: namespaces, read-only host root, runtime dir,
     * home, environment, then one block per permission.
     *
     * Two hard-won rules govern every bind below:
     *
     *  - Device nodes need --dev-bind, never --bind. bwrap's --dev mounts a tmpfs with
     *    MS_NODEV and only clears that flag for --dev-bind, so a plainly bound device
     *    node is visible, mode-correct and impossible to open. `test -w` passes on such
     *    a node, which is why device access must be verified with a real open().
     *
     *  - Never bind a symlink path. bwrap resolves the bind *source* to its target but
     *    creates the *destination* literally, so mounting onto a symlink that sits
     *    inside an already-bound read-only parent fails and the launch dies outright.
     *    Sources go through SandboxConfig.canonicalize; "-try" variants tolerate a
     *    missing source but not a failed mount.
     */
    public class SandboxBwrap {
        // Launch-time state, filled in by the supervisor before compose() is called.
        // All of it is optional: with none of it set, the sandbox gets no bus and no
        // seccomp filter.
        public int sync_fd = -1;                    // held open for the bus proxy's lifetime
        public int seccomp_fd = -1;                 // compiled BPF filter
        public string? session_bus_socket = null;   // proxied session bus socket
        public string? system_bus_socket = null;    // proxied system bus socket
        public string? a11y_bus_socket = null;      // accessibility bus socket
        public string? wayland_socket = null;       // security-context socket, if any
        public string? link_pipe = null;            // host FIFO of the link opener
        public string? bus_socket_dir = null;       // proxy sockets created after bwrap starts
        public int info_fd = -1;                    // bwrap reports the app's pid here
        public int block_fd = -1;                   // bwrap waits on this before the app runs
        public string? shared_runtime_dir = null;   // $XDG_RUNTIME_DIR shared by running instances
        public bool? nested_userns = null;          // null: probed when an app wants its own sandbox

        private SandboxManifest manifest;
        private string mount_dir;
        private string home;
        private string runtime_base;
        private bool chromium_compat;
        private bool own_sandbox;
        private Gee.ArrayList<string> args = new Gee.ArrayList<string>();
        // Read ends of pipes carrying generated file content. They must stay open
        // until bwrap has been started, and are closed by close_fds() afterwards.
        private Gee.ArrayList<int> data_fds = new Gee.ArrayList<int>();

        private static string? cached_help = null;

        public SandboxBwrap(SandboxManifest manifest, string mount_dir) {
            this.manifest = manifest;
            this.mount_dir = mount_dir;
            this.home = Environment.get_home_dir();
            this.runtime_base = AppPaths.sandbox_runtime_base;
        }

        /**
         * Composes the full argv, bwrap first and the app's own arguments last.
         * Returns null when something the sandbox cannot do without is missing.
         *
         * `target` is the path the .desktop Exec would have named without the sandbox.
         * Only its file name is used: a multi-call AppImage picks which component to
         * start from that name, so a sub-entry launched through its ~/.local/bin
         * symlink must keep the symlink's name. See argv0_for().
         */
        public string[]? compose(string target, string[] app_args) {
            var bwrap = AppPaths.bwrap_path;
            if (bwrap == null) {
                return null;
            }
            if (manifest.display != "legacy" && manifest.display != "none") {
                bool wayland = use_wayland(manifest);
                bool x11 = Environment.get_variable("DISPLAY") != null;
                if ((manifest.display == "wayland" && !wayland)
                    || (manifest.display == "x11" && !x11)
                    || (manifest.display == "wayland-or-x11" && !wayland && !x11)) {
                    warning("Sandbox: requested display %s is unavailable", manifest.display);
                    return null;
                }
            }
            if (manifest.imported_policy && manifest.full_session_bus && host_session_bus_socket() == null) {
                warning("Sandbox: requested full session bus has no bindable socket");
                return null;
            }
            if (manifest.system_bus_access == "full"
                && socket_path_in(Environment.get_variable("DBUS_SYSTEM_BUS_ADDRESS") ?? "unix:path=/run/dbus/system_bus_socket") == null) {
                warning("Sandbox: requested full system bus has no bindable socket");
                return null;
            }
            args.add(bwrap);
            var argv0 = argv0_for(target);
            chromium_compat = detect_chromium();
            own_sandbox = wants_own_sandbox();
            add_seccomp();
            // The filter is what keeps mounts closed once user namespaces are open.
            if (seccomp_fd < 0) {
                own_sandbox = false;
            }

            add_namespaces();
            add_host_root();
            add_runtime_dir();
            add_tmp_dir();
            add_link_opener();
            if (!add_home()) {
                return null;
            }
            add_environment(argv0);
            add_wayland();
            add_x11();
            add_audio();
            add_gpu();
            add_camera();
            add_input();
            add_security_keys();
            add_extra_devices();
            add_folders();
            add_ssh_config();
            add_buses();
            add_a11y_bus();

            if (seccomp_fd >= 0) {
                add("--seccomp", seccomp_fd.to_string());
                data_fds.add(seccomp_fd);
            }
            // sync_fd belongs to the bus proxy; it is passed through and must survive
            // the exec, but closing it is the proxy's job - a double close could land
            // on an unrelated descriptor.
            if (sync_fd >= 0) {
                add("--sync-fd", sync_fd.to_string());
            }
            if (info_fd >= 0) {
                add("--info-fd", info_fd.to_string());
            }
            if (block_fd >= 0) {
                add("--block-fd", block_fd.to_string());
            }

            // bubblewrap 0.9.0 added --argv0. Older ones still launch, with AppRun as
            // argv[0]: a multi-component sub-entry then starts the main component.
            if (supports_flag("--argv0")) {
                add("--argv0", argv0);
            }
            args.add("--");
            args.add(Path.build_filename(mount_dir, "AppRun"));
            // Before the app's own arguments: a Chromium command line takes switches
            // anywhere, but an argument list ending in a URL reads better this way.
            if (chromium_compat && !own_sandbox) {
                args.add("--no-sandbox");
            }
            foreach (var arg in app_args) {
                // Many Electron Exec lines carry it. It would switch the app's sandbox
                // off while user namespaces are open.
                if (own_sandbox && arg == "--no-sandbox") {
                    continue;
                }
                args.add(arg);
            }

            var argv = new string[args.size + 1];
            for (int i = 0; i < args.size; i++) {
                argv[i] = args[i];
            }
            argv[args.size] = null;
            return argv;
        }

        /**
         * File descriptors that must survive the exec into bwrap. The supervisor
         * clears FD_CLOEXEC on exactly these in the forked child.
         */
        public int[] preserved_fds() {
            var list = new Gee.ArrayList<int>();
            list.add_all(data_fds);
            foreach (var fd in new int[] { sync_fd, info_fd, block_fd }) {
                if (fd >= 0) {
                    list.add(fd);
                }
            }
            return list.to_array();
        }

        /**
         * Closes this side of every generated-content pipe. Called once bwrap has been
         * spawned; the descriptor owned by the bus proxy is left for it to close.
         */
        public void close_fds() {
            foreach (var fd in data_fds) {
                Posix.close(fd);
            }
            data_fds.clear();
        }

        /**
         * What the app sees as argv[0] and $ARGV0: the target's file name, but inside
         * the mounted AppDir.
         *
         * The file name has to survive, because a multi-call AppImage chooses which
         * component to run from it. The *directory* cannot be the real one: sharun -
         * the launcher pkgforge builds AppImages with, and so the AppRun of a large
         * share of them - resolves argv[0] to a directory and aborts with "Failed to
         * find ARG0 dir!" when that path does not exist. The launch target is either
         * the AppImage in ~/Applications or a symlink in ~/.local/bin, and neither
         * exists inside a sandbox whose home is private.
         *
         * Rooting the name at the mount point instead gives an argv[0] whose directory
         * is the AppDir, which is what an AppRun resolving it is looking for anyway,
         * and reproduces the unsandboxed behaviour: the file name decides the
         * component, and a name with no matching component falls back the same way.
         */
        private string argv0_for(string target) {
            return Path.build_filename(mount_dir, Path.get_basename(target));
        }

        /**
         * Whether this is a Chromium-based app (Chromium, Electron, CEF).
         *
         * Chromium sandboxes its own renderers by creating a user namespace, and falls
         * back to a setuid helper binary when it cannot. The helper never works here:
         * bwrap mounts nosuid and the AppImage's copy is not root-owned. So the app
         * either gets user namespaces (wants_own_sandbox) or is told --no-sandbox.
         * With neither it aborts with "No usable sandbox!" or "The SUID sandbox helper
         * binary was found, but is not configured correctly".
         *
         * With --no-sandbox the renderers run unsandboxed *within* this sandbox: one
         * renderer bug then reaches everything the app can.
         *
         * Where the helper sits depends on who built the AppImage: electron-builder
         * leaves it at the AppDir root, sharun puts it in bin/, and CEF apps (Karere)
         * nest it in usr/lib/cef/ - so the AppDir is searched rather than one path
         * probed. Some builds ship no helper at all (Helium, ChatGPT, Spotify), and
         * Helium then aborts with "No usable sandbox!", so the resource pack counts
         * as well.
         */
        private bool detect_chromium() {
            return has_chromium_file(mount_dir, 4);
        }

        /**
         * Whether the app builds a sandbox of its own inside this one: no
         * --disable-userns, and a filter that lets unshare, chroot and
         * clone(CLONE_NEWUSER) through. That is all Chromium's namespace layer calls
         * (measured 2026-12-23); its renderers then run under both filters. Mount calls
         * stay filtered. The price is kernel code that only a namespace's own root
         * reaches, such as netfilter.
         */
        private bool wants_own_sandbox() {
            if (manifest.own_sandbox != "on" && !(manifest.own_sandbox == "auto" && chromium_compat)) {
                return false;
            }
            if (nested_userns == null) {
                nested_userns = probe_nested_userns();
            }
            return nested_userns == true;
        }

        /**
         * Not every host lets bwrap's children use a new user namespace: Ubuntu's
         * AppArmor profile for bwrap is expected to deny them every capability in one
         * (not tested there), and Chromium aborts when its sandbox cannot start. So try
         * it the way electron-builder's AppRun does.
         */
        private static bool probe_nested_userns() {
            var bwrap = AppPaths.bwrap_path;
            if (bwrap == null) {
                return false;
            }
            try {
                int status;
                Process.spawn_sync(null, new string[] { bwrap, "--unshare-user", "--unshare-pid",
                        "--ro-bind", "/", "/", "--proc", "/proc", "unshare", "-Ur", "true" }, null,
                    SpawnFlags.STDOUT_TO_DEV_NULL | SpawnFlags.STDERR_TO_DEV_NULL, null, null, null, out status);
                return status == 0;
            } catch (SpawnError e) {
                return false;
            }
        }

        private const string[] CHROMIUM_FILES = { "chrome-sandbox", "chrome_100_percent.pak" };

        private bool has_chromium_file(string dir, int depth) {
            foreach (unowned string marker in CHROMIUM_FILES) {
                if (GLib.FileUtils.test(Path.build_filename(dir, marker), FileTest.EXISTS)) {
                    return true;
                }
            }
            if (depth <= 1) {
                return false;
            }
            try {
                var entries = Dir.open(dir);
                string? name;
                while ((name = entries.read_name()) != null) {
                    var child = Path.build_filename(dir, name);
                    if (GLib.FileUtils.test(child, FileTest.IS_SYMLINK)
                        || !GLib.FileUtils.test(child, FileTest.IS_DIR)) {
                        continue;
                    }
                    if (has_chromium_file(child, depth - 1)) {
                        return true;
                    }
                }
            } catch (FileError e) {
            }
            return false;
        }

        // ── composition ─────────────────────────────────────────────────────────

        private void add_namespaces() {
            if (!manifest.share_processes && !manifest.share_ipc) {
                add1("--unshare-all");
                if (manifest.network) add1("--share-net");
            } else {
                // bwrap has no --share-pid/--share-ipc undo for --unshare-all.
                add1("--unshare-uts");
                add1("--unshare-cgroup-try");
                if (!manifest.share_processes) add1("--unshare-pid");
                if (!manifest.share_ipc) add1("--unshare-ipc");
                if (!manifest.network) add1("--unshare-net");
            }
            // No further user namespaces: inside one the app is root over kernel code it
            // cannot reach otherwise. Left open only for an app's own sandbox.
            add1("--unshare-user");
            if (!own_sandbox && supports_flag("--disable-userns")) {
                add1("--disable-userns");
            }
            // In its own pid namespace bwrap's pid 1 stays until the last process
            // exits, which a launcher that backgrounds the app and exits (VS Code's
            // cli.js) needs. --die-with-parent would kill it once the first process
            // exits; the supervisor waits for pid 1 instead (SandboxLauncher).
            if (manifest.share_processes) {
                add1("--die-with-parent");
            }
            // A new session detaches the app from the launching terminal's controlling
            // tty, which is what stops TIOCSTI-style keystroke injection back into it.
            // It also breaks job control, so a command-line app keeps its tty: the
            // seccomp filter blocks those ioctls, which covers the same ground without
            // taking Ctrl-Z away from a terminal app.
            if (!manifest.terminal) {
                add1("--new-session");
            }
            // Mandatory, not decorative: --setenv without --clearenv silently inherits
            // the whole host environment.
            add1("--clearenv");
            add("--proc", "/proc");
            add("--dev", "/dev");
            add("--tmpfs", "/tmp");
        }

        private void add_host_root() {
            add2("--ro-bind", "/usr", "/usr");
            // On merged-usr hosts these are symlinks into /usr; bwrap resolves the
            // source, so they arrive as directories, which is all anything needs.
            foreach (var dir in new string[] { "/bin", "/lib", "/lib64", "/lib32", "/sbin", "/opt", "/etc" }) {
                ro_bind_try(dir, dir);
            }
            // Device enumeration for SDL and libinput, and the two /sys paths Mesa and
            // libdrm need to map a device node to its driver. Never all of /sys.
            ro_bind_try("/run/udev/data", "/run/udev/data");
            ro_bind_try("/sys/dev/char", "/sys/dev/char");
            ro_bind_try("/sys/devices", "/sys/devices");
            add_resolv_conf();
        }

        /**
         * Makes /etc/resolv.conf resolvable, or the app has no DNS at all even with the
         * network shared.
         *
         * On most distributions that file is a symlink into /run - systemd-resolved's
         * stub, or NetworkManager's copy - and /run is not otherwise carried into the
         * sandbox, so the link dangles. Binding *onto* the symlink is not an option:
         * bwrap creates a bind destination literally, and creating a file inside the
         * read-only /etc bind fails with ENOENT. So the link's target is bound at its
         * own path, where the symlink already sitting inside /etc finds it.
         */
        private void add_resolv_conf() {
            if (!manifest.network) {
                return;
            }
            var target = SandboxConfig.canonicalize("/etc/resolv.conf");
            // A plain file arrives with the /etc bind and needs nothing.
            if (!Path.is_absolute(target) || target.has_prefix("/etc/")) {
                return;
            }
            ro_bind_try(target, target);
        }

        // ssh's limit for nested Include. content_fd writes before bwrap reads, and a
        // pipe holds at least one page, so a larger file keeps its original instead.
        private const int SSH_INCLUDE_DEPTH = 16;
        private const int64 SSH_CONFIG_MAX_SIZE = 4096;

        /**
         * ssh refuses an included config file that neither root nor the user owns
         * ("Bad owner or permissions"), and with only the user mapped into the user
         * namespace, root's files show up as nobody's. Fedora's ssh_config includes
         * ssh_config.d, which includes the crypto policy, so ssh failed outright and
         * git could not push. Every file the system config includes is replaced by a
         * copy the user owns, at the path its links lead to. The system config itself
         * is not checked by ssh. The copies are taken at launch.
         */
        private void add_ssh_config() {
            add_ssh_includes("/etc/ssh/ssh_config", new Gee.HashSet<string>(), 0);
        }

        private void add_ssh_includes(string config, Gee.HashSet<string> seen, int depth) {
            string text;
            try {
                GLib.FileUtils.get_contents(config, out text);
            } catch (FileError e) {
                return;
            }
            MatchInfo info;
            foreach (var line in text.split("\n")) {
                if (!/^\s*include(?:\s*=\s*|\s+)(.+?)\s*$/i.match(line, 0, out info)) {
                    continue;
                }
                foreach (var word in Regex.split_simple("\\s+", info.fetch(1))) {
                    var pattern = word.replace("\"", "");
                    // The user's own files pass the check already.
                    if (pattern == "" || pattern.has_prefix("~")) {
                        continue;
                    }
                    if (!Path.is_absolute(pattern)) {
                        pattern = Path.build_filename("/etc/ssh", pattern);
                    }
                    var matches = Posix.Glob();
                    if (matches.glob(pattern) != 0) {
                        continue;
                    }
                    foreach (var path in matches.pathv) {
                        add_ssh_copy(path, seen, depth);
                    }
                }
            }
        }

        private void add_ssh_copy(string path, Gee.HashSet<string> seen, int depth) {
            var real = Posix.realpath(path);
            // /etc and /usr come from the host as they are, so the file is there to cover.
            if (real == null || !seen.add(real) || !(real.has_prefix("/etc/") || real.has_prefix("/usr/"))) {
                return;
            }
            Posix.Stat st;
            if (Posix.stat(real, out st) != 0 || !Posix.S_ISREG(st.st_mode) || st.st_size > SSH_CONFIG_MAX_SIZE) {
                return;
            }
            // A group- or world-writable file fails on the host too, so it stays as it is.
            if (st.st_uid != Posix.getuid() && (st.st_mode & 022) == 0) {
                uint8[] bytes;
                try {
                    GLib.FileUtils.get_data(real, out bytes);
                } catch (FileError e) {
                    return;
                }
                var fd = data_fd_bytes(bytes);
                if (fd >= 0) {
                    add2("--ro-bind-data", fd.to_string(), real);
                }
            }
            if (depth + 1 < SSH_INCLUDE_DEPTH) {
                add_ssh_includes(real, seen, depth + 1);
            }
        }

        private void add_runtime_dir() {
            if (shared_runtime_dir != null) {
                add2("--bind", shared_runtime_dir, runtime_base);
                // AppManager's corner stays this launch's own, so the payload mount, the
                // link FIFO and the helper files never land in the shared directory.
                add1("--perms");
                add1("0700");
                add("--tmpfs", helper_dir());
            } else {
                add1("--perms");
                add1("0700");
                add("--tmpfs", runtime_base);
            }
            // The AppImage payload, mounted outside and bound at the identical path so
            // $APPDIR means the same thing on both sides.
            add2("--ro-bind", mount_dir, mount_dir);
        }

        /**
         * $TMPDIR at a path that means the same thing inside the sandbox and out, like
         * the cache dir below. Chromium on GNOME gives the tray host an IconThemePath
         * under $TMPDIR, which a private /tmp turns into a dead path: the tray item
         * shows no icon. Flatpak's Electron apps use $XDG_RUNTIME_DIR/app/<id> for the
         * same reason. The id is hashed to keep the path short: Chromium also puts its
         * single-instance socket here, and a socket path must fit in 107 bytes.
         *
         * Chromium-based apps only. Any $TMPDIR longer than /tmp leaves less room for
         * socket names, and WPS Office's 74-byte IPC socket no longer fit: its web
         * helper could not connect and aborted on every launch. Others keep /tmp.
         */
        private void add_tmp_dir() {
            var id = manifest.app_id.strip();
            if (id == "" || !chromium_compat) {
                return;
            }
            var dir = Path.build_filename(AppPaths.sandbox_runtime_dir, "tmp",
                Checksum.compute_for_string(ChecksumType.SHA256, id).substring(0, 16));
            if (DirUtils.create_with_parents(dir, 0700) != 0) {
                warning("Sandbox: cannot create %s: %s", dir, Posix.strerror(Posix.errno));
                return;
            }
            add2("--bind", dir, dir);
            setenv("TMPDIR", dir);
        }

        /**
         * Web links leave through sandbox-run, which checks them and opens them in the
         * host browser (SandboxLauncher.start_link_opener). Two ways in, both writing
         * the URL to the bound FIFO: an xdg-open first on PATH for Electron, Chromium
         * and Qt, and a GIO default handler for http(s) for GTK. Any other xdg-open
         * call goes to the real one and still resolves inside the sandbox.
         * Map links (maps:, geo:) leave the same way while the host has an
         * application for them. The app cannot see a link fail out there, so
         * without one it keeps its own error and can fall back.
         */
        private void add_link_opener() {
            if (link_pipe == null) {
                return;
            }
            var dir = helper_dir();
            var pipe = Path.build_filename(dir, "open-uri");
            var opener = Path.build_filename(dir, "bin", "xdg-open");
            var patterns = "http://*|https://*";
            var types = "x-scheme-handler/http;x-scheme-handler/https;";
            var mimeapps = """[Default Applications]
x-scheme-handler/http=app-manager-open-uri.desktop
x-scheme-handler/https=app-manager-open-uri.desktop
""";
            foreach (var scheme in SandboxLauncher.MAP_SCHEMES) {
                if (AppInfo.get_default_for_uri_scheme(scheme) == null) {
                    continue;
                }
                patterns += "|%s:*".printf(scheme);
                types += "x-scheme-handler/%s;".printf(scheme);
                mimeapps += "x-scheme-handler/%s=app-manager-open-uri.desktop\n".printf(scheme);
            }
            var script = """#!/bin/sh
case "$1" in
    @PATTERNS@) printf '%s\n' "$1" > '@PIPE@'; exit $? ;;
esac
exec /usr/bin/xdg-open "$@"
""".replace("@PATTERNS@", patterns).replace("@PIPE@", pipe);
            var desktop = """[Desktop Entry]
Type=Application
Name=Host browser
Exec=@OPENER@ %u
NoDisplay=true
MimeType=@TYPES@
""".replace("@OPENER@", opener).replace("@TYPES@", types);
            int script_fd = data_fd(script);
            int desktop_fd = data_fd(desktop);
            int mimeapps_fd = data_fd(mimeapps);
            if (script_fd < 0 || desktop_fd < 0 || mimeapps_fd < 0) {
                link_pipe = null;
                return;
            }
            add2("--bind", link_pipe, pipe);
            add1("--perms");
            add1("0755");
            add2("--ro-bind-data", script_fd.to_string(), opener);
            add2("--ro-bind-data", desktop_fd.to_string(),
                Path.build_filename(dir, "share", "applications", "app-manager-open-uri.desktop"));
            add2("--ro-bind-data", mimeapps_fd.to_string(), Path.build_filename(dir, "xdg", "mimeapps.list"));
        }

        // The host's GTK 4 settings as a settings.ini, in a config dir of its own.
        private string? add_gtk_settings() {
            var ini = SandboxSettings.host_gtk_settings();
            var fd = ini != null ? data_fd(ini) : -1;
            if (fd < 0) {
                return null;
            }
            var dir = Path.build_filename(helper_dir(), "gtk");
            add2("--ro-bind-data", fd.to_string(), Path.build_filename(dir, "gtk-4.0", "settings.ini"));
            return dir;
        }

        // AppManager's own corner of the sandbox's private runtime dir.
        private string helper_dir() {
            return Path.build_filename(runtime_base, DATA_DIRNAME);
        }

        private bool add_home() {
            if (manifest.home.strip() == "") {
                warning("Sandbox: manifest has no home path");
                return false;
            }
            if (DirUtils.create_with_parents(manifest.home, 0700) != 0) {
                warning("Sandbox: cannot create %s: %s", manifest.home, Posix.strerror(Posix.errno));
                return false;
            }
            add2("--bind", manifest.home, home);
            add_host_appearance(home);
            return add_cache_dir();
        }

        // Theming folders, named under the host's XDG config and data homes, and under
        // $HOME for the legacy dotfiles.
        private const string[] APPEARANCE_CONFIG = { "gtk-3.0", "gtk-4.0", "dconf", "fontconfig", "Kvantum", "qt5ct", "qt6ct", "kdeglobals" };
        private const string[] APPEARANCE_DATA = { "icons", "themes", "fonts", "gnome-shell/extensions",
            "color-schemes", "plasma/look-and-feel", "plasma/desktoptheme" };
        private const string[] APPEARANCE_HOME = { ".gtkrc-2.0", ".themes", ".icons", ".fonts" };

        /** Host paths every sandbox reads its theming from, in bind order. */
        public static string[] host_appearance_paths() {
            var paths = new Gee.ArrayList<string>();
            foreach (var name in APPEARANCE_CONFIG) paths.add(Path.build_filename(Environment.get_user_config_dir(), name));
            foreach (var name in APPEARANCE_DATA) paths.add(Path.build_filename(Environment.get_user_data_dir(), name));
            foreach (var name in APPEARANCE_HOME) paths.add(Path.build_filename(Environment.get_home_dir(), name));
            return paths.to_array();
        }

        private void add_host_appearance(string destination_home) {
            // Theming, read-only, on top of the private home: without these the app
            // renders with the default GTK/Qt theme, fonts and cursor while everything
            // around it does not. Legacy dotfile locations are included because plenty
            // of apps still read them, the GNOME extensions tree because a user
            // gtk.css commonly @imports from it, and KDE color schemes and Plasma theme
            // packages because KDE apps and theme tools look them up by name. Only those
            // two Plasma folders: the rest of ~/.local/share/plasma holds widget code.
            // Sources follow the host's XDG homes;
            // inside they land at the defaults, since the sandbox does not set those.
            var sources = host_appearance_paths();
            var inside = new Gee.ArrayList<string>();
            foreach (var name in APPEARANCE_CONFIG) inside.add(Path.build_filename(destination_home, ".config", name));
            foreach (var name in APPEARANCE_DATA) inside.add(Path.build_filename(destination_home, ".local", "share", name));
            foreach (var name in APPEARANCE_HOME) inside.add(Path.build_filename(destination_home, name));
            for (int i = 0; i < sources.length; i++) {
                ro_bind_try(SandboxConfig.canonicalize(sources[i]), inside[i]);
            }
        }

        /**
         * A cache directory whose path means the same thing inside the sandbox and out.
         *
         * The private home is bound *over* $HOME, so every absolute path the app derives
         * from $HOME is a lie from the host's point of view: the app writes to what it
         * calls ~/.cache/<x>, the bytes land in <app>.sandbox/.cache/<x>, and anything on
         * the host told to open the first path finds nothing there. That matters because
         * apps hand such paths to the desktop over D-Bus and expect them to be opened by
         * something outside the sandbox - MPRIS "mpris:artUrl" is the case that bites
         * first, since GNOME Shell resolves it with a plain Gio.File in its own
         * namespace, so a music player's album art silently never appears.
         *
         * So the cache gets a real host path, bound at that same path here. Flatpak's
         * answer to the same problem, and for the same reason: ~/.var/app/<id> is bound
         * at its own path and XDG_CACHE_HOME points straight at it.
         *
         * Only the cache is moved. XDG_DATA_HOME and XDG_CONFIG_HOME would have to move
         * with the theming binds above, which are layered onto the private home at $HOME
         * - and a cache is disposable, so nothing has to be migrated when this changes.
         * Apps that put such files anywhere else (the data dir, $XDG_RUNTIME_DIR, /tmp)
         * are not helped by this; the real cure is not shadowing $HOME at all.
         */
        private bool add_cache_dir() {
            var cache = host_cache_dir(manifest.app_id);
            if (cache != null) {
                if (DirUtils.create_with_parents(cache, 0700) != 0) {
                    warning("Sandbox: cannot create %s: %s", cache, Posix.strerror(Posix.errno));
                    return !chromium_compat;
                }
                add2("--bind", cache, cache);
                setenv("XDG_CACHE_HOME", cache);
            }
            if (!chromium_compat) return true;
            // Custom XDG_CACHE_HOME under the private home refers to its host backing.
            var effective_cache = cache ?? Path.build_filename(home, ".cache");
            foreach (var entry in manifest.env) {
                if (!entry.has_prefix("XDG_CACHE_HOME=")) continue;
                effective_cache = entry.substring("XDG_CACHE_HOME=".length);
            }
            if (!Path.is_absolute(effective_cache)) {
                warning("Sandbox: Chromium requires an absolute XDG_CACHE_HOME override");
                return false;
            }
            effective_cache = Filename.canonicalize(effective_cache);
            if (effective_cache == cache) return create_namespace_marker(cache);
            if (effective_cache.has_prefix(home + "/")) {
                return create_namespace_marker(manifest.home, effective_cache.substring(home.length + 1));
            }
            warning("Sandbox: Chromium cache override %s is outside the private home and app cache", effective_cache);
            return false;
        }

        private bool create_namespace_marker(string root, string relative_cache = "") {
            // App-writable cache paths must not redirect this host-side write through
            // a symlink. Anchor traversal to directory fds, including custom caches.
            int dir = Posix.open(root, Posix.O_RDONLY | Posix.O_DIRECTORY | Posix.O_NOFOLLOW | Posix.O_CLOEXEC);
            foreach (var part in relative_cache.split("/")) {
                if (part == "") continue;
                if (dir < 0) break;
                if (Posix.mkdirat(dir, part, 0700) != 0 && Posix.errno != Posix.EEXIST) {
                    Posix.close(dir);
                    dir = -1;
                    break;
                }
                int next = Posix.openat(dir, part,
                    Posix.O_RDONLY | Posix.O_DIRECTORY | Posix.O_NOFOLLOW | Posix.O_CLOEXEC);
                Posix.close(dir);
                dir = next;
            }
            // pkgforge's 05-fix-namespaces.hook checks this before probing unshare.
            int marker = dir < 0 ? -1 : Posix.openat(dir, ".disable-namespaces-check",
                Posix.O_CREAT | Posix.O_WRONLY | Posix.O_NOFOLLOW | Posix.O_NONBLOCK | Posix.O_CLOEXEC, 0600);
            Posix.Stat st = Posix.Stat();
            bool ok = marker >= 0 && Posix.fstat(marker, out st) == 0 && Posix.S_ISREG(st.st_mode);
            if (!ok) warning("Sandbox: cannot create Chromium namespace marker in %s/%s: %s",
                root, relative_cache, Posix.strerror(Posix.errno));
            if (marker >= 0) Posix.close(marker);
            if (dir >= 0) Posix.close(dir);
            return ok;
        }

        /**
         * Where a sandboxed app's cache lives on the host, or null when the record has no
         * app id to key it by - in which case the app keeps the cache inside its private
         * home and only loses the path agreement above.
         *
         * Keyed on the app id rather than the record id because it is the same identity
         * the Wayland security context already uses, and SandboxIdentity guarantees no
         * two records share one.
         */
        public static string? host_cache_dir(string? app_id) {
            var id = (app_id ?? "").strip();
            if (id == "") {
                return null;
            }
            return Path.build_filename(Environment.get_user_cache_dir(),
                                       DATA_DIRNAME, "sandbox", id);
        }

        private void add_environment(string argv0) {
            // A minimal PATH: the app's own bundled binaries come from $APPDIR, which
            // its AppRun prepends itself.
            var path = "/usr/local/bin:/usr/bin:/bin";
            if (link_pipe != null) {
                path = Path.build_filename(helper_dir(), "bin") + ":" + path;
            }
            setenv("PATH", path);
            setenv("HOME", home);
            setenv("SHELL", "/bin/sh");
            setenv("XDG_RUNTIME_DIR", runtime_base);

            // gvfs cannot work behind the filtered bus: its peer-to-peer route needs a
            // writable $XDG_RUNTIME_DIR/gvfsd, which the runtime tmpfs does not have, and
            // the session-bus fallback has no org.gtk.vfs.* rules. Left enabled it warns
            // once per file operation, so GIO is told to use its local backend instead.
            if (!manifest.full_session_bus) {
                setenv("GIO_USE_VFS", "local");
            }

            // dconf refuses writes behind the filtered bus; see SandboxSettings.
            if (!manifest.full_session_bus) {
                setenv("GSETTINGS_BACKEND", "keyfile");
                SandboxSettings.seed(manifest.home);
            }

            // GTK 4 reaches the Settings portal only through SandboxPortal; see
            // SandboxSettings.host_gtk_settings.
            var gtk_settings_dir = manifest.full_session_bus ? null : add_gtk_settings();

            // libadwaita takes the color scheme from GSettings only with this set. With
            // a session proxy it uses the Settings portal instead, which follows changes.
            if (!manifest.full_session_bus && !manifest.needs_session_bus()) {
                setenv("ADW_DISABLE_PORTAL", "1");
            }

            // WebKitGTK sandboxes its network, web and GPU processes with bwrap, which
            // cannot create a nested user namespace inside this sandbox. Without this
            // it aborts as soon as a page needs the network process. Its helpers then
            // run unsandboxed within this sandbox, as Chromium's renderers do. The
            // variable is ignored by non-WebKit apps.
            setenv("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS", "1");

            foreach (var name in new string[] {
                "USER", "LOGNAME", "LANG", "LANGUAGE", "TERM", "COLORTERM",
                "XDG_SESSION_TYPE", "XDG_CURRENT_DESKTOP"
            }) {
                copy_env(name);
            }
            // Let the app acknowledge this launch to the desktop. Dropping these
            // across --clearenv leaves startup feedback (the busy cursor) running
            // until it times out, even after the app has shown its window.
            copy_env("DESKTOP_STARTUP_ID");
            copy_env("XDG_ACTIVATION_TOKEN");
            var config_dirs = Environment.get_variable("XDG_CONFIG_DIRS");
            if (config_dirs == "") {
                config_dirs = null;
            }
            if (link_pipe != null) {
                // The link opener's GIO handler has to win the default-app lookup.
                prepend_env("XDG_DATA_DIRS", Path.build_filename(helper_dir(), "share"), "/usr/local/share:/usr/share");
                config_dirs = Path.build_filename(helper_dir(), "xdg") + ":" + (config_dirs ?? "/etc/xdg");
            } else {
                copy_env("XDG_DATA_DIRS");
            }
            if (gtk_settings_dir != null) {
                // GTK lets a later config dir's settings.ini override an earlier one's.
                config_dirs = (config_dirs ?? "/etc/xdg") + ":" + gtk_settings_dir;
            }
            if (config_dirs != null) {
                setenv("XDG_CONFIG_DIRS", config_dirs);
            }
            foreach (var name in new string[] { "XCURSOR_THEME", "XCURSOR_SIZE", "GTK_THEME", "QT_QPA_PLATFORMTHEME" }) copy_env(name);
            // Font rendering tweaks, such as FreeType stem darkening.
            foreach (var name in new string[] { "FREETYPE_PROPERTIES", "QT_NO_SYNTHESIZED_BOLD" }) copy_env(name);
            foreach (var name in Environment.list_variables()) {
                if (name.has_prefix("LC_")) {
                    copy_env(name);
                }
            }

            // How the AppImage runtime finds itself and, for a multi-call AppImage,
            // which component to dispatch to.
            setenv("APPIMAGE", manifest.appimage);
            setenv("APPDIR", mount_dir);
            setenv("ARGV0", argv0);

            // The record's own environment variables, which the .desktop Exec line set
            // for this process and --clearenv has just thrown away.
            foreach (var entry in manifest.env) {
                var eq = entry.index_of_char('=');
                if (eq > 0) {
                    setenv(entry.substring(0, eq), entry.substring(eq + 1));
                }
            }
        }

        public static bool use_wayland(SandboxManifest manifest) {
            if (manifest.display == "none" || manifest.display == "x11") return false;
            var name = Environment.get_variable("WAYLAND_DISPLAY") ?? "wayland-0";
            if (!name.has_prefix("wayland-") || name.contains("/")) name = "wayland-0";
            return GLib.FileUtils.test(Path.build_filename(AppPaths.sandbox_runtime_base, name), FileTest.EXISTS);
        }

        private void add_wayland() {
            if (!use_wayland(manifest)) return;
            if (wayland_socket != null) {
                // A security-context socket stands in for the compositor's own, so the
                // compositor can tell this client is sandboxed.
                var name = "wayland-0";
                add2("--ro-bind", wayland_socket, Path.build_filename(runtime_base, name));
                setenv("WAYLAND_DISPLAY", name);
                return;
            }

            var display = Environment.get_variable("WAYLAND_DISPLAY");
            var name = (display != null && display.strip() != "") ? display.strip() : "wayland-0";
            // Sanitize the way the compositor's own clients do: anything that is not a
            // plain "wayland-N" name, or that contains a path separator, would let the
            // variable name a socket outside the runtime directory.
            if (!name.has_prefix("wayland-") || name.contains("/")) {
                name = "wayland-0";
            }
            var socket = Path.build_filename(runtime_base, name);
            if (!GLib.FileUtils.test(socket, FileTest.EXISTS)) {
                return;
            }
            add2("--ro-bind", socket, socket);
            setenv("WAYLAND_DISPLAY", name);
        }

        private void add_x11() {
            // Always, and before any specific socket bind: a tmpfs here closes the
            // symlink-substitution race on the shared /tmp/.X11-unix directory.
            add("--tmpfs", "/tmp/.X11-unix");

            if (!manifest.x11 || manifest.display == "none" || manifest.display == "wayland"
                || (manifest.display == "wayland-or-x11" && use_wayland(manifest))) {
                // Stated in both directions on purpose. Leaving DISPLAY and XAUTHORITY
                // inherited but unbound is what made Electron apps pinned to X11 with
                // --ozone-platform=x11 fail with "Authorization required" and no
                // display instead of falling back to Wayland.
                return;
            }

            var display = Environment.get_variable("DISPLAY");
            if (display == null || display.strip() == "") {
                return;
            }
            display = display.strip();
            setenv("DISPLAY", display);

            // "host:N.S" and ":N.S" both split on the last colon; the screen suffix is
            // not part of the socket name.
            var number = "";
            var colon = display.last_index_of_char(':');
            if (colon >= 0) {
                number = display.substring(colon + 1);
                var dot = number.index_of_char('.');
                if (dot >= 0) {
                    number = number.substring(0, dot);
                }
                if (number != "" && number.get_char(0).isdigit()) {
                    var socket = "/tmp/.X11-unix/X%s".printf(number);
                    ro_bind_try(socket, socket);
                } else {
                    number = "";
                }
            }

            add_xauthority(number);
        }

        // Xauthority entry families. FamilyLocal covers a local connection,
        // FamilyWild an entry that applies to any host.
        private const uint16 XAUTH_FAMILY_LOCAL = 256;
        private const uint16 XAUTH_FAMILY_WILD = 65535;

        /**
         * Gives the app the X11 cookie for its own display and nothing else.
         *
         * The whole file is the wrong thing to hand over: it accumulates cookies for
         * every display and every host the user has connected to, and an X11 cookie is
         * complete control of that display. So it is parsed, filtered and passed in as
         * generated content.
         *
         * If filtering leaves nothing, the original file is bound instead. That happens
         * on a setup whose entries are written in a form this filter does not recognise,
         * and an app that cannot open its display at all is a worse outcome than one
         * that sees the other cookies.
         */
        private void add_xauthority(string display_number) {
            var xauth = Environment.get_variable("XAUTHORITY");
            if (xauth == null || xauth.strip() == "") {
                return;
            }
            var source = SandboxConfig.canonicalize(xauth.strip());
            if (!GLib.FileUtils.test(source, FileTest.EXISTS)) {
                return;
            }

            var dest = Path.build_filename(runtime_base, "Xauthority");
            var filtered = filter_xauth(source, display_number);
            if (filtered != null && filtered.length > 0) {
                var fd = data_fd_bytes(filtered);
                if (fd >= 0) {
                    add1("--perms");
                    add1("0600");
                    add2("--ro-bind-data", fd.to_string(), dest);
                    setenv("XAUTHORITY", dest);
                    return;
                }
            }

            debug("Sandbox: could not filter %s, binding it whole", source);
            add2("--ro-bind", source, dest);
            setenv("XAUTHORITY", dest);
        }

        /**
         * Rewrites an Xauthority file down to the entries that belong to this display
         * on this machine. Returns null when nothing survives.
         *
         * The format is a sequence of records, each five big-endian 16-bit lengths with
         * their bytes: family, address, display number, authorization name, and the
         * cookie itself.
         *
         * An entry with an empty display number is kept whatever display was asked for.
         * That is not laxness: mutter's Xwayland cookie file - the file in front of most
         * users of this program - writes its entries with no number at all, and
         * insisting on a match would leave every GNOME Wayland session unable to start
         * an X11 app.
         */
        private static uint8[]? filter_xauth(string path, string display_number) {
            uint8[] contents;
            try {
                if (!File.new_for_path(path).load_contents(null, out contents, null)) {
                    return null;
                }
            } catch (Error e) {
                debug("Sandbox: cannot read %s: %s", path, e.message);
                return null;
            }

            // FamilyLocal addresses are rewritten to this host's name, so an entry
            // recorded under an older hostname still matches inside the sandbox.
            var nodename = Environment.get_host_name();
            var output = new ByteArray();
            int offset = 0;
            int kept = 0;

            while (offset + 2 <= contents.length) {
                uint16 family = 0;
                uint8[] address = new uint8[0];
                uint8[] number = new uint8[0];
                uint8[] name = new uint8[0];
                uint8[] data = new uint8[0];
                if (!read_u16(contents, ref offset, out family)
                    || !read_block(contents, ref offset, out address)
                    || !read_block(contents, ref offset, out number)
                    || !read_block(contents, ref offset, out name)
                    || !read_block(contents, ref offset, out data)) {
                    break;
                }

                if (family != XAUTH_FAMILY_LOCAL && family != XAUTH_FAMILY_WILD) {
                    continue;  // another host's cookie
                }
                if (number.length > 0 && bytes_to_string(number) != display_number) {
                    continue;  // another display's cookie
                }
                if (family == XAUTH_FAMILY_LOCAL) {
                    address = nodename.data;
                }

                write_u16(output, family);
                write_block(output, address);
                write_block(output, number);
                write_block(output, name);
                write_block(output, data);
                kept++;
            }

            if (kept == 0) {
                return null;
            }
            var result = new uint8[output.len];
            Memory.copy(result, output.data, output.len);
            return result;
        }

        private static bool read_u16(uint8[] buffer, ref int offset, out uint16 value) {
            value = 0;
            if (offset + 2 > buffer.length) {
                return false;
            }
            value = (uint16) ((buffer[offset] << 8) | buffer[offset + 1]);
            offset += 2;
            return true;
        }

        private static bool read_block(uint8[] buffer, ref int offset, out uint8[] block) {
            block = new uint8[0];
            uint16 length;
            if (!read_u16(buffer, ref offset, out length)) {
                return false;
            }
            if (offset + length > buffer.length) {
                return false;
            }
            block = new uint8[length];
            for (int i = 0; i < length; i++) {
                block[i] = buffer[offset + i];
            }
            offset += length;
            return true;
        }

        private static void write_u16(ByteArray output, uint16 value) {
            uint8[] pair = { (uint8) (value >> 8), (uint8) (value & 0xff) };
            output.append(pair);
        }

        private static void write_block(ByteArray output, uint8[] block) {
            write_u16(output, (uint16) block.length);
            if (block.length > 0) {
                output.append(block);
            }
        }

        private static string bytes_to_string(uint8[] bytes) {
            var builder = new StringBuilder();
            foreach (var byte in bytes) {
                builder.append_c((char) byte);
            }
            return builder.str;
        }

        private void add_audio() {
            if (!manifest.audio) {
                return;
            }
            var pipewire = Path.build_filename(runtime_base, "pipewire-0");
            ro_bind_try(pipewire, pipewire);
            var pulse = Path.build_filename(runtime_base, "pulse", "native");
            ro_bind_try(pulse, pulse);

            // A read-only bind of a socket is still connectable, so this costs nothing.
            //
            // enable-shm=no matters twice: shared memory would carry data straight
            // across the IPC namespace the sandbox just created, and it is the surface
            // behind CVE-2026-5674, where PipeWire's PulseAudio compatibility socket
            // could be talked into loading a module and running code outside the
            // sandbox. The config lives in the runtime tmpfs rather than at
            // /etc/pulse/client.conf: /etc is bound read-only, so creating a file
            // there fails outright on any host without that file already present.
            var client_conf = Path.build_filename(runtime_base, "pulse-client.conf");
            var fd = data_fd("enable-shm=no\n");
            if (fd >= 0) {
                add2("--ro-bind-data", fd.to_string(), client_conf);
                setenv("PULSE_CLIENTCONFIG", client_conf);
            }

            dev_bind_try("/dev/snd", "/dev/snd");
        }

        private void add_gpu() {
            if (!manifest.gpu) {
                return;
            }
            // The node list flatpak grants for --device=dri, which is the only set
            // known to cover Intel, AMD, NVIDIA, Mali and ROCm without also handing
            // over unrelated hardware.
            foreach (var node in new string[] {
                "/dev/dri", "/dev/udmabuf",
                "/dev/mali", "/dev/mali0", "/dev/umplock",
                "/dev/nvidiactl", "/dev/nvidia-modeset",
                "/dev/nvidia-uvm", "/dev/nvidia-uvm-tools",
                "/dev/kfd", "/dev/ntsync"
            }) {
                dev_bind_try(node, node);
            }
            // Per-GPU NVIDIA nodes, enumerated rather than spelled out 0..19.
            foreach (var node in list_dev_nodes("nvidia")) {
                // "nvidia-modeset" and friends are handled above; only nvidiaN here.
                var suffix = node.substring("/dev/nvidia".length);
                if (suffix != "" && suffix.get_char(0).isdigit()) {
                    dev_bind_try(node, node);
                }
            }
            // NVIDIA 560+ treats its kernel module as not loaded unless
            // /sys/module/<name>/initstate is readable. Likely cause of #217.
            foreach (var module in list_dev_nodes("nvidia", "/sys/module")) {
                ro_bind_try(module, module);
            }
        }

        private void add_camera() {
            if (!manifest.camera) {
                return;
            }
            dev_bind_try("/dev/v4l", "/dev/v4l");
            foreach (var node in list_dev_nodes("video")) {
                dev_bind_try(node, node);
            }
            foreach (var node in list_dev_nodes("media")) {
                dev_bind_try(node, node);
            }
            ro_bind_try("/sys/class/video4linux", "/sys/class/video4linux");
            ro_bind_try("/sys/bus/media", "/sys/bus/media");
        }

        private void add_input() {
            if (!manifest.input) {
                return;
            }
            // /dev/input carries every input device, keyboards and mice included, so
            // this is a keylogger grant and is off by default. /dev/hidraw* is left out
            // entirely for the same reason with none of the gamepad benefit.
            dev_bind_try("/dev/input", "/dev/input");
            ro_bind_try("/sys/class/input", "/sys/class/input");
        }

        private void add_security_keys() {
            if (!manifest.security_keys) {
                return;
            }
            // Bound per node at launch, so a key plugged in later is not seen.
            foreach (var node in list_dev_nodes("hidraw")) {
                uint8[] descriptor;
                var sys = "/sys/class/hidraw/%s/device/report_descriptor".printf(Path.get_basename(node));
                try {
                    if (GLib.FileUtils.get_data(sys, out descriptor) && is_fido_descriptor(descriptor)) {
                        dev_bind_try(node, node);
                    }
                } catch (Error e) {
                    debug("Sandbox: cannot read %s: %s", sys, e.message);
                }
            }
            // udev enumerates hidraw devices here; the nodes it names are bound above.
            ro_bind_try("/sys/class/hidraw", "/sys/class/hidraw");
        }

        /**
         * Whether a HID report descriptor declares the FIDO Alliance usage page
         * (0xF1D0), the same test libfido2 makes. Walks the items rather than
         * searching bytes, which could match inside another item's data.
         */
        public static bool is_fido_descriptor(uint8[] descriptor) {
            int i = 0;
            while (i < descriptor.length) {
                uint8 prefix = descriptor[i];
                if (prefix == 0xFE) {
                    // Long item: size byte, tag byte, then data.
                    if (i + 1 >= descriptor.length) break;
                    i += 3 + descriptor[i + 1];
                    continue;
                }
                int size = prefix & 0x03;
                if (size == 3) size = 4;
                uint32 value = 0;
                for (int b = 0; b < size && i + 1 + b < descriptor.length; b++) {
                    value |= ((uint32) descriptor[i + 1 + b]) << (8 * b);
                }
                // Usage Page: global item, tag 0.
                if ((prefix & 0xFC) == 0x04 && value == 0xF1D0) return true;
                i += 1 + size;
            }
            return false;
        }

        private void add_extra_devices() {
            foreach (var category in manifest.extra_devices) {
                if (category == "usb") dev_bind_try("/dev/bus/usb", "/dev/bus/usb");
                if (category == "kvm") dev_bind_try("/dev/kvm", "/dev/kvm");
                if (category != "serial" && category != "optical") continue;
                try {
                    var dir = Dir.open("/dev");
                    string? name;
                    while ((name = dir.read_name()) != null) {
                        bool selected = false;
                        if (category == "serial") {
                            foreach (var prefix in new string[] { "ttyUSB", "ttyACM", "ttyS", "ttyAMA", "ttyTHS" }) {
                                if (name.has_prefix(prefix) && name.length > prefix.length && name[prefix.length].isdigit()) selected = true;
                            }
                        } else {
                            selected = name.has_prefix("sr") && name.length > 2 && name[2].isdigit();
                            if (name.has_prefix("sg") && name.length > 2 && name[2].isdigit()) {
                                string type;
                                if (GLib.FileUtils.get_contents("/sys/class/scsi_generic/" + name + "/device/type", out type)) selected = type.strip() == "5";
                            }
                        }
                        if (selected) dev_bind_try("/dev/" + name, "/dev/" + name);
                    }
                } catch (Error e) {
                    debug("Sandbox: device enumeration failed: %s", e.message);
                }
            }
            if (manifest.gpu && manifest.camera && manifest.input && manifest.security_keys && manifest.extra_devices.length == 4) {
                add_other_devices();
            }
        }

        /**
         * With every device permission on, the app gets every device, as with Flatpak's
         * --device=all: raw HID (hardware wallets, controllers), uinput, FUSE, tun.
         * Bound one by one rather than as /dev, which would also expose the user's
         * other terminals and every app's shared memory. A top-level node plugged in
         * later is not seen.
         */
        private void add_other_devices() {
            try {
                var dir = Dir.open("/dev");
                string? name;
                while ((name = dir.read_name()) != null) {
                    // Terminals, shared memory, and the basic nodes --dev already makes.
                    if (name in new string[] { "pts", "ptmx", "tty", "console", "shm", "mqueue", "hugepages",
                                               "null", "zero", "full", "random", "urandom" }) continue;
                    if (name.has_prefix("tty") && name.length > 3 && name[3].isdigit()) continue;
                    // Sound has its own switch, which covers the microphone too.
                    if (name == "snd" && !manifest.audio) continue;
                    var path = "/dev/" + name;
                    // Links (fd, stdin, log) point at what is above or at host sockets.
                    if (!GLib.FileUtils.test(path, FileTest.IS_SYMLINK)) dev_bind_try(path, path);
                }
            } catch (FileError e) {
                debug("Sandbox: device enumeration failed: %s", e.message);
            }
        }

        private void add_folders() {
            string? host_home_access = null;
            foreach (var name in manifest.xdg_dirs) {
                if (name == "home:ro" || name == "home:rw") host_home_access = name;
            }
            if (host_home_access != null) bind_folder(host_home_access.has_suffix(":ro") ? "--ro-bind" : "--bind", home, home, true);
            foreach (var name in manifest.xdg_dirs) {
                string runtime_mode;
                var runtime_path = SandboxConfig.runtime_grant(name, out runtime_mode);
                if (runtime_path != null) {
                    add_runtime_grant(runtime_path, runtime_mode);
                    continue;
                }
                // Bound below, once the theming they may widen is in place.
                string base_name, base_mode;
                if (SandboxConfig.base_dir_grant(name, out base_name, out base_mode) != null) continue;
                bool read_only = name.has_suffix(":ro");
                var location = (read_only || name.has_suffix(":rw")) ? name.substring(0, name.length - 3) : name;
                if (location == "home") continue;
                if (location == SSH_AGENT_TOKEN) {
                    add_ssh_agent();
                    continue;
                }
                var flag = read_only ? "--ro-bind-try" : "--bind-try";
                if (location == "removable-media") {
                    foreach (var mount_base in new string[] { "/media", "/mnt", "/run/media" }) bind_folder(flag, mount_base, mount_base, true);
                    continue;
                }
                string requested;
                var dir = xdg_dir_path(location.strip(), out requested);
                if (dir == null) {
                    continue;
                }
                bind_folder(flag, dir, dir);
                add_folder_alias(flag, requested, dir);
            }

            foreach (var entry in manifest.extra_dirs) {
                if (entry.strip() == "") {
                    continue;
                }
                string mode;
                var requested = SandboxConfig.split_mode(entry.strip(), "ro", out mode);
                // Flatpak's "create" makes a missing folder at every launch.
                if (mode == "create") DirUtils.create_with_parents(requested, 0755);
                var path = SandboxConfig.canonicalize(requested);
                var flag = mode == "ro" ? "--ro-bind-try" : "--bind-try";
                // "-try" so a folder the user has since deleted degrades to "the app
                // cannot see it" rather than "the app will not start".
                bind_folder(flag, path, path);
                add_folder_alias(flag, requested, path);
            }
            hide_host_state(host_home_access != null);
            add_own_appimage(host_home_access != null);
            string? storage = null;
            if (host_home_access != null) {
                // Host-home access must not remove the app's private writable storage.
                storage = "/run/app-manager-home";
                add2("--bind", manifest.home, storage);
                add_host_appearance(storage);
                setenv("XDG_CONFIG_HOME", storage + "/.config");
                setenv("XDG_DATA_HOME", storage + "/.local/share");
                setenv("XDG_STATE_HOME", storage + "/.local/state");
                var cache = host_cache_dir(manifest.app_id);
                if (cache != null) add2("--bind", cache, cache);
                else setenv("XDG_CACHE_HOME", storage + "/.cache");
            }
            foreach (var name in manifest.xdg_dirs) {
                string base_name, base_mode;
                var relative = SandboxConfig.base_dir_grant(name, out base_name, out base_mode);
                if (relative != null) add_base_dir_grant(relative, base_name, base_mode, storage);
            }
            // Login entries stay private even when the real home or ~/.config is
            // granted: apps that ignore XDG_CONFIG_HOME would plant an unconfined one.
            // AppAutostart mirrors them to the host.
            var autostart = AppAutostart.private_dir(manifest.home);
            var autostart_inside = Path.build_filename(home, ".config", "autostart");
            // The app owns its private home and may have swapped this folder for a
            // link to a host folder, which bwrap would follow and bind writable.
            // It is the app's own entry: drop the link and start from an empty folder.
            if (GLib.FileUtils.test(autostart, FileTest.IS_SYMLINK)) {
                GLib.FileUtils.unlink(autostart);
            }
            DirUtils.create_with_parents(autostart, 0700);
            // bwrap cannot create the mount point under a read-only bind.
            DirUtils.create_with_parents(autostart_inside, 0755);
            // Still reached through a link (.config itself): never bind what it points to.
            var expected = Path.build_filename(SandboxConfig.canonicalize(manifest.home), ".config", "autostart");
            if (SandboxConfig.canonicalize(autostart) == expected) {
                add2("--bind", autostart, autostart_inside);
            } else {
                printerr("%s: %s is reached through a link, using an empty login-entry folder instead\n", SANDBOX_RUN_VERB, autostart);
                add("--tmpfs", autostart_inside);
            }
        }

        // The template token for the ssh agent; its socket has no fixed path.
        public const string SSH_AGENT_TOKEN = "ssh-agent";

        /** The user's ssh agent: the app can sign with the loaded keys, not read them. */
        private void add_ssh_agent() {
            var socket = Environment.get_variable("SSH_AUTH_SOCK");
            if (socket == null || !GLib.FileUtils.test(socket, FileTest.EXISTS)) return;
            var inside = Path.build_filename(runtime_base, DATA_DIRNAME, SSH_AGENT_TOKEN);
            add2("--ro-bind", socket, inside);
            setenv("SSH_AUTH_SOCK", inside);
        }

        /**
         * A host folder under $XDG_RUNTIME_DIR, bound at its own path: Nextcloud's
         * file-manager socket, Discord's IPC folder. The runtime dir is wiped at
         * logout, so "create" makes the folder again at every launch, as flatpak does.
         */
        private void add_runtime_grant(string relative, string mode) {
            var path = Path.build_filename(runtime_base, relative);
            if (mode == "create" && DirUtils.create_with_parents(path, 0700) != 0) {
                warning("Sandbox: cannot create %s: %s", path, Posix.strerror(Posix.errno));
                return;
            }
            if (!GLib.FileUtils.test(path, FileTest.EXISTS)) return;
            // A symlink must not lead the grant onto what runtime_grant refuses.
            var base_dir = SandboxConfig.canonicalize(runtime_base);
            var source = SandboxConfig.canonicalize(path);
            string ignored;
            if (!source.has_prefix(base_dir + "/")
                || SandboxConfig.runtime_grant("xdg-run/" + source.substring(base_dir.length + 1), out ignored) == null) {
                warning("Sandbox: refusing runtime grant %s, it resolves to %s", relative, source);
                return;
            }
            add2(mode == "ro" ? "--ro-bind-try" : "--bind-try", source, path);
        }

        /**
         * Binds a granted folder a second time, at the path it was named by, when that
         * name reached it through a symlink.
         *
         * A grant is always mounted at its canonicalized path, because that is the only
         * form bwrap can mount at all. But it is not the form anything asks for: with
         * ~/Music a symlink to ~/Nextcloud/Music - a Nextcloud, Syncthing or
         * separate-partition setup, so not a rare one - the app asks GLib for the music
         * directory, gets /home/<user>/Music, and finds nothing there, because the
         * private home contains no such symlink. The folder is mounted and unreachable.
         *
         * A --symlink would reproduce the host exactly, but bwrap creates it inside the
         * real private home and dies outright if anything already occupies the name,
         * which an app that made the directory itself before the grant existed will
         * have. A second bind has neither problem: it mounts over an existing directory
         * and creates a missing one.
         */
        private void add_folder_alias(string flag, string requested, string resolved) {
            if (requested == resolved || !Path.is_absolute(requested)) {
                return;
            }
            if ("home:ro" in manifest.xdg_dirs || "home:rw" in manifest.xdg_dirs) return;
            // Never over the private home itself, which would undo it entirely.
            if (requested == home) {
                return;
            }
            bind_folder(flag, resolved, requested);
        }

        // A folder grant bound so far; broad ones are the home and removable media.
        private class FolderBind {
            public string flag;
            public string source;
            public string dest;
            public bool broad;
        }
        private Gee.ArrayList<FolderBind> folder_binds = new Gee.ArrayList<FolderBind>();

        private void bind_folder(string flag, string source, string dest, bool broad = false) {
            add2(flag, source, dest);
            var bind = new FolderBind();
            bind.flag = flag;
            bind.source = source;
            bind.dest = dest;
            bind.broad = broad;
            folder_binds.add(bind);
        }

        // AppManager's own folders: the apps folder, its data and its cache.
        private string[] host_state_dirs() {
            var dirs = new Gee.ArrayList<string>();
            if (manifest.appimage.strip() != "") dirs.add(Path.get_dirname(manifest.appimage));
            dirs.add(Path.build_filename(Environment.get_user_data_dir(), DATA_DIRNAME));
            dirs.add(Path.build_filename(Environment.get_user_cache_dir(), DATA_DIRNAME));
            return dirs.to_array();
        }

        /**
         * Hides what a folder grant exposes of AppManager itself, as flatpak hides
         * ~/.var/app and its own folder from apps with host or home access: the apps
         * folder (other apps' AppImages and private homes, AppManager's own binary),
         * the data folder (app list and sandbox manifests, so an app cannot widen its
         * own sandbox) and the cache (every sandbox's cache). A sandbox without home
         * access sees none of them either. A folder granted inside one of them is
         * bound again on top: an explicit grant still wins.
         */
        private void hide_host_state(bool home_shared) {
            var hidden = new Gee.ArrayList<string>();
            foreach (var path in host_state_dirs()) {
                // bwrap would have to create a missing mount point, which fails under
                // a read-only grant and litters the host under a writable one.
                if (!GLib.FileUtils.test(path, FileTest.IS_DIR)) continue;
                var resolved = SandboxConfig.canonicalize(path);
                bool granted = false;
                foreach (var bind in folder_binds) {
                    if (!bind.broad && SandboxConfig.canonicalize(bind.source) == resolved) granted = true;
                }
                if (granted) continue;
                foreach (var bind in folder_binds) {
                    var source = SandboxConfig.canonicalize(bind.source);
                    if (!resolved.has_prefix(source + "/")) continue;
                    var dest = bind.dest + resolved.substring(source.length);
                    // Never the home itself or above it (an apps folder set to ~).
                    if (dest == home || home.has_prefix(dest + "/") || dest in hidden) continue;
                    add("--tmpfs", dest);
                    hidden.add(dest);
                }
            }
            foreach (var bind in folder_binds) {
                if (bind.broad) continue;
                foreach (var dest in hidden) {
                    if (bind.dest.has_prefix(dest + "/")) {
                        add2(bind.flag, bind.source, bind.dest);
                        break;
                    }
                }
            }
            // The app's own cache sits in AppManager's. With the home shared it is
            // bound again right after this anyway.
            var cache = host_cache_dir(manifest.app_id);
            if (cache == null || home_shared) return;
            foreach (var dest in hidden) {
                if (cache.has_prefix(dest + "/")) {
                    add2("--bind", cache, cache);
                    break;
                }
            }
        }

        /**
         * The app's own file, read-only where $APPIMAGE names it: apps read it, or
         * run it again for a new instance. The folder around it stays hidden or is
         * not in the sandbox at all, so the file is bound alone, after the hiding.
         */
        private void add_own_appimage(bool home_shared) {
            if (!GLib.FileUtils.test(manifest.appimage, FileTest.IS_REGULAR)) return;
            var file = SandboxConfig.canonicalize(manifest.appimage);
            var dir = Path.get_dirname(file);
            var dests = new Gee.ArrayList<string>();
            // A private home has none of the host's links: there the path as named.
            bool as_named = !home_shared && manifest.appimage.has_prefix(home + "/");
            foreach (var bind in folder_binds) {
                var source = SandboxConfig.canonicalize(bind.source);
                // A grant of the apps folder itself shows the file, as that grant allows.
                if (!bind.broad && source == dir) return;
                // Wherever a grant shows the folder: emptied above, or the home itself.
                if (dir == source || dir.has_prefix(source + "/")) dests.add(bind.dest + file.substring(source.length));
                // A granted folder is on the way, and a link in it would stop bwrap.
                if (manifest.appimage.has_prefix(bind.dest + "/")) as_named = false;
            }
            var dest = as_named ? manifest.appimage : file;
            if (!(dest in dests) && private_home_mount_point(dest, home_shared)) dests.add(dest);
            foreach (var path in dests) ro_bind_try(file, path);
        }

        /**
         * Whether bwrap can make a file's mount point at `dest`. In the private home
         * the app owns the way there, and bwrap does not start when a link or a
         * folder sits on it: the app then goes without the file. Nothing is made
         * here, since a link on the way could lead out of the private home.
         */
        private bool private_home_mount_point(string dest, bool home_shared) {
            if (home_shared || !dest.has_prefix(home + "/")) return true;
            var point = manifest.home;
            var names = dest.substring(home.length + 1).split("/");
            for (int i = 0; i < names.length; i++) {
                point = Path.build_filename(point, names[i]);
                if (GLib.FileUtils.test(point, FileTest.IS_SYMLINK)) return false;
                // bwrap makes what is missing from here on.
                if (!GLib.FileUtils.test(point, FileTest.EXISTS)) return true;
                // Folders on the way, a file at the end.
                if (GLib.FileUtils.test(point, FileTest.IS_DIR) == (i == names.length - 1)) return false;
            }
            return true;
        }

        /**
         * A folder of the host's XDG config or data home, bound where the app reads
         * it, under its own XDG home, as flatpak binds it into ~/.var/app/<id>. It
         * comes after the read-only theming bind it may widen: Inkscape asks for
         * ~/.config/gtk-3.0 writable to keep GTK bookmarks.
         */
        private void add_base_dir_grant(string relative, string base_name, string mode, string? storage) {
            var inside_home = storage ?? home;
            var inside = base_name == "config" ? Path.build_filename(inside_home, ".config")
                                               : Path.build_filename(inside_home, ".local", "share");
            var path = Path.build_filename(SandboxConfig.host_base_dir(base_name), relative);
            if (mode == "create" && DirUtils.create_with_parents(path, 0700) != 0) {
                warning("Sandbox: cannot create %s: %s", path, Posix.strerror(Posix.errno));
                return;
            }
            if (!GLib.FileUtils.test(path, FileTest.EXISTS)) return;
            // A symlink must not lead the grant out of what the theming bind already
            // shows or, for any other folder, out of the XDG home, nor onto the home,
            // the login entries or AppManager's own folders.
            var source = SandboxConfig.canonicalize(path);
            var root = SandboxConfig.shared_appearance_root(path);
            var shown = SandboxConfig.canonicalize(root ?? SandboxConfig.host_base_dir(base_name));
            var real_home = SandboxConfig.canonicalize(home);
            var refused = new Gee.ArrayList<string>();
            foreach (var dir in host_state_dirs()) refused.add(SandboxConfig.canonicalize(dir));
            refused.add(SandboxConfig.canonicalize(Path.build_filename(Environment.get_user_config_dir(), "autostart")));
            bool blocked = !((root != null && source == shown) || source.has_prefix(shown + "/"))
                || source == real_home || real_home.has_prefix(source + "/");
            foreach (var dir in refused) blocked = blocked || source == dir || source.has_prefix(dir + "/");
            if (blocked) {
                warning("Sandbox: refusing xdg-%s grant %s, it resolves to %s", base_name, relative, source);
                return;
            }
            add2(mode == "ro" ? "--ro-bind-try" : "--bind-try", source, Path.build_filename(inside, relative));
        }

        private void add_buses() {
            if (bus_socket_dir != null) {
                // bwrap mounts before the proxy listens, so the directory is bound
                // and its sockets linked to where the app looks for them.
                add2("--ro-bind", bus_socket_dir, bus_socket_dir);
            }
            if (manifest.full_session_bus) {
                // No proxy: the real socket, and with it every desktop service. The user
                // asked for this explicitly and the UI says what it costs.
                var socket = host_session_bus_socket();
                if (socket != null) {
                    var dest = Path.build_filename(runtime_base, "bus");
                    add2("--ro-bind", socket, dest);
                    setenv("DBUS_SESSION_BUS_ADDRESS", "unix:path=%s".printf(dest));
                }
                // GSettings uses dconf here. dconf flags a rewritten database in
                // $XDG_RUNTIME_DIR/dconf; behind the private runtime dir the app never
                // sees the flag and keeps reading the copy it opened at start, so even
                // its own writes revert. Nothing new: the full bus reaches dconf anyway.
                var dconf = Path.build_filename(runtime_base, "dconf");
                add2("--bind-try", dconf, dconf);
            } else if (session_bus_socket != null) {
                var dest = Path.build_filename(runtime_base, "bus");
                bind_bus_socket(session_bus_socket, dest);
                setenv("DBUS_SESSION_BUS_ADDRESS", "unix:path=%s".printf(dest));
            }
            if (system_bus_socket != null) {
                // Both spellings: some apps have /var/run baked in.
                bind_bus_socket(system_bus_socket, "/run/dbus/system_bus_socket");
                bind_bus_socket(system_bus_socket, "/var/run/dbus/system_bus_socket");
            } else if (manifest.system_bus_access == "full") {
                var address = Environment.get_variable("DBUS_SYSTEM_BUS_ADDRESS") ?? "unix:path=/run/dbus/system_bus_socket";
                var socket = socket_path_in(address);
                if (socket != null) {
                    add2("--ro-bind", socket, "/run/dbus/system_bus_socket");
                    add2("--ro-bind", socket, "/var/run/dbus/system_bus_socket");
                    setenv("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/run/dbus/system_bus_socket");
                }
            }
        }

        // Where the accessibility bus socket lands inside the sandbox. Flatpak's path,
        // so that anything already taught to expect it finds it.
        private const string A11Y_BUS_PATH = "/run/flatpak/at-spi-bus";

        /**
         * The accessibility bus, which is a bus of its own and needs a socket and an
         * address of its own.
         *
         * A toolkit finds it by asking the session bus for the address and connecting to
         * whatever path comes back - a host path, which is not the sandbox's to reach.
         * Both ways of failing at that were reported: on a filtered bus the lookup is
         * refused outright ("ServiceUnknown", because org.a11y.Bus is not in the rules),
         * and on a full session bus the lookup succeeds and hands back a path with
         * nothing bound behind it ("Could not connect: No such file or directory").
         *
         * So the address is resolved outside, the socket bound at a fixed path, and
         * AT_SPI_BUS_ADDRESS set - which every toolkit checks before doing the lookup,
         * so the lookup never happens. --clearenv means it has to be set explicitly.
         */
        private void add_a11y_bus() {
            if (a11y_bus_socket == null) {
                return;
            }
            bind_bus_socket(a11y_bus_socket, A11Y_BUS_PATH);
            setenv("AT_SPI_BUS_ADDRESS", "unix:path=%s".printf(A11Y_BUS_PATH));
        }

        // A proxy socket in bus_socket_dir may not exist yet, so it is linked from the
        // bound directory. Anything else is bound as before.
        private void bind_bus_socket(string socket, string dest) {
            if (bus_socket_dir != null && Path.get_dirname(socket) == bus_socket_dir) {
                add2("--symlink", socket, dest);
            } else {
                add2("--ro-bind", socket, dest);
            }
        }

        /**
         * Installs the seccomp filter, unless the caller supplied one already.
         *
         * A build without libseccomp gets no filter. That is a weaker sandbox, not a
         * broken one - the mount and user-namespace routes are already closed by
         * --unshare-user and --disable-userns - so it is logged rather than refused.
         * compose() keeps --disable-userns then, whatever the app wants.
         */
        private void add_seccomp() {
            if (seccomp_fd >= 0) {
                return;
            }
            // Tracing stays off with host pids shared: the app could attach to any of
            // the user's programs, not only its own.
            var fd = Seccomp.build_fd(manifest.bluetooth, manifest.devel && !manifest.share_processes, own_sandbox);
            if (fd < 0) {
                debug("Sandbox: no seccomp filter available; syscall filtering is off");
                return;
            }
            seccomp_fd = fd;
        }

        // ── helpers ─────────────────────────────────────────────────────────────

        private void add1(string a) {
            args.add(a);
        }

        private void add(string a, string b) {
            args.add(a);
            args.add(b);
        }

        private void add2(string a, string b, string c) {
            args.add(a);
            args.add(b);
            args.add(c);
        }

        private void ro_bind_try(string src, string dest) {
            add2("--ro-bind-try", src, dest);
        }

        private void dev_bind_try(string src, string dest) {
            add2("--dev-bind-try", src, dest);
        }

        private void setenv(string name, string value) {
            add2("--setenv", name, value);
        }

        private void copy_env(string name) {
            var value = Environment.get_variable(name);
            if (value != null) {
                setenv(name, value);
            }
        }

        // An unset or empty search path means the XDG spec default, which a bare
        // prepend would otherwise replace.
        private void prepend_env(string name, string dir, string spec_default) {
            var value = Environment.get_variable(name);
            setenv(name, dir + ":" + (value == null || value == "" ? spec_default : value));
        }

        /**
         * Hands `content` to bwrap through a pipe and returns the read end's number,
         * remembering it so close_fds() can clean up.
         */
        private int data_fd(string content) {
            return data_fd_bytes(content.data);
        }

        private int data_fd_bytes(uint8[] bytes) {
            var fd = content_fd(bytes);
            if (fd >= 0) {
                data_fds.add(fd);
            }
            return fd;
        }

        /**
         * Puts `bytes` in a pipe and returns the read end's number, for passing to a
         * child that expects to read a generated file from a numbered descriptor -
         * bwrap's --ro-bind-data, and xdg-dbus-proxy's --args.
         *
         * Takes bytes rather than a string because the proxy's argument list is
         * NUL-separated, and a Vala string ends at its first NUL.
         *
         * Everything passed this way is a few hundred bytes at most, comfortably inside
         * the pipe buffer, so writing it here and closing the write end cannot block and
         * needs no helper thread. The caller owns the returned descriptor.
         */
        public static int content_fd(uint8[] bytes) {
            int[] fds = new int[2];
            if (Posix.pipe(fds) != 0) {
                warning("Sandbox: cannot create data pipe: %s", Posix.strerror(Posix.errno));
                return -1;
            }
            ssize_t written = 0;
            while (written < bytes.length) {
                var n = Posix.write(fds[1], (void*) ((uint8*) bytes + written), bytes.length - written);
                if (n < 0) {
                    if (Posix.errno == Posix.EINTR) {
                        continue;
                    }
                    warning("Sandbox: cannot write sandbox data pipe: %s", Posix.strerror(Posix.errno));
                    Posix.close(fds[0]);
                    Posix.close(fds[1]);
                    return -1;
                }
                written += n;
            }
            Posix.close(fds[1]);
            return fds[0];
        }

        /**
         * Existing entries of `parent` (/dev unless given) whose name starts with
         * `prefix`. Enumerated rather than guessed at so the command line only names
         * hardware that is actually present.
         */
        private static Gee.ArrayList<string> list_dev_nodes(string prefix, string parent = "/dev") {
            var found = new Gee.ArrayList<string>();
            try {
                var dir = Dir.open(parent);
                string? name;
                while ((name = dir.read_name()) != null) {
                    if (name.has_prefix(prefix)) {
                        found.add(Path.build_filename(parent, name));
                    }
                }
            } catch (Error e) {
                debug("Sandbox: cannot scan %s: %s", parent, e.message);
            }
            return found;
        }

        /**
         * The real path of one of the six offered XDG user directories, or null when it
         * is unset, missing, or resolves to the home directory itself - binding $HOME
         * would undo the private home the sandbox exists to provide.
         *
         * `requested` returns the unresolved path, which is what the app will ask for.
         * See add_folder_alias().
         */
        public static string? xdg_dir_path(string name, out string requested) {
            requested = "";
            UserDirectory which;
            switch (name) {
                case "downloads": which = UserDirectory.DOWNLOAD; break;
                case "documents": which = UserDirectory.DOCUMENTS; break;
                case "desktop":   which = UserDirectory.DESKTOP; break;
                case "pictures":  which = UserDirectory.PICTURES; break;
                case "videos":    which = UserDirectory.VIDEOS; break;
                case "music":     which = UserDirectory.MUSIC; break;
                case "public-share": which = UserDirectory.PUBLIC_SHARE; break;
                case "templates": which = UserDirectory.TEMPLATES; break;
                default:
                    debug("Sandbox: unknown XDG directory \"%s\"", name);
                    return null;
            }
            var dir = Environment.get_user_special_dir(which);
            if (dir == null || dir.strip() == "") {
                return null;
            }
            var resolved = SandboxConfig.canonicalize(dir);
            if (resolved == Environment.get_home_dir() || !GLib.FileUtils.test(resolved, FileTest.IS_DIR)) {
                return null;
            }
            requested = dir;
            return resolved;
        }

        /**
         * The host session bus socket, from DBUS_SESSION_BUS_ADDRESS. Returns null for
         * an abstract-socket address, which cannot be bind-mounted at all - those are
         * reached through the network namespace instead, and there is nothing to do.
         */
        public static string? host_session_bus_socket() {
            var address = Environment.get_variable("DBUS_SESSION_BUS_ADDRESS");
            if (address == null || address.strip() == "") {
                var fallback = Path.build_filename(AppPaths.sandbox_runtime_base, "bus");
                return GLib.FileUtils.test(fallback, FileTest.EXISTS) ? fallback : null;
            }
            var socket = socket_path_in(address);
            if (socket == null) {
                debug("Sandbox: no bindable session bus socket in DBUS_SESSION_BUS_ADDRESS");
            }
            return socket;
        }

        /**
         * The socket path named by a D-Bus address, or null when it names none. An
         * abstract socket has no path and cannot be bind-mounted at all.
         */
        public static string? socket_path_in(string address) {
            foreach (var part in address.strip().split(",")) {
                var field = part.strip();
                // "unix:path=/run/user/1000/bus" - the only form that can be bound.
                var index = field.index_of("path=");
                if (index >= 0) {
                    var path = field.substring(index + "path=".length);
                    if (path != "" && GLib.FileUtils.test(path, FileTest.EXISTS)) {
                        return path;
                    }
                }
            }
            return null;
        }

        /**
         * Whether the installed bwrap understands `flag`. Only used for options added
         * after the oldest bwrap still in wide use, so that an older one degrades to a
         * slightly weaker sandbox instead of refusing to start the app.
         */
        private static bool supports_flag(string flag) {
            if (cached_help == null) {
                var bwrap = AppPaths.bwrap_path;
                cached_help = "";
                if (bwrap != null) {
                    try {
                        string out_str, err_str;
                        int status;
                        Process.spawn_sync(null, new string[] { bwrap, "--help" }, null,
                            SpawnFlags.SEARCH_PATH, null, out out_str, out err_str, out status);
                        cached_help = "%s%s".printf(out_str ?? "", err_str ?? "");
                    } catch (SpawnError e) {
                        debug("Sandbox: cannot query bwrap options: %s", e.message);
                    }
                }
            }
            return cached_help.contains(flag);
        }
    }
}
