namespace AppManager.Core {
    public class CatalogReleaseResolver : Object {
        public static bool is_direct_appimage_url(string? url) {
            if (url == null || url.strip() == "") {
                return false;
            }
            // string.split() on an empty value can hand back a null token, and
            // calling down() on that token aborts in GLib.
            var query = url.index_of("?");
            var path = query < 0 ? url : url.substring(0, query);
            return path.down().has_suffix(".appimage");
        }

        public static string? normalize_github_repo(string raw) {
            var value = raw.strip();
            if (value == "") {
                return null;
            }
            if (value.has_suffix(".git")) {
                value = value.substring(0, value.length - 4);
            }
            try {
                var remote = new Regex("(?:https?://)?(?:www\\.)?github\\.com/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)");
                MatchInfo match;
                if (remote.match(value, 0, out match)) {
                    return "%s/%s".printf(match.fetch(1), match.fetch(2));
                }
                var slug = new Regex("^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$");
                if (slug.match(value)) {
                    return value;
                }
            } catch (RegexError e) {
                warning("GitHub repository parse failed: %s", e.message);
            }
            return null;
        }

        // Fills version, released (YYYYMMDD), and the AppImage size when a release
        // publishes them. AM and Portable Linux Apps only name the app in their
        // lists, so those rows consult the install script for the repository first.
        public static async bool fill_release_stamp(CatalogEntry entry, Cancellable? cancellable = null) throws Error {
            var need_stamp = entry.version.strip() == "" || entry.released.strip() == "";
            var need_size = entry.size_bytes <= 0;
            if (!need_stamp && !need_size) {
                return true;
            }
            var size_before = entry.size_bytes;
            if (entry.source == CatalogSource.APPHUB) {
                yield fill_apphub_release(entry, cancellable);
                need_stamp = entry.version.strip() == "" || entry.released.strip() == "";
                need_size = entry.size_bytes <= 0;
                if (!need_stamp && !need_size) {
                    return true;
                }
            }
            var repo = yield github_repo_for_stamp(entry, cancellable);
            if (repo == null || repo.strip() == "") {
                return entry.size_bytes > size_before;
            }
            var cache = new CatalogCache();
            string text;
            try {
                text = yield cache.fetch(
                    "github-latest-%s.json".printf(sanitize_filename(repo.replace("/", "-"))),
                    "https://api.github.com/repos/%s/releases/latest".printf(repo),
                    false,
                    cancellable
                );
            } catch (Error e) {
                if (cancellable != null && cancellable.is_cancelled()) {
                    throw e;
                }
                if (e.message.contains("403")) {
                    throw e;
                }
                return entry.size_bytes > size_before;
            }
            var parser = new Json.Parser();
            try {
                parser.load_from_data(text);
            } catch (Error e) {
                return entry.size_bytes > size_before;
            }
            var root = parser.get_root();
            if (root == null || root.get_node_type() != Json.NodeType.OBJECT) {
                return entry.size_bytes > size_before;
            }
            var release = root.get_object();
            var tag = CatalogJson.str(release, "tag_name").strip();
            var published = CatalogEntry.compact_date(CatalogJson.str(release, "published_at"));
            if (entry.size_bytes <= 0) {
                var bytes = best_asset_size(release);
                if (bytes > 0) {
                    entry.size_bytes = bytes;
                }
            }
            if (tag == "" || published == "") {
                return entry.size_bytes > size_before;
            }
            if (entry.version.strip() == "") {
                entry.version = tag;
            }
            if (entry.released.strip() == "") {
                entry.released = published;
            }
            return true;
        }

        // The list record names the release, but the AppImage size is on the detail.
        private static async bool fill_apphub_release(CatalogEntry entry, Cancellable? cancellable) throws Error {
            var app = yield apphub_app(entry, cancellable);
            var release = CatalogJson.obj(app, "latestRelease");
            if (release == null) {
                return false;
            }
            if (entry.version.strip() == "") {
                entry.version = CatalogJson.str(release, "version").strip();
            }
            if (entry.released.strip() == "") {
                entry.released = CatalogEntry.compact_date(CatalogJson.str(release, "publishedAt"));
            }
            if (entry.size_bytes <= 0) {
                var bytes = best_apphub_size(release);
                if (bytes > 0) {
                    entry.size_bytes = bytes;
                }
            }
            var repo = normalize_github_repo(CatalogJson.str(app, "repository")) ?? "";
            if (repo != "" && entry.github_repo.strip() == "") {
                entry.github_repo = repo;
            }
            return entry.size_bytes > 0;
        }

        private static int64 best_apphub_size(Json.Object release) {
            var artifacts = CatalogJson.array(release, "artifacts");
            if (artifacts == null) {
                return 0;
            }
            int64 best = 0;
            int best_score = -1;
            artifacts.foreach_element((arr, index, node) => {
                if (node.get_node_type() != Json.NodeType.OBJECT) {
                    return;
                }
                var artifact = node.get_object();
                var score = apphub_artifact_score(artifact);
                if (score > best_score) {
                    best_score = score;
                    best = CatalogJson.integer(artifact, "size");
                }
            });
            return best_score >= 0 ? best : 0;
        }

        private static int64 best_asset_size(Json.Object release) {
            var assets = CatalogJson.array(release, "assets");
            if (assets == null) {
                return 0;
            }
            int64 best = 0;
            int best_score = -1;
            assets.foreach_element((arr, index, node) => {
                if (node.get_node_type() != Json.NodeType.OBJECT) {
                    return;
                }
                var asset = node.get_object();
                var name = CatalogJson.str(asset, "name");
                var url = CatalogJson.str(asset, "browser_download_url");
                var score = asset_score(name);
                if (url != "" && score > best_score) {
                    best_score = score;
                    best = CatalogJson.integer(asset, "size");
                }
            });
            return best_score >= 0 ? best : 0;
        }

        public static async string resolve(CatalogEntry entry, Cancellable? cancellable = null) throws Error {
            if (is_direct_appimage_url(entry.direct_url)) {
                return entry.direct_url;
            }
            if (entry.source == CatalogSource.APPHUB) {
                return yield resolve_apphub(entry, cancellable);
            }
            if (entry.ocs_id.strip() != "") {
                return yield resolve_hub(entry, cancellable);
            }
            if (entry.source == CatalogSource.AM || entry.source == CatalogSource.PORTABLE_LINUX_APPS) {
                return yield resolve_am_script(entry, cancellable);
            }
            if (entry.github_repo.strip() != "") {
                var url = yield github_appimage(entry.github_repo, cancellable);
                if (url != null) {
                    return url;
                }
                throw new IOError.FAILED(
                    "No AppImage asset was found in the latest GitHub releases for %s.".printf(entry.github_repo)
                );
            }
            if (entry.page_url != "") {
                throw new IOError.NOT_FOUND(
                    "No direct AppImage was published for %s. The listing page is %s.".printf(entry.name, entry.page_url)
                );
            }
            throw new IOError.NOT_FOUND("No download could be found for %s.".printf(entry.name));
        }

        public static string filename_for(CatalogEntry entry, string url) {
            if (entry.download_name.down().has_suffix(".appimage")) {
                return sanitize_filename(entry.download_name);
            }
            var path = Uri.unescape_string(url.split("?")[0]) ?? url.split("?")[0];
            var basename = Path.get_basename(path);
            if (!basename.down().has_suffix(".appimage")) {
                var stem = entry.slug.strip() != "" ? entry.slug : entry.name;
                basename = sanitize_filename(stem) + ".AppImage";
            }
            return sanitize_filename(basename);
        }

        public static string sanitize_filename(string name) {
            var builder = new StringBuilder();
            int index = 0;
            int count = 0;
            unichar character;
            while (name.get_next_char(ref index, out character) && count < 160) {
                if (character.isalnum() || character == '.' || character == '-' || character == '_') {
                    builder.append_unichar(character);
                } else {
                    builder.append_c('_');
                }
                count++;
            }
            var cleaned = builder.str.strip();
            if (cleaned == "" || cleaned == "." || cleaned == "..") {
                return "download.AppImage";
            }
            return cleaned;
        }

        // AppHub summaries omit the developer site. The detail record has it.
        public static async bool fill_author_website(CatalogEntry entry, Cancellable? cancellable = null) throws Error {
            if (entry.author_url.strip() != "") {
                return true;
            }
            if (entry.source != CatalogSource.APPHUB) {
                return false;
            }
            var app = yield apphub_app(entry, cancellable);
            note_apphub_author(entry, app);
            return entry.author_url.strip() != "";
        }

        // Summaries omit download URLs. The detail record names the AppImage
        // AppHub already matched to a CPU family, hosted by the upstream release.
        private static async string resolve_apphub(CatalogEntry entry, Cancellable? cancellable) throws Error {
            var app = yield apphub_app(entry, cancellable);
            note_apphub_author(entry, app);
            var status = CatalogJson.str(app, "status").strip().down();
            if (status == "revoked" || status == "quarantined") {
                throw new IOError.FAILED("%s is %s on AppHub and cannot be downloaded.".printf(entry.name, status));
            }
            var release = CatalogJson.obj(app, "latestRelease");
            var artifacts = CatalogJson.array(release, "artifacts");
            if (artifacts == null || artifacts.get_length() == 0) {
                throw new IOError.FAILED("AppHub has no AppImage release for %s.".printf(entry.name));
            }
            string? best_url = null;
            string best_name = "";
            int best_score = -1;
            artifacts.foreach_element((arr, index, node) => {
                if (node.get_node_type() != Json.NodeType.OBJECT) {
                    return;
                }
                var artifact = node.get_object();
                var score = apphub_artifact_score(artifact);
                if (score > best_score) {
                    best_score = score;
                    best_url = CatalogJson.str(artifact, "url").strip();
                    best_name = CatalogJson.str(artifact, "name").strip();
                }
            });
            if (best_url == null || best_url == "" || best_score < 0) {
                throw new IOError.FAILED(
                    "AppHub has no installable AppImage for this architecture for %s.".printf(entry.name)
                );
            }
            if (best_name != "") {
                entry.download_name = best_name;
            }
            if (entry.version.strip() == "") {
                entry.version = CatalogJson.str(release, "version").strip();
            }
            if (entry.released.strip() == "") {
                entry.released = CatalogEntry.compact_date(CatalogJson.str(release, "publishedAt"));
            }
            var repo = normalize_github_repo(CatalogJson.str(app, "repository")) ?? "";
            if (repo != "" && entry.github_repo.strip() == "") {
                entry.github_repo = repo;
            }
            return best_url;
        }

        private static async Json.Object apphub_app(CatalogEntry entry, Cancellable? cancellable) throws Error {
            var id = entry.slug.strip();
            if (id == "") {
                throw new IOError.FAILED("AppHub listing for %s has no application id.".printf(entry.name));
            }
            var cache = new CatalogCache();
            var text = yield cache.fetch(
                "apphub-app-%s.json".printf(sanitize_filename(id)),
                "%s/apps/%s.json".printf(CATALOG_APPHUB_API, Uri.escape_string(id)),
                false,
                cancellable
            );
            var parser = new Json.Parser();
            try {
                parser.load_from_data(text);
            } catch (Error e) {
                throw new IOError.FAILED("AppHub did not return a valid listing for %s.".printf(entry.name));
            }
            var root = parser.get_root();
            if (root == null || root.get_node_type() != Json.NodeType.OBJECT) {
                throw new IOError.FAILED("AppHub did not return a listing for %s.".printf(entry.name));
            }
            var app = CatalogJson.obj(root.get_object(), "app");
            if (app == null) {
                throw new IOError.FAILED("AppHub listing for %s was empty.".printf(entry.name));
            }
            var copy = new Json.Object();
            app.foreach_member((obj, name, node) => {
                copy.set_member(name, node.copy());
            });
            return copy;
        }

        private static void note_apphub_author(CatalogEntry entry, Json.Object app) {
            if (entry.author_url.strip() != "") {
                return;
            }
            entry.author_url = CatalogEntry.http_url(CatalogJson.str(CatalogJson.obj(app, "developer"), "url"));
        }

        private static int apphub_artifact_score(Json.Object artifact) {
            if (!json_bool(artifact, "installable", true)) {
                return -1;
            }
            var url = CatalogJson.str(artifact, "url").strip();
            var name = CatalogJson.str(artifact, "name");
            if (url == "" || (!is_direct_appimage_url(url) && !name.down().has_suffix(".appimage"))) {
                return -1;
            }
            var arch = CatalogJson.str(artifact, "architecture").strip().down();
            var host = CatalogHost.arch();
            if (arch == host) {
                return 100;
            }
            if (host == "i686" && arch == "x86_64") {
                return 40;
            }
            if (arch == "") {
                return 20;
            }
            return -1;
        }

        private static bool json_bool(Json.Object obj, string key, bool fallback) {
            if (!obj.has_member(key)) {
                return fallback;
            }
            var node = obj.get_member(key);
            if (node == null || node.is_null() || node.get_node_type() != Json.NodeType.VALUE) {
                return fallback;
            }
            if (node.get_value_type() != typeof(bool)) {
                return fallback;
            }
            return node.get_boolean();
        }

        private static async string resolve_hub(CatalogEntry entry, Cancellable? cancellable) throws Error {
            var url = "https://api.appimagehub.com/ocs/v1/content/download/%s/1?format=json".printf(
                Uri.escape_string(entry.ocs_id)
            );
            var text = yield CatalogHttp.get_string(url, cancellable);
            var parser = new Json.Parser();
            parser.load_from_data(text);
            var root = parser.get_root();
            if (root == null || root.get_node_type() != Json.NodeType.OBJECT) {
                throw new IOError.FAILED("AppImageHub did not return a download link");
            }
            var data = CatalogJson.array(root.get_object(), "data");
            if (data == null || data.get_length() == 0) {
                throw new IOError.FAILED("AppImageHub did not return a download link");
            }
            var first = data.get_element(0);
            if (first.get_node_type() != Json.NodeType.OBJECT) {
                throw new IOError.FAILED("AppImageHub download record was empty");
            }
            var link = CatalogJson.str(first.get_object(), "downloadlink").strip();
            if (link == "") {
                throw new IOError.FAILED("AppImageHub download link was empty");
            }
            var filename = entry.download_name.strip();
            if (filename == "") {
                filename = Path.get_basename((Uri.unescape_string(link.split("?")[0]) ?? link));
            }
            if (!filename.down().has_suffix(".appimage")) {
                throw new IOError.FAILED(
                    "%s is listed on AppImageHub as %s, which is not an AppImage.".printf(entry.name, filename)
                );
            }
            entry.download_name = filename;
            return link;
        }

        private static async string? github_repo_for_stamp(CatalogEntry entry, Cancellable? cancellable) throws Error {
            if (entry.github_repo.strip() != "") {
                return entry.github_repo.strip();
            }
            if (entry.source != CatalogSource.AM && entry.source != CatalogSource.PORTABLE_LINUX_APPS) {
                return null;
            }
            if (entry.slug.strip() == "") {
                return null;
            }
            var arch = CatalogHost.arch();
            var cache = new CatalogCache();
            string script;
            try {
                script = yield cache.fetch(
                    "am-script-%s-%s".printf(arch, sanitize_filename(entry.slug)),
                    "https://raw.githubusercontent.com/ivan-hc/AM/main/programs/%s/%s".printf(
                        arch,
                        Uri.escape_string(entry.slug)
                    ),
                    false,
                    cancellable
                );
            } catch (Error e) {
                if (cancellable != null && cancellable.is_cancelled()) {
                    throw e;
                }
                if (e.message.contains("403") || arch == "x86_64") {
                    if (e.message.contains("403")) {
                        throw e;
                    }
                    return null;
                }
                script = yield cache.fetch(
                    "am-script-x86_64-%s".printf(sanitize_filename(entry.slug)),
                    "https://raw.githubusercontent.com/ivan-hc/AM/main/programs/x86_64/%s".printf(
                        Uri.escape_string(entry.slug)
                    ),
                    false,
                    cancellable
                );
            }
            var repo = github_repo_from_script(script);
            if (repo != null) {
                entry.github_repo = repo;
            }
            return repo;
        }

        private static async string resolve_am_script(CatalogEntry entry, Cancellable? cancellable) throws Error {
            var arch = CatalogHost.arch();
            var script_url = "https://raw.githubusercontent.com/ivan-hc/AM/main/programs/%s/%s".printf(
                arch,
                Uri.escape_string(entry.slug)
            );
            string script;
            try {
                script = yield CatalogHttp.get_string(script_url, cancellable);
            } catch (Error e) {
                if (arch == "x86_64") {
                    throw new IOError.FAILED(
                        "AM has no install script for %s. %s".printf(entry.slug, CatalogText.brief_error(e.message))
                    );
                }
                script = yield CatalogHttp.get_string(
                    "https://raw.githubusercontent.com/ivan-hc/AM/main/programs/x86_64/%s".printf(
                        Uri.escape_string(entry.slug)
                    ),
                    cancellable
                );
            }
            if (!script.contains("APP=") && !script.contains("SITE=")) {
                throw new IOError.FAILED("AM did not return an install script for %s.".printf(entry.slug));
            }

            var repo = github_repo_from_script(script);
            if (repo != null) {
                var url = yield github_appimage(repo, cancellable);
                if (url != null) {
                    return url;
                }
            }
            var direct = direct_appimage_url(script);
            if (direct != null) {
                return direct;
            }
            throw new IOError.FAILED(
                "%s does not publish an AppImage URL in its AM install script.".printf(entry.name)
            );
        }

        private static string? github_repo_from_script(string script) {
            try {
                MatchInfo match;
                var api = new Regex("api\\.github\\.com/repos/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)/releases");
                if (api.match(script, 0, out match)) {
                    return "%s/%s".printf(match.fetch(1), match.fetch(2));
                }
                var site = new Regex("(?m)^SITE=\"([^\"]+)\"");
                if (site.match(script, 0, out match)) {
                    return normalize_github_repo(match.fetch(1));
                }
            } catch (RegexError e) {
                warning("AM script parse failed: %s", e.message);
            }
            return null;
        }

        private static string? direct_appimage_url(string script) {
            try {
                var remote = new Regex("https?://[^\\s\"'<>]+\\.AppImage", RegexCompileFlags.CASELESS);
                MatchInfo match;
                if (remote.match(script, 0, out match)) {
                    return match.fetch(0);
                }
            } catch (RegexError e) {
                warning("AM download URL parse failed: %s", e.message);
            }
            return null;
        }

        private static async string? github_appimage(string repo, Cancellable? cancellable) throws Error {
            var latest = "https://api.github.com/repos/%s/releases/latest".printf(repo);
            try {
                var text = yield CatalogHttp.get_string(latest, cancellable);
                var url = appimage_from_release_text(text, false);
                if (url != null) {
                    return url;
                }
            } catch (Error e) {
                if (cancellable != null && cancellable.is_cancelled()) {
                    throw e;
                }
            }

            var list_url = "https://api.github.com/repos/%s/releases?per_page=8".printf(repo);
            var list_text = yield CatalogHttp.get_string(list_url, cancellable);
            return appimage_from_release_text(list_text, true);
        }

        private static string? appimage_from_release_text(string text, bool list) throws Error {
            var parser = new Json.Parser();
            parser.load_from_data(text);
            var root = parser.get_root();
            if (root == null) {
                return null;
            }
            if (!list) {
                if (root.get_node_type() != Json.NodeType.OBJECT) {
                    return null;
                }
                return pick_asset(root.get_object());
            }
            if (root.get_node_type() != Json.NodeType.ARRAY) {
                return null;
            }
            string? found = null;
            root.get_array().foreach_element((arr, index, node) => {
                if (found != null || node.get_node_type() != Json.NodeType.OBJECT) {
                    return;
                }
                found = pick_asset(node.get_object());
            });
            return found;
        }

        private static string? pick_asset(Json.Object release) {
            var assets = CatalogJson.array(release, "assets");
            if (assets == null) {
                return null;
            }
            string? best_url = null;
            int best_score = -1;
            assets.foreach_element((arr, index, node) => {
                if (node.get_node_type() != Json.NodeType.OBJECT) {
                    return;
                }
                var asset = node.get_object();
                var name = CatalogJson.str(asset, "name");
                var url = CatalogJson.str(asset, "browser_download_url");
                var score = asset_score(name);
                if (url != "" && score > best_score) {
                    best_score = score;
                    best_url = url;
                }
            });
            return best_score >= 0 ? best_url : null;
        }

        // Prefer an AppImage built for this machine. zsync metadata and other
        // CPU families stay available only when nothing closer was published.
        public static int asset_score(string name) {
            var lower = name.down();
            if (!lower.has_suffix(".appimage")) {
                return -1;
            }
            var arch = CatalogHost.arch();
            if (arch == "aarch64") {
                if (lower.contains("aarch64") || lower.contains("arm64")) {
                    return 100;
                }
                if (lower.contains("x86_64") || lower.contains("amd64") || lower.contains("i386") || lower.contains("i686")) {
                    return 5;
                }
                return 40;
            }
            if (arch == "i686") {
                if (lower.contains("i386") || lower.contains("i686")) {
                    return 100;
                }
                if (lower.contains("aarch64") || lower.contains("arm64") || lower.contains("x86_64")) {
                    return 5;
                }
                return 40;
            }
            if (lower.contains("aarch64") || lower.contains("arm64") || lower.contains("armhf")
                || lower.contains("i386") || lower.contains("i686")) {
                return 5;
            }
            if (lower.contains("x86_64") || lower.contains("amd64") || lower.contains("x86-64")) {
                return 100;
            }
            return 50;
        }
    }
}
