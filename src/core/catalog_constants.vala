namespace AppManager.Core {
    public const int CATALOG_CACHE_MAX_AGE_HOURS = 12;
    public const string CATALOG_APPHUB_ORIGIN = "https://xlc-dev.github.io";
    public const string CATALOG_APPHUB_API = "https://xlc-dev.github.io/apphub/api/v1";
    public const int CATALOG_BROWSE_LIMIT = 80;
    public const int CATALOG_BROWSE_ALL_LIMIT = 24;
    public const int CATALOG_SEARCH_LIMIT = 40;
    public const int CATALOG_SEARCH_HISTORY_LIMIT = 20;

    public class CatalogHost : Object {
        private static string? arch_cached;

        // AM publishes one list per CPU family. Anything that is not aarch64 or
        // i686 is asked for the x86_64 list, which is the catalog AM treats as default.
        public static string arch() {
            if (arch_cached != null) {
                return arch_cached;
            }
            arch_cached = "x86_64";
            var uts = Posix.utsname();
            var machine = uts.machine;
            if (machine == "aarch64" || machine == "arm64") {
                arch_cached = "aarch64";
            } else if (machine == "i686" || machine == "i386") {
                arch_cached = "i686";
            }
            return arch_cached;
        }
    }

    public class CatalogSearchRecord : Object {
        public string term { get; construct; }
        public string source { get; construct; }
        public string when { get; construct; }

        public CatalogSearchRecord(string term, string source, string when) {
            Object(term: term, source: source, when: when);
        }
    }

    /**
     * Searches typed into the catalog dialog, newest first, kept in the
     * catalog-search-history key. Browsing and reloads are not recorded.
     */
    public class CatalogSearchHistory : Object {
        private const string KEY = "catalog-search-history";

        public static Gee.ArrayList<CatalogSearchRecord> load(GLib.Settings settings) {
            var records = new Gee.ArrayList<CatalogSearchRecord>();
            var value = settings.get_value(KEY);
            for (size_t i = 0; i < value.n_children(); i++) {
                var child = value.get_child_value(i);
                var term = dict_string(child, "term").strip();
                if (term == "") {
                    continue;
                }
                var source = dict_string(child, "source").strip();
                if (source == "") {
                    source = "all";
                }
                records.add(new CatalogSearchRecord(term, source, dict_string(child, "when")));
            }
            return records;
        }

        // Repeating a term in the same catalog moves it to the top with the latest spelling.
        public static void remember(GLib.Settings settings, string term, string source) {
            var clean = term.strip();
            if (clean == "") {
                return;
            }
            var source_id = source.strip() == "" ? "all" : source.strip();
            var stamp = new DateTime.now_local().format("%Y-%m-%dT%H:%M:%S");
            var kept = new Gee.ArrayList<CatalogSearchRecord>();
            kept.add(new CatalogSearchRecord(clean, source_id, stamp));
            foreach (var existing in load(settings)) {
                if (kept.size >= CATALOG_SEARCH_HISTORY_LIMIT) {
                    break;
                }
                if (existing.term.down() == clean.down() && existing.source == source_id) {
                    continue;
                }
                kept.add(existing);
            }

            var list = new VariantBuilder(new VariantType("aa{sv}"));
            foreach (var record in kept) {
                var item = new VariantBuilder(new VariantType("a{sv}"));
                item.add("{sv}", "term", new Variant.string(record.term));
                item.add("{sv}", "source", new Variant.string(record.source));
                item.add("{sv}", "when", new Variant.string(record.when));
                list.add_value(item.end());
            }
            settings.set_value(KEY, list.end());
        }

        public static void clear(GLib.Settings settings) {
            settings.reset(KEY);
        }

        private static string dict_string(Variant dict, string key) {
            var child = dict.lookup_value(key, VariantType.STRING);
            return child == null ? "" : child.get_string();
        }
    }
}
