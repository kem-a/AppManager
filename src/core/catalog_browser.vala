namespace AppManager.Core {
    public class CatalogBrowser : Object {
        private const string FEED_URL = "https://appimage.github.io/feed.json";
        private const string FEED_ICON_BASE = "https://appimage.github.io/database/";
        private const string HUB_DATA_URL = "https://api.appimagehub.com/ocs/v1/content/data";
        private const string PLA_APPS_URL = "https://portable-linux-apps.github.io/apps.json";
        private const string PLA_PAGE_BASE = "https://portable-linux-apps.github.io/apps/";
        private const string ANYLINUX_CATALOG_URL = "https://pkgforge-dev.github.io/Anylinux-Metadata/catalog.json";
        private const string ZAP_INDEX_URL = "https://g.srev.in/get-appimage/index.min.json";

        private CatalogCache cache = new CatalogCache();
        private Gee.List<CatalogEntry>? feed_entries;
        private Gee.List<CatalogEntry>? am_entries;
        private Gee.List<CatalogEntry>? pla_entries;
        private Gee.List<CatalogEntry>? anylinux_entries;
        private Gee.List<CatalogEntry>? zap_entries;
        private Gee.List<CatalogEntry>? apphub_entries;

        public async Gee.List<CatalogEntry> query(
            CatalogSource source,
            string query,
            int limit,
            bool force,
            Cancellable? cancellable = null
        ) throws Error {
            var needle = query.strip().down();
            if (source == CatalogSource.APPIMAGEHUB) {
                return yield query_hub(needle, limit, cancellable);
            }

            Gee.List<CatalogEntry> all;
            switch (source) {
            case CatalogSource.APPIMAGE_CATALOG:
                all = yield feed(force, cancellable);
                break;
            case CatalogSource.AM:
                all = yield am_list(force, cancellable);
                break;
            case CatalogSource.PORTABLE_LINUX_APPS:
                all = yield pla_list(force, cancellable);
                break;
            case CatalogSource.ANYLINUX:
                all = yield anylinux_list(force, cancellable);
                break;
            case CatalogSource.ZAP:
                all = yield zap_list(force, cancellable);
                break;
            case CatalogSource.APPHUB:
                all = yield apphub_list(force, cancellable);
                break;
            default:
                all = new Gee.ArrayList<CatalogEntry>();
                break;
            }

            return filter_entries(all, needle, limit);
        }

        private Gee.List<CatalogEntry> filter_entries(
            Gee.List<CatalogEntry> all,
            string needle,
            int limit
        ) {
            var matched = new Gee.ArrayList<CatalogEntry>();
            foreach (var entry in all) {
                if (needle == "" || matches(entry, needle)) {
                    matched.add(entry);
                }
            }
            matched.sort((a, b) => compare_entries(a, b, needle));
            return take(matched, limit);
        }

        private static bool matches(CatalogEntry entry, string needle) {
            if (entry.name.down().contains(needle)) {
                return true;
            }
            if (entry.slug.down().contains(needle)) {
                return true;
            }
            if (entry.summary.down().contains(needle)) {
                return true;
            }
            if (entry.categories.down().contains(needle)) {
                return true;
            }
            return entry.github_repo.down().contains(needle);
        }

        private static int compare_entries(CatalogEntry a, CatalogEntry b, string needle) {
            var rank_a = rank(a, needle);
            var rank_b = rank(b, needle);
            if (rank_a != rank_b) {
                return rank_a - rank_b;
            }
            return a.name.down().collate(b.name.down());
        }

        private static int rank(CatalogEntry entry, string needle) {
            if (needle == "") {
                return 1;
            }
            var name = entry.name.down();
            if (name == needle) {
                return 0;
            }
            if (name.has_prefix(needle)) {
                return 1;
            }
            if (name.contains(needle)) {
                return 2;
            }
            return 3;
        }

        private static Gee.List<CatalogEntry> take(Gee.List<CatalogEntry> entries, int limit) {
            if (limit <= 0 || entries.size <= limit) {
                return entries;
            }
            var trimmed = new Gee.ArrayList<CatalogEntry>();
            int kept = 0;
            foreach (var entry in entries) {
                trimmed.add(entry);
                kept++;
                if (kept >= limit) {
                    break;
                }
            }
            return trimmed;
        }

        private async Gee.List<CatalogEntry> feed(bool force, Cancellable? cancellable) throws Error {
            if (!force && feed_entries != null) {
                return feed_entries;
            }
            var text = yield cache.fetch("feed.json", FEED_URL, force, cancellable);
            feed_entries = parse_feed(text);
            return feed_entries;
        }

        private Gee.List<CatalogEntry> parse_feed(string text) throws Error {
            var root = parse_object(text, "AppImage Catalog");
            var items = CatalogJson.array(root, "items");
            var entries = new Gee.ArrayList<CatalogEntry>();
            if (items == null) {
                return entries;
            }
            items.foreach_element((arr, index, node) => {
                if (node.get_node_type() != Json.NodeType.OBJECT) {
                    return;
                }
                var item = node.get_object();
                var name = CatalogJson.str(item, "name").strip();
                if (name == "") {
                    return;
                }
                string github = "";
                string direct = "";
                string page = "";
                string author_url = "";
                var authors = CatalogJson.array(item, "authors");
                if (authors != null) {
                    authors.foreach_element((author_arr, author_index, author_node) => {
                        if (author_url != "") {
                            return;
                        }
                        if (author_node.get_node_type() != Json.NodeType.OBJECT) {
                            return;
                        }
                        author_url = CatalogJson.str(author_node.get_object(), "url").strip();
                    });
                }
                var links = CatalogJson.array(item, "links");
                if (links != null) {
                    links.foreach_element((link_arr, link_index, link_node) => {
                        if (link_node.get_node_type() != Json.NodeType.OBJECT) {
                            return;
                        }
                        var link = link_node.get_object();
                        var type = CatalogJson.str(link, "type");
                        var url = CatalogJson.str(link, "url").strip();
                        if (type == "GitHub" && github == "") {
                            github = CatalogReleaseResolver.normalize_github_repo(url) ?? "";
                        }
                        if (CatalogReleaseResolver.is_direct_appimage_url(url) && direct == "") {
                            direct = url;
                        }
                        if (page == "" && (url.has_prefix("https://") || url.has_prefix("http://"))) {
                            page = url;
                        }
                    });
                }
                if (page == "" && github != "") {
                    page = "https://github.com/%s".printf(github);
                }
                var entry = new CatalogEntry(
                    CatalogSource.APPIMAGE_CATALOG,
                    name,
                    name,
                    CatalogText.truncate(CatalogText.strip_html(CatalogJson.str(item, "description")), 280),
                    "",
                    catalog_icon_url(CatalogJson.array(item, "icons")),
                    page,
                    direct,
                    github,
                    "",
                    "",
                    CatalogJson.string_list(item, "categories"),
                    CatalogJson.str(item, "license")
                );
                entry.author_url = CatalogEntry.http_url(author_url);
                entries.add(entry);
            });
            return entries;
        }

        private static string catalog_icon_url(Json.Array? icons) {
            if (icons == null || icons.get_length() == 0) {
                return "";
            }
            string chosen = "";
            icons.foreach_element((arr, index, node) => {
                if (node.get_node_type() != Json.NodeType.VALUE || node.get_value_type() != typeof(string)) {
                    return;
                }
                var path = (node.get_string() ?? "").strip();
                if (path == "") {
                    return;
                }
                if (chosen == "" || path.contains("128x128") || path.contains("256x256")) {
                    chosen = path;
                }
            });
            if (chosen == "") {
                return "";
            }
            if (chosen.has_prefix("https://") || chosen.has_prefix("http://")) {
                return chosen;
            }
            return FEED_ICON_BASE + Uri.escape_string(chosen, "/", true);
        }

        private async Gee.List<CatalogEntry> query_hub(
            string needle,
            int limit,
            Cancellable? cancellable
        ) throws Error {
            var pagesize = limit > 0 ? limit.clamp(1, 100) : 40;
            string url;
            if (needle == "") {
                url = "%s?format=json&pagesize=%d&page=0&sortmode=new".printf(HUB_DATA_URL, pagesize);
            } else {
                url = "%s?format=json&pagesize=%d&page=0&search=%s".printf(
                    HUB_DATA_URL,
                    pagesize,
                    Uri.escape_string(needle)
                );
            }
            var text = yield CatalogHttp.get_string(url, cancellable);
            return parse_hub(text);
        }

        private Gee.List<CatalogEntry> parse_hub(string text) throws Error {
            var root = parse_object(text, "AppImageHub");
            var data = CatalogJson.array(root, "data");
            var entries = new Gee.ArrayList<CatalogEntry>();
            if (data == null) {
                return entries;
            }
            data.foreach_element((arr, index, node) => {
                if (node.get_node_type() != Json.NodeType.OBJECT) {
                    return;
                }
                var item = node.get_object();
                var name = CatalogJson.str(item, "name").strip();
                var id = CatalogJson.str(item, "id").strip();
                if (name == "" || id == "") {
                    return;
                }
                var summary_text = CatalogJson.str(item, "summary").strip();
                if (summary_text == "") {
                    summary_text = CatalogJson.str(item, "description");
                }
                var summary = CatalogText.truncate(CatalogText.strip_html(summary_text), 280);
                var icon = CatalogJson.str(item, "smallpreviewpic1");
                if (icon == "") {
                    icon = CatalogJson.str(item, "previewpic1");
                }
                var page = CatalogJson.str(item, "detailpage");
                if (page == "") {
                    page = "https://www.appimagehub.com/p/%s".printf(id);
                }
                var version = CatalogJson.str(item, "version").strip();
                if (version == "") {
                    version = CatalogJson.str(item, "download_version1").strip();
                }
                var released = CatalogEntry.compact_date(CatalogJson.str(item, "changed"));
                if (released == "") {
                    released = CatalogEntry.compact_date(CatalogJson.str(item, "created"));
                }
                var entry = new CatalogEntry(
                    CatalogSource.APPIMAGEHUB,
                    name,
                    id,
                    summary,
                    version,
                    icon,
                    page,
                    "",
                    "",
                    id,
                    CatalogJson.str(item, "downloadname1"),
                    CatalogJson.str(item, "typename"),
                    ""
                );
                entry.released = released;
                entry.size_bytes = CatalogEntry.bytes_from_kilobytes(CatalogJson.str(item, "downloadsize1"));
                entries.add(entry);
            });
            return entries;
        }

        private async Gee.List<CatalogEntry> am_list(bool force, Cancellable? cancellable) throws Error {
            if (!force && am_entries != null) {
                return am_entries;
            }
            var arch = CatalogHost.arch();
            var url = "https://raw.githubusercontent.com/ivan-hc/AM/main/programs/%s-appimages".printf(arch);
            string text;
            try {
                text = yield cache.fetch("am-%s-appimages.txt".printf(arch), url, force, cancellable);
            } catch (Error e) {
                if (arch == "x86_64") {
                    throw e;
                }
                text = yield cache.fetch(
                    "am-x86_64-appimages.txt",
                    "https://raw.githubusercontent.com/ivan-hc/AM/main/programs/x86_64-appimages",
                    force,
                    cancellable
                );
                arch = "x86_64";
            }
            am_entries = parse_am_list(text, arch);
            return am_entries;
        }

        private Gee.List<CatalogEntry> parse_am_list(string text, string arch) {
            var entries = new Gee.ArrayList<CatalogEntry>();
            foreach (var raw_line in text.split("\n")) {
                var line = raw_line.strip();
                if (!line.has_prefix("◆")) {
                    continue;
                }
                var body = line.substring("◆".length).strip();
                var separator = body.index_of(" : ");
                string slug;
                string summary;
                if (separator < 0) {
                    slug = body;
                    summary = "";
                } else {
                    slug = body.substring(0, separator).strip();
                    summary = body.substring(separator + 3).strip();
                }
                if (slug == "") {
                    continue;
                }
                entries.add(new CatalogEntry(
                    CatalogSource.AM,
                    slug,
                    slug,
                    CatalogText.truncate(summary, 280),
                    "",
                    "",
                    PLA_PAGE_BASE + Uri.escape_string(slug),
                    "",
                    "",
                    "",
                    "",
                    arch,
                    ""
                ));
            }
            return entries;
        }

        private async Gee.List<CatalogEntry> pla_list(bool force, Cancellable? cancellable) throws Error {
            if (!force && pla_entries != null) {
                return pla_entries;
            }
            var text = yield cache.fetch("pla-apps.json", PLA_APPS_URL, force, cancellable);
            pla_entries = parse_pla(text);
            return pla_entries;
        }

        private Gee.List<CatalogEntry> parse_pla(string text) throws Error {
            var root = parse_object(text, "Portable Linux Apps");
            var arch = CatalogHost.arch();
            var entries = new Gee.ArrayList<CatalogEntry>();
            root.foreach_member((obj, slug, node) => {
                if (node.get_node_type() != Json.NodeType.OBJECT) {
                    return;
                }
                var item = node.get_object();
                if (!CatalogJson.string_list_contains(item, "archs", arch)
                    && CatalogJson.array(item, "archs") != null
                    && CatalogJson.array(item, "archs").get_length() > 0) {
                    return;
                }
                entries.add(new CatalogEntry(
                    CatalogSource.PORTABLE_LINUX_APPS,
                    slug,
                    slug,
                    CatalogText.truncate(CatalogJson.str(item, "description"), 280),
                    "",
                    "",
                    PLA_PAGE_BASE + Uri.escape_string(slug),
                    "",
                    "",
                    "",
                    "",
                    arch,
                    ""
                ));
            });
            return entries;
        }

        private async Gee.List<CatalogEntry> anylinux_list(bool force, Cancellable? cancellable) throws Error {
            if (!force && anylinux_entries != null) {
                return anylinux_entries;
            }
            var text = yield cache.fetch("anylinux-catalog.json", ANYLINUX_CATALOG_URL, force, cancellable);
            anylinux_entries = parse_anylinux(text);
            return anylinux_entries;
        }

        private Gee.List<CatalogEntry> parse_anylinux(string text) throws Error {
            var root = parse_object(text, "Anylinux");
            var apps = CatalogJson.obj(root, "apps");
            var entries = new Gee.ArrayList<CatalogEntry>();
            if (apps == null) {
                return entries;
            }
            apps.foreach_member((obj, slug, node) => {
                if (node.get_node_type() != Json.NodeType.OBJECT) {
                    return;
                }
                var app = node.get_object();
                var metadata = CatalogJson.obj(CatalogJson.obj(app, "appstream"), "metadata");
                var media = CatalogJson.obj(CatalogJson.obj(app, "appstream"), "media");
                var release = CatalogJson.obj(app, "releaseSource");
                var name = CatalogJson.str(metadata, "name").strip();
                if (name == "") {
                    name = slug;
                }
                var summary = CatalogJson.str(metadata, "summary");
                if (metadata != null && metadata.has_member("description")) {
                    var longer = CatalogJson.collect_text(metadata.get_member("description"));
                    if (longer.length > summary.length) {
                        summary = longer;
                    }
                }
                var repo = CatalogReleaseResolver.normalize_github_repo(CatalogJson.str(release, "repository")) ?? "";
                var page = CatalogJson.str(metadata, "homepage");
                if (page == "" && repo != "") {
                    page = "https://github.com/%s".printf(repo);
                }
                var entry = new CatalogEntry(
                    CatalogSource.ANYLINUX,
                    name,
                    slug,
                    CatalogText.truncate(summary, 280),
                    "",
                    CatalogJson.str(media, "icon"),
                    page,
                    "",
                    repo,
                    "",
                    "",
                    CatalogJson.string_list(metadata, "categories"),
                    CatalogJson.str(metadata, "projectLicense")
                );
                entry.author_url = CatalogEntry.http_url(CatalogJson.str(CatalogJson.obj(metadata, "developer"), "url"));
                entries.add(entry);
            });
            return entries;
        }

        private async Gee.List<CatalogEntry> zap_list(bool force, Cancellable? cancellable) throws Error {
            if (!force && zap_entries != null) {
                return zap_entries;
            }
            var text = yield cache.fetch("zap-index.min.json", ZAP_INDEX_URL, force, cancellable);
            zap_entries = parse_zap(text);
            return zap_entries;
        }

        private Gee.List<CatalogEntry> parse_zap(string text) throws Error {
            var parser = new Json.Parser();
            try {
                parser.load_from_data(text);
            } catch (Error e) {
                throw new IOError.FAILED("Zap index was not valid JSON: %s".printf(e.message));
            }
            var root = parser.get_root();
            if (root == null || root.get_node_type() != Json.NodeType.ARRAY) {
                throw new IOError.FAILED("Zap index did not contain a list of applications");
            }
            var entries = new Gee.ArrayList<CatalogEntry>();
            root.get_array().foreach_element((arr, index, node) => {
                if (node.get_node_type() != Json.NodeType.OBJECT) {
                    return;
                }
                var item = node.get_object();
                var name = CatalogJson.str(item, "name").strip();
                if (name == "") {
                    return;
                }
                string github = "";
                string direct = "";
                string page = "";
                var links = CatalogJson.array(item, "links");
                if (links != null) {
                    links.foreach_element((link_arr, link_index, link_node) => {
                        if (link_node.get_node_type() != Json.NodeType.OBJECT) {
                            return;
                        }
                        var link = link_node.get_object();
                        var url = CatalogJson.str(link, "url").strip();
                        if (CatalogJson.str(link, "type") == "GitHub" && github == "") {
                            github = CatalogReleaseResolver.normalize_github_repo(url) ?? "";
                        }
                        if (CatalogReleaseResolver.is_direct_appimage_url(url) && direct == "") {
                            direct = url;
                        }
                        if (page == "" && (url.has_prefix("https://") || url.has_prefix("http://"))) {
                            page = url;
                        }
                    });
                }
                if (page == "" && github != "") {
                    page = "https://github.com/%s".printf(github);
                }
                entries.add(new CatalogEntry(
                    CatalogSource.ZAP,
                    name,
                    name.down(),
                    CatalogText.truncate(CatalogText.strip_html(CatalogJson.str(item, "summary")), 280),
                    "",
                    CatalogJson.str(item, "image"),
                    page,
                    direct,
                    github,
                    "",
                    "",
                    CatalogJson.string_list(item, "categories"),
                    CatalogJson.str(item, "maintainer")
                ));
            });
            return entries;
        }

        private async Gee.List<CatalogEntry> apphub_list(bool force, Cancellable? cancellable) throws Error {
            if (!force && apphub_entries != null) {
                return apphub_entries;
            }
            // AppHub publishes one list per CPU family. i686 has no list, so those
            // machines use the x86_64 catalog, which is the one AppHub treats as default.
            var arch = CatalogHost.arch() == "aarch64" ? "aarch64" : "x86_64";
            var url = "%s/architectures/%s.json".printf(CATALOG_APPHUB_API, arch);
            var entries = new Gee.ArrayList<CatalogEntry>();
            int page = 1;
            while (url != "" && page <= 40) {
                var text = yield cache.fetch(
                    "apphub-%s-page-%d.json".printf(arch, page),
                    url,
                    force,
                    cancellable
                );
                var root = parse_object(text, "AppHub");
                parse_apphub_page(root, entries);
                var next = apphub_next_url(root);
                if (next == "" || next == url) {
                    break;
                }
                url = next;
                page++;
            }
            apphub_entries = entries;
            return apphub_entries;
        }

        private static void parse_apphub_page(Json.Object root, Gee.List<CatalogEntry> entries) {
            var items = CatalogJson.array(root, "items");
            if (items == null) {
                return;
            }
            items.foreach_element((arr, index, node) => {
                if (node.get_node_type() != Json.NodeType.OBJECT) {
                    return;
                }
                var item = node.get_object();
                var name = CatalogJson.str(item, "name").strip();
                var id = CatalogJson.str(item, "id").strip();
                if (name == "" || id == "") {
                    return;
                }
                var status = CatalogJson.str(item, "status").strip().down();
                if (status == "revoked" || status == "quarantined") {
                    return;
                }
                var release = CatalogJson.obj(item, "latestRelease");
                var slug = CatalogJson.str(item, "slug").strip();
                var page = apphub_absolute(CatalogJson.str(item, "webUrl"));
                if (page == "" && slug != "") {
                    page = "%s/apphub/apps/%s/".printf(CATALOG_APPHUB_ORIGIN, Uri.escape_string(slug));
                }
                var icon = CatalogJson.obj(item, "icon");
                var icon_url = CatalogJson.str(icon, "url").strip();
                if (icon_url == "") {
                    icon_url = CatalogJson.str(icon, "source").strip();
                }
                var entry = new CatalogEntry(
                    CatalogSource.APPHUB,
                    name,
                    id,
                    CatalogText.truncate(CatalogJson.str(item, "summary"), 280),
                    CatalogJson.str(release, "version").strip(),
                    icon_url,
                    page,
                    "",
                    "",
                    "",
                    "",
                    CatalogJson.string_list(item, "categories"),
                    CatalogJson.str(item, "projectLicense")
                );
                entry.released = CatalogEntry.compact_date(CatalogJson.str(release, "publishedAt"));
                entries.add(entry);
            });
        }

        private static string apphub_next_url(Json.Object root) {
            return apphub_absolute(CatalogJson.str(CatalogJson.obj(root, "pagination"), "next"));
        }

        private static string apphub_absolute(string path) {
            var value = path.strip();
            if (value == "") {
                return "";
            }
            if (value.has_prefix("https://") || value.has_prefix("http://")) {
                return value;
            }
            if (value.has_prefix("/")) {
                return CATALOG_APPHUB_ORIGIN + value;
            }
            return CATALOG_APPHUB_ORIGIN + "/" + value;
        }

        private static Json.Object parse_object(string text, string source_name) throws Error {
            var parser = new Json.Parser();
            try {
                parser.load_from_data(text);
            } catch (Error e) {
                throw new IOError.FAILED("%s was not valid JSON: %s".printf(source_name, e.message));
            }
            var root = parser.get_root();
            if (root == null || root.get_node_type() != Json.NodeType.OBJECT) {
                throw new IOError.FAILED("%s JSON did not contain an object".printf(source_name));
            }
            // Copy members into a detached object so the parser can be freed.
            var copy = new Json.Object();
            root.get_object().foreach_member((obj, name, node) => {
                copy.set_member(name, node.copy());
            });
            return copy;
        }
    }
}
