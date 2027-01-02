use app_manager_core::installation_registry::FileIdentity;

use super::*;

pub fn test_renamed_app_identity() {
    let registry = InstallationRegistry::new();
    let mut r = InstallationRecord::new("renamed", "Notes", InstallMode::Portable);
    r.original_name = Some("Obsidian".into());
    r.custom_name = Some("Notes".into());
    r.source_checksum = "renamed".into();
    r.source_path = "/tmp/renamed-input.AppImage".into();
    r.installed_path = "/tmp/Obsidian.AppImage".into();
    let r = Record::new(r);
    registry.register(&r);
    // A custom name does not change which app this is.
    assert!(registry.lookup_by_name("Obsidian") == Some(r.clone()));
    assert!(registry.lookup_by_name("Notes").is_none());
    assert!(registry.next_copy_index("Obsidian") == 2);
    assert!(registry.next_copy_index("Notes") == 0);
    registry.unregister(&r.id());
    assert!(registry.list().is_empty());
}

pub fn test_superseded_record_update() {
    let registry = InstallationRegistry::new();
    let mut stale = InstallationRecord::new("old-id", "App", InstallMode::Portable);
    stale.source_checksum = "old-id".into();
    stale.installed_path = "/tmp/Superseded.AppImage".into();
    let stale = Record::new(stale);
    registry.register(&stale);
    // An upgrade: the old record goes and a new id takes the same file.
    registry.unregister(&stale.id());
    let mut current = InstallationRecord::new("new-id", "App", InstallMode::Portable);
    current.source_checksum = "new-id".into();
    current.installed_path = stale.get().installed_path;
    current.updated_at = glib::real_time();
    let current = Record::new(current);
    registry.register(&current);
    // A details page that still holds the old record saves an edit.
    expect_warning("*superseded record old-id*");
    registry.update(&stale, false);
    assert_expected_warnings();
    assert!(registry.list().len() == 1 && registry.list()[0].id() == "new-id");
    // The current record still saves.
    current.edit(|r| r.updates_enabled = false);
    registry.update(&current, false);
    let found = registry
        .lookup_by_installed_path(&current.get().installed_path)
        .unwrap();
    assert!(!found.get().updates_enabled);
    registry.unregister(&current.id());
    assert!(registry.list().is_empty());
}

pub fn test_verified_sha256() {
    let registry = InstallationRegistry::new();
    let mut r = InstallationRecord::new("verified-id", "Verified", InstallMode::Portable);
    r.source_checksum = "verified-id".into();
    r.installed_path = "/tmp/Verified.AppImage".into();
    r.file_fingerprint = Some("1:1:1".into());
    r.verified_sha256 = Some("verified-id".into());
    let r = Record::new(r);
    registry.register(&r);
    assert!(round_trip(&r.get()).verified_sha256.as_deref() == Some("verified-id"));
    assert!(
        round_trip(&InstallationRecord::new(
            "plain",
            "Plain",
            InstallMode::Portable
        ))
        .verified_sha256
        .is_none()
    );
    // Upgrades and restores carry settings through copy_sandbox_from, never the verification.
    let mut next = InstallationRecord::new("next-id", "Verified", InstallMode::Portable);
    next.copy_sandbox_from(&r.get());
    assert!(next.verified_sha256.is_none());
    // The app's own updater replaced the file in place.
    let old = r.get();
    let identity = FileIdentity {
        id: &old.id,
        path: &old.installed_path,
        checksum: &old.source_checksum,
        old_fingerprint: Some("1:1:1"),
    };
    registry.update_file_metadata(&identity, "2:2:2", None);
    let replaced = registry
        .lookup_by_installed_path(&old.installed_path)
        .unwrap();
    assert!(replaced.get().verified_sha256.is_none());
    registry.unregister(&r.id());
    assert!(registry.list().is_empty());
}

/// Text is always valid UTF-8 here, so nothing invalid can be written. A file another program
/// damaged still loads, where Vala's parser refused it whole.
pub fn test_registry_refuses_invalid_utf8() {
    let registry = InstallationRegistry::new();
    let mut r = InstallationRecord::new("utf8-id", "Utf8", InstallMode::Portable);
    r.installed_path = "/tmp/Utf8.AppImage".into();
    r.original_categories = Some("GARBAGE".into());
    registry.register(&Record::new(r));
    let file = app_paths::registry_file();
    let mut data = std::fs::read(&file).unwrap();
    let at = data.windows(7).position(|part| part == b"GARBAGE").unwrap();
    data[at] = 0xb0;
    write_text(&file, data);
    let registry = InstallationRegistry::new();
    assert!(
        registry
            .lookup_by_installed_path("/tmp/Utf8.AppImage")
            .is_some()
    );
    registry.persist(false);
    read_text(&file);
    registry.unregister("utf8-id");
}
