using Gee;

namespace AppManager.Core {
    public delegate string AppHubPublicFetch(string url, Cancellable? cancel) throws Error;
    /** Source identity, not the literal version/architecture-specific update URL. */
    public class AppHubSource : Object {
        public string kind;
        public string repository;
        public string key { owned get { return kind + ":" + (kind == "github" ? repository.down() : repository); } }

        public static AppHubSource parse(string? url) throws Error {
            if (url == null || url.strip() == "") throw new IOError.INVALID_ARGUMENT(_("A valid update URL is required."));
            var uri = Uri.parse(url.strip(), UriFlags.NONE);
            if (uri.get_scheme() != "https" || uri.get_userinfo() != null || uri.get_port() > 0)
                throw new IOError.INVALID_ARGUMENT(_("The update URL must be a public HTTPS release source."));
            var host = (uri.get_host() ?? "").down();
            var parts = new ArrayList<string>();
            foreach (var part in uri.get_path().split("/")) if (part != "") parts.add(part);
            var source = new AppHubSource();
            if (host == "github.com" || host == "codeberg.org") {
                if (parts.size < 2 || !Regex.match_simple("^[A-Za-z0-9_.-]+$", parts[0])
                    || !Regex.match_simple("^[A-Za-z0-9_.-]+$", parts[1])
                    || parts[0] == "." || parts[0] == ".." || parts[1] == "." || parts[1] == "..")
                    throw new IOError.INVALID_ARGUMENT(_("The update URL must identify a release repository."));
                source.kind = host == "github.com" ? "github" : "codeberg";
                source.repository = parts[0] + "/" + parts[1];
            } else if (host == "gitlab.com") {
                int end = parts.index_of("-");
                if (end < 0) end = parts.size;
                if (end < 2) throw new IOError.INVALID_ARGUMENT(_("The update URL must identify a release repository."));
                var path = new StringBuilder();
                for (int i = 0; i < end; i++) {
                    if (!Regex.match_simple("^[A-Za-z0-9_.-]+$", parts[i]) || parts[i] == "." || parts[i] == "..") throw new IOError.INVALID_ARGUMENT(_("Invalid GitLab repository path."));
                    if (i > 0) path.append("/");
                    path.append(parts[i]);
                }
                source.kind = "gitlab";
                source.repository = path.str;
            } else {
                // A feed must actually be fetched and validated before submission.
                if (host == "" || !uri.get_path().has_suffix(".json") || uri.get_query() != null || uri.get_fragment() != null)
                    throw new IOError.NOT_SUPPORTED(_("AppHub needs GitHub, GitLab.com, Codeberg, or a public AppHub JSON release feed. A direct AppImage or zsync URL is not sufficient."));
                source.kind = "feed";
                source.repository = url.strip();
            }
            return source;
        }

        public Json.Node to_json() {
            var obj = new Json.Object();
            obj.set_string_member("type", kind);
            obj.set_string_member(kind == "feed" ? "url" : "repository", repository);
            var node = new Json.Node(Json.NodeType.OBJECT);
            node.set_object(obj);
            return node;
        }
    }

    public class AppHubMatch : Object {
        public string url;
        public string message;
        // This app's manifest from the same release source: the file and its content.
        public string? path;
        public Json.Node? manifest;
        // The open pull request that holds it; null for a listing on main.
        public string? head_repo;
        public string? head_branch;
        public AppHubMatch(string url, string message) { this.url = url; this.message = message; }

        /** Any listing on main, or the contributor's own open pull request. */
        public bool editable_by(string login) {
            return path != null && (head_repo == null || head_repo.split("/")[0].down() == login.down());
        }
    }

    /** Submission fields found in the release repository; null when nothing fit. */
    public class AppHubDiscovery : Object {
        public string? id;
        public string? metainfo_url;
        public string? icon_url;
    }

    public class AppHubSubmission : Object {
        public const string REPO = "/repos/xlc-dev/apphub";
        private GitHubClient github;
        private AppHubPublicFetch? public_fetch;
        // Memory only. Main-branch tree SHA determines whether cached manifests remain current.
        private string? cached_tree;
        private HashMap<string, Json.Node> manifests = new HashMap<string, Json.Node>();
        public string? source_warning { get; private set; }
        // AppHub's limit for one page of forge releases (scripts/releases/http.ts).
        private const size_t RELEASE_LIST_LIMIT = 16 * 1024 * 1024;
        public AppHubSubmission(GitHubClient github, owned AppHubPublicFetch? public_fetch = null) {
            this.github = github;
            this.public_fetch = (owned) public_fetch;
        }

        private static void https_url(string url) throws Error {
            var uri = Uri.parse(url, UriFlags.NONE);
            if (uri.get_scheme() != "https" || uri.get_host() == null || uri.get_userinfo() != null || uri.get_fragment() != null)
                throw new IOError.INVALID_ARGUMENT(_("Source and media URLs must use public HTTPS."));
        }

        /** Public-source checks never carry the GitHub token, including on redirects. */
        private string fetch(string url, Cancellable? cancel, size_t limit = 2 * 1024 * 1024) throws Error {
            if (public_fetch != null) return public_fetch(url, cancel);
            var session = new Soup.Session();
            session.timeout = 30;
            session.user_agent = "AppManager/" + APPLICATION_VERSION;
            string target = url;
            for (int hop = 0; hop < 4; hop++) {
                https_url(target);
                var uri = Uri.parse(target, UriFlags.NONE);
                var addresses = Resolver.get_default().lookup_by_name(uri.get_host(), cancel);
                foreach (var address in addresses) {
                    if (address.get_is_loopback() || address.get_is_link_local() || address.get_is_site_local()
                        || address.get_is_any() || address.get_is_multicast())
                        throw new IOError.INVALID_ARGUMENT(_("AppHub sources must be publicly accessible."));
                }
                var message = new Soup.Message("GET", target);
                message.set_flags(Soup.MessageFlags.NO_REDIRECT);
                string? redirect = null;
                string? result = null;
                TlsSession.with_session(() => {
                    var input = session.send(message, cancel);
                    if (message.status_code >= 300 && message.status_code < 400) {
                        var location = message.response_headers.get_one("Location");
                        if (location == null) throw new IOError.INVALID_DATA(_("Invalid source redirect."));
                        redirect = Uri.resolve_relative(target, location, UriFlags.NONE);
                        input.close(cancel);
                        return;
                    }
                    if (message.status_code != 200) throw new IOError.FAILED(_("Public source is unavailable (HTTP %u).").printf(message.status_code));
                    var text = new StringBuilder();
                    uint8[] buffer = new uint8[16384];
                    ssize_t count;
                    while ((count = input.read(buffer, cancel)) > 0) {
                        if (text.len + count > limit) throw new IOError.FAILED(_("Public source response is too large."));
                        text.append_len((string) buffer, count);
                    }
                    input.close(cancel);
                    result = text.str;
                });
                if (result != null) return result;
                target = redirect;
            }
            throw new IOError.FAILED(_("Too many source redirects."));
        }

        private static Json.Node parse_json(string text) throws Error {
            var parser = new Json.Parser();
            parser.load_from_data(text);
            return parser.get_root().copy();
        }

        public void validate_sources(Json.Node manifest, Cancellable? cancel = null) throws Error {
            var obj = manifest.get_object();
            var id = manifest_id(obj);
            var metadata = obj.get_object_member("appstream");
            var type = metadata.get_string_member("type");
            if (type == "flathub") {
                var data = parse_json(fetch("https://flathub.org/api/v2/appstream/" + Uri.escape_string(id, null, false), cancel));
                if (SubmissionJson.text(SubmissionJson.object(data), "id") != id
                    || SubmissionJson.text(SubmissionJson.object(data), "type") != "desktop-application")
                    throw new IOError.INVALID_DATA(_("Flathub did not return application metadata."));
                AppHubMetainfo.check_categories(SubmissionJson.member(SubmissionJson.object(data), "categories"));
            } else if (type == "url") {
                var xml = fetch(metadata.get_string_member("url"), cancel);
                if (!identifies(xml, id)) throw new IOError.INVALID_DATA(_("The MetaInfo XML does not identify this application."));
                AppHubMetainfo.check(xml);
                // AppHub takes media from remote MetaInfo entries unless the manifest overrides them.
                var media = metadata.has_member("media") ? metadata.get_object_member("media") : null;
                if ((media == null || !media.has_member("icon"))
                    && !Regex.match_simple(REMOTE_ICON, xml))
                    throw new IOError.INVALID_DATA(_("The MetaInfo has no remote HTTPS icon. Add one under media overrides."));
                if ((media == null || !media.has_member("screenshots"))
                    && !Regex.match_simple("<image\\b[^>]*\\btype=[\"']source[\"'][^>]*>\\s*https://", xml))
                    throw new IOError.INVALID_DATA(_("The MetaInfo has no remote HTTPS screenshots. Add them under media overrides."));
            }
            var src = obj.get_object_member("releaseSource");
            var provider = src.get_string_member("type");
            string? tags = src.has_member("tags") ? src.get_string_member("tags") : null;
            string repo = "";
            if (provider == "github") {
                repo = "/repos/" + src.get_string_member("repository");
                var info = github.require("GET", repo, null, cancel).get_object();
                if (SubmissionJson.boolean(info, "private", true)) throw new IOError.INVALID_ARGUMENT(_("AppHub cannot list a private release repository."));
            }
            // AppHub reads every page when tags are set; the first page with a stable match is enough here.
            Json.Object? latest = null;
            for (int page = 1; latest == null && page <= (tags != null ? 10 : 1); page++) {
                Json.Node releases;
                if (provider == "github") {
                    releases = github.require("GET", repo + "/releases?per_page=100&page=%d".printf(page), null, cancel);
                } else if (provider == "gitlab") {
                    releases = parse_json(fetch("https://gitlab.com/api/v4/projects/" + Uri.escape_string(src.get_string_member("repository"), null, false) + "/releases?per_page=100&page=%d".printf(page), cancel, RELEASE_LIST_LIMIT));
                } else if (provider == "codeberg") {
                    releases = parse_json(fetch("https://codeberg.org/api/v1/repos/" + src.get_string_member("repository") + "/releases?limit=100&page=%d".printf(page), cancel, RELEASE_LIST_LIMIT));
                } else {
                    var feed = parse_json(fetch(src.get_string_member("url"), cancel));
                    releases = SubmissionJson.member(SubmissionJson.object(feed), "releases");
                }
                if (releases == null || releases.get_node_type() != Json.NodeType.ARRAY)
                    throw new IOError.INVALID_DATA(_("The source did not return a release list."));
                if (releases.get_array().get_length() == 0) break;
                latest = latest_release(releases.get_array(), provider, tags);
            }
            if (latest == null && tags != null) throw new IOError.INVALID_DATA(_("No stable release has a tag matching %s.").printf(tags));
            if (latest == null) throw new IOError.INVALID_DATA(_("The release source has no stable release."));
            var tag = SubmissionJson.text(latest, provider == "feed" ? "version" : "tag_name");
            if (provider != "feed") {
                var assets = provider == "gitlab" ? SubmissionJson.member(SubmissionJson.child(latest, "assets"), "links") : SubmissionJson.member(latest, "assets");
                string[] names = {};
                foreach (var node in SubmissionJson.array(assets).get_elements()) names += SubmissionJson.text(SubmissionJson.object(node), "name");
                select_assets(obj.has_member("assets") ? obj.get_object_member("assets") : null, names, tag);
                return;
            }
            https_url(SubmissionJson.text(latest, "page"));
            foreach (var node in SubmissionJson.array(SubmissionJson.member(latest, "artifacts")).get_elements()) {
                var asset = SubmissionJson.object(node);
                if (!SubmissionJson.text(asset, "name").has_suffix(".AppImage")) continue;
                if (asset.get_string_member_with_default("architecture", "") == "" || asset.get_int_member_with_default("size", 0) <= 0) continue;
                https_url(SubmissionJson.text(asset, "url"));
                return;
            }
            throw new IOError.INVALID_DATA(_("The latest stable release %s does not publish an AppImage. AppHub uses only the newest stable release of a source.").printf(tag));
        }

        private const string REMOTE_ICON = "<icon\\b[^>]*\\btype=[\"']remote[\"'][^>]*>\\s*https://";
        private const string[] METAINFO_SUFFIXES = { ".metainfo.xml", ".appdata.xml", ".metainfo.xml.in", ".appdata.xml.in" };
        // Each candidate icon is one blob download.
        private const int MAX_ICON_CANDIDATES = 8;

        private static bool identifies(string xml, string id) {
            var identity = new AppStreamIdentity(id.has_suffix(".desktop") ? id : id + ".desktop", null);
            identity.add_xml(xml);
            return identity.matched_id() == id;
        }

        /**
         * Best effort prefill from the release repository's default branch: the MetaInfo
         * for one of `ids` and, when it lists no remote icon, a PNG of the installed icon.
         * Upstream MetaInfo rarely names an icon, and AppHub does not read the AppImage.
         */
        public AppHubDiscovery discover(AppHubSource source, string[] ids, string? icon_name, string? icon_path,
                                        Cancellable? cancel = null) throws Error {
            var result = new AppHubDiscovery();
            if (source.kind == "feed" || ids.length == 0) return result;
            string raw;
            var files = repository_files(source, out raw, cancel);
            string? xml = null;
            foreach (var path in metainfo_candidates(files, ids)) {
                var url = raw + Uri.escape_string(path, "/", false);
                try { xml = fetch(url, cancel); }
                catch (IOError.CANCELLED e) { throw e; }
                catch (Error e) { continue; }
                foreach (var id in ids) {
                    if (!identifies(xml, id)) continue;
                    result.id = id;
                    result.metainfo_url = url;
                    break;
                }
                if (result.id != null) break;
            }
            if (result.id == null || Regex.match_simple(REMOTE_ICON, xml)) return result;

            uint8[] local = {};
            string? local_sha = null;
            try {
                if (icon_path != null && GLib.FileUtils.get_data(icon_path, out local)) local_sha = git_blob_sha(local);
            } catch (FileError e) {}
            var names = new string[] { result.id };
            if (icon_name != null) names += icon_stem(icon_name);
            uint best = 0;
            foreach (var path in icon_candidates(files, local_sha, names)) {
                bool identical = files[path] == local_sha;
                uint8[] data;
                try { data = identical ? local : blob_data(source, files[path], cancel); }
                catch (IOError.CANCELLED e) { throw e; }
                catch (Error e) { continue; }
                var size = png_icon_size(data);
                if (size > best) {
                    best = size;
                    result.icon_url = raw + Uri.escape_string(path, "/", false);
                }
                // The installed icon itself beats a larger namesake.
                if (identical && best > 0) break;
            }
            return result;
        }

        private static string api_root(AppHubSource source) {
            return source.kind == "gitlab" ? "https://gitlab.com/api/v4/projects/" + Uri.escape_string(source.repository, null, false)
                : "https://codeberg.org/api/v1/repos/" + source.repository;
        }

        /** Default-branch blobs (path to git blob SHA) and the raw URL prefix of that branch. */
        private Gee.TreeMap<string, string> repository_files(AppHubSource source, out string raw, Cancellable? cancel) throws Error {
            var files = new Gee.TreeMap<string, string>();
            string branch;
            if (source.kind == "github") {
                var repo = "/repos/" + source.repository;
                branch = SubmissionJson.text(SubmissionJson.object(github.require("GET", repo, null, cancel)), "default_branch");
                var tree = SubmissionJson.object(github.require("GET", repo + "/git/trees/" + Uri.escape_string(branch, null, false) + "?recursive=1", null, cancel));
                add_blobs(files, SubmissionJson.array(SubmissionJson.member(tree, "tree")), "sha");
                raw = "https://raw.githubusercontent.com/" + source.repository + "/";
            } else {
                var api = api_root(source);
                branch = SubmissionJson.text(SubmissionJson.object(parse_json(fetch(api, cancel))), "default_branch");
                var escaped = Uri.escape_string(branch, null, false);
                // Large repositories are listed only in part.
                bool gitlab = source.kind == "gitlab";
                for (int page = 1; page <= 20; page++) {
                    var entries = gitlab
                        ? parse_json(fetch(api + "/repository/tree?recursive=true&per_page=100&ref=" + escaped + "&page=%d".printf(page), cancel))
                        : SubmissionJson.object(parse_json(fetch(api + "/git/trees/" + escaped + "?recursive=true&per_page=1000&page=%d".printf(page), cancel))).get_member("tree");
                    // Codeberg keeps "truncated" set on its last page and answers the next one with a null tree.
                    if (entries == null || entries.is_null()) break;
                    var list = SubmissionJson.array(entries);
                    add_blobs(files, list, gitlab ? "id" : "sha");
                    if (list.get_length() < (gitlab ? 100 : 1000)) break;
                }
                raw = source.kind == "gitlab" ? "https://gitlab.com/" + source.repository + "/-/raw/"
                    : "https://codeberg.org/" + source.repository + "/raw/branch/";
            }
            raw += Uri.escape_string(branch, "/", false) + "/";
            return files;
        }

        private static void add_blobs(Gee.Map<string, string> files, Json.Array entries, string sha_key) throws Error {
            foreach (var node in entries.get_elements()) {
                var entry = SubmissionJson.object(node);
                if (SubmissionJson.text(entry, "type") == "blob") files[SubmissionJson.text(entry, "path")] = SubmissionJson.text(entry, sha_key);
            }
        }

        private uint8[] blob_data(AppHubSource source, string sha, Cancellable? cancel) throws Error {
            if (!Regex.match_simple("^[0-9a-f]{40,64}$", sha)) throw new IOError.INVALID_DATA(_("Invalid GitHub blob identity."));
            var node = source.kind == "github" ? github.require("GET", "/repos/" + source.repository + "/git/blobs/" + sha, null, cancel)
                : parse_json(fetch(api_root(source) + (source.kind == "gitlab" ? "/repository/blobs/" : "/git/blobs/") + sha, cancel));
            var obj = SubmissionJson.object(node);
            if (SubmissionJson.text(obj, "encoding") != "base64") throw new IOError.INVALID_DATA(_("Unexpected GitHub manifest encoding."));
            return Base64.decode(SubmissionJson.text(obj, "content"));
        }

        /** Repository paths that may hold the MetaInfo of one of `ids`, best first. */
        internal static string[] metainfo_candidates(Gee.SortedMap<string, string> files, string[] ids) {
            var found = new Gee.ArrayList<string>();
            foreach (var suffix in METAINFO_SUFFIXES) {
                foreach (var id in ids) {
                    foreach (var path in files.keys) {
                        if (Path.get_basename(path) == id + suffix && !(path in found)) found.add(path);
                    }
                }
            }
            return found.to_array();
        }

        /** PNGs for the installed icon: the identical file first, then PNGs sharing its or `names`' stem. */
        internal static string[] icon_candidates(Gee.SortedMap<string, string> files, string? icon_sha, string[] names) {
            var found = new Gee.ArrayList<string>();
            var stems = new Gee.HashSet<string>();
            foreach (var name in names) stems.add(name);
            foreach (var entry in files.entries) {
                if (icon_sha == null || entry.value != icon_sha) continue;
                if (entry.key.down().has_suffix(".png")) found.insert(0, entry.key);
                // An SVG icon often has rendered PNGs next to it under the same name.
                stems.add(icon_stem(entry.key));
            }
            foreach (var path in files.keys) {
                if (found.size >= MAX_ICON_CANDIDATES) break;
                if (path.down().has_suffix(".png") && icon_stem(path) in stems && !(path in found)) found.add(path);
            }
            return found.to_array();
        }

        private static string icon_stem(string path) {
            var name = Path.get_basename(path);
            foreach (var extension in new string[] { ".png", ".svg", ".xpm" }) {
                if (name.down().has_suffix(extension)) return name.substring(0, name.length - extension.length);
            }
            return name;
        }

        internal static string git_blob_sha(uint8[] data) {
            var checksum = new Checksum(ChecksumType.SHA1);
            var header = "blob %d".printf(data.length);
            // The header includes its NUL terminator.
            checksum.update(header.data, header.length + 1);
            checksum.update(data, data.length);
            return checksum.get_string();
        }

        /** Side of a square PNG of at least 128 px (AppHub's icon minimum), else 0. */
        internal static uint png_icon_size(uint8[] data) {
            // PNG signature, then the 13-byte IHDR chunk that holds width and height.
            uint8[] header = { 0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52 };
            if (data.length < 24) return 0;
            for (int i = 0; i < header.length; i++) if (data[i] != header[i]) return 0;
            uint width = (uint) data[16] << 24 | (uint) data[17] << 16 | (uint) data[18] << 8 | data[19];
            uint height = (uint) data[20] << 24 | (uint) data[21] << 16 | (uint) data[22] << 8 | data[23];
            return width == height && width >= 128 ? width : 0;
        }

        // AppHub uses only the newest stable release of the tagged channel. Forges are ordered by publication date, not API order.
        private static Json.Object? latest_release(Json.Array releases, string provider, string? tags) throws Error {
            Json.Object? latest = null;
            string latest_date = "";
            foreach (var release_node in releases.get_elements()) {
                var release = SubmissionJson.object(release_node);
                if (provider == "feed") {
                    if (release.get_string_member_with_default("version", "") == "" || release.get_string_member_with_default("publishedAt", "") == "") continue;
                    return release;
                }
                if (SubmissionJson.boolean(release, "draft") || SubmissionJson.boolean(release, "prerelease")
                    || SubmissionJson.boolean(release, "upcoming_release")) continue;
                if (tags != null && !glob_match(tags, release.get_string_member_with_default("tag_name", ""))) continue;
                var date = release.get_string_member_with_default(provider == "gitlab" ? "released_at" : "published_at", "");
                if (date != null && date > latest_date) {
                    latest = release;
                    latest_date = date;
                }
            }
            return latest;
        }

        private const string[] ARCHITECTURES = { "x86_64", "i686", "aarch64", "armv7l", "riscv64", "ppc64le", "s390x" };
        private const string[] ARCHITECTURE_NAMES = { "x86[_-]?64|amd64|x64", "i[3-6]86|x86[_-]?32", "aarch64|arm64", "armv7l?|armhf", "riscv64", "ppc64le", "s390x" };

        private static bool names_architecture(string name, string names) {
            return Regex.match_simple("(?:^|[^a-z0-9])(?:" + names + ")(?:[^a-z0-9]|$)", name, RegexCompileFlags.CASELESS);
        }

        private static bool glob_match(string pattern, string name) {
            var expression = new StringBuilder("^");
            for (int i = 0; i < pattern.length; i++) {
                char c = pattern[i];
                if (c == '*') expression.append(".*");
                else if (c == '?') expression.append_c('.');
                else {
                    if (".+^${}()|[]\\".index_of_char(c) >= 0) expression.append_c('\\');
                    expression.append_c(c);
                }
            }
            expression.append_c('$');
            return Regex.match_simple(expression.str, name);
        }

        /** Mirrors AppHub's selectAssets (catalog/artifacts.ts): exactly one AppImage per architecture rule. */
        public static void select_assets(Json.Object? patterns, string[] names, string release) throws Error {
            var rules = new Gee.ArrayList<string>();
            if (patterns != null) {
                foreach (var key in patterns.get_members()) rules.add(key);
                rules.sort();
            } else {
                foreach (var architecture in ARCHITECTURES) rules.add(architecture);
            }
            var selected = new Gee.HashSet<string>();
            for (int i = 0; i < rules.size; i++) {
                var architecture = rules[i];
                var pattern = patterns != null ? patterns.get_string_member(architecture) : null;
                var matches = new Gee.ArrayList<string>();
                foreach (var name in names) {
                    // Without patterns the rules are ARCHITECTURES, in order.
                    if (pattern != null ? glob_match(pattern, name)
                        : name.ascii_down().has_suffix(".appimage") && names_architecture(name, ARCHITECTURE_NAMES[i]))
                        matches.add(name);
                }
                // Untagged AppImages count as x86_64; AppHub's ELF check rejects a wrong guess.
                if (pattern == null && architecture == "x86_64" && matches.size == 0) {
                    foreach (var name in names) {
                        if (!name.ascii_down().has_suffix(".appimage") || names_architecture(name, "ia32|arm32")) continue;
                        bool tagged = false;
                        foreach (var names_pattern in ARCHITECTURE_NAMES) tagged = tagged || names_architecture(name, names_pattern);
                        if (!tagged) matches.add(name);
                    }
                }
                if (pattern == null && matches.size == 0) continue;
                if (matches.size != 1) {
                    if (pattern != null)
                        throw new IOError.INVALID_DATA(_("The %s pattern %s matches %d files in the latest stable release %s. It must match exactly one.").printf(architecture, pattern, matches.size, release));
                    throw new IOError.INVALID_DATA(_("The latest stable release %s has %d AppImages for %s: %s. Add an architecture filename pattern that selects one.").printf(release, matches.size, architecture, string.joinv(", ", matches.to_array())));
                }
                if (!selected.add(matches[0])) throw new IOError.INVALID_DATA(_("Two architecture patterns select %s.").printf(matches[0]));
            }
            if (selected.size == 0)
                throw new IOError.INVALID_DATA(_("The latest stable release %s does not publish an AppImage. AppHub uses only the newest stable release of a source.").printf(release));
        }

        private static void check_screenshots(Json.Object media) throws Error {
            var screenshots = SubmissionJson.array(SubmissionJson.member(media, "screenshots"));
            if (screenshots.get_length() < 1 || screenshots.get_length() > 5) throw new IOError.INVALID_ARGUMENT(_("Provide one to five public screenshots."));
            foreach (var item in screenshots.get_elements()) {
                https_url(SubmissionJson.text(SubmissionJson.object(item), "source"));
                if (SubmissionJson.text(SubmissionJson.object(item), "caption") == "") throw new IOError.INVALID_ARGUMENT(_("Screenshot captions are required."));
            }
        }

        public static void complete_manifest(Json.Node manifest, string? manual, string? evidence, string assets_json, string? media_json = null,
                                             string? tags = null) throws Error {
            var obj = manifest.get_object();
            var id = manifest_id(obj);
            if (tags != null && tags.strip() != "") {
                var source = SubmissionJson.child(obj, "releaseSource");
                if (SubmissionJson.text(source, "type") == "feed") throw new IOError.INVALID_ARGUMENT(_("Release tags apply to GitHub, GitLab, and Codeberg sources only."));
                if (tags.strip().length > 200) throw new IOError.INVALID_ARGUMENT(_("The release tag glob is longer than 200 characters."));
                source.set_string_member("tags", tags.strip());
            }
            if (manual != null) {
                var node = parse_json(manual);
                var source = SubmissionJson.object(node);
                if (SubmissionJson.text(source, "type") != "manual" || manifest_id_from_source(source) != id)
                    throw new IOError.INVALID_ARGUMENT(_("Manual metadata must use the same AppStream ID."));
                foreach (var key in source.get_members()) if (!(key in new string[] { "type", "metadata", "media" }))
                    throw new IOError.INVALID_ARGUMENT(_("Unknown manual source field: %s").printf(key));
                var metadata = SubmissionJson.child(source, "metadata");
                foreach (var key in new string[] { "name", "summary", "projectLicense" })
                    if (SubmissionJson.text(metadata, key).strip() == "") throw new IOError.INVALID_ARGUMENT(_("Manual metadata is missing: %s").printf(key));
                if (SubmissionJson.text(SubmissionJson.child(metadata, "developer"), "name") == ""
                    || SubmissionJson.array(SubmissionJson.member(metadata, "description")).get_length() == 0 || SubmissionJson.array(SubmissionJson.member(metadata, "categories")).get_length() == 0)
                    throw new IOError.INVALID_ARGUMENT(_("Manual metadata needs a developer, description, and categories."));
                AppHubMetainfo.check_categories(SubmissionJson.member(metadata, "categories"));
                https_url(SubmissionJson.text(metadata, "homepage"));
                var media = SubmissionJson.child(source, "media");
                https_url(SubmissionJson.text(media, "icon"));
                check_screenshots(media);
                obj.set_member("appstream", node);
            }
            if (media_json != null) {
                var node = parse_json(media_json);
                if (node.get_node_type() != Json.NodeType.OBJECT) throw new IOError.INVALID_ARGUMENT(_("Media overrides must be a JSON object."));
                var media = node.get_object();
                if (media.get_size() > 0) {
                    var appstream = SubmissionJson.child(obj, "appstream");
                    if (SubmissionJson.text(appstream, "type") != "url") throw new IOError.INVALID_ARGUMENT(_("Media overrides need a public MetaInfo URL."));
                    foreach (var key in media.get_members()) if (!(key in new string[] { "icon", "screenshots" }))
                        throw new IOError.INVALID_ARGUMENT(_("Unknown media field: %s").printf(key));
                    if (media.has_member("icon")) https_url(SubmissionJson.text(media, "icon"));
                    if (media.has_member("screenshots")) check_screenshots(media);
                    appstream.set_object_member("media", media);
                }
            }
            if (evidence != null) {
                https_url(evidence);
                var origin = new Json.Object();
                origin.set_string_member("type", "upstream");
                var method = "upstream-link";
                // A page of the release repository itself is repository evidence.
                try {
                    var linked = AppHubSource.parse(evidence);
                    if (linked.kind != "feed" && linked.key == source_key(obj)) method = "upstream-repository";
                } catch (Error e) {}
                var proof = new Json.Object();
                proof.set_string_member("method", method);
                proof.set_string_member("url", evidence);
                origin.set_object_member("evidence", proof);
                obj.set_object_member("origin", origin);
            }
            var assets = parse_json(assets_json);
            if (assets.get_node_type() != Json.NodeType.OBJECT) throw new IOError.INVALID_ARGUMENT(_("Architecture patterns must be a JSON object."));
            foreach (var key in assets.get_object().get_members()) {
                var value = assets.get_object().get_member(key);
                if (!Regex.match_simple("^[a-z0-9][a-z0-9_+-]*$", key) || value.get_value_type() != typeof(string)
                    || !value.get_string().has_suffix(".AppImage") || value.get_string().contains("/"))
                    throw new IOError.INVALID_ARGUMENT(_("Invalid architecture filename pattern."));
            }
            if (assets.get_object().get_size() > 0) obj.set_member("assets", assets);
        }

        private static string manifest_id_from_source(Json.Object source) throws Error {
            return SubmissionJson.text(SubmissionJson.child(source, "metadata"), "id");
        }

        public static string manifest_id(Json.Object manifest) throws Error {
            var appstream = SubmissionJson.child(manifest, "appstream");
            if (SubmissionJson.text(appstream, "type") == "manual") return SubmissionJson.text(SubmissionJson.child(appstream, "metadata"), "id");
            return SubmissionJson.text(appstream, "id");
        }

        public static string source_key(Json.Object manifest) throws Error {
            var source = SubmissionJson.child(manifest, "releaseSource");
            var kind = SubmissionJson.text(source, "type");
            var repository = SubmissionJson.text(source, kind == "feed" ? "url" : "repository");
            return kind + ":" + (kind == "github" ? repository.down() : repository);
        }

        public static string source_url(Json.Object manifest) throws Error {
            var src = SubmissionJson.child(manifest, "releaseSource");
            var kind = SubmissionJson.text(src, "type");
            if (kind == "feed") return SubmissionJson.text(src, "url");
            return "https://" + (kind == "github" ? "github.com/" : kind == "gitlab" ? "gitlab.com/" : "codeberg.org/") + SubmissionJson.text(src, "repository");
        }

        private Json.Node blob(string repo, string sha, Cancellable? cancel) throws Error {
            if (!Regex.match_simple("^[0-9a-f]{40,64}$", sha)) throw new IOError.INVALID_DATA(_("Invalid GitHub blob identity."));
            var obj = SubmissionJson.object(github.require("GET", repo + "/git/blobs/" + sha, null, cancel));
            if (SubmissionJson.text(obj, "encoding") != "base64") throw new IOError.INVALID_DATA(_("Unexpected GitHub manifest encoding."));
            var data = Base64.decode(SubmissionJson.text(obj, "content"));
            if (data.length > 65536) throw new IOError.INVALID_DATA(_("AppHub manifest is too large."));
            var parser = new Json.Parser();
            parser.load_from_data((string) data, data.length);
            return parser.get_root().copy();
        }

        private static Json.Node object_node(Json.Object obj) {
            var node = new Json.Node(Json.NodeType.OBJECT);
            node.set_object(obj);
            return node;
        }

        /** A null `source` (an app installed from AppHub) accepts the listed one. */
        public static AppHubMatch? match_manifest(Json.Node node, string id, AppHubSource? source, string url, string path) throws Error {
            var manifest = SubmissionJson.object(node);
            if (manifest_id(manifest) != id) return null;
            if (source != null && source_key(manifest) != source.key)
                return new AppHubMatch(url, _("This app is already listed or proposed from another release source. Changing the source requires AppHub maintainer review."));
            var match = new AppHubMatch(url, _("This app already has an AppHub listing or submission."));
            match.path = path;
            match.manifest = node;
            return match;
        }

        /**
         * Complete, paginated remote checks; any incomplete response fails closed.
         * An open pull request wins over the listing on main: it holds the newer state.
         */
        public AppHubMatch? check(string id, AppHubSource? source, Cancellable? cancel = null) throws Error {
            source_warning = null;
            var branch = SubmissionJson.object(github.require("GET", REPO + "/branches/main", null, cancel));
            var tree_sha = SubmissionJson.text(SubmissionJson.child(SubmissionJson.child(SubmissionJson.child(branch, "commit"), "commit"), "tree"), "sha");
            if (cached_tree != tree_sha) {
                var tree = SubmissionJson.object(github.require("GET", REPO + "/git/trees/" + tree_sha + "?recursive=1", null, cancel));
                if (!tree.has_member("truncated")) throw new IOError.INVALID_DATA(_("Incomplete GitHub tree response."));
                if (SubmissionJson.boolean(tree, "truncated")) throw new IOError.FAILED(_("AppHub duplicate check is incomplete. Please retry later."));
                var fresh = new HashMap<string, Json.Node>();
                foreach (var entry in SubmissionJson.array(SubmissionJson.member(tree, "tree")).get_elements()) {
                    var file = SubmissionJson.object(entry);
                    var path = SubmissionJson.text(file, "path");
                    if (path.has_prefix("apps/") && path.has_suffix(".json") && SubmissionJson.text(file, "type") == "blob")
                        fresh[path] = blob(REPO, SubmissionJson.text(file, "sha"), cancel);
                }
                manifests = fresh;
                cached_tree = tree_sha;
            }
            AppHubMatch? listed = null;
            foreach (var entry in manifests.entries) {
                listed = match_manifest(entry.value, id, source, "https://github.com/xlc-dev/apphub/blob/main/" + entry.key, entry.key);
                if (listed != null) break;
                if (source != null && source_key(SubmissionJson.object(entry.value)) == source.key)
                    source_warning = _("This release repository is already used by another AppStream ID. Submit only if it genuinely publishes a separate application.");
            }
            for (int page = 1; page <= 20; page++) {
                var pulls = SubmissionJson.array(github.require("GET", REPO + "/pulls?state=open&per_page=100&page=%d".printf(page), null, cancel));
                foreach (var node in pulls.get_elements()) {
                    var pr = SubmissionJson.object(node);
                    var number = SubmissionJson.integer(pr, "number");
                    if (number <= 0) throw new IOError.INVALID_DATA(_("Invalid pull request number."));
                    var head = SubmissionJson.child(pr, "head");
                    var head_repo_node = SubmissionJson.member(head, "repo");
                    if (head_repo_node == null || head_repo_node.is_null()) throw new IOError.FAILED(_("An AppHub submission could not be checked. Please retry later."));
                    var head_repo_name = SubmissionJson.text(SubmissionJson.object(head_repo_node), "full_name");
                    if (!Regex.match_simple("^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$", head_repo_name)) throw new IOError.INVALID_DATA(_("Invalid pull request repository."));
                    var head_repo = "/repos/" + head_repo_name;
                    for (int files_page = 1; files_page <= 30; files_page++) {
                        var files = SubmissionJson.array(github.require("GET", REPO + "/pulls/%lld/files?per_page=100&page=%d".printf(number, files_page), null, cancel));
                        foreach (var file_node in files.get_elements()) {
                            var file = SubmissionJson.object(file_node);
                            var path = SubmissionJson.text(file, "filename");
                            if (path.has_prefix("apps/") && path.has_suffix(".json") && SubmissionJson.text(file, "status") != "removed") {
                                var proposed = blob(head_repo, SubmissionJson.text(file, "sha"), cancel);
                                var found = match_manifest(proposed, id, source, SubmissionJson.text(pr, "html_url"), path);
                                if (found != null) {
                                    found.head_repo = head_repo_name;
                                    found.head_branch = SubmissionJson.text(head, "ref");
                                    return found;
                                }
                                if (source != null && source_key(SubmissionJson.object(proposed)) == source.key)
                                    source_warning = _("Another submission uses this repository for a different AppStream ID. Confirm that your listing is a separate application.");
                            }
                        }
                        if (files.get_length() < 100) break;
                        if (files_page == 30) throw new IOError.FAILED(_("AppHub duplicate check is incomplete. Please retry later."));
                    }
                }
                if (pulls.get_length() < 100) return listed;
            }
            throw new IOError.FAILED(_("AppHub duplicate check is incomplete. Please retry later."));
        }

        /** Same name grammar as AppHub sandbox v1: exact names only, no wildcards. */
        private static bool v1_bus_name(string name) {
            return name.length >= 3 && name.length <= 255
                && Regex.match_simple("^[A-Za-z_][A-Za-z0-9_-]*(\\.[A-Za-z_][A-Za-z0-9_-]*)+$", name);
        }

        private static void add_rule(HashMap<string, string> rules, string name, string access) {
            if (!v1_bus_name(name)) return;
            if (access == "own" && !SandboxIdentity.is_ownable_bus_name(name)) return;
            int rank = access == "own" ? 3 : access == "talk" ? 2 : access == "see" ? 1 : 0;
            if (rank == 0) return;
            var existing = rules.get(name);
            int existing_rank = existing == null ? 0 : existing == "own" ? 3 : existing == "talk" ? 2 : 1;
            if (rank > existing_rank) rules.set(name, access);
        }

        private static void add_exact_rules(HashMap<string, string> rules, string[]? entries) {
            foreach (var entry in entries ?? new string[0]) {
                var separator = entry.index_of_char(':');
                if (separator <= 0) continue;
                add_rule(rules, entry.substring(separator + 1), entry.substring(0, separator));
            }
        }

        private static Json.Object bus_object(string access, HashMap<string, string> rules) {
            var bus = new Json.Object();
            bus.set_string_member("access", access);
            var array = new Json.Array();
            // Sorted so the prefilled JSON is stable between openings.
            var names = new Gee.TreeSet<string>();
            foreach (var name in rules.keys) names.add(name);
            foreach (var name in names) {
                var rule = new Json.Object();
                rule.set_string_member("name", name);
                rule.set_string_member("access", rules.get(name));
                array.add_object_element(rule);
            }
            bus.set_array_member("rules", array);
            return bus;
        }

        /**
         * Builds the AppHub sandbox v1 policy from the app's effective AppManager
         * permissions. AppHub v1 has no category for some grants (accessibility,
         * dynamic tray names, security keys); those are skipped and
         * returned in `notes` so the reviewer sees what still needs attention.
         */
        public static string sandbox_policy_json(InstallationRecord record, out string[] notes) {
            var warnings = new Gee.ArrayList<string>();
            var policy = new Json.Object();
            policy.set_string_member("network", record.sandbox_allow_network ? "full" : "none");
            policy.set_string_member("audio", record.sandbox_allow_audio ? "full" : "none");
            var display = record.sandbox_display;
            if (!(display in new string[] { "none", "wayland", "x11", "wayland-or-x11" }))
                display = record.sandbox_allow_x11 ? "wayland-or-x11" : "wayland";
            policy.set_string_member("display", display);
            policy.set_string_member("processes", record.sandbox_share_processes || record.sandbox_allow_polkit ? "full" : "isolated");
            policy.set_boolean_member("ipc", record.sandbox_share_ipc);

            var filesystem = new Json.Array();
            var locations = new Gee.HashSet<string>();
            foreach (var location in new string[] { "downloads", "documents", "desktop", "pictures", "videos", "music" }) {
                int access = SandboxConfig.folder_access(record, location);
                if (access == 0 || !locations.add(location)) continue;
                var rule = new Json.Object();
                rule.set_string_member("location", location);
                rule.set_string_member("access", access == 1 ? "read-only" : "read-write");
                filesystem.add_object_element(rule);
            }
            foreach (var entry in record.sandbox_other_dirs ?? new string[0]) {
                var text = entry.strip();
                var writable = text.has_suffix(":rw");
                if (!writable && text.has_suffix(":ro")) text = text.substring(0, text.length - 3);
                else if (writable) text = text.substring(0, text.length - 3);
                // A template's folder paths go back as they were listed.
                bool path = text.has_prefix("~/") || text.has_prefix("/");
                if (!(path || text in new string[] { "home", "public-share", "templates", "removable-media" }) || !locations.add(text)) continue;
                var rule = new Json.Object();
                rule.set_string_member("location", text);
                rule.set_string_member("access", writable ? "read-write" : "read-only");
                filesystem.add_object_element(rule);
            }
            // Custom folders as paths, home-relative with "~/" so the template carries
            // no user name. Not in AppHub's v1 schema yet.
            // Stored paths are resolved, so a home reached through a link is checked resolved too.
            var homes = new string[] { SandboxConfig.canonicalize(Environment.get_home_dir()), Environment.get_home_dir() };
            foreach (var entry in record.sandbox_extra_dirs ?? new string[0]) {
                var path = SandboxConfig.strip_access_suffix(entry);
                var location = path;
                foreach (var home in homes) {
                    if (location != path) break;
                    if (path == home) location = "home";
                    else if (path.has_prefix(home + "/")) location = "~" + path.substring(home.length);
                }
                if (!locations.add(location)) continue;
                var rule = new Json.Object();
                rule.set_string_member("location", location);
                rule.set_string_member("access", entry.strip().has_suffix(":rw") ? "read-write" : "read-only");
                filesystem.add_object_element(rule);
            }
            policy.set_array_member("filesystem", filesystem);

            var devices = new Json.Array();
            var seen_devices = new Gee.HashSet<string>();
            if (record.sandbox_allow_gpu && seen_devices.add("gpu")) devices.add_string_element("gpu");
            if (record.sandbox_allow_input && seen_devices.add("input")) devices.add_string_element("input");
            if (record.sandbox_allow_camera && seen_devices.add("camera")) devices.add_string_element("camera");
            foreach (var device in record.sandbox_extra_devices ?? new string[0]) {
                if ((device in new string[] { "usb", "serial", "optical", "kvm" }) && seen_devices.add(device))
                    devices.add_string_element(device);
            }
            policy.set_array_member("devices", devices);

            var session_rules = new HashMap<string, string>();
            bool full_session = record.sandbox_allow_dbus || record.sandbox_session_bus == "full";
            if (!full_session) {
                add_exact_rules(session_rules, record.sandbox_session_rules);
                if (record.sandbox_allow_notifications) add_rule(session_rules, "org.freedesktop.Notifications", "talk");
                if (record.sandbox_allow_keyring) {
                    foreach (var name in SandboxDbusProxy.KEYRING_NAMES) add_rule(session_rules, name, "talk");
                }
                if (record.sandbox_allow_online_accounts) {
                    foreach (var name in SandboxDbusProxy.ONLINE_ACCOUNTS_NAMES) add_rule(session_rules, name, "talk");
                }
                if (record.sandbox_allow_screenshots) add_rule(session_rules, "org.freedesktop.portal.Desktop", "talk");
                // A rule for the whole portal would also hand out RemoteDesktop.
                if (record.sandbox_allow_screen_sharing)
                    warnings.add(_("Screen sharing needs a narrower desktop portal rule than AppHub sandbox v1 can express."));
                if (record.sandbox_allow_tray) {
                    add_rule(session_rules, "org.kde.StatusNotifierWatcher", "talk");
                    warnings.add(_("Tray items register dynamic bus names that AppHub sandbox v1 cannot express."));
                }
                if (record.sandbox_allow_media_controls) {
                    foreach (var name in SandboxIdentity.media_names_for(record)) add_rule(session_rules, name, "own");
                }
                foreach (var name in SandboxIdentity.own_names_for(record)) add_rule(session_rules, name, "own");
                if (record.sandbox_allow_accessibility)
                    warnings.add(_("Accessibility (AT-SPI) uses a separate bus that AppHub sandbox v1 cannot express."));
            }
            policy.set_object_member("sessionBus",
                full_session ? bus_object("full", session_rules) :
                session_rules.size > 0 ? bus_object("filtered", session_rules) : bus_object("none", session_rules));

            var system_rules = new HashMap<string, string>();
            bool full_system = record.sandbox_system_bus == "full";
            if (!full_system) {
                add_exact_rules(system_rules, record.sandbox_system_rules);
                if (record.sandbox_system_bus != "none") add_rule(system_rules, "org.freedesktop.login1", "talk");
                if (record.sandbox_allow_bluetooth) add_rule(system_rules, "org.bluez", "talk");
                if (record.sandbox_allow_location) add_rule(system_rules, "org.freedesktop.GeoClue2", "talk");
                if (record.sandbox_allow_network_info) add_rule(system_rules, "org.freedesktop.NetworkManager", "talk");
                if (record.sandbox_allow_polkit) add_rule(system_rules, "org.freedesktop.PolicyKit1", "talk");
            }
            policy.set_object_member("systemBus",
                full_system ? bus_object("full", system_rules) :
                system_rules.size > 0 ? bus_object("filtered", system_rules) : bus_object("none", system_rules));

            if (!record.sandbox_enabled())
                warnings.add(_("Sandboxing is currently off for this app; these values come from its saved permissions."));
            if (record.sandbox_allow_security_keys)
                warnings.add(_("Security keys (FIDO2) have no AppHub sandbox v1 category."));

            notes = warnings.to_array();
            // Use the same Prettier-compatible layout as the committed manifest.
            return GitHubClient.pretty_json(object_node(policy));
        }

        public static Json.Node build_manifest(string id, string metadata_url, AppHubSource source, string sandbox_json) throws Error {
            if (!AppHubPolicy.valid_id(id)) throw new IOError.INVALID_ARGUMENT(_("Enter a valid AppStream ID."));
            var obj = new Json.Object();
            var appstream = new Json.Object();
            appstream.set_string_member("type", metadata_url == "" ? "flathub" : "url");
            appstream.set_string_member("id", id);
            if (metadata_url != "") {
                var uri = Uri.parse(metadata_url, UriFlags.NONE);
                if (uri.get_scheme() != "https" || uri.get_host() == null || uri.get_userinfo() != null)
                    throw new IOError.INVALID_ARGUMENT(_("The MetaInfo URL must use public HTTPS."));
                appstream.set_string_member("url", metadata_url);
            }
            obj.set_object_member("appstream", appstream);
            obj.set_string_member("addedAt", new DateTime.now_utc().format("%Y-%m-%d"));
            var origin = new Json.Object();
            origin.set_string_member("type", "third-party");
            obj.set_object_member("origin", origin);
            obj.set_member("releaseSource", source.to_json());
            obj.set_member("sandbox", sandbox_policy(sandbox_json));
            return object_node(obj);
        }

        // Catalog submissions currently use sandbox v1, not AppManager's extended policy.
        private static Json.Node sandbox_policy(string sandbox_json) throws Error {
            var parser = new Json.Parser();
            parser.load_from_data(sandbox_json);
            var policy = parser.get_root();
            if (policy == null || policy.get_node_type() != Json.NodeType.OBJECT || policy.get_object().has_member("version"))
                throw new IOError.INVALID_ARGUMENT(_("Use an AppHub sandbox v1 policy."));
            AppHubPolicy.validate_listing(policy);
            return policy.copy();
        }

        /**
         * The listed manifest with a new sandbox policy, architecture patterns and tag glob.
         * Metadata, origin, release source, addedAt and submittedBy stay as listed.
         */
        public static Json.Node update_manifest(Json.Node listed, string sandbox_json, string assets_json, string? tags) throws Error {
            // Json.Node.copy() shares objects; edits must not reach the listing.
            var manifest = parse_json(GitHubClient.json(listed));
            var obj = SubmissionJson.object(manifest);
            var policy = sandbox_policy(sandbox_json).get_object();
            // Keep the listed member order (the template puts display before audio), so the diff shows only real changes.
            var ordered = new Json.Object();
            foreach (var key in SubmissionJson.child(obj, "sandbox").get_members()) {
                if (policy.has_member(key)) ordered.set_member(key, policy.dup_member(key));
            }
            foreach (var key in policy.get_members()) {
                if (!ordered.has_member(key)) ordered.set_member(key, policy.dup_member(key));
            }
            obj.set_object_member("sandbox", ordered);
            // Cleared fields must go; complete_manifest adds only what is set.
            obj.remove_member("assets");
            SubmissionJson.child(obj, "releaseSource").remove_member("tags");
            complete_manifest(manifest, null, null, assets_json, null, tags);
            return manifest;
        }

        /** Lines removed from ("- ") and added to ("+ ") the listed manifest; empty when nothing changed. */
        public static string changes(Json.Node listed, Json.Node updated) {
            var before = GitHubClient.pretty_json(listed).split("\n");
            var after = GitHubClient.pretty_json(updated).split("\n");
            // Longest common subsequence of lines, filled from the end.
            var common = new int[before.length + 1, after.length + 1];
            for (int i = before.length - 1; i >= 0; i--) {
                for (int j = after.length - 1; j >= 0; j--)
                    common[i, j] = before[i] == after[j] ? common[i + 1, j + 1] + 1 : int.max(common[i + 1, j], common[i, j + 1]);
            }
            var text = new StringBuilder();
            int i = 0, j = 0;
            while (i < before.length || j < after.length) {
                if (i < before.length && j < after.length && before[i] == after[j]) { i++; j++; }
                else if (i < before.length && (j == after.length || common[i + 1, j] >= common[i, j + 1])) text.append("- " + before[i++].strip() + "\n");
                else text.append("+ " + after[j++].strip() + "\n");
            }
            return text.str;
        }

        /** Stable branch name recovers interrupted submissions without local history. */
        public static string branch_for(string id) {
            return "appmanager/submit-" + Checksum.compute_for_string(ChecksumType.SHA256, id).substring(0, 24);
        }

        public AppHubMatch submit(string slug, Json.Node manifest, Cancellable? cancel = null) throws Error {
            if (!Regex.match_simple("^[a-z0-9]+(-[a-z0-9]+)*$", slug) || slug.length > 100)
                throw new IOError.INVALID_ARGUMENT(_("Use a lowercase listing slug with hyphens."));
            var login = GitHubClient.authenticate(github.request("GET", "/user", null, cancel), true);
            var id = manifest_id(manifest.get_object());
            var source = AppHubSource.parse(source_url(manifest.get_object()));
            var found = check(id, source, cancel);
            if (found != null) return found;
            // The committed file is the pretty form; enforce the catalog limit on
            // exactly the bytes that will be written.
            var manifest_json = GitHubClient.pretty_json(manifest) + "\n";
            if (manifest_json.length > 65536) throw new IOError.INVALID_ARGUMENT(_("The application manifest exceeds AppHub’s 64 KiB limit."));
            validate_sources(manifest, cancel);
            var path = "apps/" + slug + ".json";
            if (manifests.has_key(path)) throw new IOError.EXISTS(_("That listing slug is already in use. Choose another."));
            var fork_path = prepare_fork(login, cancel);
            var branch = branch_for(id);
            prepare_branch(fork_path, login, branch, path, "added", cancel);
            // A closed PR on our deterministic branch must be reviewed, not silently duplicated.
            var previous = previous_pull(login, branch, cancel);
            if (previous != null) return previous;
            var file_path = fork_path + "/contents/" + path;
            var current = github.request("GET", file_path + "?ref=" + Uri.escape_string(branch, null, false), null, cancel);
            var args = new Json.Object();
            if (current.status == 200) {
                var current_obj = SubmissionJson.object(current.body);
                var parser = new Json.Parser();
                var bytes = Base64.decode(SubmissionJson.text(current_obj, "content"));
                parser.load_from_data((string) bytes, bytes.length);
                if (manifest_id(SubmissionJson.object(parser.get_root())) != id)
                    throw new IOError.EXISTS(_("The submission branch belongs to another app."));
                // Reuse the reviewed remote manifest after a lost PUT response. Do not
                // create another commit or overwrite edits made in the browser.
                var previous_manifest = parser.get_root().copy();
                previous_manifest.get_object().set_string_member("addedAt", manifest.get_object().get_string_member("addedAt"));
                if (GitHubClient.json(previous_manifest) != GitHubClient.json(manifest))
                    throw new IOError.EXISTS(_("A different manifest already exists on the submission branch. Review it on GitHub before retrying."));
            } else if (current.status != 404) GitHubClient.fail_status(current.status);
            args.set_string_member("message", "Add " + id);
            args.set_string_member("branch", branch);
            args.set_string_member("content", Base64.encode(manifest_json.data));
            if (current.status == 404) github.require("PUT", file_path, object_node(args), cancel);
            found = check(id, source, cancel);
            if (found != null) return found;
            return open_pull("Add " + id, login + ":" + branch, "Application listing submitted with AppManager.\n\nAppStream ID: `" + id + "`\nRelease source: `" + source.key + "`\n\nPlease review the metadata source, declared origin, and requested sandbox permissions.\n", _("AppHub submission created."), cancel);
        }

        /**
         * Proposes `manifest` in place of `listing`, a match check() returned for this app.
         * A listing on main gets a pull request from the contributor's fork, their own
         * open pull request a commit on its branch. Nothing is written before the listing
         * is checked again and the sources validate.
         */
        public AppHubMatch submit_update(AppHubMatch listing, Json.Node manifest, Cancellable? cancel = null) throws Error {
            var login = GitHubClient.authenticate(github.request("GET", "/user", null, cancel), true);
            var id = manifest_id(manifest.get_object());
            var current = check(id, AppHubSource.parse(source_url(manifest.get_object())), cancel);
            if (current == null || current.path != listing.path)
                throw new IOError.FAILED(_("The AppHub listing changed since your check. Check again."));
            if (!current.editable_by(login)) return current;
            // A lost response left this change in place already, possibly in a new pull request.
            if (GitHubClient.json(current.manifest) == GitHubClient.json(manifest))
                return new AppHubMatch(current.url, _("AppHub submission updated."));
            if (current.head_repo != listing.head_repo || GitHubClient.json(current.manifest) != GitHubClient.json(listing.manifest))
                throw new IOError.FAILED(_("The AppHub listing changed since your check. Check again."));
            var manifest_json = GitHubClient.pretty_json(manifest) + "\n";
            if (manifest_json.length > 65536) throw new IOError.INVALID_ARGUMENT(_("The application manifest exceeds AppHub’s 64 KiB limit."));
            validate_sources(manifest, cancel);
            if (current.head_repo != null) {
                put_manifest("/repos/" + current.head_repo, current.head_branch, current.path, "Update " + id, manifest_json, current.manifest, cancel);
                return new AppHubMatch(current.url, _("AppHub submission updated."));
            }
            var fork_path = prepare_fork(login, cancel);
            // Named after the change, so a retry finds its branch and a closed proposal is not repeated.
            var branch = "appmanager/update-" + Checksum.compute_for_string(ChecksumType.SHA256, id + "\n" + manifest_json).substring(0, 24);
            prepare_branch(fork_path, login, branch, current.path, "modified", cancel);
            var previous = previous_pull(login, branch, cancel);
            if (previous != null) return previous;
            put_manifest(fork_path, branch, current.path, "Update " + id, manifest_json, current.manifest, cancel);
            return open_pull("Update " + id, login + ":" + branch, "Listing update proposed with AppManager.\n\nAppStream ID: `" + id + "`\nRelease source: `" + source_key(manifest.get_object()) + "`\n\nPlease review the changed sandbox permissions and release settings.\n", _("AppHub update created."), cancel);
        }

        /**
         * Commits `manifest_json` to `path` on `branch`, unless the branch holds it already.
         * Otherwise the branch must hold `listed`: edits made in the browser are never overwritten.
         */
        private void put_manifest(string repo, string branch, string path, string message, string manifest_json,
                                  Json.Node listed, Cancellable? cancel) throws Error {
            var file_path = repo + "/contents/" + path;
            var file = SubmissionJson.object(github.require("GET", file_path + "?ref=" + Uri.escape_string(branch, null, false), null, cancel));
            var bytes = Base64.decode(SubmissionJson.text(file, "content"));
            var parser = new Json.Parser();
            parser.load_from_data((string) bytes, bytes.length);
            var content = GitHubClient.json(parser.get_root());
            var wanted = new Json.Parser();
            wanted.load_from_data(manifest_json);
            if (content == GitHubClient.json(wanted.get_root())) return;
            if (content != GitHubClient.json(listed))
                throw new IOError.EXISTS(_("A different manifest already exists on the submission branch. Review it on GitHub before retrying."));
            var args = new Json.Object();
            args.set_string_member("message", message);
            args.set_string_member("branch", branch);
            args.set_string_member("content", Base64.encode(manifest_json.data));
            args.set_string_member("sha", SubmissionJson.text(file, "sha"));
            github.require("PUT", file_path, object_node(args), cancel);
        }

        private AppHubMatch? previous_pull(string login, string branch, Cancellable? cancel) throws Error {
            var previous = SubmissionJson.array(github.require("GET", REPO + "/pulls?state=all&head=" + Uri.escape_string(login + ":" + branch, null, false) + "&per_page=100", null, cancel));
            if (previous.get_length() == 0) return null;
            return new AppHubMatch(SubmissionJson.text(SubmissionJson.object(previous.get_element(0)), "html_url"), _("A previous submission exists. Review its outcome on GitHub."));
        }

        private AppHubMatch open_pull(string title, string head, string body, string message, Cancellable? cancel) throws Error {
            var args = new Json.Object();
            args.set_string_member("title", title);
            args.set_string_member("head", head);
            args.set_string_member("base", "main");
            args.set_string_member("body", body);
            var pr = SubmissionJson.object(github.require("POST", REPO + "/pulls", object_node(args), cancel));
            return new AppHubMatch(SubmissionJson.text(pr, "html_url"), message);
        }

        /** The contributor's fork of AppHub, created when missing. */
        private string prepare_fork(string login, Cancellable? cancel) throws Error {
            var fork_path = "/repos/" + login + "/apphub";
            if (fork_path == REPO) throw new IOError.NOT_SUPPORTED(_("Use a contributor account with its own AppHub fork."));
            var fork = github.request("GET", fork_path, null, cancel);
            if (fork.status == 404) {
                var args = new Json.Object();
                args.set_boolean_member("default_branch_only", true);
                github.require("POST", REPO + "/forks", object_node(args), cancel);
            } else if (fork.status != 200) GitHubClient.fail_status(fork.status);
            bool available = false;
            for (int attempt = 0; attempt < 10; attempt++) {
                var ready = github.request("GET", fork_path, null, cancel);
                if (ready.status == 200) {
                    var obj = SubmissionJson.object(ready.body);
                    if (!SubmissionJson.boolean(obj, "fork") || !obj.has_member("parent")
                        || SubmissionJson.text(SubmissionJson.child(obj, "parent"), "full_name") != "xlc-dev/apphub")
                        throw new IOError.EXISTS(_("Your apphub repository is not a fork of xlc-dev/apphub."));
                    var probe = github.request("GET", fork_path + "/git/ref/heads/main", null, cancel);
                    if (probe.status == 200) { available = true; break; }
                    if (probe.status != 404 && probe.status != 409) GitHubClient.fail_status(probe.status);
                } else if (ready.status != 404) GitHubClient.fail_status(ready.status);
                GitHubClient.cancel_check(cancel);
                Thread.usleep(1000000);
            }
            if (!available) throw new IOError.TIMED_OUT(_("GitHub is still preparing your fork. Please retry shortly."));
            return fork_path;
        }

        /** `branch` on the fork, from AppHub's main, holding at most one commit that changes only `path`. */
        private void prepare_branch(string fork_path, string login, string branch, string path, string status, Cancellable? cancel) throws Error {
            var branch_ref = fork_path + "/git/ref/heads/" + branch;
            var existing = github.request("GET", branch_ref, null, cancel);
            if (existing.status == 404) {
                var base_sha = github.require("GET", REPO + "/git/ref/heads/main", null, cancel).get_object().get_object_member("object").get_string_member("sha");
                var args = new Json.Object();
                args.set_string_member("ref", "refs/heads/" + branch);
                args.set_string_member("sha", base_sha);
                var created = github.request("POST", fork_path + "/git/refs", object_node(args), cancel);
                // An out-of-date fork made GitHub refuse the branch with 404 (2026-12-13).
                if (created.status == 404) {
                    var behind = SubmissionJson.object(github.require("GET", REPO + "/compare/main..." + Uri.escape_string(login + ":main", null, false), null, cancel));
                    if (SubmissionJson.integer(behind, "behind_by") > 0)
                        throw new IOError.FAILED(_("Sync your fork %s with xlc-dev/apphub on GitHub, then submit again.").printf(login + "/apphub"));
                }
                if (created.status < 200 || created.status >= 300) GitHubClient.fail_status(created.status);
            } else {
                if (existing.status != 200) GitHubClient.fail_status(existing.status);
                // Never overwrite a user's branch or generate a PR containing unrelated changes.
                var diff = SubmissionJson.object(github.require("GET", REPO + "/compare/main..." + Uri.escape_string(login + ":" + branch, null, false), null, cancel));
                if (SubmissionJson.integer(diff, "ahead_by") > 1)
                    throw new IOError.EXISTS(_("The submission branch has additional commits. Review it on GitHub before retrying."));
                foreach (var node in SubmissionJson.array(SubmissionJson.member(diff, "files")).get_elements()) {
                    var file = SubmissionJson.object(node);
                    if (SubmissionJson.text(file, "filename") != path || SubmissionJson.text(file, "status") != status)
                        throw new IOError.EXISTS(_("The submission branch contains other changes. Review it on GitHub before retrying."));
                }
            }
        }
    }
}
