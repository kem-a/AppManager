namespace AppManager.Core {
    /**
     * Unified version comparison and sanitization utilities.
     * Consolidates version handling logic previously scattered across multiple files.
     */
    public class VersionUtils : Object {
        /**
         * Sanitizes a version string by extracting the numeric version portion.
         * Handles common patterns like:
         *   - "v1.2.3" → "1.2.3"
         *   - "desktop-v1.0" → "1.0"
         *   - "1.2.3-beta" → "1.2.3"
         *
         * @param value The raw version string (may include prefixes, suffixes)
         * @return The cleaned numeric version, or null if no version found
         */
        public static string? sanitize(string? value) {
            if (value == null) return null;
            
            var trimmed = value.strip();
            if (trimmed.length == 0) return null;

            // Skip leading channel prefix (e.g., "desktop-v1.0") to get version
            int start = 0;
            for (int i = 0; i < trimmed.length; i++) {
                char ch = trimmed[i];
                if (ch >= '0' && ch <= '9') {
                    start = i;
                    // Include preceding 'v' if present
                    if (i > 0 && (trimmed[i - 1] == 'v' || trimmed[i - 1] == 'V')) {
                        start = i - 1;
                    }
                    break;
                }
            }
            if (start > 0) {
                trimmed = trimmed.substring(start);
            }

            // Strip leading 'v' or 'V'
            if (trimmed.has_prefix("v") || trimmed.has_prefix("V")) {
                trimmed = trimmed.substring(1);
            }

            // Extract numeric version (digits and dots only)
            var builder = new StringBuilder();
            for (int i = 0; i < trimmed.length; i++) {
                char ch = trimmed[i];
                if ((ch >= '0' && ch <= '9') || ch == '.') {
                    builder.append_c(ch);
                } else {
                    break;
                }
            }

            var result = builder.len > 0 ? builder.str.strip() : null;
            return (result != null && result.length > 0) ? result : null;
        }

        /**
         * Compares two version strings.
         * Handles null values, strips prefixes, and compares numeric segments.
         *
         * @param left First version string
         * @param right Second version string
         * @return negative if left < right, 0 if equal, positive if left > right
         */
        public static int compare(string? left, string? right) {
            var a = sanitize(left);
            var b = sanitize(right);
            
            if (a == null && b == null) return 0;
            if (a == null) return -1;
            if (b == null) return 1;

            var left_parts = a.split(".");
            var right_parts = b.split(".");
            var max_parts = int.max(left_parts.length, right_parts.length);

            for (int i = 0; i < max_parts; i++) {
                // CI run ids and timestamps exceed 32 bits. Base 10, or "08" is read as octal.
                int64 lv = i < left_parts.length ? int64.parse(left_parts[i], 10) : 0;
                int64 rv = i < right_parts.length ? int64.parse(right_parts[i], 10) : 0;
                if (lv != rv) {
                    return lv > rv ? 1 : -1;
                }
            }
            // Same numbers: a pre-release ("2.0.0-beta1") is older than the release
            // ("2.0.0"), and beta1 is older than beta2. Any other suffix is ignored.
            int left_stage, right_stage;
            int64 left_number, right_number;
            prerelease(left, out left_stage, out left_number);
            prerelease(right, out right_stage, out right_number);
            if (left_stage != right_stage) {
                return left_stage > right_stage ? 1 : -1;
            }
            if (left_number != right_number) {
                return left_number > right_number ? 1 : -1;
            }
            return 0;
        }

        private const string[] PRERELEASE_MARKERS = { "dev", "nightly", "snapshot", "alpha", "a", "beta", "b", "pre", "rc" };
        private const int[] PRERELEASE_STAGES = { 1, 1, 1, 2, 2, 3, 3, 4, 4 };
        private const int RELEASE_STAGE = 5;

        /**
         * What follows the numeric part of a version: the pre-release stage (dev <
         * alpha < beta < rc < release) and its number. A marker only counts when a
         * digit, a separator or the end follows, so "amd64" or "appimage" is no alpha.
         */
        private static void prerelease(string? value, out int stage, out int64 number) {
            stage = RELEASE_STAGE;
            number = 0;
            if (value == null) return;
            var text = value.strip().down();
            int i = 0;
            while (i < text.length && !(text[i] >= '0' && text[i] <= '9')) i++;
            while (i < text.length && ((text[i] >= '0' && text[i] <= '9') || text[i] == '.')) i++;
            while (i < text.length && (text[i] == '-' || text[i] == '_' || text[i] == '+' || text[i] == '~' || text[i] == '.')) i++;
            var rest = text.substring(i);
            for (int m = 0; m < PRERELEASE_MARKERS.length; m++) {
                var marker = PRERELEASE_MARKERS[m];
                if (!rest.has_prefix(marker)) continue;
                var after = rest.substring(marker.length);
                while (after.length > 0 && (after[0] == '-' || after[0] == '_' || after[0] == '.')) after = after.substring(1);
                if (after.length > 0 && !(after[0] >= '0' && after[0] <= '9')) continue;
                stage = PRERELEASE_STAGES[m];
                number = int64.parse(after, 10);
                return;
            }
        }
    }
}
