use super::*;

pub fn test_permission_persistence() {
    let mut r = fixture_record();
    assert!(!r.sandbox.allow_network_info);
    r.sandbox.allow_network_info = true;
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_CUSTOM);
    let restored = round_trip(&r);
    assert!(restored.sandbox.allow_network_info);
    assert!(restored.appstream_id == r.appstream_id && restored.appstream_checked);
    let mut upgraded = fixture_record();
    upgraded.copy_sandbox_from(&restored);
    assert!(upgraded.sandbox.allow_network_info);
    let mut reinstalled = InstallationRecord::new("reinstall", "Fixture", InstallMode::Portable);
    reinstalled.apply_history(r.to_custom_values_json().as_object().unwrap());
    assert!(!reinstalled.sandbox.allow_network_info && reinstalled.sandbox.profile.is_none());
    assert!(reinstalled.appstream_id.is_none() && !reinstalled.appstream_checked);
    let mut old = r.to_json();
    let old = old.as_object_mut().unwrap();
    old.remove("sandbox_allow_network_info");
    old.remove("appstream_id");
    old.remove("appstream_checked");
    let legacy = InstallationRecord::from_json(old);
    assert!(!legacy.sandbox.allow_network_info && !legacy.appstream_checked);
    sandbox_config::apply_preset(&mut upgraded, SANDBOX_PROFILE_STANDARD);
    assert!(!upgraded.sandbox.allow_network_info);
    sandbox_config::apply_preset(&mut upgraded, SANDBOX_PROFILE_STRICT);
    assert!(!upgraded.sandbox.allow_network_info);
    let mut manifest = SandboxManifest::from_record(&r);
    manifest.full_session_bus = true;
    assert!(
        manifest.needs_system_bus() && manifest.needs_bus_proxy() && !manifest.needs_session_bus()
    );
    write_manifest(&r, &manifest);
    let read = read_manifest(&r);
    assert!(read.network_info && read.full_session_bus);
    let kf = keyfile::parse(&manifest.to_data(&r.name), glib::KeyFileFlags::NONE).unwrap();
    keyfile::remove_key(&kf, "Permissions", "network-info");
    write_text(&app_paths::sandbox_manifest_file(&r.id), kf.to_data());
    assert!(!read_manifest(&r).network_info);
}

pub fn test_keyring_permission() {
    let mut r = fixture_record();
    assert!(!r.sandbox.allow_keyring);
    let mut rules = sandbox_dbus_proxy::session_rules(&SandboxManifest::from_record(&r), 0);
    for name in sandbox_dbus_proxy::KEYRING_NAMES {
        assert!(!has(&rules, &format!("--talk={name}")));
    }
    sandbox_config::set_service_access(&mut r, "keyring", true);
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_CUSTOM);
    let manifest = SandboxManifest::from_record(&r);
    assert!(manifest.keyring && manifest.needs_session_bus());
    rules = sandbox_dbus_proxy::session_rules(&manifest, 0);
    assert!(has(&rules, "--talk=org.freedesktop.secrets"));
    assert!(has(&rules, "--talk=org.kde.kwalletd5") && has(&rules, "--talk=org.kde.kwalletd6"));
    assert!(has(&rules, "--talk=org.gnome.keyring.SystemPrompter"));
    assert!(sandbox_config::service_enabled(&r, "keyring"));
    let restored = round_trip(&r);
    assert!(restored.sandbox.allow_keyring);
    let mut upgraded = fixture_record();
    upgraded.copy_sandbox_from(&restored);
    assert!(upgraded.sandbox.allow_keyring);
    sandbox_config::apply_preset(&mut upgraded, SANDBOX_PROFILE_STANDARD);
    assert!(!upgraded.sandbox.allow_keyring);
    write_manifest(&r, &manifest);
    assert!(read_manifest(&r).keyring);
    // An imported rule shows as on, and switching it off removes only that rule.
    let mut imported = fixture_record();
    imported.sandbox.session_rules = strings!("talk:org.kde.kwalletd6", "talk:org.example.Other");
    assert!(sandbox_config::service_enabled(&imported, "keyring"));
    sandbox_config::set_service_access(&mut imported, "keyring", false);
    assert!(!sandbox_config::service_enabled(&imported, "keyring"));
    assert!(
        imported.sandbox.session_rules.len() == 1
            && imported.sandbox.session_rules[0] == "talk:org.example.Other"
    );
    imported.sandbox.allow_dbus = true;
    assert!(sandbox_config::service_has_full_bus(&imported, "keyring"));
}

pub fn test_online_accounts_permission() {
    let mut r = fixture_record();
    assert!(!r.sandbox.allow_online_accounts);
    let mut rules = sandbox_dbus_proxy::session_rules(&SandboxManifest::from_record(&r), 0);
    for name in sandbox_dbus_proxy::ONLINE_ACCOUNTS_NAMES {
        assert!(!has(&rules, &format!("--talk={name}")));
    }
    assert!(!has(&rules, "--talk=org.gnome.evolution.dataserver.*"));
    sandbox_config::set_service_access(&mut r, "online-accounts", true);
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_CUSTOM);
    let manifest = SandboxManifest::from_record(&r);
    assert!(manifest.online_accounts && manifest.needs_session_bus());
    rules = sandbox_dbus_proxy::session_rules(&manifest, 0);
    for name in sandbox_dbus_proxy::ONLINE_ACCOUNTS_NAMES {
        assert!(has(&rules, &format!("--talk={name}")));
    }
    assert!(has(&rules, "--talk=org.gnome.evolution.dataserver.*"));
    // The prompter belongs to Keyring now, so Online accounts alone leaves it out.
    assert!(!has(&rules, "--talk=org.gnome.keyring.SystemPrompter"));
    let restored = round_trip(&r);
    assert!(restored.sandbox.allow_online_accounts);
    let mut upgraded = fixture_record();
    upgraded.copy_sandbox_from(&restored);
    assert!(upgraded.sandbox.allow_online_accounts);
    sandbox_config::apply_preset(&mut upgraded, SANDBOX_PROFILE_STANDARD);
    assert!(!upgraded.sandbox.allow_online_accounts);
    write_manifest(&r, &manifest);
    assert!(read_manifest(&r).online_accounts);
    // An imported exact rule shows as on; switching it off removes equivalent
    // rules but keeps unrelated ones.
    let mut imported = fixture_record();
    imported.sandbox.session_rules = strings!(
        "talk:org.gnome.OnlineAccounts",
        "talk:org.gnome.evolution.dataserver.Sources5",
        "talk:org.example.Other"
    );
    assert!(sandbox_config::service_enabled(
        &imported,
        "online-accounts"
    ));
    sandbox_config::set_service_access(&mut imported, "online-accounts", false);
    assert!(!sandbox_config::service_enabled(
        &imported,
        "online-accounts"
    ));
    assert!(
        imported.sandbox.session_rules.len() == 1
            && imported.sandbox.session_rules[0] == "talk:org.example.Other"
    );
    imported.sandbox.allow_dbus = true;
    assert!(sandbox_config::service_has_full_bus(
        &imported,
        "online-accounts"
    ));
}

pub fn test_screenshot_permission() {
    let mut r = fixture_record();
    assert!(!r.sandbox.allow_screenshots);
    let portal = "--call=org.freedesktop.portal.Desktop=org.freedesktop.portal.Screenshot.*@/org/freedesktop/portal/desktop";
    assert!(!has(
        &sandbox_dbus_proxy::session_rules(&SandboxManifest::from_record(&r), 0),
        portal
    ));
    sandbox_config::set_service_access(&mut r, "screenshots", true);
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_CUSTOM);
    let manifest = SandboxManifest::from_record(&r);
    assert!(manifest.screenshots && manifest.needs_session_bus());
    let rules = sandbox_dbus_proxy::session_rules(&manifest, 0);
    assert!(has(&rules, portal));
    // Only Screenshot and Request calls reach the portal: no talk, no properties.
    let shared = [settings_portal_rules(), idle_inhibit_rules()].concat();
    for rule in rules {
        if !rule.contains("org.freedesktop.portal") || has(&shared, &rule) {
            continue;
        }
        assert!(
            rule.starts_with(
                "--call=org.freedesktop.portal.Desktop=org.freedesktop.portal.Screenshot."
            ) || rule.starts_with(
                "--call=org.freedesktop.portal.Desktop=org.freedesktop.portal.Request.Close@"
            )
        );
    }
    let restored = round_trip(&r);
    assert!(restored.sandbox.allow_screenshots);
    let mut upgraded = fixture_record();
    upgraded.copy_sandbox_from(&restored);
    assert!(upgraded.sandbox.allow_screenshots);
    sandbox_config::apply_preset(&mut upgraded, SANDBOX_PROFILE_STANDARD);
    assert!(!upgraded.sandbox.allow_screenshots);
    write_manifest(&r, &manifest);
    assert!(read_manifest(&r).screenshots);
    r.sandbox.allow_dbus = true;
    assert!(sandbox_config::service_has_full_bus(&r, "screenshots"));
}

pub fn test_screen_sharing_permission() {
    let mut r = fixture_record();
    sandbox_config::apply_preset(&mut r, SANDBOX_PROFILE_STANDARD);
    assert!(
        !r.sandbox.allow_screen_sharing
            && sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_STANDARD
    );
    for rule in sandbox_dbus_proxy::session_rules(&SandboxManifest::from_record(&r), 0) {
        assert!(!rule.contains("ScreenCast") && !rule.contains("portal.Session"));
    }
    sandbox_config::set_service_access(&mut r, "screen-sharing", true);
    assert!(
        sandbox_config::service_enabled(&r, "screen-sharing")
            && !sandbox_config::service_enabled(&r, "screenshots")
    );
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_CUSTOM);
    let manifest = SandboxManifest::from_record(&r);
    let rules = sandbox_dbus_proxy::session_rules(&manifest, 0);
    for rule in sandbox_dbus_proxy::screen_sharing_rules() {
        assert!(has(&rules, &rule));
    }
    // No talk, no properties, no input control.
    for rule in rules {
        assert!(
            !rule.contains("RemoteDesktop") && !rule.contains("=org.freedesktop.DBus.Properties")
        );
        assert!(rule != "--talk=org.freedesktop.portal.Desktop");
    }
    let mut alone = SandboxManifest::default();
    assert!(!alone.needs_session_bus());
    alone.screen_sharing = true;
    assert!(alone.needs_session_bus());
    let restored = round_trip(&r);
    assert!(restored.sandbox.allow_screen_sharing);
    let mut upgraded = fixture_record();
    upgraded.copy_sandbox_from(&restored);
    assert!(upgraded.sandbox.allow_screen_sharing);
    // Flathub never lists it, so its profile keeps the choice; the presets drop it.
    flathub(
        "org.example.Call",
        r#"{"sockets":["wayland"]}"#,
        &mut upgraded,
    );
    assert!(upgraded.sandbox.allow_screen_sharing);
    write_manifest(&r, &manifest);
    assert!(read_manifest(&r).screen_sharing);
    // The AppHub export warns instead of opening the whole portal.
    let (policy, notes) = apphub_submission::sandbox_policy_json(&r);
    let mut warned = false;
    for note in notes {
        warned = warned || note.contains("Screen sharing");
    }
    assert!(warned && !policy.contains("org.freedesktop.portal.Desktop"));
    sandbox_config::apply_preset(&mut upgraded, SANDBOX_PROFILE_STRICT);
    assert!(!upgraded.sandbox.allow_screen_sharing);
    r.sandbox.allow_dbus = true;
    assert!(sandbox_config::service_has_full_bus(&r, "screen-sharing"));
}

// Kiwi Weather asks the Location portal, not GeoClue2.
pub fn test_location_portal() {
    let mut r = fixture_record();
    sandbox_config::apply_preset(&mut r, SANDBOX_PROFILE_STANDARD);
    for rule in sandbox_dbus_proxy::session_rules(&SandboxManifest::from_record(&r), 0) {
        assert!(!rule.contains("portal.Location"));
    }
    sandbox_config::set_service_access(&mut r, "location", true);
    let manifest = SandboxManifest::from_record(&r);
    let rules = sandbox_dbus_proxy::session_rules(&manifest, 0);
    for rule in sandbox_dbus_proxy::location_portal_rules() {
        assert!(has(&rules, &rule));
    }
    for rule in rules {
        assert!(
            !rule.contains("=org.freedesktop.DBus.Properties")
                && rule != "--talk=org.freedesktop.portal.Desktop"
        );
    }
    let mut alone = SandboxManifest::default();
    assert!(!alone.needs_session_bus());
    alone.location = true;
    assert!(alone.needs_session_bus());
    // The AppHub export keeps the switch, not the portal.

    assert!(
        !apphub_submission::sandbox_policy_json(&r)
            .0
            .contains("org.freedesktop.portal.Desktop")
    );
}

pub fn test_home_folder_access() {
    let mut r = fixture_record();
    r.sandbox.other_dirs = strings!("removable-media:ro", "xdg-run/pipewire-0:rw");
    assert!(sandbox_config::folder_access(&r, "home") == 0);
    sandbox_config::set_folder_access(&mut r, "home", 1);
    assert!(sandbox_config::folder_access(&r, "home") == 1);
    sandbox_config::set_folder_access(&mut r, "home", 2);
    assert!(
        sandbox_config::folder_access(&r, "home") == 2 && !has(&r.sandbox.other_dirs, "home:ro")
    );
    assert!(
        has(&r.sandbox.other_dirs, "removable-media:ro")
            && has(&r.sandbox.other_dirs, "xdg-run/pipewire-0:rw")
    );
    assert!(r.sandbox.read_only_dirs.is_empty() || !has(&r.sandbox.read_only_dirs, "home"));
    assert!(has(&SandboxManifest::from_record(&r).xdg_dirs, "home:rw"));
    sandbox_config::set_folder_access(&mut r, "home", 0);
    assert!(sandbox_config::folder_access(&r, "home") == 0 && r.sandbox.other_dirs.len() == 2);
    r.sandbox.other_dirs = vec![];
    sandbox_config::set_folder_access(&mut r, "home", 2);
    sandbox_config::set_folder_access(&mut r, "home", 0);
    assert!(r.sandbox.other_dirs.is_empty());
}

pub fn test_settings_portal() {
    // Every filtered session bus reads the Settings portal: calls and its signal
    // only, besides idle inhibition.
    let manifest = SandboxManifest::from_record(&fixture_record());
    let rules = sandbox_dbus_proxy::session_rules(&manifest, 0);
    assert!(
        sandbox_dbus_proxy::settings_portal_rules()
            .iter()
            .all(|rule| has(&rules, rule))
    );
    for rule in rules {
        if !rule.contains("org.freedesktop.portal") || has(&idle_inhibit_rules(), &rule) {
            continue;
        }
        assert!(rule.starts_with("--call=org.freedesktop.portal.Desktop=org.freedesktop.portal.Settings.*@")
            || rule.starts_with("--broadcast=org.freedesktop.portal.Desktop=org.freedesktop.portal.Settings.SettingChanged@"));
    }
    if app_paths::bwrap_path().is_none() {
        skip("bubblewrap not installed");
        return;
    }
    let root = make_tmp("appmanager-portal");
    let mut m = SandboxManifest::default();
    m.home = path!(root, "home");
    // With a proxy libadwaita follows the portal; without one it needs GSettings.
    m.own_names = strings!("org.example.Fixture");
    assert!(m.needs_session_bus());
    let argv = sandbox::argv_for(&m, &root);
    assert!(
        setenv_value(&argv, "GSETTINGS_BACKEND") == Some("keyfile")
            && setenv_value(&argv, "ADW_DISABLE_PORTAL").is_none()
    );
    assert!(setenv_value(&argv, "WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS") == Some("1"));

    m.own_names = vec![];
    assert!(!m.needs_session_bus());
    let argv = sandbox::argv_for(&m, &root);
    assert!(
        setenv_value(&argv, "GSETTINGS_BACKEND") == Some("keyfile")
            && setenv_value(&argv, "ADW_DISABLE_PORTAL") == Some("1")
    );

    // The full session bus reaches dconf itself.
    m.full_session_bus = true;
    let argv = sandbox::argv_for(&m, &root);
    assert!(
        setenv_value(&argv, "GSETTINGS_BACKEND").is_none()
            && setenv_value(&argv, "ADW_DISABLE_PORTAL").is_none()
    );

    file_utils::remove_dir_recursive(&root);
}

pub fn test_gtk_settings_fonts() {
    // Host font rendering reaches GTK 4 converted as GTK converts the portal's keys.
    let convert = |keys: &str| {
        let namespaces = format!("{{'org.gnome.desktop.interface': {keys}}}");
        let ty = glib::VariantTy::new("a{sa{sv}}").unwrap();
        let namespaces = glib::Variant::parse(Some(ty), &namespaces).unwrap();
        let ini = sandbox_settings::gtk_settings_ini(&namespaces).unwrap();
        let ini = keyfile::parse(&ini, glib::KeyFileFlags::NONE).unwrap();
        move |key: &str| keyfile::string(&ini, "Settings", key).unwrap_or_default()
    };
    let ini = convert(
        "{'font-rendering': <'manual'>, 'font-hinting': <'slight'>, \
         'font-antialiasing': <'grayscale'>, 'font-rgba-order': <'rgb'>}",
    );
    assert_eq!(ini("gtk-font-rendering"), "manual");
    assert_eq!(ini("gtk-xft-hinting"), "1");
    assert_eq!(ini("gtk-xft-hintstyle"), "hintslight");
    assert_eq!(ini("gtk-xft-antialias"), "1");
    assert_eq!(ini("gtk-xft-rgba"), "none");
    let ini = convert(
        "{'font-hinting': <'none'>, 'font-antialiasing': <'rgba'>, 'font-rgba-order': <'bgr'>}",
    );
    assert_eq!(ini("gtk-xft-hinting"), "0");
    assert_eq!(ini("gtk-xft-hintstyle"), "hintnone");
    assert_eq!(ini("gtk-xft-rgba"), "bgr");
    let ini = convert("{'font-antialiasing': <'none'>, 'font-rgba-order': <'rgb'>}");
    assert_eq!(ini("gtk-xft-antialias"), "0");
    assert_eq!(ini("gtk-xft-rgba"), "none");
}

pub fn test_settings_seed() {
    let host = "[org/gnome/desktop/interface]\ncolor-scheme='prefer-dark'\nfont-name='Cantarell 11'\n\n[org/example/app]\nwidth=800\n";
    // First launch: the host's values, the app's own included.
    let current = keyfile::parse(
        &sandbox_settings::merge("", "", host).unwrap(),
        glib::KeyFileFlags::NONE,
    )
    .unwrap();
    assert!(keyfile::value(&current, "org/example/app", "width").as_deref() == Some("800"));
    // The app writes; the host switches scheme and drops the font.
    current.set_value("org/example/app", "width", "1400");
    current.set_value("org/example/app", "tabs", "true");
    let next_host =
        "[org/gnome/desktop/interface]\ncolor-scheme='default'\n\n[org/example/app]\nwidth=800\n";
    let merged = keyfile::parse(
        &sandbox_settings::merge(&current.to_data(), host, next_host).unwrap(),
        glib::KeyFileFlags::NONE,
    )
    .unwrap();
    assert!(
        keyfile::value(&merged, "org/gnome/desktop/interface", "color-scheme").as_deref()
            == Some("'default'")
    );
    assert!(!keyfile::has_key(
        &merged,
        "org/gnome/desktop/interface",
        "font-name"
    ));
    assert!(keyfile::value(&merged, "org/example/app", "width").as_deref() == Some("1400"));
    assert!(keyfile::value(&merged, "org/example/app", "tabs").as_deref() == Some("true"));

    let root = make_tmp("appmanager-settings");
    let home = path!(root, "home");
    mkdir(&home);
    let keyfile = path!(home, ".config", "glib-2.0", "settings", "keyfile");
    assert!(sandbox_settings::apply(&home, host).unwrap_or(false));
    let written = read_text(&keyfile);
    assert!(written.contains("color-scheme='prefer-dark'"));
    // Planted links must not redirect the host-side write.
    let outside = path!(root, "outside");
    mkdir(&outside);
    let target = path!(outside, "target");
    write_text(&target, "keep");
    util::remove(&keyfile);
    symlink(&target, &keyfile);
    assert!(sandbox_settings::apply(&home, host).unwrap_or(false));
    assert!(!util::is_symlink(&keyfile));
    let written = read_text(&target);
    assert!(written == "keep");
    let linked = path!(root, "linked");
    mkdir(&linked);
    symlink(&outside, &path!(linked, ".config"));
    assert!(!sandbox_settings::apply(&linked, host).unwrap_or(false));
    assert!(!exists(&path!(outside, "glib-2.0")));
    file_utils::remove_dir_recursive(&root);
}

pub fn test_system_authentication() {
    let mut r = fixture_record();
    assert!(!r.sandbox.allow_polkit);
    let mut manifest = SandboxManifest::from_record(&r);
    assert!(!manifest.polkit && !manifest.share_processes);
    sandbox_config::set_service_access(&mut r, "system-authentication", true);
    assert!(sandbox_config::service_enabled(&r, "system-authentication"));
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_CUSTOM);
    // Polkit checks the caller's host pid, so the switch also shares host pids.
    manifest = SandboxManifest::from_record(&r);
    assert!(manifest.polkit && manifest.share_processes && manifest.needs_system_bus());
    assert!(!r.sandbox.share_processes);
    let mut rules = sandbox_dbus_proxy::system_rules(&manifest);
    for rule in sandbox_dbus_proxy::polkit_rules() {
        assert!(has(&rules, &rule));
    }
    assert!(!has(&rules, "--talk=org.freedesktop.PolicyKit1"));
    // A full system bus reaches polkit but shares no pids: the switch stays its own.
    let mut full = fixture_record();
    full.sandbox.system_bus = Some("full".into());
    assert!(!sandbox_config::service_enabled(
        &full,
        "system-authentication"
    ));
    assert!(!sandbox_config::service_has_full_bus(
        &full,
        "system-authentication"
    ));
    // Tray names follow the real pid the launcher passes, else the namespace's pid 2.
    assert!(manifest.tray);
    rules = sandbox_dbus_proxy::session_rules(&manifest, 4242);
    assert!(has(
        &rules,
        "--own=org.freedesktop.StatusNotifierItem-4242-1"
    ));
    assert!(has(&rules, "--own=org.kde.StatusNotifierItem-4256-4"));
    assert!(!has(&rules, "--own=org.freedesktop.StatusNotifierItem-2-1"));
    assert!(!has(
        &rules,
        "--own=org.freedesktop.StatusNotifierItem-4257-1"
    ));
    rules = sandbox_dbus_proxy::session_rules(&manifest, 0);
    assert!(has(&rules, "--own=org.freedesktop.StatusNotifierItem-2-1"));
    assert!(has(&rules, "--own=org.freedesktop.StatusNotifierItem-16-4"));
    assert!(!has(
        &rules,
        "--own=org.freedesktop.StatusNotifierItem-17-1"
    ));
    let restored = round_trip(&r);
    assert!(restored.sandbox.allow_polkit);
    let mut upgraded = fixture_record();
    upgraded.copy_sandbox_from(&restored);
    assert!(upgraded.sandbox.allow_polkit);
    sandbox_config::apply_preset(&mut upgraded, SANDBOX_PROFILE_STANDARD);
    assert!(
        !upgraded.sandbox.allow_polkit && !SandboxManifest::from_record(&upgraded).share_processes
    );
    write_manifest(&r, &manifest);
    let read = read_manifest(&r);
    assert!(read.polkit && read.share_processes && read.needs_system_bus());
}

pub fn test_lock_and_sleep_events() {
    // Every profile hears sleep and screen-lock changes, through narrow rules only.
    let r = fixture_record();
    let mut manifest = SandboxManifest::from_record(&r);
    assert!(manifest.needs_system_bus() && manifest.needs_bus_proxy());
    let system = sandbox_dbus_proxy::system_rules(&manifest);
    assert!(
        sandbox_dbus_proxy::logind_rules()
            .iter()
            .all(|rule| has(&system, rule))
    );
    let session = sandbox_dbus_proxy::session_rules(&manifest, 0);
    assert!(
        sandbox_dbus_proxy::screen_lock_rules()
            .iter()
            .all(|rule| has(&session, rule))
    );
    assert!(
        sandbox_dbus_proxy::idle_inhibit_rules()
            .iter()
            .all(|rule| has(&session, rule))
    );
    assert!(
        sandbox_dbus_proxy::app_menu_rules()
            .iter()
            .all(|rule| has(&session, rule))
    );
    assert!(
        sandbox_dbus_proxy::file_manager_rules()
            .iter()
            .all(|rule| has(&session, rule))
    );
    for rule in system {
        assert!(!rule.starts_with("--talk="));
    }
    for rule in session {
        assert!(
            !rule.starts_with("--talk=org.gnome.ScreenSaver")
                && !rule.starts_with("--talk=org.freedesktop.ScreenSaver")
        );
        assert!(!rule.starts_with("--talk=com.canonical.AppMenu.Registrar"));
        assert!(!rule.starts_with("--talk=org.freedesktop.FileManager1"));
    }
    // A store template asking for no system bus still gets none.
    manifest.system_bus_access = "none".into();
    assert!(!manifest.needs_system_bus());
    for rule in sandbox_dbus_proxy::logind_rules() {
        assert!(!has(&sandbox_dbus_proxy::system_rules(&manifest), &rule));
    }
    manifest.bluetooth = true;
    assert!(manifest.needs_system_bus());
    manifest.system_bus_access = "full".into();
    assert!(!manifest.needs_system_bus());
}

pub fn test_security_keys() {
    // YubiKey FIDO interface, then a touchpad, the FIDO page hidden in another
    // item's data, a 4-byte usage page, and a long item to skip.
    assert!(sandbox_bwrap::is_fido_descriptor(&[
        0x06, 0xD0, 0xF1, 0x09, 0x01, 0xA1, 0x01
    ]));
    assert!(!sandbox_bwrap::is_fido_descriptor(&[
        0x05, 0x01, 0x09, 0x02, 0xA1, 0x01
    ]));
    assert!(!sandbox_bwrap::is_fido_descriptor(&[
        0x27, 0x06, 0xD0, 0xF1, 0x00
    ]));
    assert!(sandbox_bwrap::is_fido_descriptor(&[
        0x07, 0xD0, 0xF1, 0x00, 0x00
    ]));
    assert!(sandbox_bwrap::is_fido_descriptor(&[
        0xFE, 0x03, 0x10, 0x06, 0xD0, 0xF1, 0x06, 0xD0, 0xF1
    ]));
    assert!(!sandbox_bwrap::is_fido_descriptor(&[
        0xFE, 0x03, 0x10, 0x06, 0xD0, 0xF1
    ]));
    assert!(!sandbox_bwrap::is_fido_descriptor(&[0x06, 0xD0]));

    let mut r = fixture_record();
    assert!(!r.sandbox.allow_security_keys);
    r.sandbox.allow_security_keys = true;
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_CUSTOM);
    let restored = round_trip(&r);
    assert!(restored.sandbox.allow_security_keys);
    let mut upgraded = fixture_record();
    upgraded.copy_sandbox_from(&restored);
    assert!(upgraded.sandbox.allow_security_keys);
    sandbox_config::apply_preset(&mut upgraded, SANDBOX_PROFILE_STANDARD);
    assert!(!upgraded.sandbox.allow_security_keys);
    let mut manifest = SandboxManifest::from_record(&r);
    assert!(manifest.security_keys);
    write_manifest(&r, &manifest);
    assert!(read_manifest(&r).security_keys);
    if app_paths::bwrap_path().is_none() {
        skip("bubblewrap not installed");
        return;
    }
    let root = make_tmp("appmanager-fido");
    manifest.home = path!(root, "home");
    for granted in [false, true] {
        manifest.security_keys = granted;
        let argv = sandbox::argv_for(&manifest, &root);

        assert!(
            (has(&argv, "/sys/class/hidraw")) == (granted && util::is_dir("/sys/class/hidraw"))
        );
        // Only FIDO nodes, never a keyboard, touchpad or sensor hub.
        for arg in argv {
            if !arg.starts_with("/dev/hidraw") {
                continue;
            }
            let name = util::basename(&arg);
            let descriptor =
                std::fs::read(format!("/sys/class/hidraw/{name}/device/report_descriptor"))
                    .unwrap();
            assert!(granted && sandbox_bwrap::is_fido_descriptor(&descriptor));
        }
    }
    file_utils::remove_dir_recursive(&root);
}

// Issue #217: NVIDIA 560+ needs /sys/module/nvidia*/initstate.
pub fn test_gpu_driver_modules() {
    if app_paths::bwrap_path().is_none() {
        skip("bubblewrap not installed");
        return;
    }
    let modules: Vec<String> = std::fs::read_dir("/sys/module")
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("nvidia"))
        .map(|name| format!("/sys/module/{name}"))
        .collect();
    let root = make_tmp("appmanager-gpu");
    let mut manifest = SandboxManifest::from_record(&fixture_record());
    manifest.home = path!(root, "home");
    for granted in [false, true] {
        manifest.gpu = granted;
        let argv = sandbox::argv_for(&manifest, &root);

        for module in &modules {
            assert!(has(&argv, module) == granted);
        }
        for arg in argv {
            if arg.starts_with("/sys/module/") {
                assert!(granted && util::basename(&arg).starts_with("nvidia"));
            }
        }
    }
    file_utils::remove_dir_recursive(&root);
}

pub fn test_sandbox_history() {
    let mut r = fixture_record();
    r.apphub.policy_customized = true;
    assert!(!r.has_custom_values());
    r.sandbox.profile = Some(SANDBOX_PROFILE_OFF.into());
    r.sandbox.extra_dirs = strings!("/tmp/history-theme:rw");
    assert!(r.has_custom_values());
    let check_keys = |saved: &Value| {
        for key in saved.as_object().unwrap().keys() {
            assert!(!key.starts_with("sandbox_") || key == "sandbox_extra_dirs");
            assert!(!key.starts_with("apphub_"));
        }
    };
    let mut saved = r.to_custom_values_json();
    check_keys(&saved);
    // Simulate old history with a profile, permission grants and provenance.
    saved["sandbox_profile"] = SANDBOX_PROFILE_OFF.into();
    saved["sandbox_allow_music"] = true.into();
    saved["sandbox_allow_network_info"] = true.into();
    saved["apphub_policy_customized"] = true.into();
    saved["apphub_id"] = "org.example.Old".into();
    saved["apphub_policy"] = "{}".into();
    saved["custom_name"] = "Saved name".into();
    let file = app_paths::custom_values_file();
    write_text(&file, json!({ "entries": [saved] }).to_string());
    let store = CustomValuesStore::new();
    let mut fresh = InstallationRecord::new("fresh", "Fixture", InstallMode::Portable);
    store.apply_to_record(&mut fresh);
    assert!(fresh.sandbox.profile.is_none() && !fresh.apphub.policy_customized);
    assert!(!fresh.sandbox.allow_music && !fresh.sandbox.allow_network_info);
    assert!(fresh.custom_name.as_deref() == Some("Saved name"));
    assert!(has(&fresh.sandbox.extra_dirs, "/tmp/history-theme:rw"));
    let migrated: Value = serde_json::from_str(&read_text(&file)).unwrap();
    let migrated = &migrated["entries"][0];
    assert!(!migrated["sandbox_extra_dirs"].is_null() && !migrated["custom_name"].is_null());
    check_keys(migrated);
    // Direct legacy application is safe even before on-disk migration.
    fresh = InstallationRecord::new("direct", "Fixture", InstallMode::Portable);
    fresh.apply_history(saved.as_object().unwrap());
    assert!(
        fresh.sandbox.profile.is_none()
            && !fresh.sandbox.allow_music
            && !fresh.apphub.policy_customized
    );
    assert!(has(&fresh.sandbox.extra_dirs, "/tmp/history-theme:rw"));
}

pub fn test_preset_display() {
    // Standard gives one display per session, Strict Wayland only.
    let mut r = fixture_record();
    assert!(r.sandbox.display.as_deref() == Some("wayland-or-x11") && r.sandbox.allow_x11);
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_STANDARD);
    assert!(SandboxManifest::from_record(&r).display == "wayland-or-x11");
    sandbox_config::apply_preset(&mut r, SANDBOX_PROFILE_STRICT);
    assert!(r.sandbox.display.is_none() && !r.sandbox.allow_x11);
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_STRICT);
    // A Standard record from before keeps Legacy, which no longer matches Standard.
    sandbox_config::apply_preset(&mut r, SANDBOX_PROFILE_STANDARD);
    r.sandbox.display = None;
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_CUSTOM);
}
