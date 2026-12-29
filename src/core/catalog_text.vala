namespace AppManager.Core {
    public class CatalogText : Object {
        public static string collapse_space(string text) {
            try {
                var regex = new Regex("\\s+");
                return regex.replace(text, -1, 0, " ").strip();
            } catch (RegexError e) {
                return text.strip();
            }
        }

        public static string strip_html(string text) {
            var without_tags = text;
            try {
                var regex = new Regex("<[^>]*>");
                without_tags = regex.replace(text, -1, 0, " ");
            } catch (RegexError e) {
                without_tags = text;
            }
            without_tags = without_tags
                .replace("&amp;", "&")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&#39;", "'")
                .replace("&nbsp;", " ");
            return collapse_space(without_tags);
        }

        public static string truncate(string text, int max_chars) {
            var clean = collapse_space(text);
            if (clean.char_count() <= max_chars) {
                return clean;
            }
            return clean.substring(0, clean.index_of_nth_char(max_chars)).strip() + "…";
        }

        public static string brief_error(string message) {
            var line = message.split("\n")[0].strip();
            return truncate(line, 280);
        }
    }
}
