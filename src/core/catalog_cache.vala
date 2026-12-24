namespace AppManager.Core {
    public class CatalogCache : Object {
        public async string fetch(
            string filename,
            string url,
            bool force,
            Cancellable? cancellable = null
        ) throws Error {
            var path = Path.build_filename(cache_directory(), filename);
            if (!force && is_fresh(path)) {
                string contents;
                GLib.FileUtils.get_contents(path, out contents);
                return contents;
            }

            var text = yield CatalogHttp.get_string(url, cancellable);
            DirUtils.create_with_parents(cache_directory(), 0755);
            var tmp = path + ".part";
            GLib.FileUtils.set_contents(tmp, text);
            var staged = File.new_for_path(tmp);
            staged.move(
                File.new_for_path(path),
                FileCopyFlags.OVERWRITE | FileCopyFlags.NOFOLLOW_SYMLINKS,
                cancellable,
                null
            );
            return text;
        }

        public static string cache_directory() {
            return Path.build_filename(Environment.get_user_cache_dir(), DATA_DIRNAME, "catalogs");
        }

        private static bool is_fresh(string path) {
            var file = File.new_for_path(path);
            if (!file.query_exists()) {
                return false;
            }
            try {
                var info = file.query_info(FileAttribute.TIME_MODIFIED, FileQueryInfoFlags.NONE, null);
                var modified = info.get_modification_date_time();
                var age = new DateTime.now_utc().difference(modified);
                return age < CATALOG_CACHE_MAX_AGE_HOURS * TimeSpan.HOUR;
            } catch (Error e) {
                return false;
            }
        }
    }
}
