namespace AppManager.Core {
    // Special value to indicate user explicitly cleared a property
    public const string CLEARED_VALUE = "__CLEARED__";

    public enum InstallMode {
        PORTABLE,
        EXTRACTED
    }

    public class InstallationRecord : Object {
        public string id { get; construct; }
        public string name { get; set; }
        public InstallMode mode { get; set; }
        public string source_checksum { get; set; }
        public string source_path { get; set; }
        public string installed_path { get; set; }
        public string desktop_file { get; set; }
        public string? icon_path { get; set; }
        public string? bin_symlink { get; set; }
        // Additional desktop entries installed from usr/share/applications/ inside the AppImage
        // (issue #106 - multi-component apps like WPS Office). Custom env vars and command-line
        // args propagate to sub-entries too; these arrays track files for cleanup on uninstall/upgrade.
        public string[]? extra_desktop_files { get; set; }   // ~/.local/share/applications/<name>.desktop
        public string[]? extra_icon_paths    { get; set; }   // ~/.local/share/icons/<name>.<ext>
        public string[]? extra_bin_symlinks  { get; set; }   // ~/.local/bin/<sub-binary>
        // Icon-theme files exported from the AppImage into ~/.local/share/icons/<theme>/... .
        // Flatpak exports $FLATPAK_ID* icons from the app to the host theme automatically; an
        // AppImage needs its installer to do it, otherwise names the app resolves at runtime
        // (e.g. the SNI tray icon "<app-id>-tray-symbolic") render as missing for the shell.
        // Full destination paths, removed on uninstall so the theme doesn't go stale.
        public string[]? theme_icon_paths    { get; set; }
        // Name the "Add to PATH" toggle could not claim in ~/.local/bin because a file AppManager
        // did not create already uses it; carries the reason out to the toast. Not persisted.
        // Installs report the same conflict via the warning in create_bin_symlink (issue #175).
        public string? bin_conflict_slug { get; set; }
        public int64 installed_at { get; set; }
        public int64 updated_at { get; set; default = 0; }
        // Copy index for side-by-side installs of the same app. 0 means the primary
        // install (no suffix); >=2 means a secondary copy shown as "Name N".
        public int copy_index { get; set; default = 0; }
        public string? version { get; set; }
        public string? description { get; set; }  // App description from metainfo <summary> or desktop Comment
        public string? appstream_id { get; set; }
        public bool appstream_checked { get; set; default = false; }
        public string? apphub_id { get; set; }
        public string? apphub_policy { get; set; }
        public bool apphub_policy_customized { get; set; default = false; }
        // AppHub's developer name and link, and the app's AppHub page, shown on the details page.
        public string? apphub_developer { get; set; }
        public string? apphub_developer_url { get; set; }
        public string? apphub_page_url { get; set; }
        // The catalog's download URL at the last match; the blue badge compares the update source with it.
        public string? apphub_download_url { get; set; }
        // The Flathub app matching this one, once looked up; the Flathub profile needs it.
        public string? flathub_id { get; set; }
        public bool flathub_checked { get; set; default = false; }
        // Flathub has this app, found right after install and not yet looked at.
        public bool flathub_notice { get; set; default = false; }
        public string? last_modified { get; set; }  // HTTP Last-Modified header for change detection
        public int64 content_length { get; set; default = 0; }  // HTTP Content-Length for change detection
        public string? last_release_tag { get; set; }  // Stores release tag_name for apps without version
        public string? last_release_asset { get; set; }  // Release asset fingerprint for same-tag re-uploads
        
        // Zsync update info from .upd_info section (e.g., gh-releases-zsync|owner|repo|latest|*.zsync)
        // If set, app uses zsync delta updates instead of full downloads
        public string? zsync_update_info { get; set; }
        
        // SHA-1 checksum from zsync file header - used for reliable update detection
        // when app filename has no version (e.g., zen-x86_64.AppImage)
        public string? zsync_sha1 { get; set; }

        // Release tag a zsync update installed. Display only: no update check reads it.
        public string? zsync_release_tag { get; set; }
        
        // size:mtime:inode of the portable AppImage when last read. A change means the
        // file was replaced outside AppManager, e.g. by the app's own updater (issue #219).
        public string? file_fingerprint { get; set; }

        // SHA-256 the user entered and Verify matched to this file (golden badge). Never
        // carried to a new record, so an update, extraction or restore clears it.
        public string? verified_sha256 { get; set; }
        
        // Original values captured from AppImage's .desktop during install/update
        // original_name is the name AppManager assigns at install (base name, plus the
        // " N" suffix for secondary copies); it is the restore target for custom_name.
        public string? original_name { get; set; }
        public string? original_commandline_args { get; set; }
        public string[]? original_env_vars { get; set; }
        public string? original_keywords { get; set; }
        // Null: installed before Categories were tracked, "": the bundle ships none.
        public string? original_categories { get; set; }
        public string? original_icon_name { get; set; }
        public string? original_startup_wm_class { get; set; }
        public string? original_update_link { get; set; }
        public string? original_web_page { get; set; }
        // Per-action original Exec args from the bundled .desktop, captured at install/update.
        // Each entry is "action_name=args" (mirroring custom_env_vars storage shape).
        public string[]? original_action_args { get; set; }
        // "entry_name=NAME=VALUE", captured separately from application arguments.
        public string[]? original_action_env_vars { get; set; }
        // Per-sub-entry pristine Exec args from the bundled .desktop, captured at install/update.
        // Each entry is "<installed_desktop_basename>=<args>"; used to re-apply custom env vars and
        // command-line args to sub-entries on live edits without compounding previously-added args.
        public string[]? original_sub_args { get; set; }
        public string[]? original_sub_env_vars { get; set; }
        public string? entry_exec { get; set; }
        public bool is_terminal { get; set; default = false; }

        // Custom values set by user (null means use original, CLEARED_VALUE means user cleared it, other means user set custom value)
        public string? custom_name { get; set; }
        public string? custom_commandline_args { get; set; }
        public string? custom_keywords { get; set; }
        public string? custom_categories { get; set; }
        public string? custom_icon_name { get; set; }
        public string? custom_startup_wm_class { get; set; }
        public string? custom_update_link { get; set; }
        // Filename glob for release sources that publish several AppImages per architecture.
        public string? update_asset_pattern { get; set; }
        // Release tag glob for repositories that publish several channels (desktop-v*, cli-v*).
        public string? update_tag_pattern { get; set; }
        public string? custom_web_page { get; set; }
        public string? custom_app_id { get; set; }
        // Boolean toggle overrides. Only set when the user deviates from the default,
        // so they survive updates. Stored as "true"/"false"; null means "use default".
        // - custom_no_display: default comes from the bundled .desktop file at install/update.
        // - custom_add_to_path: default is true (every app gets a bin symlink).
        public string? custom_no_display { get; set; }
        public string? custom_add_to_path { get; set; }
        
        // NAME=VALUE overrides. Null uses bundled defaults; an empty array clears them.
        public string[]? custom_env_vars { get; set; }

        // Login autostart (AppAutostart). The switch lives only in the registry (a fresh
        // install starts without it); the extra args and delay go to custom.json.
        public bool autostart_enabled { get; set; default = false; }
        public string? custom_autostart_args { get; set; }
        public int custom_autostart_delay { get; set; default = 0; }

        // Whether to include pre-release versions when checking for updates (GitHub only)
        public bool prerelease_enabled { get; set; default = false; }
        public bool updates_enabled { get; set; default = true; }

        // Sandbox configuration. sandbox_profile is "off" | "standard" | "strict" | "custom";
        // null is treated as "off" and nothing is wrapped. The sandbox_allow_* toggles carry
        // the real state - the profile only labels which preset was last applied. Every
        // toggle reads as a permission: true means the app IS allowed the thing, matching
        // the UI switches one-for-one. Honored only while sandbox_enabled().
        //
        // There is deliberately no microphone toggle: one PulseAudio/PipeWire connection
        // carries capture and playback together, so sandbox_allow_audio covers both and
        // the UI says so.
        public string? sandbox_profile { get; set; }
        public bool sandbox_allow_network { get; set; default = true; }
        // Unfiltered session bus. Named "dbus" for serialization compatibility; the UI
        // calls it "Full session bus" because that is what granting it means - with it
        // on, the session bus is unfiltered; system-bus permissions stay independent.
        public bool sandbox_allow_dbus { get; set; default = false; }
        public bool sandbox_allow_audio { get; set; default = true; }
        // Legacy X11 access. Defaults on: without it any app pinned to X11 fails to
        // start on a Wayland session.
        public bool sandbox_allow_x11 { get; set; default = true; }
        // Hardware rendering: the GPU device nodes. On by default - software rendering
        // makes most apps unusable without materially improving isolation.
        public bool sandbox_allow_gpu { get; set; default = true; }
        // Direct V4L2 camera device access: the /dev/video* nodes are bound into the
        // sandbox. The only camera path there is, now that portals are gone.
        public bool sandbox_allow_camera { get; set; default = false; }
        // Game controllers: /dev/input. Off by default - that tree carries keyboards
        // and mice too, so granting it hands the app a keylogger.
        public bool sandbox_allow_input { get; set; default = false; }
        // FIDO2/U2F security keys: only the hidraw nodes that declare the FIDO usage
        // page, so keyboards and other HID devices stay out.
        public bool sandbox_allow_security_keys { get; set; default = false; }
        // System-bus BlueZ access, for apps that talk to Bluetooth devices directly.
        public bool sandbox_allow_bluetooth { get; set; default = false; }
        // org.freedesktop.Notifications access through the filtered session bus. The
        // only notification path there is, now that portals are gone.
        public bool sandbox_allow_notifications { get; set; default = true; }
        // StatusNotifierItem tray icons. Media controls are independent.
        public bool sandbox_allow_tray { get; set; default = true; }
        public bool sandbox_allow_media_controls { get; set; default = true; }
        public bool sandbox_allow_accessibility { get; set; default = true; }
        public string[]? sandbox_media_names { get; set; }
        // Location. Reaches GeoClue2 on the system bus through the filtered proxy.
        public bool sandbox_allow_location { get; set; default = false; }
        public bool sandbox_allow_network_info { get; set; default = false; }
        // Secret Service and KWallet. Off by default: neither separates apps, so this
        // exposes every stored password, not just the app's own.
        public bool sandbox_allow_keyring { get; set; default = false; }
        // GNOME Online Accounts plus the services a GOA-backed mail or calendar app
        // needs: Evolution Data Server, Contacts, Settings and the keyring prompter.
        // Off by default: it exposes every configured account and its personal data.
        public bool sandbox_allow_online_accounts { get; set; default = false; }
        // Polkit, for "unlock with system authentication". Off by default: polkit
        // identifies the caller by host pid, so this also shares host processes.
        public bool sandbox_allow_polkit { get; set; default = false; }
        // The Screenshot portal. Off by default: after one approval, a full-screen
        // capture needs no further confirmation.
        public bool sandbox_allow_screenshots { get; set; default = false; }
        // The ScreenCast portal. Off by default: the desktop asks what to share, but
        // can remember the answer.
        public bool sandbox_allow_screen_sharing { get; set; default = false; }
        // Stable sandbox identity, generated once when sandboxing is first enabled and
        // carried across upgrades: the compositor's security context and the sandbox
        // cache dir are keyed by it, so it must never change under an app.
        public string? sandbox_app_id { get; set; }
        public bool sandbox_allow_downloads { get; set; default = true; }
        public bool sandbox_allow_documents { get; set; default = false; }
        public bool sandbox_allow_desktop { get; set; default = false; }
        public bool sandbox_allow_pictures { get; set; default = false; }
        public bool sandbox_allow_videos { get; set; default = false; }
        public bool sandbox_allow_music { get; set; default = false; }
        // The issue #37 "manual override": extra paths the app may read. An entry
        // ending in ":rw" is granted write access too.
        public string[]? sandbox_extra_dirs { get; set; }
        public string[]? sandbox_read_only_dirs { get; set; }
        public string[]? sandbox_other_dirs { get; set; }
        public string? sandbox_display { get; set; }
        public bool sandbox_share_processes { get; set; default = false; }
        public bool sandbox_share_ipc { get; set; default = false; }
        // Flatpak's --allow=devel: debuggers, Wine and crash reporters trace their own
        // processes. Imported from Flathub only.
        public bool sandbox_allow_devel { get; set; default = false; }
        // User namespaces for the app's own sandbox: null (Chromium-based apps only),
        // "on" or "off". See SandboxBwrap.wants_own_sandbox. Not part of any profile:
        // presets and templates neither set nor compare it.
        public string? sandbox_own_sandbox { get; set; }
        // Null bus mode retains legacy semantic toggles and automatic own names.
        public string? sandbox_session_bus { get; set; }
        public string? sandbox_system_bus { get; set; }
        public string[]? sandbox_session_rules { get; set; }
        public string[]? sandbox_system_rules { get; set; }
        public string[]? sandbox_extra_devices { get; set; }

        /**
         * True when this record should be launched through the sandbox.
         */
        public bool sandbox_enabled() {
            return sandbox_profile != null
                && sandbox_profile != ""
                && sandbox_profile != SANDBOX_PROFILE_OFF;
        }

        public bool is_self_app() {
            return original_startup_wm_class == APPLICATION_ID
                || (desktop_file != null
                    && Path.get_basename(desktop_file) == APPLICATION_ID + ".desktop");
        }

        /**
         * Copies the whole sandbox block from another record. Used when an upgrade
         * builds a fresh record for the same app: permissions the user granted must
         * survive, and sandbox_app_id especially so - the Wayland security context and
         * the sandbox cache dir are keyed by it.
         *
         * Kept here rather than spelled out at the call site so a new toggle only has
         * to be added in this file.
         */
        public void copy_sandbox_from(InstallationRecord other) {
            sandbox_profile             = other.sandbox_profile;
            sandbox_app_id              = other.sandbox_app_id;
            sandbox_allow_network       = other.sandbox_allow_network;
            sandbox_allow_dbus          = other.sandbox_allow_dbus;
            sandbox_allow_audio         = other.sandbox_allow_audio;
            sandbox_allow_x11           = other.sandbox_allow_x11;
            sandbox_allow_gpu           = other.sandbox_allow_gpu;
            sandbox_allow_camera        = other.sandbox_allow_camera;
            sandbox_allow_input         = other.sandbox_allow_input;
            sandbox_allow_security_keys = other.sandbox_allow_security_keys;
            sandbox_allow_bluetooth     = other.sandbox_allow_bluetooth;
            sandbox_allow_notifications = other.sandbox_allow_notifications;
            sandbox_allow_tray          = other.sandbox_allow_tray;
            sandbox_allow_media_controls = other.sandbox_allow_media_controls;
            sandbox_allow_accessibility = other.sandbox_allow_accessibility;
            sandbox_media_names = other.sandbox_media_names;
            sandbox_allow_location      = other.sandbox_allow_location;
            sandbox_allow_network_info  = other.sandbox_allow_network_info;
            sandbox_allow_keyring       = other.sandbox_allow_keyring;
            sandbox_allow_online_accounts = other.sandbox_allow_online_accounts;
            sandbox_allow_polkit        = other.sandbox_allow_polkit;
            sandbox_allow_screenshots   = other.sandbox_allow_screenshots;
            sandbox_allow_screen_sharing = other.sandbox_allow_screen_sharing;
            sandbox_allow_downloads     = other.sandbox_allow_downloads;
            sandbox_allow_documents     = other.sandbox_allow_documents;
            sandbox_allow_desktop       = other.sandbox_allow_desktop;
            sandbox_allow_pictures      = other.sandbox_allow_pictures;
            sandbox_allow_videos        = other.sandbox_allow_videos;
            sandbox_allow_music         = other.sandbox_allow_music;
            sandbox_extra_dirs          = other.sandbox_extra_dirs;
            sandbox_read_only_dirs      = other.sandbox_read_only_dirs;
            sandbox_other_dirs          = other.sandbox_other_dirs;
            sandbox_display             = other.sandbox_display;
            sandbox_share_processes     = other.sandbox_share_processes;
            sandbox_share_ipc           = other.sandbox_share_ipc;
            sandbox_allow_devel         = other.sandbox_allow_devel;
            sandbox_own_sandbox         = other.sandbox_own_sandbox;
            sandbox_session_bus         = other.sandbox_session_bus;
            sandbox_system_bus          = other.sandbox_system_bus;
            sandbox_session_rules       = other.sandbox_session_rules;
            sandbox_system_rules        = other.sandbox_system_rules;
            sandbox_extra_devices       = other.sandbox_extra_devices;
            apphub_id                   = other.apphub_id;
            apphub_policy               = other.apphub_policy;
            apphub_policy_customized    = other.apphub_policy_customized;
            apphub_developer            = other.apphub_developer;
            apphub_developer_url        = other.apphub_developer_url;
            apphub_page_url             = other.apphub_page_url;
            apphub_download_url         = other.apphub_download_url;
            flathub_id                  = other.flathub_id;
            flathub_checked             = other.flathub_checked;
            flathub_notice              = other.flathub_notice;
        }

        public InstallationRecord(string id, string name, InstallMode mode) {
            Object(id: id, name: name, mode: mode, installed_at: (int64)GLib.get_real_time());
        }

        /**
         * Helper: gets effective value considering CLEARED_VALUE sentinel.
         */
        private static string? get_effective(string? custom, string? original) {
            if (custom == CLEARED_VALUE) return null;
            return custom ?? original;
        }

        public string? get_effective_name() {
            // Name must never resolve to empty: fall back to original_name, then the
            // current record name so older records (no original_name) still work.
            if (custom_name != null && custom_name != CLEARED_VALUE && custom_name.strip() != "") {
                return custom_name;
            }
            return (original_name != null && original_name.strip() != "") ? original_name : name;
        }

        public string? get_effective_commandline_args() {
            return get_effective(custom_commandline_args, original_commandline_args);
        }

        public string[] get_effective_env_vars(string[]? entry_env_vars = null) {
            var merged = new Gee.ArrayList<string>();
            var defaults = custom_env_vars == null ? original_env_vars : null;
            merge_env_vars(merged, defaults);
            merge_env_vars(merged, entry_env_vars);
            merge_env_vars(merged, custom_env_vars);
            return merged.to_array();
        }

        private static void merge_env_vars(Gee.ArrayList<string> merged, string[]? source) {
            foreach (var entry in source ?? new string[0]) {
                var eq = entry.index_of_char('=');
                if (eq <= 0) continue;
                var name = entry.substring(0, eq);
                for (int i = merged.size - 1; i >= 0; i--) {
                    if (merged[i].has_prefix(name + "=")) merged.remove_at(i);
                }
                merged.add(entry);
            }
        }

        public string? get_effective_keywords() {
            return get_effective(custom_keywords, original_keywords);
        }

        public string? get_effective_categories() {
            return get_effective(custom_categories, original_categories);
        }

        public bool has_update_source(string? link) {
            if (zsync_update_info != null && zsync_update_info.strip() != "") return true;
            return link != null && DirectUrlSource.parse(link.strip()) != null;
        }

        public string? get_effective_icon_name() {
            return get_effective(custom_icon_name, original_icon_name);
        }

        public string? get_effective_startup_wm_class() {
            return get_effective(custom_startup_wm_class, original_startup_wm_class);
        }

        public string? get_effective_update_link() {
            return get_effective(custom_update_link, original_update_link);
        }

        // Blue badge: from AppHub, and updates still come from the catalog's project (zsync
        // info first, as the updater picks it). Records from before apphub_download_url only
        // have the catalog URL as their original link.
        public bool updates_from_apphub() {
            if (apphub_id == null) return false;
            var catalog = Updater.normalize_update_url(apphub_download_url ?? original_update_link);
            var zsync = zsync_update_info != null && zsync_update_info.strip() != "";
            return catalog != null && catalog == Updater.normalize_update_url(zsync ? zsync_update_info : get_effective_update_link());
        }

        public string? get_effective_web_page() {
            return get_effective(custom_web_page, original_web_page);
        }

        /** The ID the app declares itself; AppHub's catalog ID wins. */
        public string? get_original_app_id() {
            if (apphub_id != null) return apphub_id;
            var declared = SandboxIdentity.declared_names_for(this);
            return declared.length > 0 ? declared[0] : null;
        }

        public string? get_effective_app_id() {
            return get_effective(custom_app_id, get_original_app_id());
        }

        /**
         * Returns true if this record has any custom values worth preserving.
         */
        public bool has_custom_values() {
            return !updates_enabled ||
                   prerelease_enabled ||
                   custom_name != null ||
                   custom_commandline_args != null ||
                   custom_keywords != null ||
                   custom_categories != null ||
                   custom_icon_name != null ||
                   custom_startup_wm_class != null ||
                   custom_update_link != null ||
                   update_asset_pattern != null ||
                   update_tag_pattern != null ||
                   custom_web_page != null ||
                   custom_app_id != null ||
                   custom_no_display != null ||
                   custom_add_to_path != null ||
                   custom_env_vars != null ||
                   custom_autostart_args != null ||
                   custom_autostart_delay > 0 ||
                   (sandbox_extra_dirs != null && sandbox_extra_dirs.length > 0);
        }

        public Json.Node to_json() {
            var builder = new Json.Builder();
            builder.begin_object();
            builder.set_member_name("id");
            builder.add_string_value(id);
            builder.set_member_name("name");
            builder.add_string_value(name);
            builder.set_member_name("mode");
            builder.add_string_value(mode_to_string(mode));
            builder.set_member_name("source_checksum");
            builder.add_string_value(source_checksum);
            builder.set_member_name("source_path");
            builder.add_string_value(source_path);
            builder.set_member_name("installed_path");
            builder.add_string_value(installed_path);
            builder.set_member_name("desktop_file");
            builder.add_string_value(desktop_file);
            builder.set_member_name("icon_path");
            builder.add_string_value(icon_path ?? "");
            builder.set_member_name("bin_symlink");
            builder.add_string_value(bin_symlink ?? "");
            builder.set_member_name("installed_at");
            builder.add_int_value(installed_at);
            builder.set_member_name("updated_at");
            builder.add_int_value(updated_at);
            builder.set_member_name("copy_index");
            builder.add_int_value(copy_index);
            builder.set_member_name("version");
            builder.add_string_value(version ?? "");
            builder.set_member_name("description");
            builder.add_string_value(description ?? "");
            builder.set_member_name("appstream_id");
            builder.add_string_value(appstream_id ?? "");
            put_bool(builder, "appstream_checked", appstream_checked);
            builder.set_member_name("apphub_id");
            builder.add_string_value(apphub_id ?? "");
            builder.set_member_name("apphub_policy");
            builder.add_string_value(apphub_policy ?? "");
            put_bool(builder, "apphub_policy_customized", apphub_policy_customized);
            builder.set_member_name("apphub_developer");
            builder.add_string_value(apphub_developer ?? "");
            builder.set_member_name("apphub_developer_url");
            builder.add_string_value(apphub_developer_url ?? "");
            builder.set_member_name("apphub_page_url");
            builder.add_string_value(apphub_page_url ?? "");
            builder.set_member_name("apphub_download_url");
            builder.add_string_value(apphub_download_url ?? "");
            builder.set_member_name("flathub_id");
            builder.add_string_value(flathub_id ?? "");
            put_bool(builder, "flathub_checked", flathub_checked);
            put_bool(builder, "flathub_notice", flathub_notice);
            builder.set_member_name("last_modified");
            builder.add_string_value(last_modified ?? "");
            builder.set_member_name("content_length");
            builder.add_int_value(content_length);
            builder.set_member_name("last_release_tag");
            builder.add_string_value(last_release_tag ?? "");
            builder.set_member_name("last_release_asset");
            builder.add_string_value(last_release_asset ?? "");
            builder.set_member_name("entry_exec");
            builder.add_string_value(entry_exec ?? "");
            builder.set_member_name("is_terminal");
            builder.add_boolean_value(is_terminal);
            
            // Zsync update info (if app supports zsync delta updates)
            if (zsync_update_info != null && zsync_update_info.strip() != "") {
                builder.set_member_name("zsync_update_info");
                builder.add_string_value(zsync_update_info);
            }
            
            // Zsync SHA-1 checksum for reliable update detection
            if (zsync_sha1 != null && zsync_sha1.strip() != "") {
                builder.set_member_name("zsync_sha1");
                builder.add_string_value(zsync_sha1);
            }
            if (zsync_release_tag != null && zsync_release_tag.strip() != "") {
                builder.set_member_name("zsync_release_tag");
                builder.add_string_value(zsync_release_tag);
            }
            builder.set_member_name("file_fingerprint");
            builder.add_string_value(file_fingerprint ?? "");
            if (verified_sha256 != null) {
                builder.set_member_name("verified_sha256");
                builder.add_string_value(verified_sha256);
            }
            
            // Original values from AppImage's .desktop
            builder.set_member_name("original_name");
            builder.add_string_value(original_name ?? "");
            builder.set_member_name("original_commandline_args");
            builder.add_string_value(original_commandline_args ?? "");
            put_array(builder, "original_env_vars", original_env_vars);
            put_array(builder, "original_action_env_vars", original_action_env_vars);
            put_array(builder, "original_sub_env_vars", original_sub_env_vars);
            builder.set_member_name("original_keywords");
            builder.add_string_value(original_keywords ?? "");
            if (original_categories != null) {
                builder.set_member_name("original_categories");
                builder.add_string_value(original_categories);
            }
            builder.set_member_name("original_icon_name");
            builder.add_string_value(original_icon_name ?? "");
            builder.set_member_name("original_startup_wm_class");
            builder.add_string_value(original_startup_wm_class ?? "");
            builder.set_member_name("original_update_link");
            builder.add_string_value(original_update_link ?? "");
            builder.set_member_name("original_web_page");
            builder.add_string_value(original_web_page ?? "");

            if (original_action_args != null && original_action_args.length > 0) {
                builder.set_member_name("original_action_args");
                builder.begin_array();
                foreach (var pair in original_action_args) {
                    builder.add_string_value(pair);
                }
                builder.end_array();
            }

            if (original_sub_args != null && original_sub_args.length > 0) {
                builder.set_member_name("original_sub_args");
                builder.begin_array();
                foreach (var pair in original_sub_args) {
                    builder.add_string_value(pair);
                }
                builder.end_array();
            }

            if (extra_desktop_files != null && extra_desktop_files.length > 0) {
                builder.set_member_name("extra_desktop_files");
                builder.begin_array();
                foreach (var p in extra_desktop_files) {
                    builder.add_string_value(p);
                }
                builder.end_array();
            }
            if (extra_icon_paths != null && extra_icon_paths.length > 0) {
                builder.set_member_name("extra_icon_paths");
                builder.begin_array();
                foreach (var p in extra_icon_paths) {
                    builder.add_string_value(p);
                }
                builder.end_array();
            }
            if (extra_bin_symlinks != null && extra_bin_symlinks.length > 0) {
                builder.set_member_name("extra_bin_symlinks");
                builder.begin_array();
                foreach (var p in extra_bin_symlinks) {
                    builder.add_string_value(p);
                }
                builder.end_array();
            }
            if (theme_icon_paths != null && theme_icon_paths.length > 0) {
                builder.set_member_name("theme_icon_paths");
                builder.begin_array();
                foreach (var p in theme_icon_paths) {
                    builder.add_string_value(p);
                }
                builder.end_array();
            }

            // Pre-release channel preference
            builder.set_member_name("prerelease_enabled");
            builder.add_boolean_value(prerelease_enabled);
            builder.set_member_name("updates_enabled");
            builder.add_boolean_value(updates_enabled);
            put_bool(builder, "autostart_enabled", autostart_enabled);

            // Active sandbox state belongs to the registry. Reinstall history
            // keeps only explicitly granted special folders.
            serialize_sandbox(builder);

            builder.end_object();
            return builder.get_root();
        }

        /**
         * Helper: writes all custom values to JSON builder.
         */
        private void serialize_custom_values(Json.Builder builder) {
            builder.set_member_name("updates_enabled");
            builder.add_boolean_value(updates_enabled);
            
            builder.set_member_name("prerelease_enabled");
            builder.add_boolean_value(prerelease_enabled);

            if (custom_name != null) {
                builder.set_member_name("custom_name");
                builder.add_string_value(custom_name);
            }
            if (custom_commandline_args != null) {
                builder.set_member_name("custom_commandline_args");
                builder.add_string_value(custom_commandline_args);
            }
            if (custom_keywords != null) {
                builder.set_member_name("custom_keywords");
                builder.add_string_value(custom_keywords);
            }
            if (custom_categories != null) {
                builder.set_member_name("custom_categories");
                builder.add_string_value(custom_categories);
            }
            if (custom_icon_name != null) {
                builder.set_member_name("custom_icon_name");
                builder.add_string_value(custom_icon_name);
            }
            if (custom_startup_wm_class != null) {
                builder.set_member_name("custom_startup_wm_class");
                builder.add_string_value(custom_startup_wm_class);
            }
            if (custom_update_link != null) {
                builder.set_member_name("custom_update_link");
                builder.add_string_value(custom_update_link);
            }
            if (update_asset_pattern != null) {
                builder.set_member_name("update_asset_pattern");
                builder.add_string_value(update_asset_pattern);
            }
            if (update_tag_pattern != null) {
                builder.set_member_name("update_tag_pattern");
                builder.add_string_value(update_tag_pattern);
            }
            if (custom_web_page != null) {
                builder.set_member_name("custom_web_page");
                builder.add_string_value(custom_web_page);
            }
            if (custom_app_id != null) {
                builder.set_member_name("custom_app_id");
                builder.add_string_value(custom_app_id);
            }
            if (custom_no_display != null) {
                builder.set_member_name("custom_no_display");
                builder.add_string_value(custom_no_display);
            }
            if (custom_add_to_path != null) {
                builder.set_member_name("custom_add_to_path");
                builder.add_string_value(custom_add_to_path);
            }
            if (custom_env_vars != null) {
                builder.set_member_name("custom_env_vars");
                builder.begin_array();
                foreach (var env_var in custom_env_vars) {
                    builder.add_string_value(env_var);
                }
                builder.end_array();
            }
            put_string(builder, "custom_autostart_args", custom_autostart_args);
            if (custom_autostart_delay > 0) {
                builder.set_member_name("custom_autostart_delay");
                builder.add_int_value(custom_autostart_delay);
            }
            put_array(builder, "sandbox_extra_dirs", sandbox_extra_dirs);
        }

        private static void put_bool(Json.Builder builder, string key, bool value) {
            builder.set_member_name(key);
            builder.add_boolean_value(value);
        }

        private static bool read_bool(Json.Object obj, string key, bool fallback) {
            return obj.has_member(key) ? obj.get_boolean_member(key) : fallback;
        }

        /**
         * Writes active permissions or an explicit user override, including Off.
         * Keeping Off and its special folders prevents defaults from undoing it.
         */
        private void serialize_sandbox(Json.Builder builder) {
            if (!sandbox_enabled() && !apphub_policy_customized) {
                return;
            }
            builder.set_member_name("sandbox_profile");
            builder.add_string_value(sandbox_profile ?? SANDBOX_PROFILE_OFF);
            put_bool(builder, "sandbox_allow_network", sandbox_allow_network);
            put_bool(builder, "sandbox_allow_dbus", sandbox_allow_dbus);
            put_bool(builder, "sandbox_allow_audio", sandbox_allow_audio);
            put_bool(builder, "sandbox_allow_x11", sandbox_allow_x11);
            put_bool(builder, "sandbox_allow_gpu", sandbox_allow_gpu);
            put_bool(builder, "sandbox_allow_camera", sandbox_allow_camera);
            put_bool(builder, "sandbox_allow_input", sandbox_allow_input);
            put_bool(builder, "sandbox_allow_security_keys", sandbox_allow_security_keys);
            put_bool(builder, "sandbox_allow_bluetooth", sandbox_allow_bluetooth);
            put_bool(builder, "sandbox_allow_notifications", sandbox_allow_notifications);
            put_bool(builder, "sandbox_allow_tray", sandbox_allow_tray);
            put_bool(builder, "sandbox_allow_media_controls", sandbox_allow_media_controls);
            put_bool(builder, "sandbox_allow_accessibility", sandbox_allow_accessibility);
            put_array(builder, "sandbox_media_names", sandbox_media_names);
            put_bool(builder, "sandbox_allow_location", sandbox_allow_location);
            put_bool(builder, "sandbox_allow_network_info", sandbox_allow_network_info);
            put_bool(builder, "sandbox_allow_keyring", sandbox_allow_keyring);
            put_bool(builder, "sandbox_allow_online_accounts", sandbox_allow_online_accounts);
            put_bool(builder, "sandbox_allow_polkit", sandbox_allow_polkit);
            put_bool(builder, "sandbox_allow_screenshots", sandbox_allow_screenshots);
            put_bool(builder, "sandbox_allow_screen_sharing", sandbox_allow_screen_sharing);
            put_bool(builder, "sandbox_share_processes", sandbox_share_processes);
            put_bool(builder, "sandbox_share_ipc", sandbox_share_ipc);
            put_bool(builder, "sandbox_allow_devel", sandbox_allow_devel);
            put_string(builder, "sandbox_own_sandbox", sandbox_own_sandbox);
            put_string(builder, "sandbox_display", sandbox_display);
            put_string(builder, "sandbox_session_bus", sandbox_session_bus);
            put_string(builder, "sandbox_system_bus", sandbox_system_bus);
            put_array(builder, "sandbox_read_only_dirs", sandbox_read_only_dirs);
            put_array(builder, "sandbox_other_dirs", sandbox_other_dirs);
            put_array(builder, "sandbox_session_rules", sandbox_session_rules);
            put_array(builder, "sandbox_system_rules", sandbox_system_rules);
            put_array(builder, "sandbox_extra_devices", sandbox_extra_devices);
            if (sandbox_app_id != null && sandbox_app_id.strip() != "") {
                builder.set_member_name("sandbox_app_id");
                builder.add_string_value(sandbox_app_id);
            }
            put_bool(builder, "sandbox_allow_downloads", sandbox_allow_downloads);
            put_bool(builder, "sandbox_allow_documents", sandbox_allow_documents);
            put_bool(builder, "sandbox_allow_desktop", sandbox_allow_desktop);
            put_bool(builder, "sandbox_allow_pictures", sandbox_allow_pictures);
            put_bool(builder, "sandbox_allow_videos", sandbox_allow_videos);
            put_bool(builder, "sandbox_allow_music", sandbox_allow_music);
            if (sandbox_extra_dirs != null && sandbox_extra_dirs.length > 0) {
                builder.set_member_name("sandbox_extra_dirs");
                builder.begin_array();
                foreach (var dir in sandbox_extra_dirs) {
                    builder.add_string_value(dir);
                }
                builder.end_array();
            }
        }

        /**
         * Reads the sandbox block. Absent keys keep their current value, so a
         * record written by an older version simply stays un-sandboxed.
         */
        private static void put_string(Json.Builder builder, string key, string? value) {
            if (value == null) return;
            builder.set_member_name(key);
            builder.add_string_value(value);
        }

        private static void put_array(Json.Builder builder, string key, string[]? values) {
            if (values == null || values.length == 0) return;
            builder.set_member_name(key);
            builder.begin_array();
            foreach (var value in values) builder.add_string_value(value);
            builder.end_array();
        }

        private static string[]? read_array(Json.Object obj, string key) {
            if (!obj.has_member(key)) return null;
            var array = obj.get_array_member(key);
            var values = new string[array.get_length()];
            for (uint i = 0; i < array.get_length(); i++) values[i] = array.get_string_element(i);
            return values;
        }

        private void deserialize_sandbox(Json.Object obj) {
            if (!obj.has_member("sandbox_profile")) {
                return;
            }
            var profile = obj.get_string_member("sandbox_profile");
            sandbox_profile = (profile != null && profile.strip() != "") ? profile : null;
            sandbox_allow_network    = read_bool(obj, "sandbox_allow_network", sandbox_allow_network);
            sandbox_allow_dbus       = read_bool(obj, "sandbox_allow_dbus", sandbox_allow_dbus);
            sandbox_allow_audio      = read_bool(obj, "sandbox_allow_audio", sandbox_allow_audio);
            sandbox_allow_x11        = read_bool(obj, "sandbox_allow_x11", sandbox_allow_x11);
            sandbox_allow_gpu        = read_bool(obj, "sandbox_allow_gpu", sandbox_allow_gpu);
            sandbox_allow_camera     = read_bool(obj, "sandbox_allow_camera", sandbox_allow_camera);
            sandbox_allow_input      = read_bool(obj, "sandbox_allow_input", sandbox_allow_input);
            sandbox_allow_security_keys = read_bool(obj, "sandbox_allow_security_keys", sandbox_allow_security_keys);
            sandbox_allow_bluetooth  = read_bool(obj, "sandbox_allow_bluetooth", sandbox_allow_bluetooth);
            sandbox_allow_notifications = read_bool(obj, "sandbox_allow_notifications", sandbox_allow_notifications);
            sandbox_allow_tray       = read_bool(obj, "sandbox_allow_tray", sandbox_allow_tray);
            // Older records combined tray/media and used implicit legacy a11y/ownership.
            sandbox_allow_media_controls = read_bool(obj, "sandbox_allow_media_controls", sandbox_allow_tray);
            sandbox_allow_accessibility = read_bool(obj, "sandbox_allow_accessibility", !obj.has_member("sandbox_session_bus") || sandbox_allow_dbus);
            sandbox_media_names = read_array(obj, "sandbox_media_names");
            sandbox_allow_location   = read_bool(obj, "sandbox_allow_location", sandbox_allow_location);
            sandbox_allow_network_info = read_bool(obj, "sandbox_allow_network_info", false);
            sandbox_allow_keyring = read_bool(obj, "sandbox_allow_keyring", false);
            sandbox_allow_online_accounts = read_bool(obj, "sandbox_allow_online_accounts", false);
            sandbox_allow_polkit = read_bool(obj, "sandbox_allow_polkit", false);
            sandbox_allow_screenshots = read_bool(obj, "sandbox_allow_screenshots", false);
            sandbox_allow_screen_sharing = read_bool(obj, "sandbox_allow_screen_sharing", false);
            sandbox_share_processes = read_bool(obj, "sandbox_share_processes", false);
            sandbox_share_ipc = read_bool(obj, "sandbox_share_ipc", false);
            sandbox_allow_devel = read_bool(obj, "sandbox_allow_devel", false);
            sandbox_own_sandbox = obj.has_member("sandbox_own_sandbox") ? obj.get_string_member("sandbox_own_sandbox") : null;
            sandbox_display = obj.has_member("sandbox_display") ? obj.get_string_member("sandbox_display") : null;
            sandbox_session_bus = obj.has_member("sandbox_session_bus") ? obj.get_string_member("sandbox_session_bus") : null;
            sandbox_system_bus = obj.has_member("sandbox_system_bus") ? obj.get_string_member("sandbox_system_bus") : null;
            sandbox_read_only_dirs = read_array(obj, "sandbox_read_only_dirs");
            sandbox_other_dirs = read_array(obj, "sandbox_other_dirs");
            sandbox_session_rules = read_array(obj, "sandbox_session_rules");
            sandbox_system_rules = read_array(obj, "sandbox_system_rules");
            sandbox_extra_devices = read_array(obj, "sandbox_extra_devices");
            if (obj.has_member("sandbox_app_id")) {
                var app_id = obj.get_string_member("sandbox_app_id");
                sandbox_app_id = (app_id != null && app_id.strip() != "") ? app_id.strip() : null;
            }
            sandbox_allow_downloads  = read_bool(obj, "sandbox_allow_downloads", sandbox_allow_downloads);
            sandbox_allow_documents  = read_bool(obj, "sandbox_allow_documents", sandbox_allow_documents);
            sandbox_allow_desktop    = read_bool(obj, "sandbox_allow_desktop", sandbox_allow_desktop);
            sandbox_allow_pictures   = read_bool(obj, "sandbox_allow_pictures", sandbox_allow_pictures);
            sandbox_allow_videos     = read_bool(obj, "sandbox_allow_videos", sandbox_allow_videos);
            sandbox_allow_music      = read_bool(obj, "sandbox_allow_music", sandbox_allow_music);
            if (obj.has_member("sandbox_extra_dirs")) {
                var arr = obj.get_array_member("sandbox_extra_dirs");
                var list = new string[arr.get_length()];
                for (uint i = 0; i < arr.get_length(); i++) {
                    list[i] = arr.get_string_element(i);
                }
                sandbox_extra_dirs = list;
            }
        }

        /**
         * Serializes name and all custom values to a JSON node.
         * Used by CustomValuesStore to persist user customizations separately.
         */
        public Json.Node to_custom_values_json() {
            var builder = new Json.Builder();
            builder.begin_object();
            // The store keys entries by this member. The installed name, not the
            // display name: a custom name is one of the values stored here.
            builder.set_member_name("name");
            builder.add_string_value((original_name != null && original_name.strip() != "") ? original_name : name);
            serialize_custom_values(builder);
            builder.end_object();
            return builder.get_root();
        }

        public static InstallationRecord from_json(Json.Object obj) {
            var id = obj.get_string_member("id");
            var name = obj.get_string_member("name");
            var mode = parse_mode(obj.get_string_member("mode"));
            var record = new InstallationRecord(id, name, mode);
            record.source_checksum = obj.get_string_member("source_checksum");
            record.source_path = obj.get_string_member("source_path");
            record.installed_path = obj.get_string_member("installed_path");
            record.desktop_file = obj.get_string_member("desktop_file");
            var icon = obj.get_string_member_with_default("icon_path", "");
            record.icon_path = icon == "" ? null : icon;
            var bin = obj.get_string_member_with_default("bin_symlink", "");
            record.bin_symlink = bin == "" ? null : bin;
            record.installed_at = (int64)obj.get_int_member("installed_at");
            record.updated_at = (int64)obj.get_int_member_with_default("updated_at", 0);
            record.copy_index = (int)obj.get_int_member_with_default("copy_index", 0);
            var version = obj.get_string_member_with_default("version", "");
            record.version = version == "" ? null : version;
            var description = obj.get_string_member_with_default("description", "");
            record.description = description == "" ? null : description;
            var appstream_id = obj.get_string_member_with_default("appstream_id", "");
            record.appstream_id = appstream_id == "" ? null : appstream_id;
            record.appstream_checked = read_bool(obj, "appstream_checked", false);
            var apphub_id = obj.get_string_member_with_default("apphub_id", "");
            record.apphub_id = apphub_id == "" ? null : apphub_id;
            var apphub_policy = obj.get_string_member_with_default("apphub_policy", "");
            record.apphub_policy = apphub_policy == "" ? null : apphub_policy;
            record.apphub_policy_customized = read_bool(obj, "apphub_policy_customized", false);
            var apphub_developer = obj.get_string_member_with_default("apphub_developer", "");
            record.apphub_developer = apphub_developer == "" ? null : apphub_developer;
            var apphub_developer_url = obj.get_string_member_with_default("apphub_developer_url", "");
            record.apphub_developer_url = apphub_developer_url == "" ? null : apphub_developer_url;
            var apphub_page_url = obj.get_string_member_with_default("apphub_page_url", "");
            record.apphub_page_url = apphub_page_url == "" ? null : apphub_page_url;
            var apphub_download_url = obj.get_string_member_with_default("apphub_download_url", "");
            record.apphub_download_url = apphub_download_url == "" ? null : apphub_download_url;
            var flathub_id = obj.get_string_member_with_default("flathub_id", "");
            record.flathub_id = flathub_id == "" ? null : flathub_id;
            record.flathub_checked = read_bool(obj, "flathub_checked", false);
            record.flathub_notice = read_bool(obj, "flathub_notice", false);
            var last_modified = obj.get_string_member_with_default("last_modified", "");
            record.last_modified = last_modified == "" ? null : last_modified;
            record.content_length = (int64)obj.get_int_member_with_default("content_length", 0);
            var last_release_tag = obj.get_string_member_with_default("last_release_tag", "");
            record.last_release_tag = last_release_tag == "" ? null : last_release_tag;
            var last_release_asset = obj.get_string_member_with_default("last_release_asset", "");
            record.last_release_asset = last_release_asset == "" ? null : last_release_asset;
            var entry_exec = obj.get_string_member_with_default("entry_exec", "");
            record.entry_exec = entry_exec == "" ? null : entry_exec;
            if (obj.has_member("is_terminal")) {
                record.is_terminal = obj.get_boolean_member("is_terminal");
            }
            if (obj.has_member("prerelease_enabled")) {
                record.prerelease_enabled = obj.get_boolean_member("prerelease_enabled");
            }
            if (obj.has_member("updates_enabled")) {
                record.updates_enabled = obj.get_boolean_member("updates_enabled");
            }
            record.autostart_enabled = read_bool(obj, "autostart_enabled", false);

            // Zsync update info (if app supports zsync delta updates)
            if (obj.has_member("zsync_update_info")) {
                var zsync_info = obj.get_string_member("zsync_update_info");
                record.zsync_update_info = (zsync_info != null && zsync_info.strip() != "") ? zsync_info : null;
            }
            
            // Zsync SHA-1 checksum
            if (obj.has_member("zsync_sha1")) {
                var sha1 = obj.get_string_member("zsync_sha1");
                record.zsync_sha1 = (sha1 != null && sha1.strip() != "") ? sha1 : null;
            }
            var zsync_release_tag = obj.get_string_member_with_default("zsync_release_tag", "");
            record.zsync_release_tag = zsync_release_tag == "" ? null : zsync_release_tag;
            var file_fingerprint = obj.get_string_member_with_default("file_fingerprint", "");
            record.file_fingerprint = file_fingerprint == "" ? null : file_fingerprint;
            var verified_sha256 = obj.get_string_member_with_default("verified_sha256", "");
            record.verified_sha256 = verified_sha256 == "" ? null : verified_sha256;
            
            // Original values from AppImage's .desktop
            var original_name = obj.get_string_member_with_default("original_name", "");
            // Older records have no original_name; fall back to the stored name so the
            // editable App Name field always has a sensible restore target.
            record.original_name = original_name == "" ? name : original_name;
            var original_commandline_args = obj.get_string_member_with_default("original_commandline_args", "");
            record.original_commandline_args = original_commandline_args == "" ? null : original_commandline_args;
            record.original_env_vars = read_array(obj, "original_env_vars");
            record.original_action_env_vars = read_array(obj, "original_action_env_vars");
            record.original_sub_env_vars = read_array(obj, "original_sub_env_vars");
            var original_keywords = obj.get_string_member_with_default("original_keywords", "");
            record.original_keywords = original_keywords == "" ? null : original_keywords;
            if (obj.has_member("original_categories")) {
                record.original_categories = obj.get_string_member("original_categories");
            }
            var original_icon_name = obj.get_string_member_with_default("original_icon_name", "");
            record.original_icon_name = original_icon_name == "" ? null : original_icon_name;
            var original_startup_wm_class = obj.get_string_member_with_default("original_startup_wm_class", "");
            record.original_startup_wm_class = original_startup_wm_class == "" ? null : original_startup_wm_class;
            var original_update_link = obj.get_string_member_with_default("original_update_link", "");
            record.original_update_link = original_update_link == "" ? null : original_update_link;
            var original_web_page = obj.get_string_member_with_default("original_web_page", "");
            record.original_web_page = original_web_page == "" ? null : original_web_page;

            if (obj.has_member("original_action_args")) {
                var arr = obj.get_array_member("original_action_args");
                var list = new string[arr.get_length()];
                for (uint i = 0; i < arr.get_length(); i++) {
                    list[i] = arr.get_string_element(i);
                }
                record.original_action_args = list;
            }

            if (obj.has_member("original_sub_args")) {
                var arr = obj.get_array_member("original_sub_args");
                var list = new string[arr.get_length()];
                for (uint i = 0; i < arr.get_length(); i++) {
                    list[i] = arr.get_string_element(i);
                }
                record.original_sub_args = list;
            }

            if (obj.has_member("extra_desktop_files")) {
                var arr = obj.get_array_member("extra_desktop_files");
                var list = new string[arr.get_length()];
                for (uint i = 0; i < arr.get_length(); i++) {
                    list[i] = arr.get_string_element(i);
                }
                record.extra_desktop_files = list;
            }
            if (obj.has_member("extra_icon_paths")) {
                var arr = obj.get_array_member("extra_icon_paths");
                var list = new string[arr.get_length()];
                for (uint i = 0; i < arr.get_length(); i++) {
                    list[i] = arr.get_string_element(i);
                }
                record.extra_icon_paths = list;
            }
            if (obj.has_member("extra_bin_symlinks")) {
                var arr = obj.get_array_member("extra_bin_symlinks");
                var list = new string[arr.get_length()];
                for (uint i = 0; i < arr.get_length(); i++) {
                    list[i] = arr.get_string_element(i);
                }
                record.extra_bin_symlinks = list;
            }
            if (obj.has_member("theme_icon_paths")) {
                var arr = obj.get_array_member("theme_icon_paths");
                var list = new string[arr.get_length()];
                for (uint i = 0; i < arr.get_length(); i++) {
                    list[i] = arr.get_string_element(i);
                }
                record.theme_icon_paths = list;
            }

            // Legacy support: migrate old update_link/web_page to original_* fields
            if (record.original_update_link == null) {
                var legacy_update_link = obj.get_string_member_with_default("update_link", "");
                record.original_update_link = legacy_update_link == "" ? null : legacy_update_link;
            }
            if (record.original_web_page == null) {
                var legacy_web_page = obj.get_string_member_with_default("web_page", "");
                record.original_web_page = legacy_web_page == "" ? null : legacy_web_page;
            }
            
            // Custom values set by user - only present if explicitly set
            if (obj.has_member("custom_name")) {
                record.custom_name = obj.get_string_member("custom_name");
            }
            if (obj.has_member("custom_commandline_args")) {
                record.custom_commandline_args = obj.get_string_member("custom_commandline_args");
            }
            if (obj.has_member("custom_keywords")) {
                record.custom_keywords = obj.get_string_member("custom_keywords");
            }
            if (obj.has_member("custom_categories")) {
                record.custom_categories = obj.get_string_member("custom_categories");
            }
            if (obj.has_member("custom_icon_name")) {
                record.custom_icon_name = obj.get_string_member("custom_icon_name");
            }
            if (obj.has_member("custom_startup_wm_class")) {
                record.custom_startup_wm_class = obj.get_string_member("custom_startup_wm_class");
            }
            if (obj.has_member("custom_update_link")) {
                record.custom_update_link = obj.get_string_member("custom_update_link");
            }
            if (obj.has_member("custom_web_page")) {
                record.custom_web_page = obj.get_string_member("custom_web_page");
            }
            if (obj.has_member("custom_no_display")) {
                record.custom_no_display = obj.get_string_member("custom_no_display");
            }
            if (obj.has_member("custom_add_to_path")) {
                record.custom_add_to_path = obj.get_string_member("custom_add_to_path");
            }
            if (obj.has_member("custom_env_vars")) {
                var env_array = obj.get_array_member("custom_env_vars");
                var env_list = new string[env_array.get_length()];
                for (uint i = 0; i < env_array.get_length(); i++) {
                    env_list[i] = env_array.get_string_element(i);
                }
                record.custom_env_vars = env_list;
            }
            record.deserialize_sandbox(obj);

            return record;
        }

        /**
         * Loads custom values from a history JSON object (uninstalled app's saved custom values).
         * Only sets values that are currently null (doesn't overwrite existing custom values).
         */
        public void apply_history(Json.Object obj) {
            if (obj.has_member("updates_enabled")) {
                updates_enabled = obj.get_boolean_member("updates_enabled");
            }
            if (obj.has_member("prerelease_enabled")) {
                prerelease_enabled = obj.get_boolean_member("prerelease_enabled");
            }
            if (custom_name == null && obj.has_member("custom_name")) {
                custom_name = obj.get_string_member("custom_name");
            }
            if (custom_commandline_args == null && obj.has_member("custom_commandline_args")) {
                custom_commandline_args = obj.get_string_member("custom_commandline_args");
            }
            if (custom_keywords == null && obj.has_member("custom_keywords")) {
                custom_keywords = obj.get_string_member("custom_keywords");
            }
            if (custom_categories == null && obj.has_member("custom_categories")) {
                custom_categories = obj.get_string_member("custom_categories");
            }
            if (custom_icon_name == null && obj.has_member("custom_icon_name")) {
                custom_icon_name = obj.get_string_member("custom_icon_name");
            }
            if (custom_startup_wm_class == null && obj.has_member("custom_startup_wm_class")) {
                custom_startup_wm_class = obj.get_string_member("custom_startup_wm_class");
            }
            if (custom_update_link == null && obj.has_member("custom_update_link")) {
                custom_update_link = obj.get_string_member("custom_update_link");
            }
            if (update_asset_pattern == null && obj.has_member("update_asset_pattern")) {
                update_asset_pattern = obj.get_string_member("update_asset_pattern");
            }
            if (update_tag_pattern == null && obj.has_member("update_tag_pattern")) {
                update_tag_pattern = obj.get_string_member("update_tag_pattern");
            }
            if (custom_web_page == null && obj.has_member("custom_web_page")) {
                custom_web_page = obj.get_string_member("custom_web_page");
            }
            if (custom_app_id == null && obj.has_member("custom_app_id")) {
                custom_app_id = obj.get_string_member("custom_app_id");
            }
            if (custom_no_display == null && obj.has_member("custom_no_display")) {
                custom_no_display = obj.get_string_member("custom_no_display");
            }
            if (custom_add_to_path == null && obj.has_member("custom_add_to_path")) {
                custom_add_to_path = obj.get_string_member("custom_add_to_path");
            }
            if (custom_env_vars == null && obj.has_member("custom_env_vars")) {
                var env_array = obj.get_array_member("custom_env_vars");
                var env_list = new string[env_array.get_length()];
                for (uint i = 0; i < env_array.get_length(); i++) {
                    env_list[i] = env_array.get_string_element(i);
                }
                custom_env_vars = env_list;
            }
            if (custom_autostart_args == null && obj.has_member("custom_autostart_args")) {
                custom_autostart_args = obj.get_string_member("custom_autostart_args");
            }
            if (custom_autostart_delay == 0 && obj.has_member("custom_autostart_delay")) {
                custom_autostart_delay = (int) obj.get_int_member("custom_autostart_delay");
            }
            // Profiles/toggles from older history must not override fresh defaults
            // or store templates. Only Special permissions folders are restored.
            if (sandbox_extra_dirs == null) sandbox_extra_dirs = read_array(obj, "sandbox_extra_dirs");
        }

        public static InstallMode parse_mode(string value) {
            if (value == null || value.strip() == "") {
                return InstallMode.PORTABLE;
            }
            var normalized = value.strip().down();
            switch (normalized) {
                case "portable":
                    return InstallMode.PORTABLE;
                case "extracted":
                    return InstallMode.EXTRACTED;
            }
            if (normalized.contains("extracted")) {
                return InstallMode.EXTRACTED;
            }
            return InstallMode.PORTABLE;
        }

        public string mode_label() {
            switch (mode) {
                case InstallMode.PORTABLE:
                    return "Portable";
                case InstallMode.EXTRACTED:
                    return "Extracted";
                default:
                    return "Portable";
            }
        }

        private static string mode_to_string(InstallMode mode) {
            return mode == InstallMode.EXTRACTED ? "extracted" : "portable";
        }
    }
}
