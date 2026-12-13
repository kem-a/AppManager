using Gee;

namespace AppManager.Core {
    /**
     * AppHub's MetaInfo rules, checked before a submission so AppHub's CI does not fail it.
     * Ported from AppHub catalog/appstream.ts, schema.ts and category-registry.ts (upstream
     * 8bed4c64, 2026-12-13). Nothing AppHub accepts may be refused here: rules that cannot be
     * ported exactly (the SPDX license list, Intl locale canonicalization) are checked loosely.
     */
    public class AppHubMetainfo {
        private const string[] MAIN_CATEGORIES = {
            "AudioVideo", "Audio", "Video", "Development", "Education", "HealthFitness", "Game", "Graphics",
            "Network", "Office", "Science", "Settings", "System", "Utility"
        };
        private const string[] ADDITIONAL_CATEGORIES = {
            "Building", "Debugger", "IDE", "GUIDesigner", "Profiling", "RevisionControl", "Translation", "Calendar",
            "ContactManagement", "Database", "Dictionary", "Chart", "Email", "Finance", "FlowChart", "PDA",
            "ProjectManagement", "Presentation", "Spreadsheet", "WordProcessor", "2DGraphics", "VectorGraphics",
            "RasterGraphics", "3DGraphics", "Scanning", "OCR", "Photography", "Publishing", "Viewer", "TextTools",
            "DesktopSettings", "HardwareSettings", "Printing", "PackageManager", "Dialup", "InstantMessaging", "Chat",
            "IRCClient", "Feed", "FileTransfer", "HamRadio", "News", "P2P", "RemoteAccess", "Telephony",
            "TelephonyTools", "VideoConference", "WebBrowser", "WebDevelopment", "Midi", "Mixer", "Sequencer", "Tuner",
            "TV", "AudioVideoEditing", "Player", "Recorder", "DiscBurning", "ActionGame", "AdventureGame",
            "ArcadeGame", "BoardGame", "BlocksGame", "CardGame", "KidsGame", "LogicGame", "RolePlaying", "Shooter",
            "Simulation", "SportsGame", "StrategyGame", "LauncherStore", "GameTool", "Exercise", "Medication",
            "Mindfulness", "Nutrition", "CareProvider", "Sleep", "Art", "Construction", "Music", "Languages",
            "ArtificialIntelligence", "Astronomy", "Biology", "Chemistry", "ComputerScience", "DataVisualization",
            "Economy", "Electricity", "Geography", "Geology", "Geoscience", "History", "Humanities",
            "ImageProcessing", "Literature", "Maps", "Math", "NumericalAnalysis", "MedicalSoftware", "Physics",
            "Robotics", "Spirituality", "Sports", "ParallelComputing", "Amusement", "Archiving", "Compression",
            "Electronics", "Emulator", "Engineering", "FileTools", "FileManager", "TerminalEmulator", "Filesystem",
            "Monitor", "Security", "Accessibility", "Calculator", "Clock", "TextEditor", "Documentation", "Adult",
            "Core", "KDE", "COSMIC", "GNOME", "LXQt", "XFCE", "DDE", "GTK", "Qt", "Motif", "Java", "ConsoleOnly"
        };
        private const string[] METADATA_LICENSES = {
            "0BSD", "BSL-1.0", "CC0-1.0", "CC-BY-3.0", "CC-BY-4.0", "CC-BY-SA-3.0", "CC-BY-SA-4.0", "FSFAP", "FSFUL",
            "FTL", "GFDL-1.1", "GFDL-1.2", "GFDL-1.3", "MIT"
        };
        private const string[] LINK_TYPES = { "bugtracker", "help", "contact", "donation", "translate", "contribute", "faq" };

        private class Node {
            public string? name;
            public StringBuilder text = new StringBuilder();
            public HashTable<string, string> attrs = new HashTable<string, string>(str_hash, str_equal);
            public ArrayList<Node> children = new ArrayList<Node>();

            public Node(string? name) { this.name = name; }

            public ArrayList<Node> all(string tag) {
                var found = new ArrayList<Node>();
                foreach (var child in children) if (child.name == tag) found.add(child);
                return found;
            }

            public Node? first(string tag) {
                foreach (var child in children) if (child.name == tag) return child;
                return null;
            }

            // A repeated group becomes an array in AppHub's parser, which then reads none of it.
            public Node? only(string tag) {
                var found = all(tag);
                return found.size == 1 ? found[0] : null;
            }

            // Direct text, trimmed as AppHub's parser trims it.
            public string value() {
                var result = new StringBuilder();
                foreach (var child in children) if (child.name == null) result.append(child.text.str);
                return result.str.strip();
            }

            public bool has_text() {
                if (name == null) return !blank(text.str);
                foreach (var child in children) if (child.has_text()) return true;
                return false;
            }
        }

        private class Builder {
            public ArrayList<Node> stack = new ArrayList<Node>();

            public static void start(MarkupParseContext context, string element, string[] names, string[] values) throws MarkupError {
                var self = (Builder) context.get_user_data();
                var node = new Node(element);
                for (int i = 0; i < names.length; i++) node.attrs[names[i]] = values[i];
                self.stack.last().children.add(node);
                self.stack.add(node);
            }

            public static void end(MarkupParseContext context, string element) throws MarkupError {
                var self = (Builder) context.get_user_data();
                self.stack.remove_at(self.stack.size - 1);
            }

            public static void text(MarkupParseContext context, string content, size_t length) throws MarkupError {
                var self = (Builder) context.get_user_data();
                var node = new Node(null);
                node.text.append_len(content, (ssize_t) length);
                self.stack.last().children.add(node);
            }
        }

        private static Node parse(string xml) throws MarkupError {
            var builder = new Builder();
            var root = new Node("");
            builder.stack.add(root);
            MarkupParser parser = { Builder.start, Builder.end, Builder.text, null, null };
            var context = new MarkupParseContext(parser, MarkupParseFlags.TREAT_CDATA_AS_TEXT, builder, null);
            context.parse(xml, xml.length);
            context.end_parse();
            return root;
        }

        // JavaScript's trim() counts Unicode spaces, so a no-break space alone is blank there too.
        private static bool blank(string text) {
            for (int i = 0; i < text.length;) {
                unichar c;
                text.get_next_char(ref i, out c);
                if (!c.isspace()) return false;
            }
            return true;
        }

        private static Error invalid(string message) {
            return new IOError.INVALID_DATA(message);
        }

        private static Error missing(string field) {
            return invalid(_("The MetaInfo is missing: %s").printf(field));
        }

        private static bool is_https(string url) {
            try {
                var uri = Uri.parse(url, UriFlags.PARSE_RELAXED);
                return uri.get_scheme().down() == "https" && uri.get_host() != null && uri.get_host() != "";
            } catch (UriError e) {
                return false;
            }
        }

        public static void check(string xml) throws Error {
            if (Regex.match_simple("<!DOCTYPE|<!ENTITY", xml, RegexCompileFlags.CASELESS))
                throw invalid(_("The MetaInfo must not contain DOCTYPE or ENTITY declarations."));
            Node document;
            try { document = parse(xml); }
            catch (MarkupError e) { throw invalid(_("The MetaInfo is not valid XML: %s").printf(e.message)); }
            if (document.first("components") != null)
                throw invalid(_("AppHub needs one MetaInfo file, not an AppStream collection."));
            var component = document.first("component");
            if (component == null || component.attrs["type"] != "desktop-application")
                throw invalid(_("The MetaInfo must describe one component of type desktop-application."));
            if (component.first("developer_name") != null)
                throw invalid(_("AppHub does not accept %s in the MetaInfo. Use %s.").printf("developer_name", "developer/name"));
            if (component.first("mimetypes") != null)
                throw invalid(_("AppHub does not accept %s in the MetaInfo. Use %s.").printf("mimetypes", "provides/mediatype"));

            var metadata_license = component.first("metadata_license");
            if (metadata_license == null) throw missing("metadata_license");
            if (!spdx_ok(metadata_license.value(), true))
                throw invalid(_("AppHub cannot redistribute MetaInfo under %s. Use a metadata_license such as CC0-1.0 or MIT.")
                    .printf(metadata_license.value()));

            check_descriptions(xml);
            text_field(component.all("name"), "name", 100);
            text_field(component.all("summary"), "summary", 200);
            var developer = component.only("developer");
            text_field(developer != null ? developer.all("name") : new ArrayList<Node>(), "developer/name", 100);

            var license_node = component.first("project_license");
            var license = license_node != null ? license_node.value() : "";
            if (license.has_prefix("LicenseRef-") && license.index_of("=") > 0) license = license.substring(0, license.index_of("="));
            if (license == "") throw missing("project_license");
            if (license.char_count() > 100 || !spdx_ok(license, false))
                throw invalid(_("The MetaInfo project_license is not a valid SPDX expression: %s").printf(license));

            check_urls(component.all("url"));
            check_keywords(component.only("keywords"));

            string[] categories = {};
            var group = component.only("categories");
            if (group != null) {
                // AppHub drops a category element that carries attributes.
                foreach (var category in group.all("category"))
                    if (category.attrs.size() == 0 && category.value() != "") categories += category.value();
            }
            check_category_list(categories);

            var provides = component.only("provides");
            if (provides != null) {
                var seen = new HashSet<string>();
                foreach (var mediatype in provides.all("mediatype")) {
                    var value = mediatype.value();
                    if (mediatype.attrs.size() > 0 || value == "") continue;
                    if (!Regex.match_simple("^[a-z0-9][a-z0-9!#$&^_.+-]*/[a-z0-9][a-z0-9!#$&^_.+-]*$", value, RegexCompileFlags.CASELESS))
                        throw invalid(_("The MetaInfo mediatype %s is not a valid MIME type.").printf(value));
                    if (!seen.add(value.down())) throw invalid(_("The MetaInfo repeats %s: %s").printf("mediatype", value));
                }
                if (seen.size > 100) throw invalid(_("The MetaInfo has more than %d %s.").printf(100, "mediatype"));
            }
        }

        /** The categories of a Flathub or manual source, which AppHub checks like MetaInfo ones. */
        public static void check_categories(Json.Node? node) throws Error {
            string[] categories = {};
            foreach (var item in SubmissionJson.array(node).get_elements())
                categories += item.get_value_type() == typeof(string) ? item.get_string() : "";
            check_category_list(categories);
        }

        private static void check_category_list(string[] categories) throws Error {
            var seen = new HashSet<string>();
            bool main = false;
            foreach (var category in categories) {
                if (!(category in MAIN_CATEGORIES) && !(category in ADDITIONAL_CATEGORIES))
                    throw invalid(_("%s is not an AppHub category.").printf(category));
                if (!seen.add(category)) throw invalid(_("The MetaInfo repeats %s: %s").printf("category", category));
                main = main || category in MAIN_CATEGORIES;
            }
            if (categories.length > 20) throw invalid(_("The MetaInfo has more than %d %s.").printf(20, "category"));
            if (!main) throw invalid(_("AppHub needs a main category, such as Utility, Office, Graphics or Game."));
        }

        // AppHub's localizedText: the first untranslated entry is the default text.
        private static string? localized(ArrayList<Node> nodes, string field, int max) throws Error {
            string? fallback = null;
            var locales = new HashSet<string>();
            foreach (var node in nodes) {
                if (node.attrs.contains("lang")) throw invalid(_("The MetaInfo uses lang on %s. AppHub needs xml:lang.").printf(field));
                var value = node.value();
                if (value == "") continue;
                if (value.char_count() > max) throw invalid(_("The MetaInfo %s is longer than %d characters.").printf(field, max));
                var lang = node.attrs["xml:lang"];
                if (lang == null) {
                    if (fallback == null) fallback = value;
                } else if (!locales.add(locale_key(lang))) {
                    throw invalid(_("The MetaInfo repeats %s: %s").printf(field, lang));
                }
            }
            return fallback;
        }

        private static void text_field(ArrayList<Node> nodes, string field, int max) throws Error {
            if (localized(nodes, field, max) == null) throw missing(field);
        }

        // Intl.getCanonicalLocales then AppHub's locale schema leave only language, script and region.
        private static string locale_key(string lang) throws Error {
            var tag = lang.strip().replace("_", "-");
            if (!Regex.match_simple("^[A-Za-z]{2,3}(-[A-Za-z]{4})?(-([A-Za-z]{2}|[0-9]{3}))?$", tag))
                throw invalid(_("AppHub does not accept the MetaInfo language tag %s.").printf(lang));
            return tag.down();
        }

        private static void check_urls(ArrayList<Node> urls) throws Error {
            string? homepage = null;
            string? repository = null;
            var links = new HashMap<string, string>();
            foreach (var url in urls) {
                var type = url.attrs["type"];
                var value = url.value();
                if (type == null) continue;
                if (type == "homepage" && homepage == null) homepage = value;
                if (type == "vcs-browser" && repository == null) repository = value;
                // The last link of a type wins, as in AppHub.
                if (value != "") links[type] = value;
            }
            if (homepage == null || homepage == "") throw missing("url type=\"homepage\"");
            if (!is_https(homepage)) throw invalid(_("The MetaInfo %s link must use HTTPS.").printf("homepage"));
            if (repository != null && repository != "" && !is_https(repository))
                throw invalid(_("The MetaInfo %s link must use HTTPS.").printf("vcs-browser"));
            foreach (var type in LINK_TYPES)
                if (links.has_key(type) && !is_https(links[type])) throw invalid(_("The MetaInfo %s link must use HTTPS.").printf(type));
        }

        private static void check_keywords(Node? keywords) throws Error {
            if (keywords == null) return;
            var seen = new HashSet<string>();
            foreach (var keyword in keywords.all("keyword")) {
                var list = new ArrayList<Node>();
                list.add(keyword);
                var value = localized(list, "keyword", 100);
                if (value != null && !seen.add(value.down())) throw invalid(_("The MetaInfo repeats %s: %s").printf("keyword", value));
            }
            if (seen.size > 50) throw invalid(_("The MetaInfo has more than %d %s.").printf(50, "keyword"));
        }

        // AppHub matches descriptions in the raw text, release notes included.
        private static void check_descriptions(string xml) throws Error {
            MatchInfo match;
            new Regex("<description([^>]*)>([\\s\\S]*?)</description>").match(xml, 0, out match);
            bool have_default = false;
            var locales = new HashSet<string>();
            while (match.matches()) {
                var attributes = match.fetch(1);
                var body = match.fetch(2);
                MatchInfo lang;
                if (!attributes.contains("xml:lang=")) {
                    if (!have_default) {
                        if (body == "") throw missing("description");
                        check_description(body);
                        have_default = true;
                    }
                } else if (new Regex("xml:lang=[\"']([^\"']+)[\"']").match(attributes, 0, out lang) && body != "") {
                    if (!locales.add(locale_key(lang.fetch(1))))
                        throw invalid(_("The MetaInfo repeats %s: %s").printf("description", lang.fetch(1)));
                    check_description(body);
                }
                match.next();
            }
            if (!have_default) throw missing("description");
        }

        private static void check_description(string body) throws Error {
            Node root;
            try { root = parse("<description>" + body + "</description>"); }
            catch (MarkupError e) { throw invalid(_("The MetaInfo is not valid XML: %s").printf(e.message)); }
            int blocks = 0;
            foreach (var block in root.first("description").children) {
                if (block.name == null) {
                    if (!blank(block.text.str)) throw invalid(_("The MetaInfo description has text outside p, ul and ol."));
                    continue;
                }
                if (block.name == "p") {
                    check_inline(block);
                    if (!block.has_text()) throw invalid(_("The MetaInfo description has an empty paragraph or list."));
                } else if (block.name == "ul" || block.name == "ol") {
                    // Children other than li are skipped, as in AppHub.
                    var items = block.all("li");
                    if (items.size == 0) throw invalid(_("The MetaInfo description has an empty paragraph or list."));
                    if (items.size > 100) throw invalid(_("The MetaInfo has more than %d %s.").printf(100, "li in one list"));
                    foreach (var item in items) {
                        check_inline(item);
                        if (!item.has_text()) throw invalid(_("The MetaInfo description has an empty paragraph or list."));
                    }
                } else {
                    throw invalid(_("The MetaInfo description may use only p, ul, ol, li, em and code, not %s.").printf(block.name));
                }
                blocks++;
            }
            if (blocks == 0) throw missing("description");
            // Old MetaInfo translates inside one description with <p xml:lang>, which counts here.
            if (blocks > 100) throw invalid(_("The MetaInfo has more than %d %s.").printf(100, "p, ul and ol in the description"));
        }

        private static void check_inline(Node node) throws Error {
            foreach (var child in node.children) {
                if (child.name == null) continue;
                if (child.name != "em" && child.name != "code")
                    throw invalid(_("The MetaInfo description may use only p, ul, ol, li, em and code, not %s.").printf(child.name));
                foreach (var inner in child.children)
                    if (inner.name != null)
                        throw invalid(_("The MetaInfo description may use only p, ul, ol, li, em and code, not %s.").printf(inner.name));
            }
        }

        // A loose SPDX grammar (AND binds tighter than OR). AppHub also checks ids against the SPDX
        // list, which is not ported, so any id passes unless `metadata` asks for AppHub's own set.
        private static bool spdx_ok(string expression, bool metadata) {
            string[] tokens = {};
            foreach (var part in Regex.split_simple("([()]|\\s+)", expression))
                if (part.strip() != "") tokens += part;
            int pos = 0;
            try {
                bool suitable = spdx_or(tokens, ref pos, metadata);
                return pos == tokens.length && suitable;
            } catch (Error e) {
                return false;
            }
        }

        private static bool spdx_or(string[] tokens, ref int pos, bool metadata) throws Error {
            bool result = spdx_and(tokens, ref pos, metadata);
            while (pos < tokens.length && tokens[pos].up() == "OR") {
                pos++;
                bool right = spdx_and(tokens, ref pos, metadata);
                result = result || right;
            }
            return result;
        }

        private static bool spdx_and(string[] tokens, ref int pos, bool metadata) throws Error {
            bool result = spdx_atom(tokens, ref pos, metadata);
            while (pos < tokens.length && tokens[pos].up() == "AND") {
                pos++;
                bool right = spdx_atom(tokens, ref pos, metadata);
                result = result && right;
            }
            return result;
        }

        private static bool spdx_id(string token) {
            return Regex.match_simple("^[A-Za-z0-9.:+-]+$", token) && !(token.up() in new string[] { "AND", "OR", "WITH" });
        }

        private static bool spdx_atom(string[] tokens, ref int pos, bool metadata) throws Error {
            if (pos >= tokens.length) throw new IOError.INVALID_DATA("SPDX");
            var token = tokens[pos++];
            if (token == "(") {
                bool inner = spdx_or(tokens, ref pos, metadata);
                if (pos >= tokens.length || tokens[pos++] != ")") throw new IOError.INVALID_DATA("SPDX");
                return inner;
            }
            if (!spdx_id(token)) throw new IOError.INVALID_DATA("SPDX");
            bool exception = pos < tokens.length && tokens[pos].up() == "WITH";
            if (exception) {
                pos++;
                if (pos >= tokens.length || !spdx_id(tokens[pos++])) throw new IOError.INVALID_DATA("SPDX");
            }
            // GFDL-1.3+ parses as GFDL-1.3 with a plus.
            var license = token.has_suffix("+") ? token.substring(0, token.length - 1) : token;
            return !metadata || (!exception && license in METADATA_LICENSES);
        }
    }
}
