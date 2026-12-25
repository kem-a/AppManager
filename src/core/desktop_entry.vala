using GLib;

namespace AppManager.Core {
    public class DesktopExec : Object {
        public string? command { get; set; }
        public string? arguments { get; set; }
        public string[] env_vars { get; set; default = new string[0]; }
    }

    public class DesktopEntry : Object {
        private KeyFile key_file;
        private string? file_path;

        public string? name { get; set; }
        public string? exec { get; set; }
        public string? icon { get; set; }
        public string? keywords { get; set; }
        public string? categories { get; set; }
        public string? startup_wm_class { get; set; }
        public bool terminal { get; set; }
        public bool no_display { get; set; }
        public string? mime_type { get; set; }
        public string? appimage_homepage { get; set; }
        public string? appimage_update_url { get; set; }
        public string? comment { get; set; }
        public string? appimage_version { get; set; }
        public string? actions { get; set; }

        public DesktopEntry(string? path = null) {
            key_file = new KeyFile();
            if (path != null) {
                try {
                    load(path);
                } catch (Error e) {
                    warning("Failed to load desktop file %s: %s", path, e.message);
                }
            }
        }

        // Freedesktop main categories; Audio and Video count as AudioVideo.
        public const string[] MAIN_CATEGORIES = {
            "AudioVideo", "Development", "Education", "Game", "Graphics", "Network",
            "Office", "Science", "Settings", "System", "Utility"
        };

        public static string[] main_categories(string? categories) {
            string[] result = {};
            foreach (var part in (categories ?? "").split(";")) {
                var name = part.strip();
                if (name == "Audio" || name == "Video") name = "AudioVideo";
                if (name in MAIN_CATEGORIES && !(name in result)) result += name;
            }
            return result;
        }

        public void load(string path) throws Error {
            file_path = path;
            key_file.load_from_file(path, KeyFileFlags.KEEP_COMMENTS | KeyFileFlags.KEEP_TRANSLATIONS);
            drop_duplicate_keys();

            // Standard keys
            name = get_string("Name");
            comment = get_localized_string("Comment");
            exec = get_string("Exec");
            icon = get_string("Icon");
            keywords = get_localized_string("Keywords");
            categories = get_string("Categories");
            startup_wm_class = get_string("StartupWMClass");
            mime_type = get_string("MimeType");
            terminal = get_boolean("Terminal");
            no_display = get_boolean("NoDisplay");
            actions = get_string("Actions");

            // X-AppImage keys
            appimage_homepage = get_string("X-AppImage-Homepage");
            appimage_update_url = get_string("X-AppImage-UpdateURL");
            appimage_version = get_string("X-AppImage-Version") ?? find_key_in_any_group("X-AppImage-Version");
        }

        // GKeyFile keeps both of two same-named keys in a group, reads and writes only the
        // last and cannot remove the first, which would be saved as shipped. Such a file is
        // rebuilt with one of each; its comments are lost.
        private void drop_duplicate_keys() throws Error {
            bool duplicate = false;
            foreach (var group in key_file.get_groups()) {
                var seen = new Gee.HashSet<string>();
                foreach (var key in key_file.get_keys(group)) {
                    if (!seen.add(key)) duplicate = true;
                }
            }
            if (!duplicate) return;
            var clean = new KeyFile();
            foreach (var group in key_file.get_groups()) {
                foreach (var key in key_file.get_keys(group)) {
                    clean.set_value(group, key, key_file.get_value(group, key));
                }
            }
            key_file = clean;
        }

        public void save(string? path = null) throws Error {
            var target_path = path ?? file_path;
            if (target_path == null) {
                throw new FileError.FAILED("No path specified for saving desktop file");
            }

            set_string("Name", name);
            set_string("Comment", comment);
            set_string("Exec", exec);
            set_string("Icon", icon);
            set_string("Keywords", keywords);
            set_string("Categories", categories);
            set_string("StartupWMClass", startup_wm_class);
            set_string("MimeType", mime_type);
            set_boolean("Terminal", terminal);
            set_boolean("NoDisplay", no_display);
            set_string("Actions", actions);
            
            set_string("X-AppImage-Homepage", appimage_homepage);
            set_string("X-AppImage-UpdateURL", appimage_update_url);
            set_string("X-AppImage-Version", appimage_version);

            key_file.save_to_file(target_path);
        }

        public string to_data() {
            set_string("Name", name);
            set_string("Comment", comment);
            set_string("Exec", exec);
            set_string("Icon", icon);
            set_string("Keywords", keywords);
            set_string("Categories", categories);
            set_string("StartupWMClass", startup_wm_class);
            set_string("MimeType", mime_type);
            set_boolean("Terminal", terminal);
            set_boolean("NoDisplay", no_display);
            set_string("Actions", actions);
            
            set_string("X-AppImage-Homepage", appimage_homepage);
            set_string("X-AppImage-UpdateURL", appimage_update_url);
            set_string("X-AppImage-Version", appimage_version);
            
            return key_file.to_data(null, null);
        }

        public void set_action_group(string action_name, string name, string exec, string icon, string? locale_code = null, string? localized_name = null) {
            var group = "Desktop Action %s".printf(action_name);
            key_file.set_string(group, "Name", name);
            key_file.set_string(group, "Exec", exec);
            key_file.set_string(group, "Icon", icon);

            if (locale_code != null && localized_name != null && localized_name != name) {
                key_file.set_locale_string(group, "Name", locale_code, localized_name);
            }
        }

        public void remove_key(string key, string group = "Desktop Entry") {
            try {
                if (key_file.has_key(group, key)) {
                    key_file.remove_key(group, key);
                }
            } catch (Error e) {
                debug("Failed to remove key %s from group %s: %s", key, group, e.message);
            }
        }

        public string? get_string(string key, string group = "Desktop Entry") {
            try {
                if (key_file.has_key(group, key)) {
                    var val = key_file.get_string(group, key);
                    return val.strip() != "" ? val.strip() : null;
                }
            } catch (Error e) {
                debug("Failed to get string key %s from group %s: %s", key, group, e.message);
            }
            return null;
        }

        public string? get_localized_string(string key, string group = "Desktop Entry") {
            try {
                if (key_file.has_key(group, key)) {
                    var val = key_file.get_locale_string(group, key, null);
                    if (val != null && val.strip() != "") {
                        return val.strip();
                    }
                }
            } catch (Error e) {
                debug("Failed to get localized key %s from group %s: %s", key, group, e.message);
            }

            return get_string(key, group);
        }

        public bool get_boolean(string key, string group = "Desktop Entry") {
            try {
                if (key_file.has_key(group, key)) {
                    return key_file.get_boolean(group, key);
                }
            } catch (Error e) {
                debug("Failed to get boolean key %s from group %s: %s", key, group, e.message);
            }
            return false;
        }

        public void set_string(string key, string? value, string group = "Desktop Entry") {
            if (value != null && value.strip() != "") {
                key_file.set_string(group, key, value.strip());
            } else {
                try {
                    if (key_file.has_key(group, key)) {
                        key_file.remove_key(group, key);
                    }
                } catch (Error e) {
                    debug("Failed to remove key %s when setting empty value: %s", key, e.message);
                }
            }
        }

        public void set_boolean(string key, bool value, string group = "Desktop Entry") {
            if (value) {
                key_file.set_boolean(group, key, true);
            } else {
                // Usually false means remove the key or set to false. 
                // For NoDisplay/Terminal, default is false, so removing is cleaner.
                try {
                    if (key_file.has_key(group, key)) {
                        key_file.remove_key(group, key);
                    }
                } catch (Error e) {
                    debug("Failed to remove boolean key %s: %s", key, e.message);
                }
            }
        }
        
        private string? find_key_in_any_group(string key) {
            try {
                foreach (var group in key_file.get_groups()) {
                    if (key_file.has_key(group, key)) {
                        var value = key_file.get_string(group, key).strip();
                        if (value.length > 0) {
                            return value;
                        }
                    }
                }
            } catch (Error e) {
                debug("Error searching for key %s in groups: %s", key, e.message);
            }
            return null;
        }
        
        // Expose underlying KeyFile for advanced usage
        public KeyFile get_key_file() {
            return key_file;
        }

        // --- Static Utility Methods ---

        /**
         * Comparable form of the [Desktop Entry] group, with X-AppImage-* keys dropped.
         * The AppDir spec allows the root .desktop to carry any filename, so a filename
         * cannot tell the root entry apart from the payload entry it was copied from.
         * Equal signatures mean the same launcher. Returns null if unreadable.
         */
        public static string? entry_signature(string desktop_path) {
            const string group = "Desktop Entry";
            try {
                var kf = new KeyFile();
                kf.load_from_file(desktop_path, KeyFileFlags.NONE);
                if (!kf.has_group(group)) {
                    return null;
                }

                var pairs = new Gee.ArrayList<string>();
                foreach (var key in kf.get_keys(group)) {
                    if (key.has_prefix("X-AppImage-")) {
                        continue;
                    }
                    pairs.add("%s=%s".printf(key, kf.get_value(group, key).strip()));
                }
                pairs.sort();

                var builder = new StringBuilder();
                foreach (var pair in pairs) {
                    builder.append(pair);
                    builder.append_c('\n');
                }
                return builder.str;
            } catch (Error e) {
                debug("Failed to build desktop signature for %s: %s", desktop_path, e.message);
                return null;
            }
        }

        public static string? parse_bin_from_apprun(string apprun_path) {
            try {
                string contents;
                if (!GLib.FileUtils.get_contents(apprun_path, out contents)) {
                    return null;
                }
                
                // Search for BIN= line in AppRun
                foreach (var line in contents.split("\n")) {
                    var trimmed = line.strip();
                    if (trimmed.has_prefix("BIN=")) {
                        // Extract the value: BIN="$APPDIR/curseforge" -> curseforge
                        var value = trimmed.substring("BIN=".length).strip();
                        // Remove quotes
                        if (value.has_prefix("\"") && value.has_suffix("\"")) {
                            value = value.substring(1, value.length - 2);
                        } else if (value.has_prefix("'") && value.has_suffix("'")) {
                            value = value.substring(1, value.length - 2);
                        }
                        
                        // Extract basename from path like "$APPDIR/curseforge" or "${APPDIR}/curseforge"
                        if ("$APPDIR" in value || "${APPDIR}" in value) {
                            // Remove $APPDIR/ or ${APPDIR}/
                            value = value.replace("$APPDIR/", "").replace("${APPDIR}/", "");
                            value = value.replace("$APPDIR", "").replace("${APPDIR}", "");
                            // Clean up any leading slashes
                            if (value.has_prefix("/")) {
                                value = value.substring(1);
                            }
                        }
                        
                        return value.strip();
                    }
                }
            } catch (Error e) {
                warning("Failed to parse AppRun file: %s", e.message);
            }
            return null;
        }

        /**
         * Resolves the actual executable from a .desktop Exec value.
         */
        public static string? resolve_exec_from_desktop(string exec_value, string? app_run_path) {
            var base_exec = extract_base_exec_token(exec_value);
            var normalized_exec = base_exec != null ? strip_appdir_prefix(base_exec) : null;
            
            if (normalized_exec != null && normalized_exec.strip() != "" && !is_apprun_token(normalized_exec)) {
                return normalized_exec.strip();
            }
            
            // Try to resolve from AppRun BIN variable
            if (app_run_path != null && app_run_path.strip() != "") {
                var bin_name = parse_bin_from_apprun(app_run_path);
                if (bin_name != null && bin_name.strip() != "") {
                    return bin_name.strip();
                }
            }
            
            return null;
        }

        /**
         * Splits an Exec into its application command, arguments and env assignments.
         * Keep the argument substring verbatim: re-quoting it can break desktop field codes.
         */
        public static DesktopExec parse_exec(string exec_value) throws ShellError {
            var result = new DesktopExec();
            var trimmed = exec_value.strip();
            if (trimmed == "") return result;

            var tokens = new Gee.ArrayList<string>();
            var ends = new Gee.ArrayList<int>();
            int pos = 0;
            while (pos < trimmed.length) {
                while (pos < trimmed.length && trimmed[pos].isspace()) pos++;
                if (pos == trimmed.length) break;
                int start = pos;
                char quote = '\0';
                while (pos < trimmed.length) {
                    var ch = trimmed[pos];
                    if (ch == '\\' && quote != '\'') {
                        pos += 2;
                        continue;
                    }
                    if (quote != '\0') {
                        if (ch == quote) quote = '\0';
                    } else if (ch == '"' || ch == '\'') {
                        quote = ch;
                    } else if (ch.isspace()) {
                        break;
                    }
                    pos++;
                }
                string[] decoded;
                Shell.parse_argv(trimmed.substring(start, int.min(pos, trimmed.length) - start), out decoded);
                tokens.add(decoded[0]);
                ends.add(pos);
            }

            int command_index = 0;
            var env_vars = new Gee.ArrayList<string>();
            if (tokens[0] == "env" || tokens[0] == "/usr/bin/env" || tokens[0] == "/bin/env") {
                command_index = 1;
                if (command_index < tokens.size && tokens[command_index] == "--") command_index++;
                while (command_index < tokens.size && tokens[command_index].index_of_char('=') > 0) {
                    env_vars.add(tokens[command_index].replace("%%", "%"));
                    command_index++;
                }
                if (command_index < tokens.size && tokens[command_index] == "--") command_index++;
                if (command_index == tokens.size || tokens[command_index].has_prefix("-")) {
                    throw new ShellError.FAILED("Unsupported env Exec prefix: %s", exec_value);
                }
            }
            result.command = tokens[command_index];
            var arguments = trimmed.substring(ends[command_index]).strip();
            result.arguments = arguments == "" ? null : arguments;
            result.env_vars = env_vars.to_array();
            return result;
        }

        public static string? extract_exec_arguments(string exec_value) {
            try {
                return parse_exec(exec_value).arguments;
            } catch (Error e) {
                debug("Failed to parse desktop Exec: %s", e.message);
                return null;
            }
        }

        public static string? extract_base_exec_token(string exec_value) {
            try {
                return parse_exec(exec_value).command;
            } catch (Error e) {
                debug("Failed to parse desktop Exec: %s", e.message);
                return null;
            }
        }

        public static string strip_appdir_prefix(string token) {
            var value = token.strip();
            value = value.replace("$APPDIR/", "").replace("${APPDIR}/", "");
            value = value.replace("$APPDIR", "").replace("${APPDIR}", "");
            while (value.has_prefix("/")) {
                value = value.substring(1);
            }
            return value;
        }

        public static bool is_apprun_token(string token) {
            var base_name = Path.get_basename(token.strip());
            var lower = base_name.down();
            return lower == "apprun" || lower == "apprun.sh";
        }

        public static string relativize_exec_to_installed(string exec_token, string installed_path) {
            if (exec_token.strip() == "" || installed_path.strip() == "") {
                return exec_token;
            }
            if (!Path.is_absolute(exec_token)) {
                return exec_token;
            }
            var prefix = installed_path;
            if (!prefix.has_suffix("/")) {
                prefix = prefix + "/";
            }
            if (exec_token.has_prefix(prefix)) {
                return exec_token.substring(prefix.length);
            }
            return exec_token;
        }
        
        public static string resolve_exec_path(string exec_value, string? installed_path) {
            var trimmed = exec_value.strip();
            if (trimmed == "") {
                return installed_path ?? "";
            }

            var base_exec = extract_base_exec_token(trimmed) ?? "";
            if (base_exec == "") {
                return installed_path ?? "";
            }

            // If already absolute, return it
            if (Path.is_absolute(base_exec)) {
                return base_exec;
            }

            // If relative, resolve against installed_path when it is a directory
            if (installed_path != null && File.new_for_path(installed_path).query_file_type(FileQueryInfoFlags.NONE) == FileType.DIRECTORY) {
                return Path.build_filename(installed_path, base_exec);
            }

            // Fall back to the stored installed path or the token itself
            return installed_path ?? base_exec;
        }
    }
}
