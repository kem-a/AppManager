using GLib;

namespace AppManager.Core {

    /**
     * TLS trust for the AnyLinux AppImage build. Its bundled GnuTLS asks
     * p11-kit for the trust store, and quick-sharun patched p11-kit to
     * find its trust module under fixed /tmp/<token> paths. Every user of
     * one build shares those names, /tmp's sticky bit lets only the first
     * user own them, and whoever creates them chooses the module that is
     * loaded.
     *
     * So the host CA bundle becomes the TLS backend's default database
     * before the first fetch: GnuTLS then never asks p11-kit and nothing
     * under /tmp is read. A session's own tls_database is not enough: the
     * backend still loads its default for every new connection.
     *
     * The bundle is read through a persistent per-user link under
     * XDG_CONFIG_HOME, the path quick-sharun gives the trust module, so a
     * CA file the user keeps there still counts.
     *
     * When APPDIR is unset (native install), every public method is a
     * no-op.
     */
    public class TlsSession : Object {
        public delegate void Scope() throws Error;

        // const: a static array is only filled once the class is instantiated.
        private const string[] POSSIBLE_CA_BUNDLES = {
            "/etc/ssl/certs/ca-certificates.crt",
            "/etc/pki/tls/cert.pem",
            "/etc/pki/tls/cacert.pem",
            "/etc/ssl/cert.pem",
            "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
            "/var/lib/ca-certificates/ca-bundle.pem"
        };

        private static Mutex mutex;
        private static bool ready = false;

        /** Every network fetch runs inside one, so trust is set up first. */
        public static void with_session(Scope scope) throws Error {
            ensure_database();
            scope();
        }

        private static void ensure_database() throws Error {
            mutex.lock();
            try {
                if (ready) return;
                var appdir = Environment.get_variable("APPDIR");
                if (appdir != null && appdir.strip() != "") {
                    string? source = null;
                    foreach (var p in POSSIBLE_CA_BUNDLES) {
                        if (FileUtils.test(p, FileTest.IS_REGULAR)) {
                            source = p;
                            break;
                        }
                    }
                    if (source == null) {
                        // Never fall back to p11-kit and its /tmp paths.
                        throw new FileError.NOENT("TlsSession: no CA bundle found on this system");
                    }
                    var link = ensure_host_ca_link(source);
                    TlsBackend.get_default().set_default_database(TlsFileDatabase.@new(link));
                }
                // A failed setup is tried again by the next fetch.
                ready = true;
            } finally {
                mutex.unlock();
            }
        }

        private static string ensure_host_ca_link(string source) throws FileError {
            // quick-sharun changed p11-kit-trust.so's patched trust path in
            // September 2026. Creating the old /tmp link leaves it empty (#209).
            var directory = Path.build_filename(Environment.get_user_config_dir(), "anylinux-ca");
            var link = Path.build_filename(directory, "trust-anchors.pem");
            // Keep an existing usable bundle, including user-managed CA files.
            if (FileUtils.test(link, FileTest.IS_REGULAR)) return link;
            if (DirUtils.create_with_parents(directory, 0700) != 0) {
                throw new FileError.FAILED("TlsSession: mkdir %s failed: %s",
                                          directory, Posix.strerror(Posix.errno));
            }
            if (Posix.symlink(source, link) == 0) return link;
            int link_error = Posix.errno;
            if (link_error != Posix.EEXIST || !FileUtils.test(link, FileTest.IS_SYMLINK)) {
                throw new FileError.FAILED("TlsSession: symlink %s failed: %s",
                                          link, Posix.strerror(link_error));
            }
            // Repair a dangling link atomically so another process never sees
            // the trust path disappear while it is loading its CA database.
            var temporary = Path.build_filename(directory, ".trust-anchors-" + Uuid.string_random());
            if (Posix.symlink(source, temporary) != 0) {
                throw new FileError.FAILED("TlsSession: symlink %s failed: %s",
                                          temporary, Posix.strerror(Posix.errno));
            }
            if (FileUtils.rename(temporary, link) != 0) {
                int err = Posix.errno;
                Posix.unlink(temporary);
                throw new FileError.FAILED("TlsSession: rename %s failed: %s",
                                          link, Posix.strerror(err));
            }
            return link;
        }
    }
}
