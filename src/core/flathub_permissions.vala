using Gee;

namespace AppManager.Core {
    /**
     * Flathub's published permissions for an app, translated into the sandbox model.
     * The match rests on the id the AppImage declares about itself, which anyone can
     * copy, so this is only ever offered as a suggestion the user confirms.
     */
    public class FlathubPermissions : Object {
        // The repository flatpak installs from. flathub.org's own API leaves out the
        // system bus and the features (checked 2026-12-17).
        public const string REPO_BASE = "https://dl.flathub.org/repo/";
        public string app_id { get; private set; }
        private KeyFile metadata;

        /** `data` is the "metadata" keyfile of a Flatpak build. */
        public static FlathubPermissions parse(string app_id, string data) throws Error {
            var self = new FlathubPermissions();
            self.app_id = app_id;
            self.metadata = new KeyFile();
            self.metadata.load_from_data(data, -1, KeyFileFlags.NONE);
            return self;
        }

        /** The first of `ids` Flathub knows, or null when it knows none. */
        public static FlathubPermissions? lookup(string[] ids, Cancellable? cancellable = null) throws Error {
            var session = new Soup.Session();
            session.timeout = 30;
            session.user_agent = "AppManager/" + APPLICATION_VERSION;
            foreach (var id in ids) {
                if (!AppHubPolicy.valid_id(id)) continue;
                FlathubPermissions? found = null;
                TlsSession.with_session(() => {
                    // Every app has an x86_64 build, and the permissions are not per architecture.
                    var head = fetch(session, "refs/heads/app/%s/x86_64/stable".printf(id), cancellable);
                    if (head == null) return;
                    var checksum = new DataInputStream(new MemoryInputStream.from_bytes(head)).read_line() ?? "";
                    if (!Regex.match_simple("^[0-9a-f]{64}$", checksum)) throw new IOError.INVALID_DATA("Unexpected Flathub reference");
                    var commit = fetch(session, "objects/%s/%s.commit".printf(checksum.substring(0, 2), checksum.substring(2)), cancellable);
                    if (commit == null) throw new IOError.NOT_FOUND("Missing Flathub commit");
                    found = parse(id, commit_metadata(commit, checksum));
                });
                if (found != null) return found;
            }
            return null;
        }

        // Null when the repository has no such file, as for an app Flathub does not list.
        private static Bytes? fetch(Soup.Session session, string path, Cancellable? cancellable) throws Error {
            var message = new Soup.Message("GET", REPO_BASE + path);
            var bytes = session.send_and_read(message, cancellable);
            if (message.status_code == 404) return null;
            if (message.status_code != 200 || message.uri.get_host() != "dl.flathub.org") {
                throw new IOError.FAILED(_("Unable to retrieve Flathub permissions (HTTP %u)").printf(message.status_code));
            }
            return bytes;
        }

        /** The build's metadata from an OSTree commit object, which is named by its SHA-256. */
        public static string commit_metadata(Bytes commit, string checksum) throws Error {
            if (Checksum.compute_for_bytes(ChecksumType.SHA256, commit) != checksum) {
                throw new IOError.INVALID_DATA("Flathub commit does not match its checksum");
            }
            var root = new Variant.from_bytes(new VariantType("(a{sv}aya(say)sstayay)"), commit, false);
            var value = root.get_child_value(0).lookup_value("xa.metadata", VariantType.STRING);
            if (value == null) throw new IOError.INVALID_DATA("Flathub commit has no metadata");
            return value.get_string();
        }

        /**
         * After a fresh install, flags the record when Flathub has the app, so the
         * details page can point at the Flathub profile once. Runs in the background
         * and stays silent offline: the profile is still there to pick later.
         */
        public static void check_new_install(InstallationRegistry registry, InstallationRecord record) {
            if (!should_check(record)) return;
            var ids = candidate_ids(record);
            var id = record.id;
            var checksum = record.source_checksum;
            new Thread<void>("flathub-check", () => {
                try {
                    var found = lookup(ids);
                    var flathub_id = found != null ? found.app_id : null;
                    Idle.add(() => {
                        registry.set_flathub_result(id, checksum, flathub_id);
                        return Source.REMOVE;
                    });
                } catch (Error e) {
                    // Left unchecked, so the details page can try again later.
                    debug("Flathub check for %s failed: %s", id, e.message);
                }
            });
        }

        /** Whether a lookup could offer anything. For an AppHub app it is only a second choice. */
        public static bool should_check(InstallationRecord record) {
            return !record.flathub_checked && AppPaths.sandbox_available
                && SandboxConfig.supports_record(record) && candidate_ids(record).length > 0;
        }

        // Release channels upstreams append to their id while Flathub lists the plain
        // one: GIMP's AppImage is org.gimp.GIMP.Stable, Flathub's org.gimp.GIMP.
        private const string[] CHANNEL_SUFFIXES = { ".Stable", ".Devel", ".Nightly", ".Beta" };

        /**
         * The ids to try on Flathub, in order: AppHub's catalog id, those the app
         * declares (desktop file, matched AppStream id, window class), then the
         * declared ones without a channel suffix, as long as a three-part id remains.
         * An App ID the user set is exact, so it is the only one tried.
         */
        public static string[] candidate_ids(InstallationRecord record) {
            if (record.custom_app_id != null) {
                var custom = record.get_effective_app_id();
                return custom != null ? new string[] { custom } : new string[0];
            }
            var ids = new ArrayList<string>();
            if (record.apphub_id != null) ids.add(record.apphub_id);
            foreach (var id in SandboxIdentity.own_names_for(record)) {
                if (!ids.contains(id)) ids.add(id);
            }
            foreach (var id in SandboxIdentity.own_names_for(record)) {
                foreach (var suffix in CHANNEL_SUFFIXES) {
                    if (!id.has_suffix(suffix)) continue;
                    var plain = id.substring(0, id.length - suffix.length);
                    if (plain.split(".").length >= 3 && !ids.contains(plain)) ids.add(plain);
                }
            }
            return ids.to_array();
        }

        /** After an App ID edit: drops a match the new id does not give, so it is looked up again. */
        public static void app_id_changed(InstallationRecord record) {
            if (record.flathub_id != null && record.flathub_id in candidate_ids(record)) return;
            record.flathub_id = null;
            record.flathub_checked = false;
            record.flathub_notice = false;
            // The permissions stay, but they came from another app's listing.
            if (record.sandbox_profile == SANDBOX_PROFILE_FLATHUB) record.sandbox_profile = SANDBOX_PROFILE_CUSTOM;
        }

        private string[] list(string key, string group = "Context") {
            try { return metadata.get_string_list(group, key); } catch (KeyFileError e) { return new string[0]; }
        }

        private const string[] USER_FOLDERS = { "downloads", "documents", "desktop", "pictures", "videos", "music" };
        private const string[] FLATPAK_FOLDERS = { "xdg-download", "xdg-documents", "xdg-desktop", "xdg-pictures", "xdg-videos", "xdg-music" };

        /**
         * Replaces the record's permissions with Flathub's and returns the Flatpak
         * options that are not granted, spelled as on the flatpak command line. What
         * Flathub lists is granted as listed, except what would hand the app the host
         * itself (SandboxConfig.refused_path, HOST_CONTROL_NAMES).
         * Special folders the user added survive, as they do with every preset.
         */
        public string[] apply(InstallationRecord record) {
            var skipped = new ArrayList<string>();
            // Every Flatpak reaches these through portals, so a manifest that lists
            // nothing says nothing: keep the current choice, and add what it lists.
            bool screenshots = record.sandbox_allow_screenshots;
            bool screen_sharing = record.sandbox_allow_screen_sharing;
            bool geolocation = record.sandbox_allow_location;
            bool network_info = record.sandbox_allow_network_info;
            bool keyring = record.sandbox_allow_keyring;
            bool camera = record.sandbox_allow_camera;
            int[] folders = {};
            foreach (var folder in USER_FOLDERS) folders += SandboxConfig.folder_access(record, folder);
            SandboxConfig.apply_preset(record, SANDBOX_PROFILE_STRICT);
            record.sandbox_media_names = null;
            record.sandbox_allow_screenshots = screenshots;
            record.sandbox_allow_screen_sharing = screen_sharing;
            record.sandbox_allow_location = geolocation;
            record.sandbox_allow_network_info = network_info;
            record.sandbox_allow_keyring = keyring;
            record.sandbox_allow_camera = camera;

            // --share=ipc is X11 shared-memory boilerplate in nearly every manifest;
            // apps run without it here, so it is dropped rather than reported.
            record.sandbox_allow_network = "network" in list("shared");

            // Folder tokens and their widest mode, without the mode.
            var grants = new HashMap<string, string>();
            var sockets = list("sockets");
            bool wayland = "wayland" in sockets;
            bool x11 = "x11" in sockets;
            bool fallback = "fallback-x11" in sockets;
            string display = wayland ? (x11 ? "legacy" : fallback ? "wayland-or-x11" : "wayland")
                                     : (x11 || fallback ? "x11" : "none");
            record.sandbox_display = display == "legacy" ? null : display;
            record.sandbox_allow_x11 = display != "wayland" && display != "none";
            foreach (var socket in sockets) {
                switch (socket) {
                    case "wayland": case "x11": case "fallback-x11": break;
                    case "pulseaudio": record.sandbox_allow_audio = true; break;
                    case "session-bus": record.sandbox_allow_dbus = true; break;
                    case "system-bus": record.sandbox_system_bus = "full"; break;
                    case "cups": add_grant(grants, "/run/cups/cups.sock", "ro"); break;
                    case "pcsc": add_grant(grants, "/run/pcscd/pcscd.comm", "ro"); break;
                    case "gpg-agent": add_grant(grants, "xdg-run/gnupg/S.gpg-agent", "ro"); break;
                    case "ssh-auth": add_grant(grants, SandboxBwrap.SSH_AGENT_TOKEN, "ro"); break;
                    default: skipped.add("--socket=" + socket); break;
                }
            }

            // Every Flatpak reaches these through portals or the a11y bus, so Flathub
            // never lists them; keep the desktop baseline AppHub templates start from.
            bool desktop = !record.is_terminal && display != "none";
            record.sandbox_allow_notifications = desktop;
            record.sandbox_allow_tray = desktop;
            record.sandbox_allow_media_controls = desktop;
            record.sandbox_allow_accessibility = desktop;

            record.sandbox_allow_gpu = false;
            var extra_devices = new ArrayList<string>();
            foreach (var device in list("devices")) {
                switch (device) {
                    case "dri": record.sandbox_allow_gpu = true; break;
                    case "input": record.sandbox_allow_input = true; break;
                    case "kvm": case "usb":
                        if (!extra_devices.contains(device)) extra_devices.add(device);
                        break;
                    // All means all: every device switch the page has, plus every raw
                    // device class the sandbox can bind.
                    case "all":
                        record.sandbox_allow_gpu = true;
                        record.sandbox_allow_camera = true;
                        record.sandbox_allow_input = true;
                        record.sandbox_allow_security_keys = true;
                        foreach (var category in new string[] { "usb", "serial", "optical", "kvm" }) {
                            if (!extra_devices.contains(category)) extra_devices.add(category);
                        }
                        break;
                    // Fallbacks for Flatpak versions without the narrower device.
                    case "if:all:!has-input-device": case "if:all:!has-usb-device": break;
                    default: skipped.add("--device=" + device); break;
                }
            }
            record.sandbox_extra_devices = extra_devices.size > 0 ? extra_devices.to_array() : null;

            foreach (var feature in list("features")) {
                switch (feature) {
                    case "bluetooth": record.sandbox_allow_bluetooth = true; break;
                    case "devel": record.sandbox_allow_devel = true; break;
                    case "multiarch": break; // 32-bit programs always run
                    default: skipped.add("--allow=" + feature); break;
                }
            }

            bool lists_folder = false;
            // Paths, judged once the wider grants are known.
            var paths = new ArrayList<string>();
            foreach (var entry in list("filesystems")) {
                string mode, ignored;
                var spec = SandboxConfig.split_mode(entry, "rw", out mode);
                string? folder = null;
                for (int i = 0; i < FLATPAK_FOLDERS.length; i++) {
                    if (spec == FLATPAK_FOLDERS[i]) folder = USER_FOLDERS[i];
                }
                string[] locations = new string[0];
                switch (spec) {
                    case "xdg-public-share": locations = new string[] { "public-share" }; break;
                    case "xdg-templates": locations = new string[] { "templates" }; break;
                    case "home": case "~": locations = new string[] { "home" }; break;
                    case "/media": case "/mnt": case "/run/media": locations = new string[] { "removable-media" }; break;
                    // The closest grant there is: the user's own files and mounted drives.
                    case "host": locations = new string[] { "home", "removable-media" }; break;
                    // Every sandbox reads the host's /usr and /etc at their own paths.
                    case "host-os": case "host-etc": continue;
                    // Sound binds this socket.
                    case "xdg-run/pipewire-0": record.sandbox_allow_audio = true; continue;
                }
                string base_name;
                var runtime_path = SandboxConfig.runtime_grant(entry, out ignored);
                var base_path = SandboxConfig.base_dir_grant(entry, out base_name, out ignored);
                if (folder != null) {
                    lists_folder = true;
                    SandboxConfig.set_folder_access(record, folder, int.max(SandboxConfig.folder_access(record, folder), mode == "ro" ? 1 : 2));
                } else if (locations.length > 0) {
                    foreach (var location in locations) {
                        if (location == "home") lists_folder = true;
                        add_grant(grants, location, mode == "ro" ? "ro" : "rw");
                    }
                } else if (runtime_path != null) {
                    add_grant(grants, "xdg-run/" + runtime_path, mode);
                } else if (base_path != null) {
                    // Shared theming is readable without a grant of its own.
                    var host = Path.build_filename(SandboxConfig.host_base_dir(base_name), base_path);
                    if (mode != "ro" || SandboxConfig.shared_appearance_root(host) == null) {
                        add_grant(grants, "xdg-%s/%s".printf(base_name, base_path), mode);
                    }
                } else if (spec == "xdg-config/autostart" || spec == "~/.config/autostart") {
                    // AppAutostart mirrors the app's own login entries to the host.
                } else {
                    paths.add(entry);
                }
            }
            // An app that opens files through the file portal lists no folder, and there
            // is no such portal here: keep the folders it has.
            if (!lists_folder) {
                for (int i = 0; i < folders.length; i++) SandboxConfig.set_folder_access(record, USER_FOLDERS[i], folders[i]);
            }
            add_paths(record, grants, paths, skipped);
            var other_dirs = new ArrayList<string>();
            foreach (var grant in grants.entries) other_dirs.add("%s:%s".printf(grant.key, grant.value));
            other_dirs.sort();
            record.sandbox_other_dirs = other_dirs.size > 0 ? other_dirs.to_array() : null;

            apply_buses(record, skipped);
            foreach (var device in list("enumerable-devices", "USB Devices")) skipped.add("--usb=" + device);
            record.sandbox_profile = SANDBOX_PROFILE_FLATHUB;
            return skipped.to_array();
        }

        // A repeated grant keeps its widest mode.
        private static void add_grant(HashMap<string, string> grants, string name, string mode) {
            if (!grants.has_key(name) || mode_rank(mode) > mode_rank(grants.get(name))) grants.set(name, mode);
        }

        private static int mode_rank(string mode) {
            return mode == "create" ? 2 : mode == "rw" ? 1 : 0;
        }

        /**
         * Grants the single paths as template tokens ("~/…" below the home), parents
         * first. A path that a wider writable grant already covers gets none of its own:
         * the app could put a link in its place there, and the next launch would follow it.
         */
        private static void add_paths(InstallationRecord record, HashMap<string, string> grants, ArrayList<string> paths,
                ArrayList<string> skipped) {
            var home = Environment.get_home_dir();
            // What the app reaches so far, with true for writable.
            var reachable = new HashMap<string, bool>();
            foreach (var path in SandboxBwrap.host_appearance_paths()) reachable.set(path, false);
            var chosen = new ArrayList<string>.wrap(SandboxConfig.global_extra_dirs());
            chosen.add_all_array(record.sandbox_extra_dirs ?? new string[0]);
            foreach (var entry in chosen) reachable.set(SandboxConfig.strip_access_suffix(entry), entry.strip().has_suffix(":rw"));
            if (grants.has_key("home")) reachable.set(home, grants.get("home") != "ro");
            if (grants.has_key("removable-media")) {
                foreach (var base_dir in new string[] { "/media", "/mnt", "/run/media" }) reachable.set(base_dir, grants.get("removable-media") != "ro");
            }
            foreach (var folder in USER_FOLDERS) {
                string requested;
                var dir = SandboxBwrap.xdg_dir_path(folder, out requested);
                int access = SandboxConfig.folder_access(record, folder);
                if (dir != null && access > 0) reachable.set(requested, access == 2);
            }
            paths.sort((a, b) => a.split("/").length - b.split("/").length);
            foreach (var entry in paths) {
                string mode;
                var path = host_path(SandboxConfig.split_mode(entry, "rw", out mode));
                if (path == null || SandboxConfig.refused_path(SandboxConfig.canonicalize(path))) {
                    skipped.add("--filesystem=" + entry);
                    continue;
                }
                bool covered = false;
                foreach (var root in reachable.entries) {
                    if ((path == root.key || path.has_prefix(root.key + "/")) && (root.value || mode == "ro")) covered = true;
                }
                if (covered) continue;
                add_grant(grants, path.has_prefix(home + "/") ? "~" + path.substring(home.length) : path, mode);
                reachable.set(path, mode != "ro");
            }
        }

        // The host path a Flatpak filesystem entry names; null for what has none here.
        private static string? host_path(string spec) {
            string? path = null;
            if (spec.has_prefix("~/")) path = Path.build_filename(Environment.get_home_dir(), spec.substring(2));
            else if (spec.has_prefix("/")) path = spec;
            else if (spec == "xdg-config" || spec == "xdg-data") path = SandboxConfig.host_base_dir(spec.substring("xdg-".length));
            for (int i = 0; i < FLATPAK_FOLDERS.length; i++) {
                if (!spec.has_prefix(FLATPAK_FOLDERS[i] + "/")) continue;
                string requested;
                var dir = SandboxBwrap.xdg_dir_path(USER_FOLDERS[i], out requested);
                if (dir != null) path = requested + spec.substring(FLATPAK_FOLDERS[i].length);
            }
            if (path == null) return null;
            while (path.length > 1 && path.has_suffix("/")) path = path.substring(0, path.length - 1);
            foreach (var part in path.substring(1).split("/")) {
                if (part == "" || part == "." || part == "..") return null;
            }
            return path;
        }

        // Reached by every app through narrower --call rules that cover what apps use.
        private const string[] CALL_ONLY_NAMES = {
            "com.canonical.AppMenu.Registrar", "com.canonical.AppMenu.Registrar.*",
            "org.gnome.ScreenSaver", "org.freedesktop.ScreenSaver", "org.freedesktop.FileManager1"
        };

        // Desktop screenshot APIs that refuse third-party callers since 2021. Apps
        // still listing them (GIMP) take screenshots through the portal instead,
        // which the Screenshots switch grants.
        private const string[] SCREENSHOT_NAMES = { "org.gnome.Shell.Screenshot", "org.kde.kwin.Screenshot" };

        // KDE's settings-change interfaces. Their signals come from connections that
        // own no such name, and xdg-dbus-proxy passes a broadcast only from a name the
        // app may talk to, so the grant does nothing under Flatpak either. Apps read
        // kdeglobals, part of the shared theming, at startup instead.
        private const string[] BROADCAST_ONLY_NAMES = { "org.kde.kconfig.notify", "org.kde.KGlobalSettings" };

        // Session services that run programs on the host or widen the app's own rights,
        // and do nothing for an AppImage otherwise: only a Flatpak build calls Flatpak's
        // own, GVfs is switched off here, and settings go to a private file.
        private const string[] HOST_CONTROL_NAMES = {
            "org.freedesktop.Flatpak", "org.freedesktop.systemd1", "org.freedesktop.impl.portal",
            "org.kde.klauncher", "org.gtk.vfs", "ca.desrt.dconf"
        };

        // The bus policy of one group as "talk:name" rules.
        private string[] bus_rules(string group) {
            string[] rules = {};
            try {
                foreach (var name in metadata.get_keys(group)) rules += "%s:%s".printf(metadata.get_string(group, name), name);
            } catch (KeyFileError e) {
                // No such group: the app asks for nothing on this bus.
            }
            return rules;
        }

        /**
         * Turns names that stand for a switch into that switch, as for AppHub templates,
         * and keeps the others as rules of their own.
         */
        private void apply_buses(InstallationRecord record, ArrayList<string> skipped) {
            var session = new ArrayList<string>();
            foreach (var rule in record.sandbox_allow_dbus ? new string[0] : bus_rules("Session Bus Policy")) {
                var name = rule.substring(rule.index_of_char(':') + 1);
                if (rule.has_prefix("own:") && AppHubPolicy.valid_media_name(name)) {
                    record.sandbox_allow_media_controls = true;
                    string[] names = record.sandbox_media_names ?? new string[0];
                    names += name;
                    record.sandbox_media_names = names;
                } else if (name in SCREENSHOT_NAMES) {
                    record.sandbox_allow_screenshots = true;
                } else if (!(name in CALL_ONLY_NAMES) && !(name in BROADCAST_ONLY_NAMES)
                    && !name.has_prefix("org.freedesktop.DBus") && !name.has_prefix("org.a11y.")) {
                    session.add(rule);
                }
            }
            var system = new ArrayList<string>();
            foreach (var rule in record.sandbox_system_bus == "full" ? new string[0] : bus_rules("System Bus Policy")) {
                // The service's own sub-names come with its switch.
                var plain = rule.has_suffix(".*") ? rule.substring(0, rule.length - 2) : rule;
                system.add(plain in new string[] { "talk:org.freedesktop.NetworkManager", "talk:org.freedesktop.GeoClue2", "talk:org.bluez" } ? plain : rule);
            }
            record.sandbox_session_rules = session.to_array();
            record.sandbox_system_rules = system.to_array();
            SandboxConfig.adopt_imported_rules(record);

            // All names asked for: a switch does not bring every name it replaces along.
            var session_rules = session.to_array();
            var system_rules = record.sandbox_system_rules;
            record.sandbox_session_rules = null;
            record.sandbox_system_rules = null;
            // Judge each name against the rules the proxy will actually build, so one a
            // switch brings along is neither kept nor reported.
            var manifest = SandboxManifest.from_record(record);
            record.sandbox_session_rules = kept_rules(session_rules, SandboxDbusProxy.session_rules(manifest), "--", HOST_CONTROL_NAMES, skipped);
            record.sandbox_system_rules = kept_rules(system_rules, SandboxDbusProxy.system_rules(manifest), "--system-", new string[0], skipped);
        }

        private static string[]? kept_rules(string[]? rules, Gee.List<string> granted_rules, string prefix, string[] refused, ArrayList<string> skipped) {
            string[] kept = {};
            foreach (var rule in rules ?? new string[0]) {
                var access = rule.substring(0, rule.index_of_char(':'));
                var name = rule.substring(access.length + 1);
                if (granted(granted_rules, access, name)) continue;
                bool host_control = false;
                foreach (var service in refused) host_control = host_control || name.has_prefix(service);
                if (!host_control && SandboxManifest.valid_rule(rule)) kept += rule;
                else skipped.add("%s%s-name=%s".printf(prefix, access, name));
            }
            return kept.length > 0 ? kept : null;
        }

        // As in xdg-dbus-proxy: owning implies talking, and "name.*" covers every
        // name below it but not the name itself.
        private static bool granted(Gee.List<string> rules, string access, string name) {
            foreach (var rule in rules) {
                string target;
                if (rule.has_prefix("--own=")) {
                    target = rule.substring("--own=".length);
                } else if (access == "talk" && rule.has_prefix("--talk=")) {
                    target = rule.substring("--talk=".length);
                } else {
                    continue;
                }
                if (target == name || (target.has_suffix(".*") && name.has_prefix(target.substring(0, target.length - 1)))) {
                    return true;
                }
            }
            return false;
        }
    }
}
