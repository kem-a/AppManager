namespace AppManager.Core {
    public enum CatalogSource {
        AM,
        ANYLINUX,
        APPIMAGE_CATALOG,
        APPIMAGEHUB,
        APPHUB,
        PORTABLE_LINUX_APPS,
        ZAP;

        public string label() {
            switch (this) {
            case AM:
                return "AM";
            case ANYLINUX:
                return "Anylinux";
            case APPIMAGE_CATALOG:
                return "AppImage Catalog";
            case APPIMAGEHUB:
                return "AppImageHub";
            case APPHUB:
                return "AppHub";
            case PORTABLE_LINUX_APPS:
                return "Portable Linux Apps";
            case ZAP:
                return "Zap";
            default:
                return "Unknown";
            }
        }

        public string cli_id() {
            switch (this) {
            case AM:
                return "am";
            case ANYLINUX:
                return "anylinux";
            case APPIMAGE_CATALOG:
                return "catalog";
            case APPIMAGEHUB:
                return "hub";
            case APPHUB:
                return "apphub";
            case PORTABLE_LINUX_APPS:
                return "pla";
            case ZAP:
                return "zap";
            default:
                return "unknown";
            }
        }

        public static CatalogSource? from_cli(string id) {
            switch (id.strip().down()) {
            case "am":
                return AM;
            case "anylinux":
            case "pkgforge":
                return ANYLINUX;
            case "app-hub":
            case "apphub":
                return APPHUB;
            case "appimage":
            case "appimage.github.io":
            case "catalog":
                return APPIMAGE_CATALOG;
            case "appimagehub":
            case "hub":
                return APPIMAGEHUB;
            case "pla":
            case "portable":
            case "portable-linux-apps":
                return PORTABLE_LINUX_APPS;
            case "zap":
                return ZAP;
            default:
                return null;
            }
        }
    }

    public class CatalogEntry : Object {
        public CatalogSource source { get; construct; }
        public string name { get; construct; }
        public string slug { get; construct set; default = ""; }
        public string summary { get; construct set; default = ""; }
        public string version { get; construct set; default = ""; }
        // Compact release day, YYYYMMDD. Empty until a catalog or GitHub release provides one.
        public string released { get; set; default = ""; }
        public string icon_url { get; construct set; default = ""; }
        public string page_url { get; construct set; default = ""; }
        // Project author's own site, when a catalog publishes one separately from page_url.
        public string author_url { get; set; default = ""; }
        public string direct_url { get; construct set; default = ""; }
        public string github_repo { get; construct set; default = ""; }
        public string ocs_id { get; construct set; default = ""; }
        public string download_name { get; construct set; default = ""; }
        public string categories { get; construct set; default = ""; }
        public string license { get; construct set; default = ""; }
        // Download size in bytes. Zero means the catalog did not publish one.
        public int64 size_bytes { get; set; default = 0; }

        public CatalogEntry(
            CatalogSource source,
            string name,
            string slug = "",
            string summary = "",
            string version = "",
            string icon_url = "",
            string page_url = "",
            string direct_url = "",
            string github_repo = "",
            string ocs_id = "",
            string download_name = "",
            string categories = "",
            string license = ""
        ) {
            Object(
                source: source,
                name: name,
                slug: slug,
                summary: summary,
                version: version,
                icon_url: icon_url,
                page_url: page_url,
                direct_url: direct_url,
                github_repo: github_repo,
                ocs_id: ocs_id,
                download_name: download_name,
                categories: categories,
                license: license
            );
        }

        public string source_label {
            owned get {
                return source.label();
            }
        }

        public string key {
            owned get {
                return "%d\n%s\n%s".printf(source, slug, name);
            }
        }

        // "(version 1.2.3 | 20261202)" once both pieces are known.
        public string release_caption() {
            var number = version_number();
            var date = released.strip();
            if (number == "" || date == "") {
                return "";
            }
            return "(version %s | %s)".printf(number, date);
        }

        public string size_caption() {
            if (size_bytes <= 0) {
                return "";
            }
            return format_size((uint64) size_bytes);
        }

        public string listing_title() {
            var title = name;
            var size = size_caption();
            if (size != "") {
                title = "%s %s".printf(title, size);
            }
            var caption = release_caption();
            if (caption != "") {
                title = "%s %s".printf(title, caption);
            }
            return title;
        }

        // Open Collaboration Services reports downloadsize in kilobytes.
        public static int64 bytes_from_kilobytes(string raw) {
            int64 kilobytes;
            if (!int64.try_parse(raw.strip(), out kilobytes) || kilobytes <= 0) {
                return 0;
            }
            if (kilobytes > int64.MAX / 1024) {
                return 0;
            }
            return kilobytes * 1024;
        }

        public string version_number() {
            var value = version.strip();
            if ((value.has_prefix("v") || value.has_prefix("V")) && value.length > 1) {
                int index = value.index_of_nth_char(1);
                unichar next;
                if (value.get_next_char(ref index, out next) && next.isdigit()) {
                    value = value.substring(value.index_of_nth_char(1));
                }
            }
            // Package-forge tags append @YYYY-MM-DD_epoch. The day is shown separately.
            var at = value.index_of("@");
            if (at > 0) {
                value = value.substring(0, at);
            }
            return value;
        }

        public static string http_url(string raw) {
            var value = raw.strip();
            if (value.has_prefix("https://") || value.has_prefix("http://")) {
                return value;
            }
            return "";
        }

        public static string compact_date(string raw) {
            var value = raw.strip();
            if (value.length >= 10 && value[4] == '-' && value[7] == '-') {
                return "%s%s%s".printf(value.substring(0, 4), value.substring(5, 2), value.substring(8, 2));
            }
            if (value.length == 8) {
                bool digits = true;
                int index = 0;
                unichar character;
                while (value.get_next_char(ref index, out character)) {
                    if (!character.isdigit()) {
                        digits = false;
                        break;
                    }
                }
                if (digits) {
                    return value;
                }
            }
            return "";
        }
    }
}
