namespace AppManager.Core {
    /**
     * A sandboxed app's $XDG_RUNTIME_DIR, shared by its running instances as flatpak
     * shares $XDG_RUNTIME_DIR/.flatpak/<id>/xdg-run. Single-instance apps keep their
     * socket there: VS Code's second launch hands off through
     * vscode-<hash>-main.sock instead of starting a second editor on the profile.
     *
     * Unlike flatpak's, it starts empty whenever no instance runs, as the per-launch
     * tmpfs it replaces did. A fresh pid namespace hands out the same pids again, so
     * a pid file left by an earlier launch would look alive.
     *
     * Layout: $XDG_RUNTIME_DIR/app-manager/run/<16 hex of sha256(app id)>/ with
     * `holders` and `xdg-run`. Every launch holds a shared lock on `holders` while it
     * runs; one that gets an exclusive lock is alone and empties `xdg-run`.
     */
    public class SandboxRuntimeDir {
        public string path { get; private set; default = ""; }

        private string root = "";
        private int ref_fd = -1;

        /**
         * Takes a reference on the app's runtime dir, emptied first when no other
         * launch holds one. Returns null when it cannot be set up; the launch then
         * keeps a private runtime dir.
         */
        public static SandboxRuntimeDir? acquire(string app_id) {
            var id = app_id.strip();
            if (id == "") {
                return null;
            }
            var self = new SandboxRuntimeDir();
            self.root = Path.build_filename(AppPaths.sandbox_runtime_dir, "run",
                Checksum.compute_for_string(ChecksumType.SHA256, id).substring(0, 16));
            self.path = Path.build_filename(self.root, "xdg-run");
            if (DirUtils.create_with_parents(self.root, 0700) != 0) {
                warning("Sandbox: cannot create %s: %s", self.root, Posix.strerror(Posix.errno));
                return null;
            }
            self.ref_fd = Posix.open(Path.build_filename(self.root, "holders"),
                Posix.O_CREAT | Posix.O_RDWR | Posix.O_CLOEXEC, 0600);
            if (self.ref_fd < 0) {
                warning("Sandbox: cannot open %s/holders: %s", self.root, Posix.strerror(Posix.errno));
                return null;
            }
            if (SandboxMount.set_lock(self.ref_fd, Posix.F_WRLCK, false)) {
                remove_tree(self.root, "xdg-run");
                // A conversion, so no other launch can slip in between.
                SandboxMount.set_lock(self.ref_fd, Posix.F_RDLCK, false);
            } else if (!SandboxMount.set_lock(self.ref_fd, Posix.F_RDLCK, true)) {
                warning("Sandbox: cannot lock %s/holders: %s", self.root, Posix.strerror(Posix.errno));
                self.release();
                return null;
            }
            if (DirUtils.create_with_parents(self.path, 0700) != 0) {
                warning("Sandbox: cannot create %s: %s", self.path, Posix.strerror(Posix.errno));
                self.release();
                return null;
            }
            return self;
        }

        /**
         * Drops this launch's reference and empties the directory if it was the
         * last one. Safe to call more than once.
         */
        public void release() {
            if (ref_fd < 0) {
                return;
            }
            // Our own shared lock would grant the exclusive one for free.
            SandboxMount.set_lock(ref_fd, Posix.F_UNLCK, false);
            if (SandboxMount.set_lock(ref_fd, Posix.F_WRLCK, false)) {
                remove_tree(root, "xdg-run");
            }
            Posix.close(ref_fd);
            ref_fd = -1;
        }

        // The app wrote this tree, so no step follows a link: each opens relative
        // to its parent and never follows the last component.
        private static void remove_tree(string parent, string name) {
            int fd = Posix.open(parent, Posix.O_RDONLY | Posix.O_DIRECTORY | Posix.O_CLOEXEC);
            if (fd < 0) {
                return;
            }
            remove_at(fd, name);
            Posix.close(fd);
        }

        private static void remove_at(int parent, string name) {
            // Linux refuses a directory with EISDIR; anything else, a link included, is gone.
            if (Posix.unlinkat(parent, name, 0) == 0 || Posix.errno != Posix.EISDIR) {
                return;
            }
            int fd = Posix.openat(parent, name, Posix.O_RDONLY | Posix.O_DIRECTORY | Posix.O_NOFOLLOW | Posix.O_CLOEXEC);
            if (fd < 0) {
                return;
            }
            var dir = Posix.fdopendir(fd);
            if (dir == null) {
                Posix.close(fd);
                return;
            }
            var names = new Gee.ArrayList<string>();
            unowned Posix.DirEnt? entry;
            while ((entry = Posix.readdir(dir)) != null) {
                var child = (string) entry.d_name;
                if (child != "." && child != "..") {
                    names.add(child);
                }
            }
            foreach (var child in names) {
                remove_at(Posix.dirfd(dir), child);
            }
            Posix.unlinkat(parent, name, Posix.AT_REMOVEDIR);
        }
    }
}
