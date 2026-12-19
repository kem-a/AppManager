namespace AppManager.Core {
    /**
     * Small async GET helper for catalog feeds, release metadata, and icons.
     * Requests to api.github.com carry the GitHub token from Preferences when
     * one is enabled, which lifts the anonymous limit of 60 requests an hour.
     */
    public class CatalogHttp : Object {
        private static string? github_token = null;
        private static bool github_token_loaded = false;

        // Re-read the token on the next GitHub request, e.g. each time the dialog opens.
        public static void reload_github_token() {
            github_token_loaded = false;
            github_token = null;
        }

        public static async string get_string(
            string url,
            Cancellable? cancellable = null,
            int max_time_seconds = 60
        ) throws Error {
            var bytes = yield get_bytes(url, cancellable, max_time_seconds);
            return (string) bytes.get_data();
        }

        public static async Bytes get_bytes(
            string url,
            Cancellable? cancellable = null,
            int max_time_seconds = 20
        ) throws Error {
            var token = is_github_api(url) ? load_github_token() : null;
            try {
                return yield fetch(url, token, cancellable, max_time_seconds);
            } catch (CatalogHttpError.REDIRECTED e) {
                // The token is never sent to a redirect target; renamed repositories
                // answer with a redirect, so follow it without credentials.
                return yield fetch(url, null, cancellable, max_time_seconds);
            }
        }

        public static bool looks_like_image(Bytes bytes) {
            if (bytes.length < 4) {
                return false;
            }
            var data = bytes.get_data();
            if (data[0] == 0x89 && data[1] == (uint8) 'P' && data[2] == (uint8) 'N' && data[3] == (uint8) 'G') {
                return true;
            }
            if (data[0] == 0xFF && data[1] == 0xD8) {
                return true;
            }
            if (data[0] == (uint8) 'G' && data[1] == (uint8) 'I' && data[2] == (uint8) 'F') {
                return true;
            }
            if (bytes.length >= 12
                && data[0] == (uint8) 'R' && data[1] == (uint8) 'I' && data[2] == (uint8) 'F' && data[3] == (uint8) 'F'
                && data[8] == (uint8) 'W' && data[9] == (uint8) 'E' && data[10] == (uint8) 'B' && data[11] == (uint8) 'P') {
                return true;
            }
            if (data[0] == (uint8) '<' && (data[1] == (uint8) 's' || data[1] == (uint8) 'S')) {
                return true;
            }
            return false;
        }

        private static async Bytes fetch(
            string url,
            string? token,
            Cancellable? cancellable,
            int max_time_seconds
        ) throws Error {
            var session = new Soup.Session();
            session.user_agent = "AppManager/%s".printf(APPLICATION_VERSION);
            session.timeout = max_time_seconds;
            var message = new Soup.Message("GET", url);
            if (message == null) {
                throw new IOError.INVALID_ARGUMENT("Invalid URL: %s".printf(url));
            }
            if (token != null) {
                message.set_flags(Soup.MessageFlags.NO_REDIRECT);
                message.request_headers.replace("Authorization", "Bearer " + token);
            }

            // The AnyLinux AppImage build only has working TLS inside a session.
            var tls = TlsSession.get_default();
            tls.acquire();
            Bytes? body = null;
            try {
                body = yield session.send_and_read_async(message, Priority.DEFAULT, cancellable);
            } finally {
                tls.release();
            }

            var status = message.get_status();
            if (token != null && status >= 300 && status < 400) {
                throw new CatalogHttpError.REDIRECTED("Redirected");
            }
            if (status < 200 || status >= 300) {
                var detail = "HTTP %u from %s".printf(status, url);
                if (status == 403 && is_github_api(url)) {
                    detail += token == null
                        ? ". GitHub allows a limited number of unauthenticated requests per hour; add a GitHub token in Preferences to raise it."
                        : ". GitHub refused the request; the token may have expired or hit its hourly limit.";
                }
                throw new IOError.FAILED(detail);
            }
            return body;
        }

        private static bool is_github_api(string url) {
            return url.has_prefix("https://api.github.com/");
        }

        private static string? load_github_token() {
            if (!github_token_loaded) {
                github_token_loaded = true;
                github_token = TokenStore.get_update_request_token();
            }
            return github_token;
        }
    }

    public errordomain CatalogHttpError {
        REDIRECTED
    }
}
