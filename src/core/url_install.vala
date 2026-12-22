using Gee;

namespace AppManager.Core {
    public errordomain UrlInstallError {
        INVALID_URL,
        NOT_FOUND
    }

    /** One AppImage that an "Install from URL" address leads to. */
    public class UrlInstallTarget : Object {
        public string name { get; private set; }
        public string download_url { get; private set; }
        // GitHub API address of the asset, the only one that serves private repositories.
        public string? api_url { get; private set; }
        // Picks this build again on updates when a release has several.
        public string? asset_pattern { get; private set; }

        public UrlInstallTarget(string name, string download_url, string? api_url = null, string? asset_pattern = null) {
            this.name = name;
            this.download_url = download_url;
            this.api_url = api_url;
            this.asset_pattern = asset_pattern;
        }
    }

    /** What an address resolved to: the AppImages to choose from and where updates come from. */
    public class UrlInstallPlan : Object {
        public string update_link { get; private set; }
        // The project only publishes pre-releases, so its updates are pre-releases too.
        public bool prerelease { get; private set; }
        public ArrayList<UrlInstallTarget> targets { get; private set; }

        public UrlInstallPlan(string update_link, bool prerelease = false) {
            this.update_link = update_link;
            this.prerelease = prerelease;
            targets = new ArrayList<UrlInstallTarget>();
        }
    }

    namespace UrlInstall {
        /** Typed text as a web address, https:// added when missing; null when it is none. */
        public static string? parse_web_url(string? text) {
            if (text == null || text.strip() == "") return null;
            var address = text.strip();
            if (!address.contains("://")) address = "https://" + address;
            try {
                var uri = Uri.parse(address, UriFlags.NONE);
                var scheme = uri.get_scheme();
                var host = uri.get_host();
                if (scheme != "https" && scheme != "http") return null;
                if (host == null || !host.contains(".") || host.has_prefix(".") || host.has_suffix(".")) return null;
                return address;
            } catch (Error e) {
                return null;
            }
        }

        /** Typed text as the update link to store: a project page for GitHub and GitLab addresses. */
        public static string? parse_update_link(string? text) {
            return Updater.normalize_update_url(parse_web_url(text));
        }

        /**
         * Finds the AppImages behind an address: a direct download, a GitHub or GitLab
         * project (its latest release), or the page of one release. Blocking.
         */
        public static UrlInstallPlan resolve(Updater updater, string text, Cancellable? cancellable) throws Error {
            var address = parse_web_url(text);
            var update_link = parse_update_link(text);
            if (address == null || update_link == null) {
                throw new UrlInstallError.INVALID_URL(_("Enter a valid web address."));
            }

            var uri = Uri.parse(address, UriFlags.NONE);
            var path = uri.get_path();
            if (path.ascii_down().has_suffix(".appimage")) return direct_plan(address, path, update_link);

            var tag = release_tag(path);
            ReleaseSource? source = null;
            var github = GithubSource.parse(update_link, null);
            if (github != null) {
                source = tag != null ? new GithubSource(github.owner, github.repo, null, tag) : github;
            } else if (uri.get_host().down() == "github.com") {
                throw new UrlInstallError.INVALID_URL(_("This GitHub address does not lead to a project."));
            } else {
                source = GitlabSource.parse(update_link, null, null, tag);
            }
            if (source == null) return direct_plan(address, path, update_link);

            var arch = Updater.get_system_arch();
            int count = 0;
            bool prerelease = false;
            ArrayList<Updater.ReleaseAsset>? assets = null;
            var release = updater.fetch_latest_release(source, cancellable);
            if (release != null) assets = Updater.select_appimage_assets(release.assets, arch, out count);
            if (count == 0 && tag == null && source is GithubSource) {
                release = updater.fetch_latest_release(source, cancellable, true);
                if (release != null) assets = Updater.select_appimage_assets(release.assets, arch, out count);
                prerelease = count > 0 && release.prerelease;
            }
            if (count == 0) {
                throw new UrlInstallError.NOT_FOUND(_("No AppImage for %s was found in the releases of this project.").printf(arch));
            }

            string[] names = {};
            for (int i = 0; i < count; i++) names += assets[i].name;
            var plan = new UrlInstallPlan(update_link, prerelease);
            for (int i = 0; i < count; i++) {
                plan.targets.add(new UrlInstallTarget(assets[i].name, assets[i].download_url, assets[i].api_url,
                    count > 1 ? derive_asset_pattern(names[i], names, release.tag_name) : null));
            }
            return plan;
        }

        private static UrlInstallPlan direct_plan(string address, string path, string update_link) {
            var plan = new UrlInstallPlan(update_link);
            plan.targets.add(new UrlInstallTarget(Path.get_basename(path), address));
            return plan;
        }

        // The tag in …/releases/tag/<tag> (GitHub) or …/-/releases/<tag> (GitLab).
        internal static string? release_tag(string path) {
            foreach (var marker in new string[] { "/releases/tag/", "/-/releases/" }) {
                var start = path.index_of(marker);
                if (start < 0) continue;
                var tag = path.substring(start + marker.length);
                while (tag.has_suffix("/")) tag = tag.substring(0, tag.length - 1);
                if (tag != "") return tag;
            }
            return null;
        }

        /**
         * A glob that matches `name` in later releases too: version numbers and build
         * dates become wildcards. When that also matches another of the `names`
         * (ubuntu22.04 and ubuntu24.04 builds), only the release's own version does.
         * Null when the builds still cannot be told apart.
         */
        internal static string? derive_asset_pattern(string name, string[] names, string? tag = null) {
            try {
                var number = "[0-9]+(?:\\.[0-9]+)+";
                string[] versions = { number };
                if (tag != null) {
                    MatchInfo match;
                    if (new Regex(number).match(tag, 0, out match)) versions += Regex.escape_string(match.fetch(0));
                }
                var escaped = new Regex("[\\\\\\[\\]*?]").replace(name, -1, 0, "\\\\\\0");
                foreach (var version in versions) {
                    var pattern = new Regex(version + "|[0-9]{6,}").replace_literal(escaped, -1, 0, "[0-9]*");
                    if (matches_only(pattern, name, names)) return pattern;
                }
            } catch (RegexError e) {
                warning("Failed to derive an asset pattern for %s: %s", name, e.message);
            }
            return null;
        }

        private static bool matches_only(string pattern, string name, string[] names) {
            foreach (var other in names) {
                if (Updater.pattern_matches_zsync(pattern, other) != (other == name)) return false;
            }
            return true;
        }
    }
}
