use super::*;

pub fn test_self_identity() {
    let mut r = InstallationRecord::new("test", "AppManager unrelated", InstallMode::Portable);
    r.desktop_file = "/tmp/AppManager-test/Pinta.desktop".into();
    r.installed_path = "/tmp/AppManager-test/Pinta.AppImage".into();
    assert!(!r.is_self_app());
    assert!(sandbox_config::supports_record(&r));
    r.original_startup_wm_class = Some(APPLICATION_ID.into());
    r.name = "Renamed".into();
    assert!(r.is_self_app());
    assert!(!sandbox_config::supports_record(&r));
    r.original_startup_wm_class = None;
    r.desktop_file = format!("/tmp/{APPLICATION_ID}.desktop");
    assert!(r.is_self_app());
}

// Blue badge rule: from AppHub and updating from the catalog's project.
pub fn test_apphub_badge_source() {
    let catalog = "https://github.com/bitwarden/clients/releases/download/desktop-v2026.11.1/oss-Bitwarden-2026.11.1-x86_64.AppImage";
    let mut r = InstallationRecord::new("badge-test", "Bitwarden", InstallMode::Portable);
    r.original_update_link = Some(catalog.into());
    assert!(!r.updates_from_apphub());
    r.apphub.id = Some("com.bitwarden.desktop".into());
    // Older records: the catalog URL is only the original link.
    assert!(r.updates_from_apphub());
    r.custom_update_link = Some("https://github.com/someone/fork".into());
    assert!(!r.updates_from_apphub());
    r.custom_update_link = Some("https://github.com/bitwarden/clients".into());
    assert!(r.updates_from_apphub());
    r.custom_update_link = Some(CLEARED_VALUE.into());
    assert!(!r.updates_from_apphub());
    r.custom_update_link = None;
    // The package declares its own source: zsync wins, as in the updater.
    r.apphub.download_url = Some(catalog.into());
    r.original_update_link = Some("https://github.com/pkgforge-dev/Bitwarden-AppImage".into());
    r.zsync_update_info = Some(
        "gh-releases-zsync|pkgforge-dev|Bitwarden-AppImage|latest|*x86_64.AppImage.zsync".into(),
    );
    assert!(!r.updates_from_apphub());
    r.original_update_link = Some("https://github.com/bitwarden/clients".into());
    r.zsync_update_info =
        Some("gh-releases-zsync|bitwarden|clients|latest|*x86_64.AppImage.zsync".into());
    assert!(r.updates_from_apphub());
    // An uncatalogued update keeps the catalog URL: saved, and carried to the new record.
    let saved = round_trip(&r);
    assert!(saved.apphub.download_url.as_deref() == Some(catalog) && saved.updates_from_apphub());
    let mut next = InstallationRecord::new("badge-next", "Bitwarden", InstallMode::Portable);
    next.copy_sandbox_from(&r);
    next.original_update_link = Some("https://github.com/pkgforge-dev/Bitwarden-AppImage".into());
    assert!(!next.updates_from_apphub());
    next.original_update_link = Some("https://github.com/bitwarden/clients/releases/download/desktop-v2026.11.2/oss-Bitwarden-2026.11.2-x86_64.AppImage".into());
    assert!(next.updates_from_apphub());
    let mut empty = InstallationRecord::new("badge-empty", "Empty", InstallMode::Portable);
    empty.apphub.id = Some("com.example.Empty".into());
    assert!(!empty.updates_from_apphub());
}

pub fn test_appstream_identity() {
    let mut selector = AppStreamIdentity::new("Pinta.desktop", Some("Pinta"));
    selector.add_xml(
        "<components><component><id>org.unrelated.App</id><name>Other</name></component>\
        <component><id>com.github.PintaProject.Pinta</id><name>Pinta</name>\
        <launchable type='desktop-id'>Pinta.desktop</launchable></component></components>",
    );
    assert!(selector.matched_id().as_deref() == Some("com.github.PintaProject.Pinta"));
    let mut r = InstallationRecord::new("test", "Pinta", InstallMode::Portable);
    r.desktop_file = "/tmp/AppManager/org.example.App-2-1.desktop".into();
    r.copy_index = 2;
    r.appstream_id = selector.matched_id();
    let names = sandbox_identity::own_names_for(&r);
    assert!(
        names.len() == 2
            && names[0] == "org.example.App"
            && Some(&names[1]) == r.appstream_id.as_ref()
    );
    r.appstream_id = Some("org.example.App.desktop".into());
    assert!(sandbox_identity::own_names_for(&r).len() == 1);
    r.appstream_id = Some("org.freedesktop.secrets".into());
    assert!(sandbox_identity::own_names_for(&r).len() == 1);
    selector = AppStreamIdentity::new("Pinta.desktop", Some("Pinta"));
    selector.add_xml(
        "<component><id>org.other.App</id><name>Pinta</name>\
        <launchable type='desktop-id'>Other.desktop</launchable></component>",
    );
    assert!(selector.matched_id().is_none());
    selector.add_xml("<component><id>org.other.App</id><name>Pinta</name></component>");
    selector.add_xml("<component><id>org.second.App</id><name>Pinta</name></component>");
    assert!(selector.matched_id().is_none());
    selector = AppStreamIdentity::new("Pinta.desktop", Some("Pinta"));
    selector.add_xml("<component><id>org.other.App</id><name>Pinta</name></component><broken");
    assert!(selector.matched_id().is_none());
}

pub fn test_custom_app_id() {
    let mut record = InstallationRecord::new("teams-id", "Teams for Linux", InstallMode::Portable);
    record.original_name = Some("Teams for Linux".into());
    record.desktop_file = "/tmp/teams-for-linux.desktop".into();
    record.original_startup_wm_class = Some("teams-for-linux".into());
    assert!(record.get_original_app_id().is_none() && record.get_effective_app_id().is_none());
    record.custom_app_id = Some("com.github.IsmaelMartinez.teams_for_linux".into());
    // Saved to custom.json, so it survives an uninstall and reinstall.
    assert!(record.has_custom_values());
    let mut restored =
        InstallationRecord::new("other-id", "Teams for Linux", InstallMode::Portable);
    restored.apply_history(record.to_custom_values_json().as_object().unwrap());
    assert!(
        restored.get_effective_app_id().as_deref()
            == Some("com.github.IsmaelMartinez.teams_for_linux")
    );
    // The sandbox may own it, with the media name built from it. It is not a declared
    // name, or Restore Default would offer the typed ID itself.
    assert!(
        record.get_original_app_id().is_none()
            && sandbox_identity::declared_names_for(&record).is_empty()
    );
    let owned = sandbox_identity::own_names_for(&record);
    assert!(owned.len() == 1 && Some(&owned[0]) == record.custom_app_id.as_ref());
    assert!(has(
        &sandbox_identity::media_names_for(&record),
        &format!("org.mpris.MediaPlayer2.{}", owned[0])
    ));
    record.installed_path = "/tmp/Teams.AppImage".into();
    sandbox_config::apply_preset(&mut record, SANDBOX_PROFILE_STANDARD);
    assert!(has(
        &sandbox_dbus_proxy::session_rules(&SandboxManifest::from_record(&record), 0),
        &format!("--own={}", owned[0])
    ));
    assert!(sandbox_config::session_rule_covered(
        &record,
        &format!("own:{}", owned[0])
    ));
    // Host services, their parents and incomplete IDs stay refused.
    for refused in [
        "org.freedesktop.secrets",
        "org.gnome.Shell",
        "org.freedesktop",
        "Teams",
        CLEARED_VALUE,
    ] {
        record.custom_app_id = Some(refused.into());
        assert!(sandbox_identity::own_names_for(&record).is_empty());
    }
    record.custom_app_id = Some("com.github.IsmaelMartinez.teams_for_linux".into());

    record.desktop_file = "/tmp/org.example.App.desktop".into();
    assert!(record.get_original_app_id().as_deref() == Some("org.example.App"));
    // The app still claims its declared name, so a custom ID adds to it.
    assert!(sandbox_identity::own_names_for(&record).len() == 2);
    record.custom_app_id = Some(CLEARED_VALUE.into());
    assert!(record.get_effective_app_id().is_none());
    record.custom_app_id = None;
    assert!(record.get_effective_app_id().as_deref() == Some("org.example.App"));
    record.apphub.id = Some("org.example.Listed".into());
    assert!(record.get_effective_app_id().as_deref() == Some("org.example.Listed"));
}

pub fn test_backfill_guard() {
    let registry = InstallationRegistry::new();
    let mut r = fixture_record();
    r.appstream_checked = false;
    r.appstream_id = None;
    let r = Record::new(r);
    let id = r.id();
    registry.register(&r);
    let update = |checked: &InstallationRecord, appstream_id: &str| {
        registry.update_appstream_metadata(checked, Some(appstream_id.into()));
    };
    let mut elsewhere = r.get();
    elsewhere.installed_path = "/old/path".into();
    update(&elsewhere, "org.example.Wrong");
    assert!(!r.get().appstream_checked);
    registry.set_migration_in_progress(true);
    update(&r.get(), "org.example.Wrong");
    assert!(!r.get().appstream_checked);
    registry.set_migration_in_progress(false);
    registry.mark_in_flight(&id);
    update(&r.get(), "org.example.Wrong");
    assert!(!r.get().appstream_checked);
    registry.register(&r);
    update(&r.get(), "org.example.Fixture");
    assert!(r.get().appstream_checked);
    assert_eq!(r.get().appstream_id.as_deref(), Some("org.example.Fixture"));
    assert!(has(
        &read_manifest(&r.get()).own_names,
        "org.example.Fixture"
    ));
    registry.unregister(&id);
    update(&r.get(), "org.example.Wrong");
    assert!(registry.list().is_empty());
}

pub fn test_ownable_names() {
    assert!(sandbox_identity::is_ownable_bus_name("org.example.App"));
    assert!(sandbox_identity::is_ownable_bus_name(
        "org.mpris.MediaPlayer2.Gapless"
    ));
    // Two elements would make "name.*" span a whole vendor namespace.
    assert!(!sandbox_identity::is_ownable_bus_name("org.freedesktop"));
    assert!(!sandbox_identity::is_ownable_bus_name("org.gnome"));
    // A reserved service, a name below it, and a parent namespace of one.
    assert!(!sandbox_identity::is_ownable_bus_name(
        "org.freedesktop.systemd1"
    ));
    assert!(!sandbox_identity::is_ownable_bus_name(
        "org.freedesktop.portal.Desktop"
    ));
    assert!(!sandbox_identity::is_ownable_bus_name(
        "org.freedesktop.Flatpak"
    ));
    assert!(!sandbox_identity::is_ownable_bus_name("org.gnome.Shell"));
    assert!(!sandbox_identity::is_ownable_bus_name(
        "org.freedesktop.impl"
    ));
    assert!(!sandbox_identity::is_ownable_bus_name(
        "org.gnome.evolution"
    ));
    let mut r = InstallationRecord::new("wm", "Wm", InstallMode::Portable);
    r.original_startup_wm_class = Some("org.freedesktop".into());
    assert!(sandbox_identity::own_names_for(&r).is_empty());
}
