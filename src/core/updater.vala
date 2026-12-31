using Gee;
using Soup;

namespace AppManager.Core {
    public enum UpdateStatus {
        UPDATED,
        SKIPPED,
        FAILED
    }

    public enum UpdateSkipReason {
        NO_UPDATE_URL,
        UNSUPPORTED_SOURCE,
        ALREADY_CURRENT,
        MISSING_ASSET,
        API_UNAVAILABLE,
        NO_TRACKING_HEADERS,
        APP_IDENTITY_MISMATCH,
        CANCELLED
    }

    public class UpdateResult : Object {
        public InstallationRecord record { get; private set; }
        public UpdateStatus status { get; private set; }
        public string message { get; private set; }
        public string? new_version { get; private set; }
        public UpdateSkipReason? skip_reason;

        public UpdateResult(InstallationRecord record, UpdateStatus status, string message, string? new_version = null, UpdateSkipReason? skip_reason = null) {
            Object();
            this.record = record;
            this.status = status;
            this.message = message;
            this.new_version = new_version;
            this.skip_reason = skip_reason;
        }
    }

    public class UpdateProbeResult : Object {
        public InstallationRecord record { get; private set; }
        public bool has_update { get; private set; }
        public string? available_version { get; private set; }
        public UpdateSkipReason? skip_reason;
        public string? message { get; private set; }
        // False when available_version is a fingerprint or checksum, not a release.
        public bool version_is_release { get; set; default = true; }

        /**
         * The check got no answer for this app (no network, rate limit, bad reply).
         * That says nothing about updates, so earlier findings must not be dropped.
         */
        public bool failed {
            get { return !has_update && (skip_reason == null || skip_reason == UpdateSkipReason.API_UNAVAILABLE); }
        }

        public UpdateProbeResult(InstallationRecord record, bool has_update, string? available_version = null, UpdateSkipReason? skip_reason = null, string? message = null) {
            Object();
            this.record = record;
            this.has_update = has_update;
            this.available_version = available_version;
            this.skip_reason = skip_reason;
            this.message = message;
        }
    }

    internal errordomain UpdateSourceError {
        UNAVAILABLE
    }

    public class Updater : Object {
        public signal void record_checking(InstallationRecord record);
        public signal void record_downloading(InstallationRecord record);
        public signal void record_download_progress(InstallationRecord record, int64 received, int64 total);
        public signal void record_installing(InstallationRecord record);
        public signal void record_succeeded(InstallationRecord record);
        public signal void record_failed(InstallationRecord record, string reason);
        public signal void record_skipped(InstallationRecord record, UpdateSkipReason reason);

        private InstallationRegistry registry;
        private Installer installer;
        private Soup.Session session;
        private string user_agent;
        private const int MAX_PARALLEL_JOBS = 5;
        private const int MAX_ASSET_VERIFY_DEPTH = 3;
        private const int64 PROGRESS_INTERVAL_US = 250000;
        private const int DIRECT_SLICE_SIZE = 64 * 1024;
        private static string? _system_arch = null;

        public Updater(InstallationRegistry registry, Installer installer, Soup.Session? http_session = null) {
            this.registry = registry;
            this.installer = installer;
            session = http_session ?? new Soup.Session();
            user_agent = "AppManager/%s".printf(Core.APPLICATION_VERSION);
            session.user_agent = user_agent;
            session.timeout = 60;
            // libsecret registers this enum without a once-guard. A first use racing
            // across the worker pool leaves it invalid and every token lookup failing.
            typeof(Secret.SchemaAttributeType).ensure();
        }

        /**
         * Get the GitHub token from the secure store (keyring or encrypted
         * fallback), falling back to GITHUB_TOKEN or GH_TOKEN environment
         * variables.
         */
        private string? get_github_token() {
            return TokenStore.get_update_request_token();
        }

        /**
         * Add GitHub authorization header to a request if the URL
         * targets GitHub over HTTPS and a token is available.
         */
        internal void apply_github_auth(Soup.Message message) {
            var uri = message.get_uri();
            var host = uri.get_host();
            if (host == null) return;
            if (uri.get_scheme() != "https" || (uri.get_port() != -1 && uri.get_port() != 443) ||
                uri.get_userinfo() != null) return;
            if (host == "api.github.com" || host == "github.com") {
                var token = get_github_token();
                if (token != null) {
                    message.request_headers.replace("Authorization", "Bearer %s".printf(token));
                    // Signed asset redirects authenticate themselves, not with our token.
                    unowned Soup.Message request = message;
                    message.starting.connect(() => {
                        // Recheck after queueing: the switch may have been turned off
                        // between constructing this message and sending its headers.
                        if (!TokenStore.updates_enabled()) request.request_headers.remove("Authorization");
                    });
                    message.restarted.connect(() => {
                        var target = request.get_uri();
                        if (target.get_scheme() != uri.get_scheme() ||
                            target.get_host() != uri.get_host() || target.get_port() != uri.get_port() ||
                            !TokenStore.updates_enabled()) {
                            request.request_headers.remove("Authorization");
                        }
                    });
                }
            }
        }

        public ArrayList<UpdateProbeResult> probe_updates(GLib.Cancellable? cancellable = null) {
            var records = registry.list();
            var filtered = new Gee.ArrayList<InstallationRecord>();
            for (int i = 0; i < records.length; i++) {
                if (records[i].updates_enabled) {
                    filtered.add(records[i]);
                }
            }
            if (filtered.size == 0) {
                return new ArrayList<UpdateProbeResult>();
            }
            ArrayList<UpdateProbeResult> result = new ArrayList<UpdateProbeResult>();
            try {
                TlsSession.with_session(() => {
                    result = probe_updates_parallel(filtered.to_array(), cancellable);
                });
            } catch (Error e) {
                // An empty batch would discard all previously staged updates.
                foreach (var record in filtered) {
                    result.add(new UpdateProbeResult(record, false, null, UpdateSkipReason.API_UNAVAILABLE, e.message));
                }
            }
            return result;
        }

        public UpdateProbeResult probe_single(InstallationRecord record, GLib.Cancellable? cancellable = null) {
            UpdateProbeResult? result = null;
            try {
                TlsSession.with_session(() => {
                    result = probe_record(record, cancellable, true);
                });
            } catch (Error e) {
                warning("probe_single: TLS session error: %s", e.message);
            }
            return result ?? new UpdateProbeResult(record, false, null, UpdateSkipReason.API_UNAVAILABLE, "TLS session error");
        }

        public ArrayList<UpdateResult> update_all(GLib.Cancellable? cancellable = null) {
            var records = registry.list();
            var filtered = new Gee.ArrayList<InstallationRecord>();
            for (int i = 0; i < records.length; i++) {
                if (records[i].updates_enabled) {
                    filtered.add(records[i]);
                }
            }
            return update_records(filtered.to_array(), cancellable);
        }

        public ArrayList<UpdateResult> update_records(InstallationRecord[] records, GLib.Cancellable? cancellable = null) {
            if (records.length == 0) {
                return new ArrayList<UpdateResult>();
            }
            ArrayList<UpdateResult> result = new ArrayList<UpdateResult>();
            try {
                TlsSession.with_session(() => {
                    result = update_records_parallel(records, cancellable);
                });
            } catch (Error e) {
                warning("update_records: TLS session error: %s", e.message);
            }
            return result;
        }

        public UpdateResult update_single(InstallationRecord record, GLib.Cancellable? cancellable = null) {
            UpdateResult? result = null;
            try {
                TlsSession.with_session(() => {
                    result = update_record(record, cancellable);
                });
            } catch (Error e) {
                warning("update_single: TLS session error: %s", e.message);
            }
            return result ?? new UpdateResult(record, UpdateStatus.FAILED, "TLS session error");
        }

        // ─────────────────────────────────────────────────────────────────────
        // Architecture Detection
        // ─────────────────────────────────────────────────────────────────────

        /**
         * Get system architecture (cached).
         * Returns: x86_64, aarch64, armv7l, etc.
         */
        public static string get_system_arch() {
            if (_system_arch == null) {
                try {
                    string stdout_buf;
                    Process.spawn_command_line_sync("uname -m", out stdout_buf, null, null);
                    _system_arch = stdout_buf.strip();
                } catch (Error e) {
                    warning("Failed to get system architecture: %s", e.message);
                    _system_arch = "x86_64"; // fallback
                }
            }
            return _system_arch;
        }

        /**
         * Get architecture aliases for matching.
         * E.g., x86_64 should also match amd64, 64-bit, etc.
         */
        private static string[] get_arch_patterns(string arch) {
            switch (arch.down()) {
                case "x86_64":
                    return { "x86_64", "x86-64", "amd64", "x64" };
                case "aarch64":
                    return { "aarch64", "arm64" };
                case "armv7l":
                    return { "armv7l", "armhf", "arm32" };
                case "i686":
                case "i386":
                    return { "i686", "i386", "x86", "ia32" };
                default:
                    return { arch };
            }
        }

        /**
         * Check if an asset name matches the given architecture.
         */
        private static bool matches_arch(string asset_name, string arch) {
            var name_lower = asset_name.down();
            var patterns = get_arch_patterns(arch);
            
            foreach (var pattern in patterns) {
                // Check for pattern with common separators: App-x86_64.AppImage, App_amd64.AppImage
                if (name_lower.contains(pattern.down())) {
                    return true;
                }
            }
            return false;
        }

        // ─────────────────────────────────────────────────────────────────────
        // URL Normalization
        // ─────────────────────────────────────────────────────────────────────

        /**
         * Normalize update URL to project base URL.
         * Truncates full download URLs to just the project URL.
         * 
         * Examples:
         *   https://github.com/user/repo/releases/download/v1.0/App.AppImage → https://github.com/user/repo
         *   https://github.com/user/repo/releases → https://github.com/user/repo
         *   https://github.com/user/repo → https://github.com/user/repo
         *   https://gitlab.com/group/project/-/releases/v1.0/downloads/App.AppImage → https://gitlab.com/group/project
         *   https://gitlab.com/group/project/-/jobs/123/artifacts/raw/App.AppImage → https://gitlab.com/group/project
         *   gh-releases-zsync|owner|repo|latest|*.zsync → https://github.com/owner/repo
         *   zsync|https://example.com/app.zsync → https://example.com/app.zsync (with .zsync stripped)
         */
        public static string? normalize_update_url(string? url) {
            if (url == null || url.strip() == "") {
                return null;
            }

            var trimmed = url.strip();
            
            // Handle gh-releases-zsync format: gh-releases-zsync|owner|repo|tag|pattern
            // Convert to GitHub repository URL
            if (trimmed.has_prefix("gh-releases-zsync|")) {
                var parts = trimmed.split("|");
                if (parts.length >= 3) {
                    var owner = parts[1].strip();
                    var repo = parts[2].strip();
                    if (owner != "" && repo != "") {
                        return "https://github.com/%s/%s".printf(owner, repo);
                    }
                }
                return trimmed;
            }
            
            // Handle zsync direct URL format: zsync|URL
            // Strip the zsync| prefix and normalize the URL
            if (trimmed.has_prefix("zsync|")) {
                var zsync_url = trimmed.substring(6).strip();
                // Remove .zsync extension for display
                if (zsync_url.has_suffix(".zsync")) {
                    zsync_url = zsync_url.substring(0, zsync_url.length - 6);
                }
                // Recursively normalize the extracted URL
                return normalize_update_url(zsync_url);
            }
            
            try {
                var uri = GLib.Uri.parse(trimmed, GLib.UriFlags.NONE);
                var host = uri.get_host();
                var path = uri.get_path();
                var scheme = uri.get_scheme() ?? "https";
                
                if (host == null || path == null) {
                    return trimmed;
                }

                var host_lower = host.down();
                var segments = tokenize_path(path);

                // GitHub: https://github.com/owner/repo/...
                if (host_lower == "github.com" && segments.length >= 2) {
                    return "%s://%s/%s/%s".printf(scheme, host, segments[0], segments[1]);
                }

                // GitLab: find "/-/" marker or strip /releases
                if (host_lower.contains("gitlab") || path.contains("/-/")) {
                    int end = segments.length;
                    for (int i = 0; i < segments.length; i++) {
                        if (segments[i] == "-") { end = i; break; }
                    }
                    if (end == segments.length && segments.length > 0 && segments[end - 1] == "releases") {
                        end--;
                    }
                    if (end >= 1) {
                        return "%s://%s/%s".printf(scheme, host, string.joinv("/", segments[0:end]));
                    }
                }

                // Generic: strip /releases if present at end
                if (segments.length >= 2 && segments[segments.length - 1] == "releases") {
                    return "%s://%s/%s".printf(scheme, host, string.joinv("/", segments[0:segments.length - 1]));
                }

            } catch (Error e) {
                warning("Failed to parse URL %s: %s", trimmed, e.message);
            }

            return trimmed;
        }

        /**
         * Resolve zsync update info, using full release downloads for private GitHub repositories.
         */
        private UpdateSource? resolve_zsync_source(string zsync_info, bool include_prerelease = false,
                                                  GLib.Cancellable? cancellable = null, string? record_version = null) throws Error {
            if (!zsync_info.has_prefix("zsync|") && !zsync_info.has_prefix("gh-releases-zsync|")) return null;
            var full_source = private_github_source(zsync_info, record_version, cancellable);
            if (full_source != null) return full_source;
            // Direct zsync URL: zsync|https://example.com/app.zsync
            var zsync_direct = ZsyncDirectSource.parse(zsync_info);
            if (zsync_direct != null) {
                return zsync_direct;
            }

            // GitHub releases zsync: gh-releases-zsync|owner|repo|tag|pattern
            // This returns the source with version info for comparison
            return resolve_gh_releases_zsync_source(zsync_info, include_prerelease, cancellable);
        }

        // ─────────────────────────────────────────────────────────────────────
        // Update Source Resolution
        // ─────────────────────────────────────────────────────────────────────

        private UpdateSource? resolve_update_source(string update_url, string? record_version, bool include_prerelease = false,
                                                    GLib.Cancellable? cancellable = null, string? asset_pattern = null,
                                                    string? tag_pattern = null) throws Error {
            var resolved_zsync_source = resolve_zsync_source(update_url, include_prerelease, cancellable, record_version);
            if (resolved_zsync_source != null) {
                return resolved_zsync_source;
            }

            var normalized = normalize_update_url(update_url);
            if (normalized == null) {
                return null;
            }

            var github = GithubSource.parse(normalized, record_version, asset_pattern, tag_pattern);
            if (github != null) {
                return github;
            }

            var gitlab = GitlabSource.parse(normalized, record_version, asset_pattern, tag_pattern);
            if (gitlab != null) {
                return gitlab;
            }

            // Fall back to direct URL for non-GitHub/GitLab URLs
            return DirectUrlSource.parse(update_url);
        }

        private GithubSource? private_github_source(string update_info, string? record_version,
                                                    GLib.Cancellable? cancellable) throws Error {
            var source = GithubSource.parse(normalize_update_url(update_info) ?? "", record_version);
            if (source == null || get_github_token() == null) return null;

            var root = fetch_json("https://api.github.com/repos/%s/%s".printf(source.owner, source.repo),
                                  "application/vnd.github+json", cancellable);
            if (root == null || root.get_node_type() != Json.NodeType.OBJECT ||
                !root.get_object().has_member("private")) {
                throw new IOError.INVALID_DATA("GitHub repository response has no visibility information");
            }
            if (!root.get_object().get_boolean_member("private")) return null;

            // API asset URLs are not relative-file bases. Use release metadata for
            // the full AppImage instead, preserving the embedded channel and name.
            string? tag = null;
            string? pattern = null;
            if (update_info.has_prefix("gh-releases-zsync|")) {
                var parts = update_info.split("|");
                if (parts.length < 5 || parts[3].strip() == "" || !parts[4].strip().has_suffix(".zsync")) {
                    throw new IOError.INVALID_DATA("Invalid GitHub zsync update information");
                }
                tag = parts[3].strip();
                pattern = parts[4].strip();
            } else {
                var uri = Uri.parse(update_info.substring(6), UriFlags.NONE);
                var segments = tokenize_path(uri.get_path());
                if (segments.length >= 6 && segments[2] == "releases" && segments[3] == "download") {
                    tag = Uri.unescape_string(segments[4]);
                }
                pattern = Uri.unescape_string(Path.get_basename(uri.get_path()));
            }
            if (pattern != null && pattern.has_suffix(".zsync")) {
                pattern = pattern.substring(0, pattern.length - 6);
            }
            return new GithubSource(source.owner, source.repo, source.current_version, tag, pattern);
        }

        internal UpdateSource? resolve_record_source(InstallationRecord record, GLib.Cancellable? cancellable) throws Error {
            UpdateSourceError? lookup_error = null;
            if (record.zsync_update_info != null && record.zsync_update_info.strip() != "") {
                try {
                    var source = resolve_zsync_source(record.zsync_update_info, record.prerelease_enabled, cancellable, record.version);
                    if (source != null) return source;
                } catch (UpdateSourceError e) {
                    // A separately configured link can still answer the check.
                    lookup_error = e;
                }
            }
            var update_url = read_update_url(record);
            if (update_url != null && update_url.strip() != "") {
                var source = resolve_update_source(update_url, record.version, record.prerelease_enabled, cancellable,
                                                   record.update_asset_pattern, record.update_tag_pattern);
                if (source != null) return source;
            }
            if (lookup_error != null) throw lookup_error;
            return null;
        }

        /**
         * Resolve gh-releases-zsync format to actual zsync download URL and version.
         * Format: gh-releases-zsync|owner|repo|tag|filename-pattern
         * Returns null for invalid input or a release without a matching asset.
         */
        private ZsyncDirectSource? resolve_gh_releases_zsync_source(string update_info, bool include_prerelease = false, GLib.Cancellable? cancellable = null) throws Error {
            if (!update_info.has_prefix("gh-releases-zsync|")) {
                return null;
            }

            var parts = update_info.split("|");
            if (parts.length < 5) {
                return null;
            }

            var owner = parts[1].strip();
            var repo = parts[2].strip();
            var tag = parts[3].strip();
            var pattern = parts[4].strip();

            if (owner == "" || repo == "" || tag == "" || pattern == "") {
                return null;
            }

            // The "latest" tag normally resolves via /releases/latest, which GitHub
            // restricts to the newest non-prerelease release. When the user opts into
            // pre-releases, scan the releases list instead so pre-releases are visible.
            bool latest_stable = (tag == "latest" && !include_prerelease);

            // A pinned tag resolves directly via /releases/tags/<tag>. The list scan
            // below only sees the newest page, which misses rolling tags that sit deep
            // in the release history (e.g. FreeCAD's "weeklies").
            if (tag != "latest") {
                try {
                    var tag_url = "https://api.github.com/repos/%s/%s/releases/tags/%s".printf(
                        owner, repo, GLib.Uri.escape_string(tag, null, false));
                    var tag_root = fetch_json(tag_url, "application/vnd.github+json", cancellable);
                    if (tag_root != null && tag_root.get_node_type() == Json.NodeType.OBJECT) {
                        var source = find_zsync_asset_with_version(tag_root.get_object(), pattern);
                        if (source != null) return source;
                    }
                } catch (Error e) {
                    if (e is IOError.CANCELLED) throw e;
                    // Unknown tag (404) or API failure: fall through to the
                    // prefix-tolerant list scan below.
                    debug("gh-releases-zsync: tag lookup for %s failed: %s", tag, e.message);
                }
            }

            try {
                // Use appropriate API endpoint based on tag
                string api_url;
                if (latest_stable) {
                    api_url = "https://api.github.com/repos/%s/%s/releases/latest".printf(owner, repo);
                } else {
                    api_url = "https://api.github.com/repos/%s/%s/releases?per_page=10".printf(owner, repo);
                }

                var root = fetch_json(api_url, "application/vnd.github+json", cancellable);
                if (root == null) return null;

                // Find matching asset
                if (latest_stable && root.get_node_type() == Json.NodeType.OBJECT) {
                    return find_zsync_asset_with_version(root.get_object(), pattern);
                } else if (root.get_node_type() == Json.NodeType.ARRAY) {
                    var array = root.get_array();
                    for (uint i = 0; i < array.get_length(); i++) {
                        var node = array.get_element(i);
                        if (node.get_node_type() != Json.NodeType.OBJECT) continue;

                        var obj = node.get_object();

                        // Always skip drafts
                        if (obj.has_member("draft") && obj.get_boolean_member("draft")) continue;

                        if (tag == "latest") {
                            // Newest-first scan for the "latest" channel: skip
                            // pre-releases unless the user opted in.
                            bool is_pre = obj.has_member("prerelease") && obj.get_boolean_member("prerelease");
                            if (is_pre && !include_prerelease) continue;
                        } else if (obj.has_member("tag_name")) {
                            // Pinned tag: match it (prefix-tolerant); the tag itself
                            // already selects the channel, so prerelease state is moot.
                            var release_tag = obj.get_string_member("tag_name");
                            if (release_tag != tag && !release_tag.has_prefix(tag)) {
                                continue;
                            }
                        }

                        var source = find_zsync_asset_with_version(obj, pattern);
                        if (source != null) return source;
                    }
                }
            } catch (Error e) {
                if (e is IOError.CANCELLED) throw e;
                throw new UpdateSourceError.UNAVAILABLE(e.message);
            }

            return null;
        }

        /**
         * Find zsync asset URL and version in a GitHub release object matching the pattern.
         */
        private ZsyncDirectSource? find_zsync_asset_with_version(Json.Object release_obj, string pattern) {
            if (!release_obj.has_member("assets")) return null;
            
            // Extract version from tag_name
            string? version = null;
            if (release_obj.has_member("tag_name")) {
                var tag_name = release_obj.get_string_member("tag_name");
                // Handle tags like "3.1.1-2@2026-01-22_1769070653" → "3.1.1-2"
                if (tag_name != null) {
                    var at_pos = tag_name.index_of("@");
                    if (at_pos > 0) {
                        version = tag_name.substring(0, at_pos);
                    } else {
                        version = tag_name;
                    }
                }
            }
            
            var assets = release_obj.get_array_member("assets");
            for (uint i = 0; i < assets.get_length(); i++) {
                var node = assets.get_element(i);
                if (node.get_node_type() != Json.NodeType.OBJECT) continue;
                
                var asset = node.get_object();
                if (!asset.has_member("name") || !asset.has_member("browser_download_url")) continue;
                
                var name = asset.get_string_member("name");
                if (pattern_matches_zsync(pattern, name)) {
                    var url = asset.get_string_member("browser_download_url");
                    return new ZsyncDirectSource(url, version);
                }
            }
            return null;
        }

        [CCode (cname = "fnmatch", cheader_filename = "fnmatch.h")]
        private static extern int match_filename(string pattern, string text, int flags);

        internal static bool pattern_matches_zsync(string pattern, string text) {
            // Embedded update patterns use shell globs, including ranges such as
            // Bilance-*[0-9]-x86_64.AppImage.zsync. A * / ? matcher rejects those.
            return match_filename(pattern, text, 0) == 0;
        }

        private string? read_update_url(InstallationRecord record) {
            var effective_url = record.get_effective_update_link();
            if (effective_url != null && effective_url.strip() != "") {
                return effective_url;
            }
            
            // Legacy: read from desktop file
            if (record.desktop_file == null || record.desktop_file.strip() == "") {
                return null;
            }

            var entry = new DesktopEntry(record.desktop_file);
            var value = entry.appimage_update_url;
            if (value != null && value.strip() != "") {
                return value.strip();
            }
            return null;
        }

        // ─────────────────────────────────────────────────────────────────────
        // Parallel Processing
        // ─────────────────────────────────────────────────────────────────────

        private ArrayList<UpdateProbeResult> probe_updates_parallel(InstallationRecord[] records, GLib.Cancellable? cancellable) {
            var slots = new UpdateProbeResult?[records.length];
            Mutex slots_lock = Mutex();
            ThreadPool<RecordTask>? pool = null;

            try {
                pool = new ThreadPool<RecordTask>.with_owned_data((task) => {
                    // A cancelled check skips the apps still queued.
                    if (cancellable != null && cancellable.is_cancelled()) {
                        return;
                    }
                    var probe = probe_record(task.record, cancellable);

                    slots_lock.lock();
                    slots[task.index] = probe;
                    slots_lock.unlock();
                }, MAX_PARALLEL_JOBS, false);

                for (int i = 0; i < records.length; i++) {
                    var task = new RecordTask(i, records[i]);
                    pool.add((owned) task);
                }
                ThreadPool.free((owned) pool, false, true);
            } catch (Error e) {
                warning("Parallel probe failed: %s", e.message);
            }

            var results = new ArrayList<UpdateProbeResult>();
            foreach (var slot in slots) {
                if (slot != null) results.add(slot);
            }
            return results;
        }

        private ArrayList<UpdateResult> update_records_parallel(InstallationRecord[] records, GLib.Cancellable? cancellable) {
            var slots = new UpdateResult?[records.length];
            Mutex slots_lock = Mutex();
            ThreadPool<RecordTask>? pool = null;

            try {
                pool = new ThreadPool<RecordTask>.with_owned_data((task) => {
                    // A cancelled batch skips the apps still queued.
                    if (cancellable != null && cancellable.is_cancelled()) {
                        return;
                    }
                    var outcome = update_record(task.record, cancellable);
                    slots_lock.lock();
                    slots[task.index] = outcome;
                    slots_lock.unlock();
                }, MAX_PARALLEL_JOBS, false);

                for (int i = 0; i < records.length; i++) {
                    var task = new RecordTask(i, records[i]);
                    pool.add((owned) task);
                }
                ThreadPool.free((owned) pool, false, true);
            } catch (Error e) {
                warning("Parallel update failed: %s", e.message);
            }

            var results = new ArrayList<UpdateResult>();
            foreach (var slot in slots) {
                if (slot != null) results.add(slot);
            }
            return results;
        }

        // ─────────────────────────────────────────────────────────────────────
        // Probe & Update Logic
        // ─────────────────────────────────────────────────────────────────────

        private UpdateProbeResult probe_record(InstallationRecord record, GLib.Cancellable? cancellable, bool strict = false) {
            installer.refresh_from_file(record);
            try {
                var source = resolve_record_source(record, cancellable);
                if (source == null) {
                    if (read_update_url(record) == null) {
                        return new UpdateProbeResult(record, false, null, UpdateSkipReason.NO_UPDATE_URL, _("No update address configured"));
                    }
                    return new UpdateProbeResult(record, false, null, UpdateSkipReason.UNSUPPORTED_SOURCE, _("Update source not supported"));
                }

                if (source is ZsyncDirectSource) {
                    return probe_zsync(record, source, cancellable);
                }

                if (source is DirectUrlSource) {
                    return probe_direct(record, source as DirectUrlSource, cancellable);
                }

                var release_source = source as ReleaseSource;
                var release = fetch_latest_release(release_source, cancellable, record.prerelease_enabled);
                if (release == null) {
                    return new UpdateProbeResult(record, false, null, UpdateSkipReason.API_UNAVAILABLE, _("Unable to read releases"));
                }

                var asset = select_appimage_asset(release.assets);
                // With a tag glob this is the channel's newest release. Scheduled checks still
                // report it, so the update fails with the reason and a badge (renamed files).
                if (asset == null && (strict || release_source.tag_pattern == null)) {
                    return new UpdateProbeResult(record, false, release.version, UpdateSkipReason.MISSING_ASSET, missing_asset_message(release_source, release));
                }
                // Only the Test button reports this here. Scheduled checks still find the
                // update, and the update itself then fails with the reason and a badge.
                var ambiguity = strict ? asset_ambiguity(release, release_source.asset_pattern, get_system_arch()) : null;
                if (ambiguity != null) {
                    return new UpdateProbeResult(record, false, release.version, null, ambiguity);
                }

                var latest = release.version;
                var current = record.version;
                // Sanitize current version - treat unparseable values (e.g. "UNKNOWN") as null
                var current_sanitized = VersionUtils.sanitize(current);
                var asset_fingerprint = release_asset_fingerprint(asset);

                // The tag we last installed is authoritative. Upstreams that tag by
                // date (e.g. "weekly-2026.08.26") never match the app's own version,
                // so magnitude comparison alone reports an update on every check.
                bool same_tag = release.tag_name != null && record.last_release_tag == release.tag_name;
                bool same_tag_new_asset = false;
                if (same_tag) {
                    if (record.last_release_asset == null || record.last_release_asset.strip() == "") {
                        // Baseline old records without reporting an update.
                        if (asset != null && asset_fingerprint != "") {
                            record.last_release_asset = asset_fingerprint;
                            registry.persist(false);
                        }
                        return new UpdateProbeResult(record, false, latest ?? release.tag_name, UpdateSkipReason.ALREADY_CURRENT, _("Already up to date"));
                    }
                    if (asset == null || asset_fingerprint == "" || record.last_release_asset == asset_fingerprint) {
                        return new UpdateProbeResult(record, false, latest ?? release.tag_name, UpdateSkipReason.ALREADY_CURRENT, _("Already up to date"));
                    }
                    // Same tag, new asset upload.
                    same_tag_new_asset = true;
                }

                // A replaced asset under the same tag is an update.
                if (!same_tag_new_asset && latest != null && current_sanitized != null && compare_versions(latest, current) <= 0) {
                    return new UpdateProbeResult(record, false, latest, UpdateSkipReason.ALREADY_CURRENT, _("Already up to date"));
                }

                return new UpdateProbeResult(record, true, latest ?? release.tag_name);
            } catch (Error e) {
                if (!(e is IOError.CANCELLED)) {
                    warning("Failed to check updates for %s: %s", record.name, e.message);
                }
                return new UpdateProbeResult(record, false, null, null, e.message);
            }
        }

        private UpdateResult update_record(InstallationRecord record, GLib.Cancellable? cancellable) {
            record_checking(record);
            installer.refresh_from_file(record);

            try {
                var source = resolve_record_source(record, cancellable);
                if (cancellable != null && cancellable.is_cancelled()) {
                    return update_cancelled(record);
                }
                if (source == null) {
                    if (read_update_url(record) == null) {
                        record_skipped(record, UpdateSkipReason.NO_UPDATE_URL);
                        log_update_event(record, "SKIP", "no update url configured");
                        return new UpdateResult(record, UpdateStatus.SKIPPED, _("No update address configured"), null, UpdateSkipReason.NO_UPDATE_URL);
                    }
                    record_skipped(record, UpdateSkipReason.UNSUPPORTED_SOURCE);
                    log_update_event(record, "SKIP", "unsupported update source");
                    return new UpdateResult(record, UpdateStatus.SKIPPED, _("Update source not supported"), null, UpdateSkipReason.UNSUPPORTED_SOURCE);
                }

                if (source is ZsyncDirectSource) {
                    return update_zsync(record, source, cancellable);
                }

                if (source is DirectUrlSource) {
                    return update_direct(record, source as DirectUrlSource, cancellable);
                }

                var release_source = source as ReleaseSource;
                var release = fetch_latest_release(release_source, cancellable, record.prerelease_enabled);
                if (release == null) {
                    record_skipped(record, UpdateSkipReason.API_UNAVAILABLE);
                    log_update_event(record, "SKIP", "release API unavailable");
                    return new UpdateResult(record, UpdateStatus.SKIPPED, _("Unable to read releases"), null, UpdateSkipReason.API_UNAVAILABLE);
                }

                var latest = release.version;
                var current = record.version;
                // Sanitize current version - treat unparseable values (e.g. "UNKNOWN") as null
                var current_sanitized = VersionUtils.sanitize(current);
                var selected_asset = select_appimage_asset(release.assets);
                var selected_fingerprint = release_asset_fingerprint(selected_asset);

                // The tag we last installed is authoritative. Upstreams that tag by
                // date (e.g. "weekly-2026.08.26") never match the app's own version,
                // so magnitude comparison alone reports an update on every check.
                bool same_tag = release.tag_name != null && record.last_release_tag == release.tag_name;
                bool same_tag_new_asset = false;
                if (same_tag) {
                    if (record.last_release_asset == null || record.last_release_asset.strip() == "") {
                        // Baseline old records without reporting an update.
                        if (selected_asset != null && selected_fingerprint != "") {
                            record.last_release_asset = selected_fingerprint;
                            registry.persist(false);
                        }
                        record_skipped(record, UpdateSkipReason.ALREADY_CURRENT);
                        log_update_event(record, "SKIP", "release tag unchanged");
                        return new UpdateResult(record, UpdateStatus.SKIPPED, _("Already up to date"), latest ?? release.tag_name, UpdateSkipReason.ALREADY_CURRENT);
                    }
                    if (selected_asset == null || selected_fingerprint == "" || record.last_release_asset == selected_fingerprint) {
                        record_skipped(record, UpdateSkipReason.ALREADY_CURRENT);
                        log_update_event(record, "SKIP", "release tag unchanged");
                        return new UpdateResult(record, UpdateStatus.SKIPPED, _("Already up to date"), latest ?? release.tag_name, UpdateSkipReason.ALREADY_CURRENT);
                    }
                    // Same tag, new asset upload.
                    same_tag_new_asset = true;
                }

                // A replaced asset under the same tag is an update.
                if (!same_tag_new_asset && latest != null && current_sanitized != null && compare_versions(latest, current) <= 0) {
                    record_skipped(record, UpdateSkipReason.ALREADY_CURRENT);
                    log_update_event(record, "SKIP", "already current");
                    return new UpdateResult(record, UpdateStatus.SKIPPED, _("Already up to date"), latest, UpdateSkipReason.ALREADY_CURRENT);
                }

                int top;
                var candidates = select_appimage_assets(release.assets, get_system_arch(), out top);
                if (candidates.size == 0) {
                    var missing = missing_asset_message(release_source, release);
                    if (release_source.tag_pattern != null) {
                        record_failed(record, missing);
                        log_update_event(record, "FAILED", missing);
                        return new UpdateResult(record, UpdateStatus.FAILED, missing, latest);
                    }
                    record_skipped(record, UpdateSkipReason.MISSING_ASSET);
                    log_update_event(record, "SKIP", "no matching AppImage for " + get_system_arch());
                    return new UpdateResult(record, UpdateStatus.SKIPPED, missing, latest, UpdateSkipReason.MISSING_ASSET);
                }
                // Builds of the same app pass the identity check alike, so the first one
                // would be installed silently (Bitwarden bit- and oss-).
                var ambiguity = asset_ambiguity(release, release_source.asset_pattern, get_system_arch());
                if (ambiguity != null) {
                    record_failed(record, ambiguity);
                    log_update_event(record, "FAILED", ambiguity);
                    return new UpdateResult(record, UpdateStatus.FAILED, ambiguity, latest);
                }

                // Try candidates up to MAX_ASSET_VERIFY_DEPTH, verifying identity
                int depth = int.min(candidates.size, MAX_ASSET_VERIFY_DEPTH);
                string? last_mismatch_msg = null;
                for (int ci = 0; ci < depth; ci++) {
                    var asset = candidates[ci];
                    record_downloading(record);
                    var download = download_release_asset(record, asset, cancellable);
                    record_installing(record);
                    try {
                        var verify_error = verify_appimage_identity(download.file_path, record);
                        if (verify_error != null) {
                            last_mismatch_msg = verify_error;
                            warning("Identity verification failed for %s candidate #%d (%s): %s",
                                record.name, ci + 1, asset.name, verify_error);
                            log_update_event(record, "VERIFY_FAIL", "candidate #%d (%s): %s".printf(ci + 1, asset.name, verify_error));
                            continue;
                        }

                        // Verification passed - install
                        InstallationRecord? new_record = null;
                        try {
                            new_record = installer.upgrade(download.file_path, record);
                        } finally {
                            AppManager.Utils.FileUtils.remove_dir_recursive(download.temp_dir);
                        }

                        // Store the release tag and version for version-less apps
                        if (new_record != null) {
                            if (release.tag_name != null) {
                                new_record.last_release_tag = release.tag_name;
                                // Match the candidate probe compares against.
                                new_record.last_release_asset = selected_fingerprint;
                            }
                            // Store version from release API if installer didn't detect a meaningful one
                            if ((new_record.version == null || new_record.version.strip() == "" || VersionUtils.sanitize(new_record.version) == null) &&
                                release.version != null && release.version.strip() != "") {
                                new_record.version = release.version;
                            }
                            // Use registry.update() to guard against file monitor
                            // triggering registry.reload() after register()
                            registry.update(new_record, false);
                        }

                        var display_version = release.tag_name ?? asset.name;
                        record_succeeded(record);
                        log_update_event(record, "UPDATED", "updated to %s".printf(display_version));
                        return new UpdateResult(new_record ?? record, UpdateStatus.UPDATED, _("Updated to %s").printf(display_version), release.version ?? display_version);
                    } finally {
                        // Clean up download temp dir if still present (not cleaned by upgrade path)
                        if (FileUtils.test(download.temp_dir, FileTest.IS_DIR)) {
                            AppManager.Utils.FileUtils.remove_dir_recursive(download.temp_dir);
                        }
                    }
                }

                // All candidates failed identity verification
                record_failed(record, last_mismatch_msg ?? _("App identity mismatch"));
                log_update_event(record, "FAILED", "identity mismatch after %d candidate(s)".printf(depth));
                return new UpdateResult(record, UpdateStatus.FAILED, last_mismatch_msg ?? _("App identity mismatch"), latest, UpdateSkipReason.APP_IDENTITY_MISMATCH);
            } catch (UpdateSourceError e) {
                record_skipped(record, UpdateSkipReason.API_UNAVAILABLE);
                log_update_event(record, "SKIP", e.message);
                return new UpdateResult(record, UpdateStatus.SKIPPED, e.message, null, UpdateSkipReason.API_UNAVAILABLE);
            } catch (Error e) {
                if (e is IOError.CANCELLED) {
                    return update_cancelled(record);
                }
                warning("Failed to update %s: %s", record.name, e.message);
                record_failed(record, e.message);
                log_update_event(record, "FAILED", e.message);
                return new UpdateResult(record, UpdateStatus.FAILED, e.message);
            }
        }

        // Reported like a failure so the UI settles the app (it stays pending),
        // but logged as a cancellation, not an error.
        private UpdateResult update_cancelled(InstallationRecord record) {
            string message = _("Update cancelled");
            record_failed(record, message);
            log_update_event(record, "CANCELLED", message);
            return new UpdateResult(record, UpdateStatus.FAILED, message);
        }
        // ─────────────────────────────────────────────────────────────────────
        // Direct URL Updates (Last-Modified + Content-Length based)
        // Note: ETag is unreliable for mirror-based CDNs (each mirror generates different ETags)
        // Last-Modified and Content-Length are consistent across mirrors
        // ─────────────────────────────────────────────────────────────────────

        /**
         * Build a fingerprint from Last-Modified and Content-Length headers.
         * This is more reliable than ETag for mirror-based CDNs.
         */
        private string? build_direct_fingerprint(Soup.Message message) {
            var last_modified = message.response_headers.get_one("Last-Modified");
            var content_length = message.response_headers.get_content_length();
            
            if (last_modified != null && last_modified.strip() != "") {
                if (content_length > 0) {
                    return "%s|%lld".printf(last_modified.strip(), content_length);
                }
                return last_modified.strip();
            }
            
            // Fallback: just content length
            if (content_length > 0) {
                return "size:%lld".printf(content_length);
            }
            
            return null;
        }

        /**
         * Extract the stored fingerprint from record
         */
        private string? get_stored_fingerprint(InstallationRecord record) {
            if (record.last_modified != null && record.last_modified.strip() != "") {
                if (record.content_length > 0) {
                    return "%s|%lld".printf(record.last_modified.strip(), record.content_length);
                }
                return record.last_modified.strip();
            }
            
            // Fallback: just content length
            if (record.content_length > 0) {
                return "size:%lld".printf(record.content_length);
            }
            
            return null;
        }

        /**
         * Store fingerprint components from HTTP headers into the record
         */
        private void store_fingerprint(InstallationRecord record, Soup.Message message) {
            var last_modified = message.response_headers.get_one("Last-Modified");
            record.last_modified = (last_modified != null && last_modified.strip() != "") ? last_modified.strip() : null;
            record.content_length = message.response_headers.get_content_length();
        }

        // No baseline yet (issue #234): a server file that differs from the installed
        // AppImage is newer. Same-size files are compared by two Range slices: the
        // payload start (SquashFS build time) and the tail (DwarFS metadata).
        // Extracted installs have no file to compare.
        private bool direct_file_differs(InstallationRecord record, string url, Soup.Message head,
                                         GLib.Cancellable? cancellable) throws Error {
            var remote_size = head.response_headers.get_content_length();
            if (remote_size <= 0 || record.installed_path == null) return false;
            int64 size;
            try {
                var info = File.new_for_path(record.installed_path).query_info(
                    "standard::type,standard::size", FileQueryInfoFlags.NONE);
                if (info.get_file_type() != FileType.REGULAR) return false;
                size = info.get_size();
            } catch (Error e) {
                return false;
            }
            if (size != remote_size) return true;

            var payload = AppImageAssets.get_payload_offset(record.installed_path);
            if (payload < 0 || payload >= size) payload = 0;
            foreach (var start in new int64[] { payload, int64.max(0, size - DIRECT_SLICE_SIZE) }) {
                var length = (int) int64.min(DIRECT_SLICE_SIZE, size - start);
                var remote = fetch_direct_range(url, start, length, cancellable);
                // No Range support: keep the baseline rule.
                if (remote == null) return false;
                var local = new uint8[length];
                size_t read;
                var stream = File.new_for_path(record.installed_path).read(cancellable);
                stream.seek(start, SeekType.SET, cancellable);
                stream.read_all(local, out read, cancellable);
                stream.close(cancellable);
                if (read != length || Memory.cmp(local, remote, length) != 0) return true;
            }
            return false;
        }

        // Returns null when the server ignores Range. Closing the stream early ends
        // the transfer (HTTP/1 drops the connection, HTTP/2 resets the stream).
        private uint8[]? fetch_direct_range(string url, int64 start, int length,
                                            GLib.Cancellable? cancellable) throws Error {
            var message = new Soup.Message("GET", url);
            message.request_headers.set_range(start, start + length - 1);
            // Ranges count encoded bytes, so ask for the file as stored.
            message.request_headers.replace("Accept-Encoding", "identity");
            message.request_headers.replace("User-Agent", user_agent);
            var input = session.send(message, cancellable);
            try {
                var status = message.get_status();
                if (status < 200 || status >= 300) {
                    throw new GLib.IOError.FAILED("Range request failed (%u)".printf(status));
                }
                int64 first = -1, last = -1, total;
                if (status != Soup.Status.PARTIAL_CONTENT
                    || !message.response_headers.get_content_range(out first, out last, out total)
                    || first != start || last != start + length - 1) {
                    return null;
                }
                var data = new uint8[length];
                size_t read;
                input.read_all(data, out read, cancellable);
                if (read != length) throw new GLib.IOError.FAILED("Range response was truncated");
                return data;
            } finally {
                try {
                    input.close(null);
                } catch (Error e) {
                    debug("Closing range response failed: %s", e.message);
                }
            }
        }

        private UpdateProbeResult probe_direct(InstallationRecord record, DirectUrlSource source, GLib.Cancellable? cancellable) {
            try {
                var message = send_head(source.url, cancellable);
                var current_fingerprint = build_direct_fingerprint(message);
                
                if (current_fingerprint == null) {
                    return new UpdateProbeResult(record, false, null, UpdateSkipReason.NO_TRACKING_HEADERS, _("Server does not provide change tracking headers"));
                }

                var stored_fingerprint = get_stored_fingerprint(record);
                if (stored_fingerprint == null) {
                    if (direct_file_differs(record, source.url, message, cancellable)) {
                        return new UpdateProbeResult(record, true, current_fingerprint) { version_is_release = false };
                    }
                    // First time: record baseline
                    store_fingerprint(record, message);
                    registry.persist(false);
                    return new UpdateProbeResult(record, false, current_fingerprint, UpdateSkipReason.ALREADY_CURRENT, _("Baseline recorded"));
                }

                if (stored_fingerprint == current_fingerprint) {
                    return new UpdateProbeResult(record, false, current_fingerprint, UpdateSkipReason.ALREADY_CURRENT, _("Already up to date"));
                }

                return new UpdateProbeResult(record, true, current_fingerprint) { version_is_release = false };
            } catch (Error e) {
                if (!(e is IOError.CANCELLED)) {
                    warning("Failed to check direct update for %s: %s", record.name, e.message);
                }
                return new UpdateProbeResult(record, false, null, UpdateSkipReason.API_UNAVAILABLE, e.message);
            }
        }

        private UpdateResult update_direct(InstallationRecord record, DirectUrlSource source, GLib.Cancellable? cancellable) {
            try {
                var message = send_head(source.url, cancellable);
                var current_fingerprint = build_direct_fingerprint(message);
                
                if (current_fingerprint == null) {
                    record_skipped(record, UpdateSkipReason.NO_TRACKING_HEADERS);
                    log_update_event(record, "SKIP", "direct url missing tracking headers");
                    return new UpdateResult(record, UpdateStatus.SKIPPED, _("Server does not provide change tracking headers"), null, UpdateSkipReason.NO_TRACKING_HEADERS);
                }

                var stored_fingerprint = get_stored_fingerprint(record);
                if (stored_fingerprint == null && !direct_file_differs(record, source.url, message, cancellable)) {
                    // Same rule as probe_direct, so a check and an update agree.
                    store_fingerprint(record, message);
                    registry.persist(false);
                    record_skipped(record, UpdateSkipReason.ALREADY_CURRENT);
                    log_update_event(record, "SKIP", "baseline recorded");
                    return new UpdateResult(record, UpdateStatus.SKIPPED, _("Already up to date"), current_fingerprint, UpdateSkipReason.ALREADY_CURRENT);
                }
                if (stored_fingerprint != null && stored_fingerprint == current_fingerprint) {
                    record_skipped(record, UpdateSkipReason.ALREADY_CURRENT);
                    log_update_event(record, "SKIP", "fingerprint unchanged");
                    return new UpdateResult(record, UpdateStatus.SKIPPED, _("Already up to date"), current_fingerprint, UpdateSkipReason.ALREADY_CURRENT);
                }

                record_downloading(record);

                var download = download_file(record, source.url, cancellable);
                InstallationRecord? new_record = null;
                try {
                    // The server still has the installed build (issue #234): keep it as the baseline.
                    if (Utils.FileUtils.compute_checksum(download.file_path) == record.source_checksum) {
                        store_fingerprint(record, message);
                        registry.persist(false);
                        record_skipped(record, UpdateSkipReason.ALREADY_CURRENT);
                        log_update_event(record, "SKIP", "download matches installed file");
                        return new UpdateResult(record, UpdateStatus.SKIPPED, _("Already up to date"), current_fingerprint, UpdateSkipReason.ALREADY_CURRENT);
                    }
                    record_installing(record);
                    // Verify identity before installing
                    var verify_error = verify_appimage_identity(download.file_path, record);
                    if (verify_error != null) {
                        warning("Identity verification failed for %s (direct URL): %s", record.name, verify_error);
                        log_update_event(record, "VERIFY_FAIL", verify_error);
                        record_failed(record, verify_error);
                        return new UpdateResult(record, UpdateStatus.FAILED, verify_error, current_fingerprint, UpdateSkipReason.APP_IDENTITY_MISMATCH);
                    }

                    new_record = installer.upgrade(download.file_path, record);
                } finally {
                    AppManager.Utils.FileUtils.remove_dir_recursive(download.temp_dir);
                }

                // Store the new fingerprint on the new record (upgrade returns a new record)
                if (new_record != null) {
                    store_fingerprint(new_record, message);
                    // Use registry.update() to guard against file monitor
                    // triggering registry.reload() after register()
                    registry.update(new_record, false);
                } else {
                    registry.persist();
                }
                record_succeeded(record);
                log_update_event(record, "UPDATED", "direct url fingerprint=%s".printf(current_fingerprint));
                return new UpdateResult(new_record ?? record, UpdateStatus.UPDATED, _("Updated"), current_fingerprint);
            } catch (Error e) {
                if (e is IOError.CANCELLED) {
                    return update_cancelled(record);
                }
                warning("Failed to update %s via direct URL: %s", record.name, e.message);
                record_failed(record, e.message);
                log_update_event(record, "FAILED", e.message);
                return new UpdateResult(record, UpdateStatus.FAILED, e.message);
            }
        }

        // ─────────────────────────────────────────────────────────────────────
        // Asset Selection
        // ─────────────────────────────────────────────────────────────────────

        /**
         * Select the best AppImage asset for the current system.
         * Priority:
         *   1. AppImage with explicit system architecture match
         *   2. AppImage with no architecture (assumes x86_64 default)
         *   3. Single AppImage (if only one exists)
         */
        private static ReleaseAsset? select_appimage_asset(ArrayList<ReleaseAsset> assets) {
            int top;
            var ranked = select_appimage_assets(assets, get_system_arch(), out top);
            return ranked.size > 0 ? ranked[0] : null;
        }

        /**
         * Select AppImage assets for the current system, ranked by preference.
         * Returns a list of candidates so the update flow can try alternatives
         * if the top candidate fails identity verification (e.g., mono-repo).
         * Priority:
         *   1. AppImage with explicit system architecture match
         *   2. AppImage with no architecture (assumes x86_64 default)
         *   3. Remaining AppImages
         * `top` counts the candidates in the first group that has any (0 for wrong-arch only).
         */
        internal static ArrayList<ReleaseAsset> select_appimage_assets(ArrayList<ReleaseAsset> assets, string arch, out int top) {
            var arch_matches = new ArrayList<ReleaseAsset>();
            var no_arch_assets = new ArrayList<ReleaseAsset>();
            var others = new ArrayList<ReleaseAsset>();

            foreach (var asset in assets) {
                // ascii_down: down() follows the locale, Turkish maps I to dotless i (issue #250).
                var name_lower = asset.name.ascii_down();
                
                // Check both asset name and URL for .appimage extension
                if (!name_lower.has_suffix(".appimage") && !asset.download_url.ascii_down().has_suffix(".appimage")) {
                    continue;
                }
                
                // Check explicit architecture match (against both name and URL)
                if (matches_arch(asset.name, arch) || matches_arch(asset.download_url, arch)) {
                    arch_matches.add(asset);
                } else if (!has_any_arch_in_name(asset.name)) {
                    // No architecture in filename (common for x86_64 default)
                    no_arch_assets.add(asset);
                } else {
                    others.add(asset);
                }
            }

            var ranked = new ArrayList<ReleaseAsset>();

            // Architecture matches first
            ranked.add_all(arch_matches);

            // On x86_64, no-arch assets next (many projects assume x86_64 is default)
            if (arch == "x86_64") {
                ranked.add_all(no_arch_assets);
            }

            // Only include wrong-arch assets as last resort when no better candidates exist
            if (ranked.size == 0) {
                ranked.add_all(others);
            }

            // Wrong-architecture fallbacks fail the identity check anyway; they are never "several builds".
            top = arch_matches.size > 0 ? arch_matches.size : arch == "x86_64" ? no_arch_assets.size : 0;
            return ranked;
        }

        /** Names the AppImages when more than one is the best match for this architecture. */
        internal static string? asset_ambiguity(ReleaseInfo release, string? pattern, string arch) {
            int top;
            var ranked = select_appimage_assets(release.assets, arch, out top);
            if (top < 2) return null;
            string[] names = {};
            for (int i = 0; i < top; i++) names += ranked[i].name;
            var listed = string.joinv(", ", names);
            if (pattern != null) {
                return _("The asset pattern %s matches %d AppImages in release %s: %s").printf(pattern, top, release.tag_name ?? "", listed);
            }
            return _("Release %s has %d AppImages for %s: %s. Enter an asset pattern in App Updates.").printf(release.tag_name ?? "", top, arch, listed);
        }

        private static string missing_asset_message(ReleaseSource source, ReleaseInfo release) {
            if (source.tag_pattern != null && source.asset_pattern != null) {
                return _("Release %s has no AppImage matching %s").printf(release.tag_name ?? "", source.asset_pattern);
            }
            if (source.tag_pattern != null) {
                return _("Release %s has no AppImage").printf(release.tag_name ?? "");
            }
            if (source.asset_pattern != null) {
                return _("No AppImage in the recent releases matches the asset pattern %s").printf(source.asset_pattern);
            }
            return _("No matching AppImage found for %s").printf(get_system_arch());
        }
        
        /**
         * Check if an asset name contains any known architecture string.
         */
        private static bool has_any_arch_in_name(string asset_name) {
            var name_lower = asset_name.down();
            // All known arch patterns
            string[] all_archs = {
                "x86_64", "x86-64", "amd64", "x64",
                "aarch64", "arm64",
                "armv7l", "armhf", "arm32",
                "i686", "i386", "ia32"
            };
            foreach (var arch in all_archs) {
                if (name_lower.contains(arch)) {
                    return true;
                }
            }
            return false;
        }

        // ─────────────────────────────────────────────────────────────────────
        // AppImage Identity Verification
        // ─────────────────────────────────────────────────────────────────────

        /**
         * Verify that a downloaded AppImage is a valid AppImage for the correct
         * architecture and belongs to the same application as the installed one.
         *
         * Extracts the .desktop entry from the AppImage and compares the Name=
         * field against the registered app name.
         *
         * @param file_path Path to the downloaded AppImage file
         * @param record The installation record of the currently installed app
         * @return null if verification passed, or an error message if it failed
         */
        internal static string? verify_appimage_identity(string file_path, InstallationRecord record) {
            // 1. Check it's actually a valid AppImage (ELF + AI magic)
            var format = AppImageAssets.detect_format(file_path);
            if (format == AppImageFormat.UNKNOWN) {
                return _("Downloaded file is not a valid AppImage");
            }

            // 2. Check architecture compatibility
            AppImageMetadata metadata;
            try {
                metadata = new AppImageMetadata(File.new_for_path(file_path));
            } catch (Error e) {
                return _("Downloaded file is not a valid AppImage");
            }
            if (!metadata.is_architecture_compatible()) {
                return _("AppImage architecture “%s” is incompatible with this system").printf(metadata.architecture ?? "unknown");
            }

            // 3. Extract .desktop and compare Name=
            string? desktop_name = null;
            string temp_dir;
            try {
                temp_dir = AppManager.Utils.FileUtils.create_temp_dir("appmgr-verify-");
            } catch (Error e) {
                warning("Failed to create temp dir for identity verification: %s", e.message);
                // Non-fatal: skip verification if we can't create temp dir
                return null;
            }
            try {
                var desktop_path = AppImageAssets.extract_desktop_entry(file_path, temp_dir);
                var entry = new DesktopEntry(desktop_path);
                desktop_name = entry.name;
            } catch (Error e) {
                debug("Failed to extract .desktop for identity check: %s", e.message);
                // If we can't extract the desktop entry, skip identity check
                // (some AppImages may have unusual structures)
                return null;
            } finally {
                AppManager.Utils.FileUtils.remove_dir_recursive(temp_dir);
            }

            if (desktop_name == null || desktop_name.strip() == "") {
                // No Name= in .desktop - skip identity check
                return null;
            }

            var record_name = record.name;
            if (record_name == null || record_name.strip() == "") {
                // No registered name to compare against
                return null;
            }

            if (normalize_app_name(desktop_name) == normalize_app_name(record_name)) {
                return null; // Match - verification passed
            }

            // A custom name replaces record.name; the bundled one stays in original_name.
            // Secondary copies carry a " N" suffix there that the candidate's bundled
            // .desktop Name won't have - compare against the base name instead.
            var bundled_name = record.original_name ?? record_name;
            if (record.copy_index >= 2) {
                bundled_name = InstallationRegistry.base_name_of(bundled_name);
            }
            if (normalize_app_name(desktop_name) == normalize_app_name(bundled_name)) {
                return null;
            }

            return _("App identity mismatch: expected “%s” but got “%s”").printf(bundled_name, desktop_name.strip());
        }

        /**
         * Normalize an application name for comparison.
         * Strips whitespace, converts to lowercase, removes common punctuation.
         */
        internal static string normalize_app_name(string name) {
            var lower = name.strip().down();
            var builder = new StringBuilder();
            for (int i = 0; i < lower.length; i++) {
                char c = lower[i];
                if (c.isalnum()) {
                    builder.append_c(c);
                }
            }
            return builder.str;
        }

        // ─────────────────────────────────────────────────────────────────────
        // Release Fetching
        // ─────────────────────────────────────────────────────────────────────

        internal ReleaseInfo? fetch_latest_release(ReleaseSource source, GLib.Cancellable? cancellable, bool include_prerelease = false) throws Error {
            if (source is GithubSource) {
                return fetch_github_release(source as GithubSource, cancellable, include_prerelease);
            }
            if (source is GitlabSource) {
                return fetch_gitlab_release(source as GitlabSource, cancellable);
            }
            return null;
        }

        private Json.Node? fetch_json(string url, string accept_header, GLib.Cancellable? cancellable) throws Error {
            var message = new Soup.Message("GET", url);
            message.request_headers.replace("Accept", accept_header);
            message.request_headers.replace("User-Agent", user_agent);
            apply_github_auth(message);
            
            var bytes = session.send_and_read(message, cancellable);
            var status = message.get_status();
            check_github_response(message);
            if (status < 200 || status >= 300) {
                throw new GLib.IOError.FAILED("API error (%u)".printf(status));
            }

            var parser = new Json.Parser();
            parser.load_from_stream(new MemoryInputStream.from_bytes(bytes), cancellable);
            return parser.steal_root();
        }

        private void check_github_response(Soup.Message message) throws Error {
            if (message.get_uri().get_host() != "api.github.com") return;
            var status = message.get_status();
            if (status == 401) {
                throw new GLib.IOError.FAILED(_("GitHub authentication failed (401). Check your token in Preferences → GitHub."));
            }
            if (status == 403) {
                var remaining = message.response_headers.get_one("X-RateLimit-Remaining");
                if (remaining != null && remaining == "0") {
                    throw new GLib.IOError.FAILED(_("GitHub API rate limit exceeded. Add a token in Preferences → GitHub to increase your limit."));
                }
                throw new GLib.IOError.FAILED(_("GitHub access forbidden (403). Your token may lack the required permissions."));
            }
            if (status == 404) {
                throw new GLib.IOError.FAILED(_("GitHub repository or release asset not found (404). Check the address and your token’s repository access."));
            }
        }

        internal static ReleaseInfo? find_release_with_appimage(Json.Array array, ParseReleaseFunc parser, bool include_prerelease = false,
                                                                string? tag_pattern = null) throws Error {
            ReleaseInfo? fallback = null;
            for (uint i = 0; i < array.get_length(); i++) {
                var node = array.get_element(i);
                if (node.get_node_type() != Json.NodeType.OBJECT) continue;
                
                var release = parser(node.get_object());
                if (release == null) continue;
                
                // Skip pre-releases unless opted in
                if (release.prerelease && !include_prerelease) continue;

                // The channel's newest release counts even without a matching AppImage,
                // so renamed files are reported instead of an older build looking current.
                if (tag_pattern != null) {
                    if (release.tag_name != null && pattern_matches_zsync(tag_pattern, release.tag_name)) return release;
                    continue;
                }
                
                if (fallback == null) fallback = release;
                if (select_appimage_asset(release.assets) != null) return release;
            }
            if (tag_pattern != null) {
                throw new IOError.NOT_FOUND(_("No recent release has a tag matching %s").printf(tag_pattern));
            }
            return fallback;
        }

        internal delegate ReleaseInfo? ParseReleaseFunc(Json.Object obj);

        private ReleaseInfo? fetch_github_release(GithubSource source, GLib.Cancellable? cancellable, bool include_prerelease = false) throws Error {
            if (source.release_tag != null && source.release_tag != "latest") {
                var root = fetch_json("https://api.github.com/repos/%s/%s/releases/tags/%s".printf(
                    source.owner, source.repo, Uri.escape_string(source.release_tag, null, false)),
                    "application/vnd.github+json", cancellable);
                if (root == null || root.get_node_type() != Json.NodeType.OBJECT) return null;
                return parse_github_release(root.get_object(), source.asset_pattern);
            }
            if (source.release_tag == "latest" && !include_prerelease) {
                var root = fetch_json("https://api.github.com/repos/%s/%s/releases/latest".printf(source.owner, source.repo),
                    "application/vnd.github+json", cancellable);
                if (root == null || root.get_node_type() != Json.NodeType.OBJECT) return null;
                return parse_github_release(root.get_object(), source.asset_pattern);
            }
            var root = fetch_json(source.releases_api_url(), "application/vnd.github+json", cancellable);
            if (root == null || root.get_node_type() != Json.NodeType.ARRAY) return null;
            return find_release_with_appimage(root.get_array(),
                (obj) => parse_github_release(obj, source.asset_pattern), include_prerelease, source.tag_pattern);
        }

        private ReleaseInfo? parse_github_release(Json.Object obj, string? asset_pattern = null) {
            string? tag = obj.has_member("tag_name") ? obj.get_string_member("tag_name") : null;
            bool is_prerelease = obj.has_member("prerelease") ? obj.get_boolean_member("prerelease") : false;
            bool is_draft = obj.has_member("draft") ? obj.get_boolean_member("draft") : false;
            
            // Always skip drafts
            if (is_draft) return null;
            
            var assets = new ArrayList<ReleaseAsset>();
            
            if (obj.has_member("assets")) {
                var arr = obj.get_array_member("assets");
                for (uint i = 0; i < arr.get_length(); i++) {
                    var node = arr.get_element(i);
                    if (node.get_node_type() != Json.NodeType.OBJECT) continue;
                    
                    var asset_obj = node.get_object();
                    if (!asset_obj.has_member("name") || !asset_obj.has_member("browser_download_url")) continue;
                    var name = asset_obj.get_string_member("name");
                    if (asset_pattern != null && !pattern_matches_zsync(asset_pattern, name)) continue;
                    string? api_url = asset_obj.has_member("url") ? asset_obj.get_string_member("url") : null;
                    if (api_url != null && !is_github_asset_url(api_url)) {
                        continue;
                    }
                    
                    assets.add(new ReleaseAsset(
                        name,
                        asset_obj.get_string_member("browser_download_url"), api_url,
                        github_asset_fingerprint(asset_obj, name)
                    ));
                }
            }

            return new ReleaseInfo(tag, VersionUtils.sanitize(tag), is_prerelease, assets);
        }

        private static string? optional_string_member(Json.Object obj, string key) {
            if (!obj.has_member(key)) return null;
            var node = obj.get_member(key);
            if (node == null || node.get_node_type() != Json.NodeType.VALUE
                || node.get_value_type() != typeof(string)) return null;
            return node.get_string();
        }

        private static bool optional_int_member(Json.Object obj, string key, out int64 value) {
            value = 0;
            if (!obj.has_member(key)) return false;
            var node = obj.get_member(key);
            if (node == null || node.get_node_type() != Json.NodeType.VALUE
                || node.get_value_type() != typeof(int64)) return false;
            value = node.get_int();
            return true;
        }

        private static string github_asset_fingerprint(Json.Object asset_obj, string name) {
            var parts = new StringBuilder(name);
            int64 id;
            if (optional_int_member(asset_obj, "id", out id)) {
                parts.append_printf("|id=%lld", id);
            }
            int64 size;
            if (optional_int_member(asset_obj, "size", out size)) {
                parts.append_printf("|size=%lld", size);
            }
            var updated_at = optional_string_member(asset_obj, "updated_at");
            if (updated_at != null && updated_at.strip() != "") {
                parts.append("|updated=").append(updated_at.strip());
            }
            var digest = optional_string_member(asset_obj, "digest");
            if (digest != null && digest.strip() != "") {
                parts.append("|digest=").append(digest.strip());
            }
            return parts.str;
        }

        private static string release_asset_fingerprint(ReleaseAsset? asset) {
            if (asset == null) return "";
            if (asset.fingerprint != null && asset.fingerprint.strip() != "") return asset.fingerprint;
            return asset.name;
        }

        private ReleaseInfo? fetch_gitlab_release(GitlabSource source, GLib.Cancellable? cancellable) throws Error {
            var root = fetch_json(source.releases_api_url(), "application/json", cancellable);
            if (root == null) return null;
            
            if (root.get_node_type() == Json.NodeType.ARRAY) {
                return find_release_with_appimage(root.get_array(), (obj) => parse_gitlab_release(obj, source.asset_pattern), true,
                                                  source.tag_pattern);
            } else if (root.get_node_type() == Json.NodeType.OBJECT) {
                return parse_gitlab_release(root.get_object(), source.asset_pattern);
            }
            return null;
        }

        private ReleaseInfo? parse_gitlab_release(Json.Object obj, string? asset_pattern = null) {
            string? tag = obj.has_member("tag_name") ? obj.get_string_member("tag_name") : null;
            string? name = obj.has_member("name") ? obj.get_string_member("name") : null;
            var assets = new ArrayList<ReleaseAsset>();

            if (obj.has_member("assets")) {
                var assets_obj = obj.get_object_member("assets");
                if (assets_obj.has_member("links")) {
                    var links = assets_obj.get_array_member("links");
                    for (uint i = 0; i < links.get_length(); i++) {
                        var node = links.get_element(i);
                        if (node.get_node_type() != Json.NodeType.OBJECT) continue;
                        
                        var link = node.get_object();
                        string? download_url = null;
                        string? asset_name = null;
                        
                        if (link.has_member("direct_asset_url")) {
                            download_url = link.get_string_member("direct_asset_url");
                        } else if (link.has_member("url")) {
                            download_url = link.get_string_member("url");
                        }
                        
                        if (link.has_member("name")) {
                            asset_name = link.get_string_member("name");
                        }
                        
                        if (download_url != null && download_url.strip() != "") {
                            // Use link name or derive from URL
                            var final_name = asset_name ?? derive_filename(download_url);
                            if (asset_pattern != null && !pattern_matches_zsync(asset_pattern, final_name)) continue;
                            assets.add(new ReleaseAsset(final_name, download_url));
                        }
                    }
                }
            }

            return new ReleaseInfo(tag ?? name, VersionUtils.sanitize(tag ?? name), false, assets);
        }

        // ─────────────────────────────────────────────────────────────────────
        // Utilities
        // ─────────────────────────────────────────────────────────────────────

        private static string[] tokenize_path(string path) {
            var parts = new ArrayList<string>();
            foreach (var segment in path.split("/")) {
                if (segment != null && segment.strip() != "") {
                    parts.add(segment);
                }
            }
            return parts.to_array();
        }

        private static string derive_filename(string url) {
            try {
                var uri = GLib.Uri.parse(url, GLib.UriFlags.NONE);
                var path = uri.get_path();
                if (path != null && path.length > 0) {
                    var basename = Path.get_basename(path);
                    var decoded = GLib.Uri.unescape_string(basename);
                    if (decoded != null && decoded.strip() != "") {
                        return decoded;
                    }
                    if (basename != null && basename.strip() != "") {
                        return basename;
                    }
                }
            } catch (Error e) {
                // ignore
            }
            return "update.AppImage";
        }

        private static int compare_versions(string? left, string? right) {
            return VersionUtils.compare(left, right);
        }

        // Normalize a version string for zsync equality comparison. Keeps "-N"
        // (pkgforge rebuild index) so bumps count as real updates, but strips
        // suffixes known to differ between .desktop X-AppImage-Version and the
        // git tag without a real change: "@<timestamp>" (pkgforge tag suffix),
        // "+<build-meta>" (SemVer, e.g. claude-desktop-debian), and leading v/V.
        // Channel tags like "continuous-nightly" are not versions and must not match.
        private static string? normalize_zsync_version(string? value) {
            if (value == null) return null;
            if (VersionUtils.sanitize(value) == null) return null;
            var v = value.strip();
            if (v.length == 0) return null;
            int at_pos = v.index_of("@");
            if (at_pos >= 0) v = v.substring(0, at_pos);
            int plus_pos = v.index_of("+");
            if (plus_pos >= 0) v = v.substring(0, plus_pos);
            if (v.has_prefix("v") || v.has_prefix("V")) v = v.substring(1);
            v = v.strip();
            return v.length > 0 ? v : null;
        }

        internal static bool is_github_asset_url(string url) {
            try {
                var uri = Uri.parse(url, UriFlags.NONE);
                if (uri.get_scheme() != "https" || uri.get_host() != "api.github.com" ||
                    (uri.get_port() != -1 && uri.get_port() != 443) || uri.get_userinfo() != null) return false;
                var parts = tokenize_path(uri.get_path());
                if (parts.length != 6 || parts[0] != "repos" || parts[3] != "releases" || parts[4] != "assets") return false;
                for (int i = 0; i < parts[5].length; i++) {
                    if (!parts[5][i].isdigit()) return false;
                }
                return true;
            } catch (Error e) {
                return false;
            }
        }

        internal DownloadArtifact download_release_asset(InstallationRecord record, ReleaseAsset asset,
                                                         GLib.Cancellable? cancellable) throws Error {
            var url = asset.download_url;
            if (asset.api_url != null && get_github_token() != null) url = asset.api_url;
            return download_file(record, url, cancellable, asset.name);
        }

        private DownloadArtifact download_file(InstallationRecord record, string url, GLib.Cancellable? cancellable,
                                               string? filename = null) throws Error {
            var temp_dir = AppManager.Utils.FileUtils.create_temp_dir("appmgr-update-");
            var target_name = filename != null ? Path.get_basename(filename) : derive_filename(url);
            if (target_name == "" || target_name == "." || target_name == ".." || target_name == "/") target_name = "update.AppImage";
            var dest_path = Path.build_filename(temp_dir, target_name);

            try {
                var message = new Soup.Message("GET", url);
                message.request_headers.replace("Accept", "application/octet-stream");
                message.request_headers.replace("User-Agent", user_agent);
                apply_github_auth(message);
                
                var input = session.send(message, cancellable);
                var status = message.get_status();
                check_github_response(message);
                if (status < 200 || status >= 300) {
                    throw new GLib.IOError.FAILED("Download failed (%u)".printf(status));
                }

                var output = File.new_for_path(dest_path).replace(null, false, FileCreateFlags.REPLACE_DESTINATION, cancellable);
                var total = message.response_headers.get_content_length();
                int64 received = 0;
                int64 last_emit = 0;
                uint8[] buffer = new uint8[64 * 1024];
                ssize_t read;
                while ((read = input.read(buffer, cancellable)) > 0) {
                    output.write(buffer[0:read], cancellable);
                    received += read;
                    // Throttled: listeners marshal every emission to the main loop.
                    var now = GLib.get_monotonic_time();
                    if (now - last_emit >= PROGRESS_INTERVAL_US) {
                        last_emit = now;
                        record_download_progress(record, received, total);
                    }
                }
                output.close(cancellable);
                input.close(cancellable);
                
                return new DownloadArtifact(temp_dir, dest_path);
            } catch (Error e) {
                AppManager.Utils.FileUtils.remove_dir_recursive(temp_dir);
                throw e;
            }
        }

        private Soup.Message send_head(string url, GLib.Cancellable? cancellable) throws Error {
            var message = new Soup.Message("HEAD", url);
            message.request_headers.replace("User-Agent", user_agent);
            apply_github_auth(message);
            session.send_and_read(message, cancellable);
            var status = message.get_status();
            if (status < 200 || status >= 300) {
                throw new GLib.IOError.FAILED("HEAD request failed (%u)".printf(status));
            }
            return message;
        }

        private void log_update_event(InstallationRecord record, string status, string detail) {
            UpdateLog.append("[%s] %s: %s".printf(status, record.name, detail));
        }

        // ─────────────────────────────────────────────────────────────────────
        // Zsync Updates
        // ─────────────────────────────────────────────────────────────────────

        /**
         * Information extracted from a zsync file header.
         */
        private class ZsyncFileInfo : Object {
            public string? filename { get; set; }
            public string? url { get; set; }
            public string? version { get; set; }
            public string? sha1 { get; set; }

            public ZsyncFileInfo(Bytes bytes) throws IOError {
                Object();
                // The text header ends before the binary block checksums.
                var input = new DataInputStream(new MemoryInputStream.from_bytes(bytes));
                string? line;
                while ((line = input.read_line()) != null) {
                    var trimmed = line.strip();

                    // Empty line marks end of header
                    if (trimmed == "") {
                        break;
                    }

                    // Check for binary data (zsync header lines are ASCII)
                    bool has_binary = false;
                    for (int i = 0; i < trimmed.length && i < 20; i++) {
                        char c = trimmed[i];
                        if (c < 32 && c != '\t') {
                            has_binary = true;
                            break;
                        }
                    }
                    if (has_binary) {
                        break;
                    }

                    // Parse header fields
                    var colon_pos = trimmed.index_of(":");
                    if (colon_pos > 0) {
                        var key = trimmed.substring(0, colon_pos).strip().down();
                        var value = trimmed.substring(colon_pos + 1).strip();

                        if (key == "filename" && value != "") {
                            this.filename = value;
                        } else if (key == "url" && value != "") {
                            this.url = value;
                        } else if (key == "sha-1" && value != "") {
                            this.sha1 = value;
                        }
                    }
                }

                debug("zsync header parsed: filename=%s, version=%s, sha1=%s, url=%s",
                    this.filename ?? "(null)",
                    this.version ?? "(null)",
                    this.sha1 ?? "(null)",
                    this.url ?? "(null)");
            }
        }

        /**
         * Fetch and parse zsync file header to extract metadata.
         * Zsync files have a text header followed by binary data.
         * Header format:
         *   zsync: 0.6.2
         *   Filename: app-1.2.3-x86_64.AppImage
         *   MTime: ...
         *   URL: https://example.com/app-1.2.3-x86_64.AppImage
         *   ...
         *   <blank line>
         *   <binary data>
         */
        private ZsyncFileInfo fetch_zsync_file_info(string zsync_url, GLib.Cancellable? cancellable) throws Error {
            // Fetch just the first 2KB - zsync headers are typically < 1KB
            var message = new Soup.Message("GET", zsync_url);
            message.request_headers.replace("Range", "bytes=0-2047");
            message.request_headers.replace("User-Agent", user_agent);

            var bytes = session.send_and_read(message, cancellable);
            cancellable?.set_error_if_cancelled();
            var status = message.get_status();

            // Accept both 200 (full content) and 206 (partial content)
            if (status != 200 && status != 206) {
                throw new IOError.FAILED(_("HTTP error %u").printf(status));
            }

            return new ZsyncFileInfo(bytes);
        }

        /**
         * Check if zsync update is available for a record.
         * Compares the remote version from the release with the installed version.
         */
        private UpdateProbeResult probe_zsync(InstallationRecord record, UpdateSource source, GLib.Cancellable? cancellable) {
            if (!(source is ZsyncDirectSource)) {
                return new UpdateProbeResult(record, false, null, UpdateSkipReason.UNSUPPORTED_SOURCE, _("Unknown zsync source type"));
            }
            
            var zsync_source = source as ZsyncDirectSource;
            var remote_version = zsync_source.remote_version;
            var current_version = record.version;
            
            debug("probe_zsync[%s]: remote_version=%s, current_version=%s, zsync_url=%s",
                record.name ?? record.id,
                remote_version ?? "(null)",
                current_version ?? "(null)",
                zsync_source.zsync_url);
            
            // Fetch zsync file info (contains SHA-1 of the remote AppImage)
            ZsyncFileInfo zsync_info;
            try {
                zsync_info = fetch_zsync_file_info(zsync_source.zsync_url, cancellable);
            } catch (IOError.CANCELLED e) {
                return new UpdateProbeResult(record, false, null, UpdateSkipReason.CANCELLED);
            } catch (Error e) {
                warning("probe_zsync[%s]: failed to fetch zsync file info: %s", record.name ?? record.id, e.message);
                return new UpdateProbeResult(record, false, null, UpdateSkipReason.API_UNAVAILABLE, e.message);
            }

            // Resolve remote SHA-1 from zsync header (required for update checks)
            string? remote_sha1 = null;
            if (zsync_info.sha1 != null && zsync_info.sha1.strip() != "") {
                remote_sha1 = zsync_info.sha1.strip().down();
            }
            
            // SHA-1 is required - without it we cannot reliably determine update state
            if (remote_sha1 == null) {
                warning("probe_zsync[%s]: zsync header has no SHA-1, treating as malformed", record.name ?? record.id);
                return new UpdateProbeResult(record, false, null, null, _("Malformed zsync file (no checksum)"));
            }
            
            // SHA-1 is the source of truth for zsync: an unchanged file never warrants
            // an update, a changed file almost always does. Versions are only consulted
            // to suppress auto-repackaging rebuild churn (e.g. pkgforge) where SHA-1
            // flips but the upstream version is identical. Magnitude comparison is
            // intentionally avoided - upstreams like claude-desktop-debian publish the
            // packaging version and the upstream Claude version in different orderings
            // across the .desktop file and the git tag, so greater-than/less-than is
            // not meaningful.

            var sha1_changed = probe_zsync_sha1(record, remote_sha1);
            if (sha1_changed == null) {
                debug("probe_zsync[%s]: SHA-1 inconclusive, skipping to avoid false positive", record.name ?? record.id);
                return new UpdateProbeResult(record, false, null, null, _("Failed to compute local checksum"));
            }
            if (sha1_changed == false) {
                debug("probe_zsync[%s]: SHA-1 unchanged, skipping", record.name ?? record.id);
                return new UpdateProbeResult(record, false, remote_version, UpdateSkipReason.ALREADY_CURRENT, _("Already up to date"));
            }

            // SHA-1 differs. Only suppress if BOTH sides have a version AND they
            // normalize to the same string - a genuine no-op rebuild (same tag,
            // same X-AppImage-Version, just a new build artifact). Pkgforge "-N"
            // bumps are preserved by normalize_for_equality and therefore treated
            // as updates.
            if (remote_version != null && remote_version.strip() != "" &&
                current_version != null && current_version.strip() != "" &&
                current_version.strip() != remote_version.strip()) {
                var remote_norm = normalize_zsync_version(remote_version);
                var current_norm = normalize_zsync_version(current_version);
                if (remote_norm != null && current_norm != null &&
                    remote_norm == current_norm) {
                    debug("probe_zsync[%s]: SHA-1 differs but normalized versions match (%s), skipping as rebuild churn",
                        record.name ?? record.id, remote_norm);
                    return new UpdateProbeResult(record, false, remote_version, UpdateSkipReason.ALREADY_CURRENT, _("Already up to date"));
                }
            }

            debug("probe_zsync[%s]: SHA-1 changed and versions not equal, update available", record.name ?? record.id);
            return new UpdateProbeResult(record, true, remote_version ?? remote_sha1.substring(0, 8)) {
                version_is_release = remote_version != null && remote_version.strip() != ""
            };
        }

        /**
         * Check if remote SHA-1 differs from local.
         * Returns true if changed, false if same, null if inconclusive.
         */
        private bool? probe_zsync_sha1(InstallationRecord record, string remote_sha1) {
            var stored_sha1 = record.zsync_sha1;
            
            if (stored_sha1 != null && stored_sha1.strip() != "") {
                if (stored_sha1.strip().down() == remote_sha1) {
                    debug("probe_zsync[%s]: stored SHA-1 matches remote", record.name ?? record.id);
                    return false;
                }
                debug("probe_zsync[%s]: stored SHA-1 differs from remote", record.name ?? record.id);
                return true;
            }
            
            // No stored SHA-1: compute from local file.
            // Extracted installs point installed_path at the extracted directory
            // tree, not a single AppImage, so there is nothing to hash. The source
            // AppImage was consumed and deleted at install time, so a comparable
            // local hash cannot be recomputed here. Defer to the caller's version
            // comparison by reporting the SHA-1 as (potentially) changed rather
            // than failing on the directory (see issue #144).
            var installed_file = File.new_for_path(record.installed_path);
            if (installed_file.query_file_type(FileQueryInfoFlags.NONE) != FileType.REGULAR) {
                debug("probe_zsync[%s]: installed_path is not a regular file (extracted install), deferring to version comparison", record.name ?? record.id);
                return true;
            }
            debug("probe_zsync[%s]: no stored SHA-1, computing local file hash", record.name ?? record.id);
            try {
                var local_sha1 = Utils.FileUtils.compute_sha1(record.installed_path).down();
                debug("probe_zsync[%s]: local SHA-1=%s, remote SHA-1=%s", record.name ?? record.id, local_sha1, remote_sha1);
                
                if (local_sha1 == remote_sha1) {
                    // Store baseline for future checks
                    record.zsync_sha1 = remote_sha1;
                    registry.persist(false);
                    return false;
                }
                return true;
            } catch (Error e) {
                warning("probe_zsync[%s]: failed to compute local SHA-1: %s", record.name ?? record.id, e.message);
                return null;  // inconclusive
            }
        }

        /**
         * Perform a zsync delta update.
         * Uses a zsync client to download only changed blocks.
         */
        private UpdateResult update_zsync(InstallationRecord record, UpdateSource source, GLib.Cancellable? cancellable) {
            if (!(source is ZsyncDirectSource)) {
                record_skipped(record, UpdateSkipReason.UNSUPPORTED_SOURCE);
                return new UpdateResult(record, UpdateStatus.SKIPPED, _("Unknown zsync source"), null, UpdateSkipReason.UNSUPPORTED_SOURCE);
            }
            
            var zsync_source = source as ZsyncDirectSource;
            var zsync_url = zsync_source.zsync_url;
            
            // Fetch zsync file info (contains version and SHA-1)
            ZsyncFileInfo zsync_info;
            try {
                zsync_info = fetch_zsync_file_info(zsync_url, cancellable);
            } catch (IOError.CANCELLED e) {
                return update_cancelled(record);
            } catch (Error e) {
                // No update was confirmed. A failed install would stage one for retry.
                record_skipped(record, UpdateSkipReason.API_UNAVAILABLE);
                log_update_event(record, "SKIP", e.message);
                return new UpdateResult(record, UpdateStatus.SKIPPED, e.message, null, UpdateSkipReason.API_UNAVAILABLE);
            }
            
            // Get version info for display (from GitHub tag)
            string? new_version = zsync_source.remote_version;
            
            // Get SHA-1 from zsync header (required for update checks)
            string? remote_sha1 = null;
            if (zsync_info.sha1 != null && zsync_info.sha1.strip() != "") {
                remote_sha1 = zsync_info.sha1.strip().down();
            }
            
            // SHA-1 is required - without it we cannot reliably determine update state
            if (remote_sha1 == null) {
                warning("update_zsync[%s]: zsync header has no SHA-1, treating as malformed", record.name ?? record.id);
                record_skipped(record, UpdateSkipReason.UNSUPPORTED_SOURCE);
                log_update_event(record, "SKIP", "malformed zsync (no sha1)");
                return new UpdateResult(record, UpdateStatus.SKIPPED, _("Malformed zsync file (no checksum)"), null, UpdateSkipReason.UNSUPPORTED_SOURCE);
            }
            
            // Check if update is actually needed before downloading.
            // Mirror probe_zsync: SHA-1 is the source of truth; versions are only
            // consulted (as sanitized equality) to suppress auto-rebuild churn.
            var current_version = record.version;

            var sha1_changed = probe_zsync_sha1(record, remote_sha1);
            if (sha1_changed != null && sha1_changed == false) {
                record_skipped(record, UpdateSkipReason.ALREADY_CURRENT);
                log_update_event(record, "SKIP", "sha1 unchanged");
                return new UpdateResult(record, UpdateStatus.SKIPPED, _("Already up to date"), new_version, UpdateSkipReason.ALREADY_CURRENT);
            }

            if (new_version != null && new_version.strip() != "" &&
                current_version != null && current_version.strip() != "" &&
                current_version.strip() != new_version.strip()) {
                var remote_norm = normalize_zsync_version(new_version);
                var current_norm = normalize_zsync_version(current_version);
                if (remote_norm != null && current_norm != null &&
                    remote_norm == current_norm) {
                    record_skipped(record, UpdateSkipReason.ALREADY_CURRENT);
                    log_update_event(record, "SKIP", "normalized versions equal (rebuild churn)");
                    return new UpdateResult(record, UpdateStatus.SKIPPED, _("Already up to date"), new_version, UpdateSkipReason.ALREADY_CURRENT);
                }
            }
            
            var zsync_bin = AppPaths.zsync_path;
            if (zsync_bin == null) {
                // Fall back to full download if zsync is not available
                warning("zsync client not available, falling back to full download for %s", record.name);
                return update_zsync_fallback(record, zsync_url, zsync_info, new_version, cancellable);
            }

            try {
                record_downloading(record);

                // Create temp directory for zsync output
                var temp_dir = AppManager.Utils.FileUtils.create_temp_dir("appmgr-zsync-");
                
                string output_path;
                try {
                    // Hand the zsync client the original .zsync URL and let it handle
                    // any HTTP redirects. We previously substituted in a libsoup-
                    // resolved URL, but that broke signed-URL hosts (GitHub's
                    // release-assets endpoint, Azure Blob SAS) by stripping the SAS
                    // query string during the client's relative-URL resolution.
                    //
                    // The original zsync_url and parsed zsync_info are passed so the
                    // output filename is derived from a clean source (not from the
                    // URL passed to the client, which can be a long signed string).
                    try {
                        output_path = run_zsync(zsync_bin, zsync_url, zsync_url, zsync_info, record, record.installed_path, temp_dir, cancellable);
                    } catch (Error zerr) {
                        if (zerr is IOError.CANCELLED) {
                            throw zerr;
                        }
                        // Delta update failed (network, redirect, signed URL, etc.).
                        // Fall back to a full HTTP download so the user still gets
                        // the update, just without the bandwidth savings.
                        warning("zsync delta failed for %s (%s); falling back to full download", record.name, zerr.message);
                        log_update_event(record, "FALLBACK", "zsync failed: %s".printf(zerr.message));
                        return update_zsync_fallback(record, zsync_url, zsync_info, new_version, cancellable);
                    }

                    // Upgrade using the downloaded file
                    record_installing(record);
                    var new_record = installer.upgrade(output_path, record);
                    
                    // Store SHA-1 from zsync header for future update checks
                    if (new_record != null && remote_sha1 != null) {
                        new_record.zsync_sha1 = remote_sha1;
                    }
                    if (new_record != null && new_version != null && new_version.strip() != "") {
                        new_record.zsync_release_tag = new_version;
                    }
                    
                    // Store version from GitHub API if installer didn't detect one
                    if (new_record != null && (new_record.version == null || new_record.version.strip() == "") &&
                        new_version != null && VersionUtils.sanitize(new_version) != null) {
                        debug("update_zsync[%s]: storing version from GitHub API: %s", record.name ?? record.id, new_version);
                        new_record.version = new_version;
                    }
                    
                    // Persist changes - use registry.update() to re-insert the record
                    // into the HashTable before saving. This is critical because
                    // installer.upgrade() -> registry.register() writes registry to disk
                    // (with version=null), and the file monitor may trigger
                    // registry.reload() which replaces in-memory records from disk,
                    // orphaning our new_record reference. registry.update() ensures
                    // the modified record (with version set) is re-inserted and saved.
                    if (new_record != null) {
                        registry.update(new_record, false);
                    } else {
                        registry.persist();
                    }
                    
                    record_succeeded(record);
                    var version_msg = (new_version != null && new_version.strip() != "") 
                        ? _("Updated to %s").printf(new_version) 
                        : _("Updated");
                    log_update_event(record, "UPDATED", "zsync delta update to %s".printf(new_version ?? "unknown"));
                    // Return new_record so the UI can refresh with updated data
                    return new UpdateResult(new_record ?? record, UpdateStatus.UPDATED, version_msg, new_version);
                } finally {
                    AppManager.Utils.FileUtils.remove_dir_recursive(temp_dir);
                }
            } catch (Error e) {
                if (e is IOError.CANCELLED) {
                    return update_cancelled(record);
                }
                warning("Zsync update failed for %s: %s", record.name, e.message);
                record_failed(record, e.message);
                log_update_event(record, "FAILED", "zsync: %s".printf(e.message));
                return new UpdateResult(record, UpdateStatus.FAILED, e.message);
            }
        }

        /**
         * Fallback to full download when zsync is not available.
         */
        private UpdateResult update_zsync_fallback(InstallationRecord record, string zsync_url, ZsyncFileInfo zsync_info,
                                                   string? new_version, GLib.Cancellable? cancellable) {
            try {
                // Try to get actual download URL from zsync file header first
                string? download_url = null;
                string? remote_sha1 = null;
                cancellable?.set_error_if_cancelled();
                if (zsync_info.url != null && zsync_info.url.strip() != "") {
                    var header_url = zsync_info.url.strip();
                    if (header_url.has_prefix("http://") || header_url.has_prefix("https://")) {
                        download_url = header_url;
                    } else {
                        // Relative URL - resolve against the zsync URL
                        var clean_zsync = zsync_url;
                        var q = clean_zsync.index_of_char('?');
                        if (q >= 0) clean_zsync = clean_zsync.substring(0, q);
                        var last_slash = clean_zsync.last_index_of("/");
                        if (last_slash >= 0) {
                            download_url = clean_zsync.substring(0, last_slash + 1) + header_url;
                        }
                    }
                }
                // Get SHA-1 for storage after update
                if (zsync_info.sha1 != null && zsync_info.sha1.strip() != "") {
                    remote_sha1 = zsync_info.sha1.strip().down();
                }
                
                // Fallback: derive AppImage URL from zsync URL (remove .zsync suffix)
                if (download_url == null) {
                    if (zsync_url.has_suffix(".zsync")) {
                        download_url = zsync_url.substring(0, zsync_url.length - 6);
                    } else {
                        record_skipped(record, UpdateSkipReason.UNSUPPORTED_SOURCE);
                        return new UpdateResult(record, UpdateStatus.SKIPPED, _("Cannot determine download URL from zsync URL"), null, UpdateSkipReason.UNSUPPORTED_SOURCE);
                    }
                }

                record_downloading(record);

                var download = download_file(record, download_url, cancellable);
                record_installing(record);
                InstallationRecord? new_record = null;
                try {
                    new_record = installer.upgrade(download.file_path, record);
                } finally {
                    AppManager.Utils.FileUtils.remove_dir_recursive(download.temp_dir);
                }

                // Store SHA-1 from zsync header for future update checks
                if (new_record != null && remote_sha1 != null) {
                    new_record.zsync_sha1 = remote_sha1;
                }
                if (new_record != null && new_version != null && new_version.strip() != "") {
                    new_record.zsync_release_tag = new_version;
                }
                
                // Store version from GitHub API if installer didn't detect one
                if (new_record != null && (new_record.version == null || new_record.version.strip() == "") &&
                    new_version != null && VersionUtils.sanitize(new_version) != null) {
                    debug("update_zsync_fallback[%s]: storing version from GitHub API: %s", record.name ?? record.id, new_version);
                    new_record.version = new_version;
                }
                
                // Update fingerprint for future checks (fallback method)
                try {
                    var message = send_head(zsync_url, null);
                    if (new_record != null) {
                        store_fingerprint(new_record, message);
                    }
                } catch (Error e) {
                    // Non-fatal
                }
                
                // Persist changes - use registry.update() to guard against
                // file monitor triggering registry.reload() after register()
                if (new_record != null) {
                    registry.update(new_record, false);
                } else {
                    registry.persist();
                }

                record_succeeded(record);
                var version_msg = (new_version != null && new_version.strip() != "") 
                    ? _("Updated to %s").printf(new_version) 
                    : _("Updated");
                log_update_event(record, "UPDATED", "full download (zsync unavailable) to %s".printf(new_version ?? "unknown"));
                // Return new_record so the UI can refresh with updated data
                return new UpdateResult(new_record ?? record, UpdateStatus.UPDATED, version_msg, new_version);
            } catch (Error e) {
                if (e is IOError.CANCELLED) {
                    return update_cancelled(record);
                }
                warning("Fallback update failed for %s: %s", record.name, e.message);
                record_failed(record, e.message);
                log_update_event(record, "FAILED", e.message);
                return new UpdateResult(record, UpdateStatus.FAILED, e.message);
            }
        }

        /**
         * Execute the zsync client to perform delta download.
         * @param zsync_path Path to the zsync-rs client
         * @param zsync_arg URL of the .zsync file passed to the client
         * @param original_zsync_url Original (pre-redirect) .zsync URL - used only to derive a clean output filename
         * @param zsync_info Parsed zsync header (for canonical Filename)
         * @param record Installation record (for fallback filename)
         * @param seed_path Path to existing AppImage to use as seed
         * @param output_dir Directory to write the output file
         * @param cancellable Optional cancellable
         * @return Path to the downloaded AppImage
         */
        private string run_zsync(string zsync_path, string zsync_arg, string original_zsync_url, ZsyncFileInfo? zsync_info, InstallationRecord record, string seed_path, string output_dir, GLib.Cancellable? cancellable) throws Error {
            // Determine output filename. Prefer (in order):
            //   1. Filename: field from the zsync header - canonical, redirect-proof
            //   2. Basename of the original zsync URL (pre-redirect), with any query
            //      string stripped
            //   3. Synthetic fallback based on the record id
            // Never derive from a redirect-resolved URL: signed endpoints (GitHub
            // release assets, Azure blob SAS, etc.) embed multi-kilobyte query
            // strings that exceed the filesystem's filename length limit.
            string? output_name = null;
            if (zsync_info != null && zsync_info.filename != null &&
                zsync_info.filename.strip() != "") {
                output_name = Path.get_basename(zsync_info.filename.strip());
            }
            if (output_name == null || output_name == "") {
                var clean_url = original_zsync_url;
                var q = clean_url.index_of_char('?');
                if (q >= 0) {
                    clean_url = clean_url.substring(0, q);
                }
                var basename = Path.get_basename(clean_url);
                if (basename.has_suffix(".zsync")) {
                    output_name = basename.substring(0, basename.length - 6);
                } else {
                    output_name = basename + ".AppImage";
                }
            }
            // Defensive cap: if still too long for the filesystem, fall back to
            // a safe synthetic name.
            if (output_name.length > 200) {
                output_name = "%s.AppImage".printf(record.id);
            }
            var output_path = Path.build_filename(output_dir, output_name);

            // Build the zsync command
            // zsync-rs --json -i <seed> -o <output> <zsync_arg>
            // Only seed from a regular file. Extracted installs pass a directory as
            // the seed path (no single AppImage exists), which zsync cannot use;
            // omit -i so it downloads in full rather than erroring into the fallback.
            var seed_file = File.new_for_path(seed_path);
            string[] argv;
            if (seed_file.query_file_type(FileQueryInfoFlags.NONE) == FileType.REGULAR) {
                argv = {
                    zsync_path,
                    "--json",
                    "-i", seed_path,
                    "-o", output_path,
                    zsync_arg
                };
            } else {
                argv = {
                    zsync_path,
                    "--json",
                    "-o", output_path,
                    zsync_arg
                };
            }

            debug("Running zsync: %s", string.joinv(" ", argv));

            // Read the output while it runs: with --json, zsync-rs prints one
            // event per line on stdout. stderr is merged so a chatty client
            // cannot block on a full, unread pipe.
            var launcher = new SubprocessLauncher(SubprocessFlags.STDOUT_PIPE | SubprocessFlags.STDERR_MERGE);
            launcher.set_cwd(output_dir);
            var process = launcher.spawnv(argv);
            var output = new StringBuilder();
            string? zsync_error = null;
            try {
                var lines = new DataInputStream(process.get_stdout_pipe());
                var parser = new Json.Parser();
                string? line;
                while ((line = lines.read_line(null, cancellable)) != null) {
                    Json.Object? event = null;
                    if (line.has_prefix("{")) {
                        try {
                            parser.load_from_data(line);
                            event = parser.get_root().get_object();
                        } catch (Error e) {
                            event = null;
                        }
                    }
                    if (event == null) {
                        output.append(line).append_c('\n');
                        continue;
                    }
                    switch (event.get_string_member_with_default("event", "")) {
                        case "progress":
                            // Scan phases count bytes read from the seed, not the target.
                            if (event.get_string_member_with_default("phase", "") == "download") {
                                record_download_progress(record,
                                    event.get_int_member_with_default("done_bytes", 0),
                                    event.get_int_member_with_default("total_bytes", 0));
                            }
                            break;
                        case "error":
                            zsync_error = event.get_string_member_with_default("message", "");
                            break;
                    }
                }
                process.wait(cancellable);
            } catch (Error e) {
                process.force_exit();
                throw e;
            }

            if (!process.get_successful()) {
                // stderr also carries informational lines, so prefer the error event.
                var error_msg = (zsync_error ?? output.str).strip();
                if (error_msg == "") {
                    error_msg = process.get_if_exited()
                        ? "zsync exited with code %d".printf(process.get_exit_status())
                        : "zsync was terminated";
                }
                throw new GLib.IOError.FAILED("zsync failed: %s", error_msg);
            }

            // Verify output file exists
            if (!FileUtils.test(output_path, FileTest.EXISTS)) {
                throw new GLib.IOError.FAILED("zsync did not produce output file");
            }

            // Make executable
            FileUtils.chmod(output_path, 0755);

            return output_path;
        }

        // ─────────────────────────────────────────────────────────────────────
        // Data Classes
        // ─────────────────────────────────────────────────────────────────────

        internal class ReleaseAsset : Object {
            public string name { get; private set; }
            public string download_url { get; private set; }
            public string? api_url { get; private set; }
            // Identifies this upload, including re-uploads with the same name.
            public string? fingerprint { get; private set; }

            public ReleaseAsset(string name, string download_url, string? api_url = null, string? fingerprint = null) {
                Object();
                this.name = name;
                this.download_url = download_url;
                this.api_url = api_url;
                this.fingerprint = fingerprint;
            }
        }

        internal class ReleaseInfo : Object {
            public string? tag_name { get; private set; }
            public string? version { get; private set; }
            public bool prerelease { get; private set; }
            public ArrayList<ReleaseAsset> assets { get; private set; }

            public ReleaseInfo(string? tag_name, string? version, bool prerelease, ArrayList<ReleaseAsset> assets) {
                Object();
                this.tag_name = tag_name;
                this.version = version;
                this.prerelease = prerelease;
                this.assets = assets;
            }
        }

        private class RecordTask : Object {
            public int index { get; private set; }
            public InstallationRecord record { get; private set; }

            public RecordTask(int index, InstallationRecord record) {
                Object();
                this.index = index;
                this.record = record;
            }
        }

        internal class DownloadArtifact : Object {
            public string temp_dir { get; private set; }
            public string file_path { get; private set; }

            public DownloadArtifact(string temp_dir, string file_path) {
                Object();
                this.temp_dir = temp_dir;
                this.file_path = file_path;
            }
        }
    }
}
