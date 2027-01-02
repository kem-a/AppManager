use super::*;

fn detail_fixture(id: &str, url: &str, hash: &str, policy: &str) -> String {
    format!(
        r#"{{"app":{{"id":"{id}","status":"current","sandbox":{policy},"latestRelease":{{"artifacts":[{{"url":"{url}","sha256":"{hash}","installable":true}}]}}}}}}"#
    )
}

const NO_BUSES: &str =
    r#""sessionBus":{"access":"none","rules":[]},"systemBus":{"access":"none","rules":[]}"#;

fn bitwarden_policy_fixture() -> String {
    policy_fixture(false).replace(r#""processes":"isolated""#, r#""processes":"full""#).replace(
        NO_BUSES,
        r#""sessionBus":{"access":"filtered","rules":[{"name":"org.freedesktop.Notifications","access":"talk"},
        {"name":"org.freedesktop.secrets","access":"talk"},{"name":"org.gnome.keyring.SystemPrompter","access":"talk"},
        {"name":"org.kde.StatusNotifierWatcher","access":"talk"},{"name":"org.kde.kwalletd5","access":"talk"},
        {"name":"org.kde.kwalletd6","access":"talk"},{"name":"org.mpris.MediaPlayer2.Bitwarden","access":"own"}]},
        "systemBus":{"access":"filtered","rules":[{"name":"org.freedesktop.PolicyKit1","access":"talk"},
        {"name":"org.freedesktop.login1","access":"talk"}]}"#,
    )
}

pub fn test_apphub_policy() {
    let mut r = fixture_record();
    r.apphub.id = Some("com.github.PintaProject.Pinta".into());
    r.apphub.policy = Some(policy_fixture(false));
    apply_policy(
        "com.github.PintaProject.Pinta",
        &policy_fixture(false),
        &mut r,
    );
    let m = SandboxManifest::from_record(&r);
    assert!(r.sandbox_enabled() && !r.sandbox.allow_network && !r.sandbox.allow_audio);
    assert!(!r.sandbox.allow_downloads && r.sandbox.allow_notifications && r.sandbox.allow_tray);
    assert!(
        m.imported_policy
            && !m.own_names.is_empty()
            && m.xdg_dirs.is_empty()
            && m.needs_bus_proxy()
    );
    assert!(has(&m.own_names, "org.example.Fixture"));
    assert!(m.display == "wayland-or-x11" && m.gpu);
    r.apphub.id = Some("com.github.neithern.g4music".into());
    r.apphub.policy = Some(policy_fixture(true));
    apply_policy("com.github.neithern.g4music", &policy_fixture(true), &mut r);
    assert!(sandbox_config::folder_access(&r, "music") == 1);
    assert!(has(&SandboxManifest::from_record(&r).xdg_dirs, "music:ro"));
    r.apphub.developer = Some("Jonathan Pobst".into());
    r.apphub.developer_url = Some("https://www.pinta-project.com".into());
    r.apphub.page_url = Some("https://xlc-dev.github.io/apphub/apps/pinta/".into());
    let persisted = round_trip(&r);
    assert!(persisted.apphub.id == r.apphub.id && persisted.apphub.policy == r.apphub.policy);
    assert!(
        persisted.apphub.developer.as_deref() == Some("Jonathan Pobst")
            && persisted.apphub.developer_url == r.apphub.developer_url
    );
    assert!(persisted.apphub.page_url == r.apphub.page_url);
    assert!(sandbox_config::folder_access(&persisted, "music") == 1);
    let mut upgraded = fixture_record();
    upgraded.copy_sandbox_from(&persisted);
    assert!(
        sandbox_config::folder_access(&upgraded, "music") == 1
            && upgraded.sandbox.session_bus.as_deref() == Some("none")
    );
    assert!(
        upgraded.apphub.developer.as_deref() == Some("Jonathan Pobst")
            && upgraded.apphub.developer_url == r.apphub.developer_url
    );
    assert!(upgraded.apphub.page_url == r.apphub.page_url);
    let mut default_history =
        InstallationRecord::new("non-store", "Fixture", InstallMode::Portable);
    default_history.apply_history(r.to_custom_values_json().as_object().unwrap());
    assert!(
        default_history.sandbox.profile.is_none() && default_history.sandbox.session_bus.is_none()
    );
    r.apphub.policy_customized = true;
    r.sandbox.profile = Some(SANDBOX_PROFILE_OFF.into());
    r.sandbox.extra_dirs = strings!("/tmp/saved-theme:rw");
    let mut disabled = round_trip(&r);
    assert!(
        disabled.sandbox.profile.as_deref() == Some(SANDBOX_PROFILE_OFF)
            && disabled.apphub.policy_customized
    );
    assert!(has(&disabled.sandbox.extra_dirs, "/tmp/saved-theme:rw"));
    let mut history = InstallationRecord::new("history", "Fixture", InstallMode::Portable);
    history.apply_history(r.to_custom_values_json().as_object().unwrap());
    assert!(!history.apphub.policy_customized && history.sandbox.profile.is_none());
    assert!(has(&history.sandbox.extra_dirs, "/tmp/saved-theme:rw"));
    // Stale history must not replace the provenance of current user settings.
    upgraded.apphub.policy_customized = true;
    upgraded.apply_history(default_history.to_custom_values_json().as_object().unwrap());
    assert!(
        upgraded.apphub.policy_customized && sandbox_config::folder_access(&upgraded, "music") == 1
    );
    let mut legacy = fixture_record();
    legacy.sandbox.extra_dirs = strings!("/tmp/user-theme:rw");
    sandbox_config::apply_preset(&mut legacy, SANDBOX_PROFILE_STRICT);
    assert!(has(&legacy.sandbox.extra_dirs, "/tmp/user-theme:rw"));
    legacy.apphub.policy_customized = false;
    let mut restored = InstallationRecord::new("legacy-history", "Fixture", InstallMode::Portable);
    restored.apply_history(legacy.to_json().as_object().unwrap());
    assert!(
        !restored.apphub.policy_customized
            && restored.sandbox.profile.is_none()
            && has(&restored.sandbox.extra_dirs, "/tmp/user-theme:rw")
    );
    apply_policy(
        "com.github.neithern.g4music",
        &policy_fixture(true),
        &mut restored,
    );
    assert!(
        sandbox_config::folder_access(&restored, "music") == 1
            && has(&restored.sandbox.extra_dirs, "/tmp/user-theme:rw")
    );
    disabled.apply_history(legacy.to_custom_values_json().as_object().unwrap());
    assert!(
        !disabled.sandbox_enabled() && has(&disabled.sandbox.extra_dirs, "/tmp/saved-theme:rw")
    );
    upgraded.sandbox.display = Some("x11".into());
    sandbox_config::apply_preset(&mut upgraded, SANDBOX_PROFILE_STANDARD);
    assert!(
        upgraded.sandbox.session_bus.is_none()
            && upgraded.sandbox.display.as_deref() == Some("wayland-or-x11")
            && upgraded.sandbox.read_only_dirs.is_empty()
    );
}

pub fn test_desktop_services() {
    let mut r = fixture_record();
    r.desktop_file = "/tmp/Gapless.desktop".into();
    r.appstream_id = Some("com.github.neithern.g4music".into());
    let id = "com.github.neithern.g4music";
    apply_policy(id, &desktop_policy_fixture(), &mut r);
    AppHubPolicy::parse(
        id,
        &desktop_policy_fixture().replace(r#""version":2"#, r#""version":2.0"#),
    )
    .unwrap();
    let m = SandboxManifest::from_record(&r);
    assert!(m.notifications && m.media_controls && !m.tray && m.accessibility);
    assert!(sandbox_config::folder_access(&r, "music") == 1);
    let mut rules = sandbox_dbus_proxy::session_rules(&m, 0);
    assert!(has(&rules, "--talk=org.freedesktop.Notifications"));
    assert!(has(&rules, "--own=org.mpris.MediaPlayer2.Gapless"));
    assert!(has(&rules, "--own=com.github.neithern.g4music"));
    assert!(
        !has(&rules, "--talk=org.kde.StatusNotifierWatcher")
            && !has(&rules, "--own=org.mpris.MediaPlayer2.*")
    );
    let mut restored = round_trip(&r);
    assert!(restored.sandbox.allow_media_controls && restored.sandbox.allow_accessibility);
    assert!(has(
        &restored.sandbox.media_names,
        "org.mpris.MediaPlayer2.Gapless"
    ));
    // The imported profile is a first-class entry in the profile menu and can
    // be restored after any permission edit.
    assert!(restored.sandbox.profile.as_deref() == Some(SANDBOX_PROFILE_APPHUB));
    assert!(sandbox_config::has_apphub_profile(&restored));
    assert!(sandbox_config::detect_profile(&restored) == SANDBOX_PROFILE_APPHUB);
    // The app's own sandbox is no part of a template.
    restored.sandbox.own_sandbox = Some("off".into());
    assert!(sandbox_config::detect_profile(&restored) == SANDBOX_PROFILE_APPHUB);
    restored.sandbox.own_sandbox = None;
    restored.sandbox.allow_network = !restored.sandbox.allow_network;
    assert!(sandbox_config::detect_profile(&restored) == SANDBOX_PROFILE_CUSTOM);
    sandbox_config::restore_apphub_profile(&mut restored).unwrap();
    assert!(
        restored.sandbox.profile.as_deref() == Some(SANDBOX_PROFILE_APPHUB)
            && !restored.apphub.policy_customized
    );
    assert!(sandbox_config::detect_profile(&restored) == SANDBOX_PROFILE_APPHUB);
    // A legacy array template keeps its explicit list but unlisted services
    // fall back to the desktop baseline.
    let array_policy = desktop_policy_fixture().replace(
        r#"{"notifications":true,"media-controls":true,"accessibility":true,"system-tray":false}"#,
        r#"["notifications","media-controls","accessibility"]"#,
    );
    let mut array_expected = fixture_record();
    array_expected.desktop_file = "/tmp/Gapless.desktop".into();
    array_expected.appstream_id = Some("com.github.neithern.g4music".into());
    apply_policy(id, &array_policy, &mut array_expected);
    assert!(
        array_expected.sandbox.allow_media_controls && array_expected.sandbox.allow_accessibility
    );
    assert!(array_expected.sandbox.allow_tray);
    r.sandbox.session_rules = strings!(
        "talk:org.freedesktop.Notifications",
        "talk:org.example.Other"
    );
    r.sandbox.system_rules = strings!("talk:org.freedesktop.Notifications");
    r.sandbox.allow_notifications = false;
    assert!(sandbox_config::service_enabled(&r, "notifications"));
    sandbox_config::set_service_access(&mut r, "notifications", false);
    assert!(!sandbox_config::service_enabled(&r, "notifications"));
    assert!(
        has(&r.sandbox.session_rules, "talk:org.example.Other")
            && has(
                &r.sandbox.system_rules,
                "talk:org.freedesktop.Notifications"
            )
    );
    sandbox_config::set_service_access(&mut r, "media-controls", false);
    rules = sandbox_dbus_proxy::session_rules(&SandboxManifest::from_record(&r), 0);
    assert!(!has(&rules, "--own=org.mpris.MediaPlayer2.Gapless"));
    sandbox_config::set_service_access(&mut r, "system-tray", true);
    rules = sandbox_dbus_proxy::session_rules(&SandboxManifest::from_record(&r), 0);
    assert!(
        has(&rules, "--talk=org.kde.StatusNotifierWatcher")
            && !has(&rules, "--own=org.mpris.MediaPlayer2.Gapless")
    );
    assert!(has(&rules, "--own=org.freedesktop.StatusNotifierItem-2-1"));
    sandbox_config::set_service_access(&mut r, "media-controls", true);
    assert!(has(
        &record_rules(&r),
        "--own=org.mpris.MediaPlayer2.Gapless"
    ));
    let mut history = InstallationRecord::new("history", "Gapless", InstallMode::Portable);
    history.apply_history(r.to_custom_values_json().as_object().unwrap());
    assert!(
        history.sandbox.profile.is_none()
            && !history.apphub.policy_customized
            && history.sandbox.media_names.is_empty()
    );
    for (from, to) in [
        ("\"version\":2", "\"version\":3"),
        ("\"version\":2", "\"version\":null"),
        ("\"accessibility\"", "\"unknown\""),
        ("\"notifications\":true", "\"notifications\":\"yes\""),
        ("org.mpris.MediaPlayer2.Gapless", "org.freedesktop.secrets"),
        ("org.mpris.MediaPlayer2.Gapless", "org.mpris.MediaPlayer2.*"),
    ] {
        let bad = desktop_policy_fixture().replace(from, to);
        assert!(AppHubPolicy::parse("org.example.Test", &bad).is_err());
    }
}

pub fn test_additional_session_rules() {
    let mut r = fixture_record();
    r.original_name = Some("Zen Browser".into());
    // Zen Browser's v1 template: every session rule is desktop baseline.
    let policy = policy_fixture(false).replace(
        NO_BUSES,
        r#""sessionBus":{"access":"filtered","rules":[{"name":"org.freedesktop.Notifications","access":"talk"},
        {"name":"org.kde.StatusNotifierWatcher","access":"talk"},{"name":"org.mpris.MediaPlayer2.ZenBrowser","access":"own"}]},
        "systemBus":{"access":"filtered","rules":[{"name":"org.freedesktop.login1","access":"talk"}]}"#,
    );
    apply_policy("app.zen_browser.zen", &policy, &mut r);
    // Notifications and the tray watcher become their switches; the player name stays stored.
    assert!(
        r.sandbox.session_rules.len() == 1
            && r.sandbox.session_rules[0] == "own:org.mpris.MediaPlayer2.ZenBrowser"
    );
    assert!(r.sandbox.allow_notifications && r.sandbox.allow_tray);
    assert!(sandbox_config::additional_session_rules(&r).is_empty());
    assert!(
        r.sandbox.system_rules.len() == 1
            && r.sandbox.system_rules[0] == "talk:org.freedesktop.login1"
    );
    // Without the grant that covers it, a rule is extra access again.
    r.sandbox.allow_media_controls = false;
    let mut extra = sandbox_config::additional_session_rules(&r);
    assert!(extra.len() == 1 && extra[0] == "own:org.mpris.MediaPlayer2.ZenBrowser");
    // The app's own name is the automatic identity, not extra access.
    r.sandbox.session_rules = strings!(
        "own:org.example.Fixture",
        "own:app.zen_browser.zen",
        "own:org.example.Other"
    );
    extra = sandbox_config::additional_session_rules(&r);
    assert!(extra.len() == 1 && extra[0] == "own:org.example.Other");
    r.sandbox.allow_notifications = false;
    r.sandbox.session_rules = strings!("see:org.freedesktop.Notifications");
    assert!(sandbox_config::additional_session_rules(&r).len() == 1);
}

pub fn test_apphub_catalog_binding() {
    let hash = "a".repeat(64);
    let other_hash = "b".repeat(64);
    let url = "https://github.com/example/Pinta/releases/download/v1/Pinta.AppImage";
    let other_url = "https://github.com/example/Other/releases/download/v1/Other.AppImage";
    let detail = detail_fixture("org.example.Pinta", url, &hash, &policy_fixture(false));
    let other = detail_fixture(
        "org.example.Other",
        other_url,
        &other_hash,
        &policy_fixture(true),
    );
    let catalog = json!({ "apps": [
        { "id": "org.example.Other", "release": { "artifacts": [{ "url": other_url, "sha256": other_hash }] } },
        { "id": "org.example.Unreleased", "release": null },
        { "id": "org.example.Pinta", "release": { "artifacts": [{ "url": url, "sha256": hash }] } },
    ] })
    .to_string();
    let catalog_hash = util::sha256(catalog.as_bytes());
    let catalog_path = format!("tuf/{catalog_hash}.catalog.json");
    let targets =
        json!({ "signed": { "targets": { "catalog.json": { "hashes": { "sha256": catalog_hash } } } } })
            .to_string();
    let requests = std::cell::RefCell::new(String::new());
    let fetch = |resource: &str, _: Option<&gio::Cancellable>| {
        *requests.borrow_mut() += &format!("{resource} ");
        Ok(match resource {
            "tuf/targets.json" => targets.clone(),
            "apps/org.example.Pinta.json" => detail.clone(),
            "apps/org.example.Other.json" => other.clone(),
            _ if resource == catalog_path => catalog.clone(),
            _ => return Err(Error::failed(resource)),
        })
    };
    let resolve = |url: &str, hash: &str, id: Option<&str>| {
        AppHubPolicy::resolve(Some(url), hash, id, None, Some(&fetch)).unwrap()
    };
    let policy = resolve(url, &hash, None).unwrap();
    assert!(policy.app_id == "org.example.Pinta" && policy.sha256.as_ref() == Some(&hash));
    // One catalog file, then only the matched app's detail.
    assert_eq!(
        *requests.borrow(),
        format!("tuf/targets.json {catalog_path} apps/org.example.Pinta.json ")
    );
    // A catalog that is not the one targets.json names is refused.
    let altered = |resource: &str, cancellable: Option<&gio::Cancellable>| {
        if resource.ends_with(".catalog.json") {
            Ok(format!("{catalog} "))
        } else {
            fetch(resource, cancellable)
        }
    };
    let refused = AppHubPolicy::resolve(Some(url), &hash, None, None, Some(&altered));
    assert!(matches!(
        refused.err().unwrap().kind,
        Kind::Policy(PolicyError::Invalid)
    ));
    // The developer name is optional: absent in the fixture, read when present.
    assert!(policy.developer.is_none());
    let from_detail =
        |detail: &str, hash: &str| AppHubPolicy::from_detail(detail, Some(url), hash).unwrap();
    let with_developer = detail.replace(
        r#""status""#,
        r#""developer":{"name":" Jonathan Pobst ","url":"https://www.pinta-project.com"},"status""#,
    );
    let developer_policy = from_detail(&with_developer, &hash).unwrap();
    assert_eq!(
        developer_policy.developer.as_deref(),
        Some("Jonathan Pobst")
    );
    assert_eq!(
        developer_policy.developer_url.as_deref(),
        Some("https://www.pinta-project.com")
    );
    // A link that is not http(s) is dropped, the name stays.
    let bad_link = with_developer.replace("https://www.pinta-project.com", "file:///etc/passwd");
    let bad_link = from_detail(&bad_link, &hash).unwrap();
    assert!(bad_link.developer.as_deref() == Some("Jonathan Pobst"));
    assert!(bad_link.developer_url.is_none());
    // The AppHub page is kept only on AppHub's own site.
    assert!(policy.page_url.is_none());
    for (web_url, expected) in [
        (
            "/apphub/apps/pinta/",
            Some("https://xlc-dev.github.io/apphub/apps/pinta/"),
        ),
        ("/apphub/apps/../../evil/", None),
        ("https://evil.example/apphub/apps/pinta/", None),
    ] {
        let with_page = detail.replace(r#""status""#, &format!(r#""webUrl":"{web_url}","status""#));
        assert_eq!(
            from_detail(&with_page, &hash).unwrap().page_url.as_deref(),
            expected
        );
    }
    assert!(resolve(url, &other_hash, None).is_none());
    assert!(resolve(other_url, &hash, None).is_none());
    assert!(resolve(url, &hash, Some("org.example.Other")).is_none());
    assert!(from_detail(&detail, &other_hash).is_none());
    // A sandbox AppManager cannot apply keeps the catalog identity; the installer then needs the
    // sandbox off.
    let fuse = policy_fixture(false).replace(r#"["gpu"]"#, r#"["fuse"]"#);
    let unusable = from_detail(
        &detail_fixture("org.example.Pinta", url, &hash, &fuse),
        &hash,
    )
    .unwrap();
    assert!(unusable.app_id == "org.example.Pinta" && unusable.json.is_none());
    assert_eq!(unusable.download_url.as_deref(), Some(url));
    assert!(unusable.sandbox_error.unwrap().contains("FUSE"));
    let mut r = fixture_record();
    sandbox_config::apply_preset(&mut r, SANDBOX_PROFILE_STANDARD);
    assert!(r.sandbox.allow_network && r.sandbox.allow_audio && r.sandbox.allow_downloads);
    let unavailable =
        |_: &str, _: Option<&gio::Cancellable>| -> Result<String> { Err(Error::failed("offline")) };
    assert!(AppHubPolicy::resolve(Some(url), &hash, None, None, Some(&unavailable)).is_err());
}

pub fn test_imported_switches() {
    // Bitwarden's template: keyring names and PolicyKit1 are switches, not additional rules.
    let mut r = fixture_record();
    r.original_name = Some("Bitwarden".into());
    let policy = AppHubPolicy::parse("com.bitwarden.desktop", &bitwarden_policy_fixture()).unwrap();
    policy.apply(&mut r);
    assert!(
        r.sandbox.allow_keyring
            && r.sandbox.allow_polkit
            && r.sandbox.allow_notifications
            && r.sandbox.allow_tray
    );
    // System authentication shares host processes itself.
    assert!(!r.sandbox.share_processes && SandboxManifest::from_record(&r).share_processes);
    assert!(
        r.sandbox.session_rules.len() == 1
            && r.sandbox.session_rules[0] == "own:org.mpris.MediaPlayer2.Bitwarden"
    );
    assert!(
        r.sandbox.system_rules.len() == 1
            && r.sandbox.system_rules[0] == "talk:org.freedesktop.login1"
    );
    assert!(sandbox_config::additional_session_rules(&r).is_empty());
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_APPHUB);
    let manifest = SandboxManifest::from_record(&r);
    let session = sandbox_dbus_proxy::session_rules(&manifest, 0);
    for name in sandbox_dbus_proxy::KEYRING_NAMES {
        assert!(has(&session, &format!("--talk={name}")));
    }
    // PolicyKit1 narrows to the switch's calls; login1 is applied as written.
    let system = sandbox_dbus_proxy::system_rules(&manifest);
    assert!(
        !has(&system, "--talk=org.freedesktop.PolicyKit1")
            && has(&system, "--talk=org.freedesktop.login1")
    );
    assert!(has(
        &system,
        "--call=org.freedesktop.PolicyKit1=org.freedesktop.PolicyKit1.Authority.CheckAuthorization@/org/freedesktop/PolicyKit1/Authority"
    ));

    // A record imported by an older build is converted once, and stays an AppHub profile.
    let mut old = fixture_record();
    old.original_name = Some("Bitwarden".into());
    policy.apply(&mut old);
    old.sandbox.allow_keyring = false;
    old.sandbox.allow_polkit = false;
    old.sandbox.share_processes = true;
    old.sandbox.session_rules = strings!(
        "talk:org.freedesktop.secrets",
        "talk:org.kde.kwalletd6",
        "own:org.mpris.MediaPlayer2.Bitwarden"
    );
    old.sandbox.system_rules = strings!(
        "talk:org.freedesktop.PolicyKit1",
        "talk:org.freedesktop.login1"
    );
    assert!(sandbox_config::detect_profile(&old) != SANDBOX_PROFILE_APPHUB);
    assert!(sandbox_config::adopt_imported_rules(&mut old));
    assert!(!sandbox_config::adopt_imported_rules(&mut old));
    assert!(sandbox_config::detect_profile(&old) == SANDBOX_PROFILE_APPHUB);

    // Convey: Online accounts brings Contacts and Settings along; Contacts alone does not mean it.
    let mut convey = fixture_record();
    convey.sandbox.session_rules = strings!(
        "talk:org.gnome.OnlineAccounts",
        "talk:org.gnome.Contacts",
        "talk:org.gnome.Settings",
        "talk:org.example.Other"
    );
    assert!(
        sandbox_config::adopt_imported_rules(&mut convey) && convey.sandbox.allow_online_accounts
    );
    assert!(
        convey.sandbox.session_rules.len() == 1
            && convey.sandbox.session_rules[0] == "talk:org.example.Other"
    );
    let mut contacts = fixture_record();
    contacts.sandbox.session_rules =
        strings!("talk:org.gnome.Contacts", "see:org.freedesktop.secrets");
    assert!(
        !sandbox_config::adopt_imported_rules(&mut contacts)
            && !contacts.sandbox.allow_online_accounts
            && !contacts.sandbox.allow_keyring
    );
    assert!(contacts.sandbox.session_rules.len() == 2);
    // System services: each name turns its switch on.
    let mut system_record = fixture_record();
    system_record.sandbox.system_rules = strings!(
        "talk:org.bluez",
        "talk:org.freedesktop.GeoClue2",
        "talk:org.freedesktop.NetworkManager",
        "talk:org.freedesktop.UDisks2"
    );
    assert!(sandbox_config::adopt_imported_rules(&mut system_record));
    assert!(
        system_record.sandbox.allow_bluetooth
            && system_record.sandbox.allow_location
            && system_record.sandbox.allow_network_info
    );
    assert!(
        system_record.sandbox.system_rules.len() == 1
            && system_record.sandbox.system_rules[0] == "talk:org.freedesktop.UDisks2"
    );
    // Turning System authentication off removes an imported PolicyKit1 rule too.
    let mut polkit = fixture_record();
    polkit.sandbox.system_rules = strings!("talk:org.freedesktop.PolicyKit1");
    sandbox_config::set_service_access(&mut polkit, "system-authentication", false);
    assert!(polkit.sandbox.system_rules.is_empty());
}

pub fn test_export_round_trip() {
    // Importing AppManager's own export gives the same switches back, with no rule left over but login1.
    let mut r = fixture_record();
    r.original_name = Some("Example".into());
    for service in [
        "notifications",
        "keyring",
        "online-accounts",
        "bluetooth",
        "location",
        "network-information",
        "system-authentication",
    ] {
        sandbox_config::set_service_access(&mut r, service, true);
    }
    let (json, _) = apphub_submission::sandbox_policy_json(&r);
    let mut back = fixture_record();
    back.original_name = Some("Example".into());
    apply_policy("org.example.Fixture", &json, &mut back);
    assert!(
        back.sandbox.allow_notifications
            && back.sandbox.allow_keyring
            && back.sandbox.allow_online_accounts
    );
    assert!(
        back.sandbox.allow_bluetooth
            && back.sandbox.allow_location
            && back.sandbox.allow_network_info
            && back.sandbox.allow_polkit
    );
    assert!(!back.sandbox.share_processes);
    assert!(sandbox_config::additional_session_rules(&back).is_empty());
    assert!(
        back.sandbox.system_rules.len() == 1
            && back.sandbox.system_rules[0] == "talk:org.freedesktop.login1"
    );
}

pub fn test_custom_bus_rules() {
    assert!(
        sandbox_manifest::valid_rule("talk:org.gnome.Shell")
            && sandbox_manifest::valid_rule("see:org.gnome.Shell")
    );
    assert!(
        !sandbox_manifest::valid_rule("talk:org.gnome.*")
            && !sandbox_manifest::valid_rule("talk:Shell")
    );
    assert!(
        !sandbox_manifest::valid_rule("call:org.gnome.Shell")
            && !sandbox_manifest::valid_rule("talk:")
    );
    // Names below a service's own, never a whole vendor or a reserved service's.
    assert!(
        sandbox_manifest::valid_rule("own:org.mozilla.zen.*")
            && sandbox_manifest::valid_rule("talk:org.gnome.Mutter.IdleMonitor.*")
    );
    assert!(
        !sandbox_manifest::valid_rule("own:org.kde.*")
            && !sandbox_manifest::valid_rule("own:org.freedesktop.systemd1.*")
    );
    assert!(
        !sandbox_manifest::valid_rule("talk:org.*")
            && !sandbox_manifest::valid_rule("talk:org.gnome.Shell*")
    );
    assert!(
        sandbox_config::session_rule_service("talk:org.freedesktop.Notifications")
            == Some("notifications")
    );
    assert!(sandbox_config::session_rule_service("talk:org.gnome.Shell").is_none());
    let mut r = fixture_record();
    r.sandbox.allow_media_controls = true;
    r.sandbox.session_rules = strings!("own:org.mpris.MediaPlayer2.Fixture", "see:org.example.Old");
    sandbox_config::set_additional_session_rules(&mut r, &strings!("talk:org.gnome.Shell"));
    // The hidden player name stays, the listed rule is replaced.
    assert!(
        r.sandbox.session_rules.len() == 2
            && has(
                &r.sandbox.session_rules,
                "own:org.mpris.MediaPlayer2.Fixture"
            )
    );
    let extra = sandbox_config::additional_session_rules(&r);
    assert!(extra.len() == 1 && extra[0] == "talk:org.gnome.Shell");
    assert!(has(
        &sandbox_dbus_proxy::session_rules(&SandboxManifest::from_record(&r), 0),
        "--talk=org.gnome.Shell"
    ));
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_CUSTOM);
    sandbox_config::set_additional_session_rules(&mut r, &[]);
    assert!(
        r.sandbox.session_rules.len() == 1
            && r.sandbox.session_rules[0] == "own:org.mpris.MediaPlayer2.Fixture"
    );
    // Names the page refuses because the list would hide them.
    assert!(sandbox_config::session_rule_covered(
        &r,
        "own:org.mpris.MediaPlayer2.Fixture"
    ));
    assert!(sandbox_config::session_rule_covered(
        &r,
        "own:org.example.Fixture"
    ));
    assert!(!sandbox_config::session_rule_covered(
        &r,
        "talk:org.gnome.Shell"
    ));
    // A template without a session bus still gets the proxy for a typed rule.
    let mut none = fixture_record();
    none.sandbox.session_bus = Some("none".into());
    sandbox_config::set_additional_session_rules(&mut none, &strings!("talk:org.gnome.Shell"));
    let m = SandboxManifest::from_record(&none);
    assert!(
        m.needs_bus_proxy()
            && has(
                &sandbox_dbus_proxy::session_rules(&m, 0),
                "--talk=org.gnome.Shell"
            )
    );
}

pub fn test_export_custom_grants() {
    let mut r = fixture_record();
    r.original_name = Some("Example".into());
    let home = util::home_dir();
    let games = format!("{home}/Games");
    r.sandbox.extra_dirs = strings!(format!("{games}:rw"), "/opt/data");
    sandbox_config::set_additional_session_rules(&mut r, &strings!("talk:org.gnome.Shell"));
    let (json, notes) = apphub_submission::sandbox_policy_json(&r);
    let policy: Value = serde_json::from_str(&json).unwrap();
    let access = |node: &Value, key: &str, wanted: &str| {
        let mut entries = node.as_array().unwrap().iter();
        entries
            .find(|entry| entry[key] == wanted)
            .map(|entry| entry["access"].clone())
    };
    // Home-relative, so the template names no user.
    assert_eq!(
        access(&policy["filesystem"], "location", "~/Games"),
        Some(json!("read-write"))
    );
    assert_eq!(
        access(&policy["filesystem"], "location", "/opt/data"),
        Some(json!("read-only"))
    );
    assert!(!json.contains(&format!("{home}/")));
    let bus = &policy["sessionBus"];
    assert_eq!(
        access(&bus["rules"], "name", "org.gnome.Shell"),
        Some(json!("talk"))
    );
    assert_eq!(bus["access"], "filtered");
    assert!(!notes.iter().any(|note| note.starts_with("Custom folder")));
    // Submit and install both accept the paths (AppHub sandbox v1 since 2026-12-14). The
    // template keeps them as listed and the manifest binds them like custom folders.
    apphub_policy::validate_listing(&policy).unwrap();
    let mut imported = fixture_record();
    apply_policy("org.example.Fixture", &json, &mut imported);
    assert!(has(&imported.sandbox.other_dirs, "~/Games:rw"));
    assert!(has(&imported.sandbox.other_dirs, "/opt/data:ro"));
    let m = SandboxManifest::from_record(&imported);
    assert!(has(
        &m.extra_dirs,
        &(sandbox_config::canonicalize(&games) + ":rw")
    ));
    assert!(has(
        &m.extra_dirs,
        &sandbox_config::canonicalize("/opt/data")
    ));
    for entry in m.xdg_dirs {
        assert!(!entry.starts_with("~/") && !entry.starts_with("/"));
    }
    // They go back to AppHub as listed.
    let again: Value =
        serde_json::from_str(&apphub_submission::sandbox_policy_json(&imported).0).unwrap();
    assert_eq!(again["filesystem"], policy["filesystem"]);
    for bad in [
        "~/../etc",
        "/opt//data",
        "relative/path",
        "/opt/data/",
        "~",
        "/",
        "~/",
        "/opt/da\\u0001ta",
    ] {
        let bad = json.replace("\"/opt/data\"", &format!("\"{bad}\""));
        let bad: Value = serde_json::from_str(&bad).unwrap();
        assert!(apphub_policy::validate_listing(&bad).is_err());
    }
}

// Switchcraft's AppHub sandbox as listed on 2026-12-14, the first listing with a folder path.
const SWITCHCRAFT_SANDBOX: &str = r#"{"network":"none","audio":"none","display":"wayland-or-x11","processes":"isolated","ipc":false,
"filesystem":[{"location":"downloads","access":"read-write"},{"location":"pictures","access":"read-only"},{"location":"~/.config","access":"read-write"}],
"devices":["gpu"],"sessionBus":{"access":"full","rules":[]},
"systemBus":{"access":"filtered","rules":[{"name":"org.freedesktop.GeoClue2","access":"talk"},{"name":"org.freedesktop.login1","access":"talk"}]}}"#;

pub fn test_apphub_template_paths() {
    let mut r = fixture_record();
    apply_policy("com.github.Switchcraft", SWITCHCRAFT_SANDBOX, &mut r);
    assert!(has(&r.sandbox.other_dirs, "~/.config:rw"));
    let config = sandbox_config::canonicalize(&path!(util::home_dir(), ".config"));
    let mut m = SandboxManifest::from_record(&r);
    assert!(has(&m.extra_dirs, &format!("{config}:rw")));
    let exported: Value =
        serde_json::from_str(&apphub_submission::sandbox_policy_json(&r).0).unwrap();
    let listed: Value = serde_json::from_str(SWITCHCRAFT_SANDBOX).unwrap();
    assert_eq!(exported["filesystem"], listed["filesystem"]);

    // Parents are bound first, so the inner rule wins. AppManager's own folders are never granted.
    let home = util::home_dir();
    let mut nested = fixture_record();
    nested.sandbox.other_dirs = strings!(
        "~/appmanager-test/inner:rw",
        "~/appmanager-test:ro",
        path!(util::user_data_dir(), DATA_DIRNAME, "sandbox") + ":rw"
    );
    expect_warning("*inside AppManager's own folders*");
    let paths = SandboxManifest::from_record(&nested);
    assert_expected_warnings();
    assert!(paths.extra_dirs.len() == 2);
    assert!(
        paths.extra_dirs[0] == sandbox_config::canonicalize(&format!("{home}/appmanager-test"))
    );
    assert!(
        paths.extra_dirs[1]
            == sandbox_config::canonicalize(&format!("{home}/appmanager-test/inner")) + ":rw"
    );

    if app_paths::bwrap_path().is_none() {
        return;
    }
    let root = make_tmp("appmanager-paths");
    m.home = path!(root, "home");
    let argv = sandbox::argv_for(&m, &root);
    assert!(argv_find(&argv, &["--bind-try", &config, &config]).is_some());
    file_utils::remove_dir_recursive(&root);
}

pub fn test_install_link_encoding() {
    let url = "https://github.com/example/App/releases/download/v1%402026/App.AppImage?token=a%26b&download=1";
    let hash = "a".repeat(64);
    let escaped = glib::Uri::escape_string(url, None::<&str>, false);
    let link =
        appimg_link::AppimgLink::parse(&format!("appimg://install?url={escaped}&sha256={hash}"))
            .unwrap();
    assert!(link.url == url && link.sha256 == Some(hash));
}

pub fn test_apphub_invalid_policy() {
    let no_rules = r#""none","rules":[]"#;
    let rule = |name: &str| {
        let rules = format!(r#""filtered","rules":[{{"name":"{name}","access":"own"}}]"#);
        policy_fixture(false).replace(no_rules, &rules)
    };
    for json in [
        "{}".to_owned(),
        "[]".to_owned(),
        policy_fixture(false).replace(r#""ipc":false"#, r#""ipc":"false""#),
        policy_fixture(false).replace(no_rules, r#""filtered","rules":[]"#),
        policy_fixture(false).replace(r#"["gpu"]"#, r#"["fuse"]"#),
        rule("org.freedesktop.secrets"),
    ] {
        assert!(
            AppHubPolicy::parse("org.example.Test", &json).is_err(),
            "{json}"
        );
    }
    let json = rule("org.example.Test");
    let mut r = fixture_record();
    apply_policy("org.example.Test", &json, &mut r);
    let m = SandboxManifest::from_record(&r);
    assert!(m.needs_session_bus() && m.needs_system_bus());
    // Exact imported rules stay exact; the automatic app identity is a
    // separate namespace derived from the desktop/AppStream identity.
    assert!(has(&m.session_rules, "own:org.example.Test"));
    assert!(!m.session_rules[0].starts_with("own:org.example.Test.*"));
    assert!(has(&m.own_names, "org.example.Fixture"));
}
