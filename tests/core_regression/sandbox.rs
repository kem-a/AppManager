use super::*;

pub fn test_chromium_cache() {
    if app_paths::bwrap_path().is_none() {
        skip("bubblewrap not installed");
        return;
    }
    let root = make_tmp("appmanager-chromium");
    let payload = path!(root, "payload");
    // CEF layout (Karere): the deepest known chrome-sandbox location.
    mkdir(&path!(payload, "usr", "lib", "cef"));
    write_text(&path!(payload, "usr", "lib", "cef", "chrome-sandbox"), "");
    let mut m = SandboxManifest::default();
    m.app_id = "org.example.CacheTest".into();
    m.home = path!(root, "private-home");
    // The --no-sandbox path; the app's own sandbox has its own case.
    m.own_sandbox = "off".into();
    let cache = sandbox_bwrap::host_cache_dir(&m.app_id).unwrap();
    let marker = path!(cache, ".disable-namespaces-check");
    for _ in 0..2 {
        let mut builder = SandboxBwrap::new(&m, &payload);
        let argv = compose(&mut builder, &["two words"]).unwrap();
        assert!(argv[argv.len() - 2] == "--no-sandbox" && argv[argv.len() - 1] == "two words");
        assert!(util::is_regular(&marker));
        builder.close_fds();
        file_utils::remove_dir_recursive(&cache);
    }
    m.full_session_bus = true;
    let mut builder = SandboxBwrap::new(&m, &payload);
    builder.system_bus_socket = Some("/tmp/mock-system-socket".into());
    let argv = compose(&mut builder, &[]).unwrap();
    assert!(has(&argv, "/tmp/mock-system-socket"));
    assert!(has(&argv, "/run/dbus/system_bus_socket"));
    builder.close_fds();
    let custom_cache = path!(util::home_dir(), ".cache", "custom");
    m.env = strings!(format!("XDG_CACHE_HOME={custom_cache}"));
    let mut builder = SandboxBwrap::new(&m, &payload);
    assert!(compose(&mut builder, &[]).is_some());
    assert!(util::is_regular(&path!(
        m.home,
        ".cache",
        "custom",
        ".disable-namespaces-check"
    )));
    builder.close_fds();
    let outside = path!(root, "outside");
    mkdir(&outside);
    symlink(&outside, &path!(m.home, ".cache", "link"));
    m.env = strings!("XDG_CACHE_HOME=".to_owned() + &path!(util::home_dir(), ".cache", "link"));
    expect_warning("*cannot create Chromium namespace marker*");
    let mut builder = SandboxBwrap::new(&m, &payload);
    assert!(compose(&mut builder, &[]).is_none());
    assert_expected_warnings();
    assert!(!exists(&path!(outside, ".disable-namespaces-check")));
    builder.close_fds();
    // sharun layout without the helper (Helium, ChatGPT): the resource pack decides.
    m.env = vec![];
    let no_helper = path!(root, "no-helper");
    mkdir(&path!(no_helper, "bin"));
    let argv = argv_for(&m, &no_helper);
    assert!(!has(&argv, "--no-sandbox"));

    write_text(&path!(no_helper, "bin", "chrome_100_percent.pak"), "");
    let argv = argv_for(&m, &no_helper);
    assert!(argv[argv.len() - 1] == "--no-sandbox");

    file_utils::remove_dir_recursive(&root);
}

pub fn argv_for(manifest: &SandboxManifest, mount_dir: &str) -> Vec<String> {
    let mut builder = SandboxBwrap::new(manifest, mount_dir);
    let argv = compose(&mut builder, &[]).unwrap();
    builder.close_fds();
    argv
}

fn own_sandbox_argv(
    m: &SandboxManifest,
    payload: &str,
    nested: bool,
    args: &[&str],
) -> Vec<String> {
    let mut builder = SandboxBwrap::new(m, payload);
    builder.nested_userns = Some(nested);
    let argv = compose(&mut builder, args).unwrap();
    builder.close_fds();
    argv
}

pub fn test_own_sandbox() {
    let mut r = fixture_record();
    assert!(
        r.sandbox.own_sandbox.is_none() && SandboxManifest::from_record(&r).own_sandbox == "auto"
    );
    // No profile sets or compares it: the label stays and a preset keeps the choice.
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_STANDARD);
    r.sandbox.own_sandbox = Some("off".into());
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_STANDARD);
    let restored = round_trip(&r);
    assert!(restored.sandbox.own_sandbox.as_deref() == Some("off"));
    let mut upgraded = fixture_record();
    upgraded.copy_sandbox_from(&restored);
    assert!(upgraded.sandbox.own_sandbox.as_deref() == Some("off"));
    sandbox_config::apply_preset(&mut upgraded, SANDBOX_PROFILE_STRICT);
    assert!(
        upgraded.sandbox.own_sandbox.as_deref() == Some("off")
            && sandbox_config::detect_profile(&upgraded) == SANDBOX_PROFILE_STRICT
    );
    let manifest = SandboxManifest::from_record(&restored);
    write_manifest(&r, &manifest);
    assert!(read_manifest(&r).own_sandbox == "off");
    let kf = keyfile::parse(&manifest.to_data(&r.name), glib::KeyFileFlags::NONE).unwrap();
    keyfile::remove_key(&kf, "Permissions", "own-sandbox");
    write_text(&app_paths::sandbox_manifest_file(&r.id), kf.to_data());
    assert!(read_manifest(&r).own_sandbox == "auto");
    kf.set_string("Permissions", "own-sandbox", "maybe");
    write_text(&app_paths::sandbox_manifest_file(&r.id), kf.to_data());
    expect_warning("*unsupported policy value*");
    assert!(SandboxManifest::read(&r.id).is_none());
    assert_expected_warnings();

    if app_paths::bwrap_path().is_none() {
        skip("bubblewrap not installed");
        return;
    }
    let root = make_tmp("appmanager-own-sandbox");
    let chromium = path!(root, "chromium");
    let plain = path!(root, "plain");
    mkdir(&path!(chromium, "bin"));
    mkdir(&plain);
    write_text(&path!(chromium, "bin", "chrome_100_percent.pak"), "");
    let mut m = SandboxManifest::default();
    m.app_id = "org.example.OwnSandboxTest".into();
    m.home = path!(root, "private-home");
    let passed = ["--no-sandbox", "two words"];

    // Off: the flag is appended and a passed one is kept.
    m.own_sandbox = "off".into();
    let closed = own_sandbox_argv(&m, &chromium, true, &passed);
    let can_disable = has(&closed, "--disable-userns");
    assert!(
        closed[closed.len() - 3] == "--no-sandbox" && closed[closed.len() - 2] == "--no-sandbox"
    );
    if has(&closed, "--seccomp") {
        // Automatic on a Chromium app: user namespaces open, no flag from anywhere.
        m.own_sandbox = "auto".into();
        let open = own_sandbox_argv(&m, &chromium, true, &passed);
        assert!(!has(&open, "--no-sandbox") && !has(&open, "--disable-userns"));
        assert!(open[open.len() - 1] == "two words");
        // A host that refuses nested namespaces takes the closed path.
        let refused = own_sandbox_argv(&m, &chromium, false, &[]);
        assert!(
            refused[refused.len() - 1] == "--no-sandbox"
                && has(&refused, "--disable-userns") == can_disable
        );
        // Automatic leaves other apps closed; On opens them.
        let mut other = own_sandbox_argv(&m, &plain, true, &[]);
        assert!(has(&other, "--disable-userns") == can_disable && !has(&other, "--no-sandbox"));
        m.own_sandbox = "on".into();
        other = own_sandbox_argv(&m, &plain, true, &[]);
        assert!(!has(&other, "--disable-userns"));
    }
    file_utils::remove_dir_recursive(&sandbox_bwrap::host_cache_dir(&m.app_id).unwrap());
    file_utils::remove_dir_recursive(&root);
}

pub fn test_host_state_hidden() {
    if app_paths::bwrap_path().is_none() {
        skip("bubblewrap not installed");
        return;
    }
    // A folder granted above AppManager's apps, data and cache folders exposes
    // them all, like a granted home does.
    let root = util::dirname(&util::user_data_dir());
    let apps = path!(root, "Applications");
    let shared = path!(apps, "Shared");
    let data = path!(util::user_data_dir(), DATA_DIRNAME);
    let cache_root = path!(util::user_cache_dir(), DATA_DIRNAME);
    let gtk = path!(util::user_config_dir(), "gtk-3.0");
    for dir in [
        &shared,
        &path!(apps, "Other.sandbox"),
        &data,
        &cache_root,
        &gtk,
    ] {
        mkdir(dir);
    }
    let mut m = SandboxManifest::default();
    m.app_id = "org.example.HideTest".into();
    m.appimage = path!(apps, "Fixture");
    m.home = format!("{}.sandbox", m.appimage);
    m.xdg_dirs = strings!("home:rw", "xdg-config/gtk-3.0:rw");
    m.extra_dirs = strings!(format!("{root}:rw"), format!("{shared}:rw"));
    let cache = sandbox_bwrap::host_cache_dir(&m.app_id).unwrap();
    let argv = argv_for(&m, &root);

    let granted = argv_find(&argv, &["--bind-try", &root, &root]);
    let hidden_apps = argv_find(&argv, &["--tmpfs", &apps]);
    assert!(granted.is_some() && hidden_apps > granted);
    assert!(
        argv_find(&argv, &["--tmpfs", &data]) > granted
            && argv_find(&argv, &["--tmpfs", &cache_root]) > granted
    );
    // An explicit grant inside a hidden folder is bound again on top, and so is
    // the app's own cache.
    assert!(argv_find_last(&argv, &["--bind-try", &shared, &shared]) > hidden_apps);
    assert!(
        argv_find_last(&argv, &["--bind", &cache, &cache])
            > argv_find(&argv, &["--tmpfs", &cache_root])
    );
    // The GTK folder lands where the app reads it, over the read-only theming.
    let storage_gtk = "/run/app-manager-home/.config/gtk-3.0";
    let themed = argv_find(&argv, &["--ro-bind-try", &gtk, storage_gtk]);
    assert!(themed.is_some() && argv_find(&argv, &["--bind-try", &gtk, storage_gtk]) > themed);

    // Without the home the grant goes into the private home, and the own cache
    // is still bound again after its parent is hidden.
    m.xdg_dirs = strings!("xdg-config/gtk-3.0:rw");
    let argv = argv_for(&m, &root);

    let home_gtk = path!(util::home_dir(), ".config", "gtk-3.0");
    assert!(
        argv_find(&argv, &["--bind-try", &gtk, &home_gtk])
            > argv_find(&argv, &["--ro-bind-try", &gtk, &home_gtk])
    );
    assert!(
        argv_find_last(&argv, &["--bind", &cache, &cache])
            > argv_find(&argv, &["--tmpfs", &cache_root])
    );

    // A folder granted as such stays visible; a missing one is left alone.
    m.extra_dirs = strings!(format!("{root}:rw"), format!("{data}:rw"));
    let argv = argv_for(&m, &root);

    assert!(
        argv_find(&argv, &["--tmpfs", &data]).is_none()
            && argv_find(&argv, &["--tmpfs", &apps]).is_some()
    );
    let missing = path!(root, "Missing");
    m.appimage = path!(missing, "Fixture");
    let argv = argv_for(&m, &root);

    assert!(argv_find(&argv, &["--tmpfs", &missing]).is_none() && !exists(&missing));
    m.appimage = path!(apps, "Fixture");

    // A grant that resolves into AppManager's own folders, or out of the theming
    // folder it widens, is refused.
    let link = path!(util::user_config_dir(), "gtk-4.0");
    let outside = path!(root, "outside");
    let escape = path!(gtk, "escape");
    mkdir(&outside);
    symlink(&data, &link);
    symlink(&outside, &escape);
    m.xdg_dirs = strings!("xdg-config/gtk-4.0:rw", "xdg-config/gtk-3.0/escape:rw");
    expect_warning("*refusing xdg-config grant gtk-4.0,*");
    expect_warning("*refusing xdg-config grant gtk-3.0/escape,*");
    let argv = argv_for(&m, &root);

    assert_expected_warnings();
    assert!(
        argv_find(
            &argv,
            &[
                "--bind-try",
                &data,
                &path!(util::home_dir(), ".config", "gtk-4.0")
            ]
        )
        .is_none()
    );
    assert!(
        argv_find(
            &argv,
            &[
                "--bind-try",
                &outside,
                &path!(util::home_dir(), ".config", "gtk-3.0", "escape")
            ]
        )
        .is_none()
    );
    util::remove(&link);
    util::remove(&escape);
    util::remove(&outside);
    file_utils::remove_dir_recursive(&apps);
    file_utils::remove_dir_recursive(&cache_root);
}

pub fn test_link_opener() {
    if app_paths::bwrap_path().is_none() {
        skip("bubblewrap not installed");
        return;
    }
    let root = make_tmp("appmanager-links");
    let mut m = SandboxManifest::default();
    m.home = path!(root, "home");
    let mut builder = SandboxBwrap::new(&m, &root);
    builder.link_pipe = Some(path!(root, "open-uri"));
    let argv = compose(&mut builder, &[]).unwrap();
    let script = bound_data(&argv, "/bin/xdg-open");
    let desktop = bound_data(&argv, "/app-manager-open-uri.desktop");
    let mimeapps = bound_data(&argv, "/mimeapps.list");
    builder.close_fds();
    // Web links always leave through the host.
    assert!(script.contains("    http://*|https://*"));
    assert!(desktop.contains("MimeType=x-scheme-handler/http;x-scheme-handler/https;"));
    assert!(mimeapps.contains("x-scheme-handler/https=app-manager-open-uri.desktop\n"));
    // Map links only while the host has an application for them.
    for scheme in sandbox_launcher::MAP_SCHEMES {
        let handled = gio::AppInfo::default_for_uri_scheme(scheme).is_some();
        assert!(script.contains(&format!("|{}:*", scheme)) == handled);
        assert!(desktop.contains(&format!("x-scheme-handler/{};", scheme)) == handled);
        assert!(
            mimeapps.contains(&format!(
                "x-scheme-handler/{}=app-manager-open-uri.desktop\n",
                scheme
            )) == handled
        );
    }
    file_utils::remove_dir_recursive(&root);
}

pub fn test_suspend_scope_name() {
    // A desktop launch scope keeps its app id; only the pid changes.
    assert!(
        sandbox_suspend_guard::scope_name(
            "app-gnome-appmanager\\x2dbitwarden-3869.scope",
            "bitwarden",
            42
        ) == "app-gnome-appmanager\\x2dbitwarden-42.scope"
    );
    // Any other unit gets a name from the app id, escaped the way systemd does.
    assert!(
        sandbox_suspend_guard::scope_name("run-u12.service", "org.example.My-App", 42)
            == "app-appmanager-org.example.My\\x2dApp-42.scope"
    );
    assert!(
        sandbox_suspend_guard::scope_name("session-2.scope", "a", 7) == "app-appmanager-a-7.scope"
    );
}

pub fn test_manifest_by_target() {
    let mut r = fixture_record();
    let image = path!(util::user_data_dir(), "ByTarget.AppImage");
    let link = path!(std::env::var("XDG_BIN_HOME").unwrap(), "by-target-link");
    write_text(&image, "x");
    symlink(&image, &link);
    r.installed_path = image.clone();
    assert!(sandbox_manifest::write_for_record(&r));
    // A launcher that still names a pre-update id finds the manifest by its file,
    // also through a sub-entry's link.
    assert!(sandbox_manifest::find_id_for_target(&image).as_ref() == Some(&r.id));
    assert!(sandbox_manifest::find_id_for_target(&link).as_ref() == Some(&r.id));
    assert!(sandbox_manifest::find_id_for_target("/tmp/Other.AppImage").is_none());
    sandbox_manifest::remove(&r.id);
    assert!(sandbox_manifest::find_id_for_target(&image).is_none());
    util::remove(&link);
    util::remove(&image);
}
