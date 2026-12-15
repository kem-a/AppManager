namespace AppManager.Core {
    /** What the app's own login setting has done (AppAutostart.own_entry). */
    public enum OwnAutostart {
        NONE,
        ENABLED,
        // Runs a program from the AppImage's temporary mount, which is gone at login.
        BROKEN
    }

    /**
     * Login entries of installed apps. The app's own setting switches them on and off,
     * and so does the "Start at Login" switch while that setting is off or missing.
     * An app gets one entry, and its own setting wins over the switch.
     *
     * A sandboxed app writes its entry into its private home (SandboxBwrap binds that
     * folder over ~/.config/autostart even when the real home is granted), where the
     * session never looks. sandbox-run mirrors it to the host as an entry running the
     * app's sandboxed Exec line with the app's own arguments. Only the arguments are
     * taken: the program an app names is often its temporary mount, and running it
     * directly would skip the sandbox. An app can only change its entry while it
     * runs, and it runs only under sandbox-run, so no AppManager window is needed.
     * What it wrote in the real folder before it was sandboxed is removed.
     *
     * An unsandboxed app writes the real entry itself and is left alone: an entry
     * it gets wrong is for its upstream to fix.
     */
    public class AppAutostart {
        private const string MARKER = "X-AppManager-Autostart";
        // Set on an entry the switch made. sandbox-run keeps it: only the GUI has the
        // record to rewrite it from.
        private const string USER_MARKER = "X-AppManager-Autostart-User";
        private const string PREFIX = "appmanager-";
        private const string PORTAL_ENTRY = "appmanager-portal.desktop";
        // Meaningless at login; systemd's autostart generator drops them too.
        private const string[] FIELD_CODES = { "%f", "%F", "%u", "%U", "%d", "%D", "%n", "%N", "%i", "%c", "%k", "%v", "%m" };
        private const string[] SHELLS = { "sh", "bash", "dash", "zsh" };

        /**
         * Own prefix instead of the app's desktop file name, which unsandboxed apps
         * like Bitwarden use for the entry they write themselves.
         */
        public static string? entry_path(string? desktop_file) {
            if (desktop_file == null || desktop_file.strip() == "") {
                return null;
            }
            return Path.build_filename(autostart_dir(), PREFIX + Path.get_basename(desktop_file));
        }

        private static string autostart_dir() {
            return Path.build_filename(Environment.get_user_config_dir(), "autostart");
        }

        /** The host folder the sandboxed app uses as its autostart folder. */
        public static string private_dir(string sandbox_home) {
            return Path.build_filename(sandbox_home, ".config", "autostart");
        }

        /**
         * Mirrors a sandboxed record's own entry, else writes the switch's entry when
         * it is on and the app has none of its own.
         */
        public static void sync_record(InstallationRecord record) {
            var path = entry_path(record.desktop_file);
            if (path != null) {
                var own = own_entry(record);
                string? contents = null;
                if (record.sandbox_enabled() && own != OwnAutostart.NONE) {
                    var args = requested_args(private_dir(SandboxConfig.sandbox_home_path(record)));
                    contents = build_entry(record.id, record.desktop_file, args ?? new string[0]);
                } else if (own == OwnAutostart.NONE && record.autostart_enabled && !record.is_self_app()) {
                    contents = build_entry(record.id, record.desktop_file, user_args(record), record);
                }
                sync_lock.lock();
                put_entry(path, record.desktop_file, contents);
                sync_lock.unlock();
            }
            if (record.sandbox_enabled()) {
                remove_leftovers({ record });
            }
        }

        /**
         * Turns the switch off when the app's own setting took over, or when its entry
         * was removed outside AppManager (another autostart editor, or sandbox-run after
         * the app's own entry had replaced it). Returns whether the record changed.
         */
        public static bool reconcile(InstallationRecord record) {
            if (!record.autostart_enabled) {
                return false;
            }
            var path = entry_path(record.desktop_file);
            if (path != null && is_user_entry(path) && own_entry(record) == OwnAutostart.NONE) {
                return false;
            }
            record.autostart_enabled = false;
            sync_record(record);
            return true;
        }

        /**
         * Runs when AppManager starts. Turns off switches the app took over, brings our
         * entries in line with their records, which drops mirrored ones of apps that
         * are not sandboxed, and removes leftovers. Reads the one autostart folder, not
         * every app's private one: sandbox-run keeps those in step. Our entries no
         * record names are left alone, as another registry (a run with its own
         * XDG_DATA_HOME) may own them. Returns whether a record changed.
         */
        public static bool refresh(InstallationRecord[] records) {
            bool changed = false;
            foreach (var record in records) {
                changed = reconcile(record) || changed;
            }
            var names = new Gee.HashSet<string>();
            try {
                var listing = Dir.open(autostart_dir());
                string? name;
                while ((name = listing.read_name()) != null) {
                    names.add(name);
                }
            } catch (FileError e) {
                return changed;
            }
            foreach (var record in records) {
                var path = entry_path(record.desktop_file);
                if (path != null && Path.get_basename(path) in names) {
                    sync_record(record);
                }
            }
            remove_leftovers(records);
            return changed;
        }

        /**
         * Deletes the entries in the real folder that start a sandboxed record's
         * AppImage directly. The app wrote them before it was sandboxed, or an
         * instance started back then still runs; the next login would start it
         * unconfined.
         */
        private static void remove_leftovers(InstallationRecord[] records) {
            var appimages = new Gee.HashSet<string>();
            foreach (var record in records) {
                if (record.sandbox_enabled() && (record.installed_path ?? "") != "") {
                    appimages.add(SandboxConfig.canonicalize(record.installed_path));
                }
            }
            if (appimages.size == 0) {
                return;
            }
            var group = KeyFileDesktop.GROUP;
            var leftovers = new Gee.ArrayList<string>();
            try {
                var listing = Dir.open(autostart_dir());
                string? name;
                while ((name = listing.read_name()) != null) {
                    if (!name.has_suffix(".desktop") || name.has_prefix(PREFIX)) {
                        continue;
                    }
                    var path = Path.build_filename(autostart_dir(), name);
                    try {
                        var keyfile = new KeyFile();
                        keyfile.load_from_file(path, KeyFileFlags.NONE);
                        string[] argv;
                        Shell.parse_argv(keyfile.get_string(group, "Exec"), out argv);
                        int i = program_index(argv);
                        if (i < argv.length && Path.is_absolute(argv[i])
                            && SandboxConfig.canonicalize(argv[i]) in appimages) {
                            leftovers.add(path);
                        }
                    } catch (Error e) {
                        debug("Ignoring autostart entry %s: %s", path, e.message);
                    }
                }
            } catch (FileError e) {
                return;
            }
            foreach (var path in leftovers) {
                try {
                    File.new_for_path(path).delete();
                    debug("Removed autostart entry %s of a sandboxed app", path);
                } catch (Error e) {
                    warning("Failed to remove autostart entry %s: %s", path, e.message);
                }
            }
        }

        /**
         * Syncs on every change while the app runs. An app that stays in the tray all
         * session may switch login start on, and a session that ends hard never
         * reaches the sync after it exits. Returns the loop to quit once the app has
         * exited, or null when nothing is watched.
         */
        public static MainLoop? watch(string record_id, string sandbox_home, string? desktop_file) {
            var dir = private_dir(sandbox_home);
            if (entry_path(desktop_file) == null || DirUtils.create_with_parents(dir, 0700) != 0) {
                return null;
            }
            // A monitor reports to the context that is thread-default when it is made.
            var context = new MainContext();
            context.push_thread_default();
            FileMonitor? monitor = null;
            try {
                monitor = File.new_for_path(dir).monitor_directory(FileMonitorFlags.WATCH_MOVES);
            } catch (Error e) {
                warning("Sandbox: cannot watch %s: %s", dir, e.message);
            }
            context.pop_thread_default();
            if (monitor == null) {
                return null;
            }
            monitor.changed.connect((file, other, event) => {
                // CHANGES_DONE_HINT follows the writes, which arrive as CHANGED.
                if (event != FileMonitorEvent.CHANGED && event != FileMonitorEvent.ATTRIBUTE_CHANGED) {
                    sync(record_id, sandbox_home, desktop_file);
                }
            });
            var loop = new MainLoop(context);
            new Thread<void>("autostart", () => {
                loop.run();
                monitor.cancel();
            });
            return loop;
        }

        // The watch and the portal sync from their own threads.
        private static Mutex sync_lock;

        /** Returns whether a host entry is in place afterwards. */
        public static bool sync(string record_id, string sandbox_home, string? desktop_file) {
            sync_lock.lock();
            try {
                return write_host_entry(record_id, sandbox_home, desktop_file);
            } finally {
                sync_lock.unlock();
            }
        }

        private static bool write_host_entry(string record_id, string sandbox_home, string? desktop_file) {
            var path = entry_path(desktop_file);
            if (path == null || sandbox_home.strip() == "") {
                return false;
            }
            var args = requested_args(private_dir(sandbox_home));
            if (args == null && is_user_entry(path)) {
                return true;
            }
            return put_entry(path, desktop_file, (args != null) ? build_entry(record_id, desktop_file, args) : null);
        }

        // Writes the entry, or removes ours when there is nothing to write. Returns
        // whether an entry is in place afterwards.
        private static bool put_entry(string path, string desktop_file, string? contents) {
            if (contents == null) {
                remove(desktop_file);
                return false;
            }
            try {
                string current = "";
                // Apps that recreate their entry on every launch must not churn it.
                if (GLib.FileUtils.test(path, FileTest.EXISTS)
                    && GLib.FileUtils.get_contents(path, out current) && current == contents) {
                    return true;
                }
                DirUtils.create_with_parents(Path.get_dirname(path), 0755);
                GLib.FileUtils.set_contents(path, contents);
                return true;
            } catch (FileError e) {
                warning("Failed to write autostart entry %s: %s", path, e.message);
                return false;
            }
        }

        /**
         * The entry of an app that asked the Background portal (SandboxPortal) instead
         * of writing one. It goes into the app's private folder like one the app wrote,
         * so the mirror treats both alike. Null removes it.
         *
         * The app owns that folder and can swap any part of the path for a link to a
         * host folder while it runs, so every component is opened without following
         * links. The file appears by rename: the watch never reads a partial entry.
         */
        public static bool set_portal_entry(string sandbox_home, string[]? commandline) {
            int dir = Posix.open(sandbox_home, Posix.O_RDONLY | Posix.O_DIRECTORY | Posix.O_CLOEXEC);
            foreach (var name in new string[] { ".config", "autostart" }) {
                if (dir < 0) {
                    return false;
                }
                Posix.mkdirat(dir, name, 0700);
                int next = Posix.openat(dir, name, Posix.O_RDONLY | Posix.O_DIRECTORY | Posix.O_NOFOLLOW | Posix.O_CLOEXEC);
                Posix.close(dir);
                dir = next;
            }
            if (dir < 0) {
                return false;
            }
            bool done;
            if (commandline == null) {
                done = Posix.unlinkat(dir, PORTAL_ENTRY, 0) == 0 || Posix.errno == Posix.ENOENT;
            } else {
                var line = new StringBuilder();
                foreach (var arg in commandline) {
                    line.append(line.len > 0 ? " " : "").append(Shell.quote(arg));
                }
                var entry = new KeyFile();
                entry.set_string(KeyFileDesktop.GROUP, "Type", "Application");
                entry.set_string(KeyFileDesktop.GROUP, "Name", "Autostart");
                // Only the arguments are mirrored; a request without a command still
                // needs a program for the entry to be one.
                entry.set_string(KeyFileDesktop.GROUP, "Exec", line.len > 0 ? line.str : "app");
                var contents = entry.to_data();
                var temporary = PORTAL_ENTRY + ".new";
                int fd = Posix.openat(dir, temporary,
                    Posix.O_WRONLY | Posix.O_CREAT | Posix.O_TRUNC | Posix.O_NOFOLLOW | Posix.O_CLOEXEC, 0644);
                done = fd >= 0 && Posix.write(fd, contents, contents.length) == contents.length;
                if (fd >= 0) {
                    Posix.close(fd);
                }
                done = done && Posix.renameat(dir, temporary, dir, PORTAL_ENTRY) == 0;
                if (!done) {
                    Posix.unlinkat(dir, temporary, 0);
                }
            }
            Posix.close(dir);
            return done;
        }

        public static void remove(string? desktop_file) {
            var path = entry_path(desktop_file);
            if (path == null || !GLib.FileUtils.test(path, FileTest.EXISTS)) {
                return;
            }
            try {
                var keyfile = new KeyFile();
                keyfile.load_from_file(path, KeyFileFlags.NONE);
                if (keyfile.has_key(KeyFileDesktop.GROUP, MARKER)) {
                    File.new_for_path(path).delete();
                }
            } catch (Error e) {
                warning("Failed to remove autostart entry %s: %s", path, e.message);
            }
        }

        // Arguments of the first enabled entry the app wrote, or null when it has
        // none. Hidden and X-GNOME-Autostart-enabled are how apps switch it off.
        private static string[]? requested_args(string dir) {
            var names = new Gee.ArrayList<string>();
            try {
                var listing = Dir.open(dir);
                string? name;
                while ((name = listing.read_name()) != null) {
                    if (name.has_suffix(".desktop")) {
                        names.add(name);
                    }
                }
            } catch (FileError e) {
                return null;
            }
            names.sort();
            var group = KeyFileDesktop.GROUP;
            foreach (var name in names) {
                try {
                    var keyfile = new KeyFile();
                    keyfile.load_from_file(Path.build_filename(dir, name), KeyFileFlags.NONE);
                    if (!is_enabled(keyfile)) {
                        continue;
                    }
                    string[] argv;
                    Shell.parse_argv(keyfile.get_string(group, "Exec"), out argv);
                    return app_args(argv);
                } catch (Error e) {
                    debug("Sandbox: ignoring autostart entry %s: %s", name, e.message);
                }
            }
            return null;
        }

        private static bool is_enabled(KeyFile keyfile) throws KeyFileError {
            var group = KeyFileDesktop.GROUP;
            if (keyfile.has_key(group, "Hidden") && keyfile.get_boolean(group, "Hidden")) {
                return false;
            }
            return !keyfile.has_key(group, "X-GNOME-Autostart-enabled")
                || keyfile.get_boolean(group, "X-GNOME-Autostart-enabled");
        }

        /**
         * The app's own login entry. Exact for a sandboxed app: an enabled entry in its
         * private folder. For any other app a guess over the real folder: an enabled
         * entry whose program is the AppImage (by path, through PATH or a launcher
         * link) or lies in the extracted folder, or whose file name is the app's
         * desktop file name, as Bitwarden's is. A miss means two entries, a false
         * match a locked switch.
         */
        public static OwnAutostart own_entry(InstallationRecord record) {
            if (record.sandbox_enabled()) {
                return requested_args(private_dir(SandboxConfig.sandbox_home_path(record))) != null
                    ? OwnAutostart.ENABLED : OwnAutostart.NONE;
            }
            var installed = (record.installed_path ?? "").strip();
            var desktop_name = Path.get_basename(record.desktop_file ?? "");
            if (installed == "") {
                return OwnAutostart.NONE;
            }
            installed = SandboxConfig.canonicalize(installed);
            var group = KeyFileDesktop.GROUP;
            try {
                var listing = Dir.open(autostart_dir());
                string? name;
                while ((name = listing.read_name()) != null) {
                    if (!name.has_suffix(".desktop") || name.has_prefix(PREFIX)) {
                        continue;
                    }
                    try {
                        var keyfile = new KeyFile();
                        keyfile.load_from_file(Path.build_filename(autostart_dir(), name), KeyFileFlags.NONE);
                        if (!is_enabled(keyfile)) {
                            continue;
                        }
                        string[] argv;
                        Shell.parse_argv(keyfile.get_string(group, "Exec"), out argv);
                        int i = program_index(argv);
                        var program = (i < argv.length) ? argv[i] : "";
                        if (program != "" && !Path.is_absolute(program)) {
                            program = Environment.find_program_in_path(program) ?? program;
                        }
                        var resolved = SandboxConfig.canonicalize(program);
                        if (name == desktop_name || resolved == installed || resolved.has_prefix(installed + "/")) {
                            return program.contains("/.mount_") ? OwnAutostart.BROKEN : OwnAutostart.ENABLED;
                        }
                    } catch (Error e) {
                        debug("Ignoring autostart entry %s: %s", name, e.message);
                    }
                }
            } catch (FileError e) {
                return OwnAutostart.NONE;
            }
            return OwnAutostart.NONE;
        }

        private static bool is_user_entry(string path) {
            try {
                var keyfile = new KeyFile();
                keyfile.load_from_file(path, KeyFileFlags.NONE);
                return keyfile.has_key(KeyFileDesktop.GROUP, USER_MARKER);
            } catch (Error e) {
                return false;
            }
        }

        private static string[] user_args(InstallationRecord record) {
            var text = (record.custom_autostart_args ?? "").strip();
            string[] args = {};
            if (text != "") {
                try {
                    Shell.parse_argv(text, out args);
                } catch (ShellError e) {
                    warning("Ignoring login arguments of %s: %s", record.name, e.message);
                }
            }
            return args;
        }

        // Index of the program, past an env prefix.
        private static int program_index(string[] argv) {
            int i = 0;
            if (Path.get_basename(argv[0]) == "env") {
                i++;
                while (i < argv.length && (argv[i].index_of_char('=') > 0 || argv[i].has_prefix("-"))) {
                    i++;
                }
            }
            return i;
        }

        // What follows the program. A shell command line cannot be taken apart, so it
        // starts the app without arguments. Arguments with control characters are
        // dropped: the app wrote them, and a newline could reach the session's own
        // parsing of the entry.
        private static string[] app_args(string[] argv) {
            int i = program_index(argv);
            var args = new string[0];
            if (i >= argv.length || Path.get_basename(argv[i]) in SHELLS) {
                return args;
            }
            for (int j = i + 1; j < argv.length; j++) {
                var arg = argv[j];
                if (arg in FIELD_CODES || has_control_char(arg)) {
                    continue;
                }
                args += arg.replace("%%", "%");
            }
            return args;
        }

        private static bool has_control_char(string value) {
            for (int i = 0; i < value.length; i++) {
                var byte = (uchar) value[i];
                if (byte < 0x20 || byte == 0x7f) {
                    return true;
                }
            }
            return false;
        }

        // Our menu Exec line with the app's arguments in place of the field codes.
        private static string launch_line(string exec, string[] args) {
            var line = new StringBuilder();
            foreach (var token in exec.split(" ")) {
                if (token in FIELD_CODES) {
                    continue;
                }
                if (line.len > 0) {
                    line.append_c(' ');
                }
                line.append(token);
            }
            foreach (var arg in args) {
                line.append_c(' ').append(exec_quote(arg));
            }
            return line.str;
        }

        private static string exec_quote(string arg) {
            return "\"%s\"".printf(arg.replace("\\", "\\\\").replace("\"", "\\\"")
                .replace("$", "\\$").replace("`", "\\`").replace("%", "%%"));
        }

        // The host entry, or null when a sandboxed app's desktop entry does not launch
        // it sandboxed: a login entry must never start it unconfined. The arguments
        // land after sandbox-run's "--", next to the user's own. With `user` it is the
        // switch's entry, with that record's delay.
        private static string? build_entry(string record_id, string desktop_file, string[] args,
                                           InstallationRecord? user = null) {
            var group = KeyFileDesktop.GROUP;
            try {
                var source = new KeyFile();
                source.load_from_file(desktop_file, KeyFileFlags.NONE);
                var exec = source.get_string(group, "Exec");
                if ((user == null || user.sandbox_enabled())
                    && !(exec + " ").contains(" %s --id=%s ".printf(SANDBOX_RUN_VERB, record_id))) {
                    return null;
                }
                var line = launch_line(exec, args);
                if (user != null && user.custom_autostart_delay > 0) {
                    // X-GNOME-Autostart-Delay is an Ubuntu patch that systemd's generator ignores.
                    line = "/bin/sh -c %s sh %s".printf(
                        exec_quote("sleep %d; exec \"$@\"".printf(user.custom_autostart_delay)), line);
                }
                var entry = new KeyFile();
                entry.set_string(group, "Type", "Application");
                entry.set_string(group, "Name", source.get_string(group, "Name"));
                if (source.has_key(group, "Icon")) {
                    entry.set_string(group, "Icon", source.get_string(group, "Icon"));
                }
                entry.set_string(group, "Exec", line);
                entry.set_boolean(group, MARKER, true);
                if (user != null) {
                    entry.set_boolean(group, USER_MARKER, true);
                }
                return entry.to_data();
            } catch (Error e) {
                warning("Cannot mirror the autostart entry of %s: %s", desktop_file, e.message);
                return null;
            }
        }
    }
}
