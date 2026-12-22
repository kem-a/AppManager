using AppManager.Core;

private void check_staged_updates() throws Error {
    var registry = new InstallationRegistry();
    var settings = new GLib.Settings(APPLICATION_ID);
    var installer = new Installer(registry, settings);
    // Force GitHub lookups through an unavailable loopback proxy.
    settings.set_boolean("github-token-enabled", false);
    var session = new Soup.Session();
    session.proxy_resolver = new SimpleProxyResolver("http://127.0.0.1:0", null);
    var updater = new Updater(registry, installer, session);
    var github = new InstallationRecord("github", "github", InstallMode.PORTABLE);
    github.zsync_update_info = "gh-releases-zsync|example|example|latest|*.zsync";
    try {
        updater.resolve_record_source(github, null);
        assert_not_reached();
    } catch (UpdateSourceError e) {
        assert(e.message != "");
    }
    github.original_update_link = "https://example.org/app.AppImage";
    assert(updater.resolve_record_source(github, null) is DirectUrlSource);

    var staged = new StagedUpdatesManager();
    var results = new Gee.ArrayList<UpdateProbeResult>();

    foreach (var id in new string[] { "announced", "unannounced", "current" }) {
        staged.add(id, id, "2", true);
        var previous = staged.get_for_record(id);
        previous.discovered_at = 123;
        previous.announced = id == "announced";
        previous.failure = "previous failure";
        var record = new InstallationRecord(id, id, InstallMode.PORTABLE);
        var reason = id == "current" ? UpdateSkipReason.ALREADY_CURRENT : UpdateSkipReason.API_UNAVAILABLE;
        results.add(new UpdateProbeResult(record, false, null, reason));
    }
    staged.save();

    var service = new BackgroundUpdateService(settings, registry, installer);
    service.handle_probe_results(results);
    var restored = new StagedUpdatesManager();
    assert(restored.count() == 2);
    assert(restored.get_for_record("current") == null);
    foreach (var update in restored.list()) {
        assert(update.available_version == "2" && update.version_is_release);
        assert(update.discovered_at == 123 && update.failure == "previous failure");
        assert(update.announced == (update.record_id == "announced"));
    }
}

int main() {
    try {
        var root = DirUtils.make_tmp("appmanager-update-state-XXXXXX");
        try {
            Environment.set_variable("XDG_DATA_HOME", root, true);
            Environment.set_variable("XDG_CONFIG_HOME", root, true);
            Environment.set_variable("HOME", root, true);
            Environment.set_variable("GSETTINGS_BACKEND", "memory", true);
            assert(Environment.get_user_data_dir() == root);
            check_staged_updates();
        } finally {
            AppManager.Utils.FileUtils.remove_dir_recursive(root);
        }
    } catch (Error e) {
        printerr("%s\n", e.message);
        return 1;
    }
    return 0;
}
