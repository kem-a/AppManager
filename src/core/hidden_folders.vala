namespace AppManager.Core {
    /**
     * Keeps the folders next to the AppImages (.home, .config, .sandbox) out of file
     * managers through a ".hidden" list in the applications folder. GLib and KIO hide
     * every name listed there; "Show Hidden Files" shows them again.
     *
     * The file is AppManager's and is rewritten whole. One that does not start with
     * MARKER was there before (a custom folder that had its own) and is never touched.
     */
    public class HiddenFolders {
        public const string FILENAME = ".hidden";
        // Every line is read as a name, so the marker only hides a file nobody has.
        private const string MARKER = "# Managed by AppManager";
        private const string[] SUFFIXES = { ".home", ".config", ".sandbox" };

        public static void sync(string dir, InstallationRecord[] records, bool enabled) {
            if (!GLib.FileUtils.test(dir, FileTest.IS_DIR)) {
                return;
            }
            var path = Path.build_filename(dir, FILENAME);
            string? current = null;
            if (GLib.FileUtils.test(path, FileTest.EXISTS)) {
                try {
                    GLib.FileUtils.get_contents(path, out current);
                } catch (FileError e) {
                    warning("Cannot read %s: %s", path, e.message);
                    return;
                }
                if (!current.has_prefix(MARKER + "\n")) {
                    return;
                }
            }
            if (!enabled) {
                if (current != null) {
                    GLib.FileUtils.unlink(path);
                }
                return;
            }

            // Listed before they exist, so a folder the launcher or the AppImage runtime
            // creates while AppManager is closed is hidden from the start.
            var names = new Gee.TreeSet<string>();
            foreach (var record in records) {
                if (record.mode != InstallMode.PORTABLE || record.installed_path == null || record.installed_path.strip() == "") {
                    continue;
                }
                foreach (var suffix in SUFFIXES) {
                    names.add(Path.get_basename(record.installed_path) + suffix);
                }
            }
            // Folders left behind by an uninstall that kept the data, or by deleting an
            // AppImage in the file manager.
            try {
                var listing = Dir.open(dir);
                string? name;
                while ((name = listing.read_name()) != null) {
                    foreach (var suffix in SUFFIXES) {
                        if (name.has_suffix(suffix) && GLib.FileUtils.test(Path.build_filename(dir, name), FileTest.IS_DIR)) {
                            names.add(name);
                            break;
                        }
                    }
                }
            } catch (FileError e) {
                warning("Cannot list %s: %s", dir, e.message);
            }

            var content = new StringBuilder(MARKER + "\n");
            foreach (var name in names) {
                content.append(name);
                content.append_c('\n');
            }
            if (content.str == current) {
                return;
            }
            try {
                GLib.FileUtils.set_contents(path, content.str);
            } catch (FileError e) {
                warning("Cannot write %s: %s", path, e.message);
            }
        }
    }
}
