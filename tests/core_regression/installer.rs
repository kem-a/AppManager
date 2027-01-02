use app_manager_core::app_autostart::OwnAutostart;
use app_manager_core::installer::BinLauncher;
use gio::prelude::*;

use super::*;

/// Restores the applications folder setting and deletes the fixture, also after a failure.
struct AppsFolder {
    settings: gio::Settings,
    previous: String,
    delete: Vec<String>,
}

impl AppsFolder {
    fn use_folder(apps: &str, delete: &[&str]) -> Self {
        let settings = gio::Settings::new(APPLICATION_ID);
        let previous = settings.string("applications-dir").to_string();
        mkdir(apps);
        settings.set_string("applications-dir", apps).unwrap();
        AppsFolder {
            settings,
            previous,
            delete: delete.iter().map(ToString::to_string).collect(),
        }
    }
}

impl Drop for AppsFolder {
    fn drop(&mut self) {
        let _ = self.settings.set_string("applications-dir", &self.previous);
        for path in &self.delete {
            file_utils::remove_dir_recursive(path);
        }
    }
}

pub fn test_bin_launchers() {
    let root = path!(util::user_data_dir(), "launcher-fixture");
    let apps = path!(root, "apps");
    let _folder = AppsFolder::use_folder(&apps, &[&root]);
    let installer = Installer::new(InstallationRegistry::new());
    let installed = path!(apps, "Quoted ' app.AppImage");
    let mut record =
        InstallationRecord::new("launcher-test", "Launcher test", InstallMode::Portable);
    record.installed_path = installed.clone();
    record.source_path = installed.clone();
    record.source_checksum = "launcher-test".into();
    record.desktop_file = path!(root, "fixture.desktop");
    write_text(&installed, "fixture");
    write_text(
        &record.desktop_file,
        "[Desktop Entry]\nType=Application\nName=Fixture\nExec=true\n",
    );
    let record = Record::new(record);
    let slug = "launcher-test";
    let path = path!(app_paths::local_bin_dir(), slug);
    let use_profile =
        |record: &Record, profile| record.edit(|r| sandbox_config::apply_preset(r, profile));
    let ensure = |record: &Record| {
        let target = record.with(|r| r.installed_path.clone());
        installer.ensure_bin_launcher(record, &target, slug)
    };
    let created = |record: &Record| ensure(record) == BinLauncher::Created(path.clone());

    assert!(created(&record));
    assert_eq!(util::read_link(&path).unwrap(), installed);
    use_profile(&record, SANDBOX_PROFILE_STANDARD);
    assert!(created(&record));
    assert!(!util::is_symlink(&path));
    assert!(read_text(&path).contains("sandbox-run --id=launcher-test --target="));
    assert!(util::is_executable(&path));
    assert!(created(&record));

    // A wrapper for another record is not ours to replace or remove.
    let mut other = InstallationRecord::new("other-launcher", "Other", InstallMode::Portable);
    // Another executable: since e434ce7 a launcher for the same file is ours
    // whatever record id it carries (an upgrade changes the id).
    other.installed_path = path!(apps, "Other.AppImage");
    write_text(&other.installed_path, "fixture");
    let other = Record::new(other);
    use_profile(&other, SANDBOX_PROFILE_STANDARD);
    expect_warning("*Failed to create application wrapper*");
    assert!(ensure(&other) == BinLauncher::NameTaken);
    assert_expected_warnings();
    other.edit(|r| r.bin_symlink = Some(path.clone()));
    assert!(installer.remove_bin_launcher(&other));
    assert!(exists(&path));

    use_profile(&record, SANDBOX_PROFILE_OFF);
    assert!(created(&record));
    assert_eq!(util::read_link(&path).unwrap(), installed);
    use_profile(&record, SANDBOX_PROFILE_STANDARD);
    assert!(created(&record));
    record.edit(|r| r.bin_symlink = Some(path.clone()));
    assert!(installer.remove_bin_launcher(&record));
    assert!(!exists(&path));

    // Foreign scripts and dangling symlinks survive both launcher modes and removal.
    const FOREIGN_SCRIPT: &str = "#!/bin/sh\nexit 42\n";
    for foreign_link in [false, true] {
        let foreign_target = path!(root, "missing-foreign-target");
        if foreign_link {
            symlink(&foreign_target, &path);
        } else {
            write_text(&path, FOREIGN_SCRIPT);
        }
        for (profile, warning) in [
            (SANDBOX_PROFILE_OFF, "*Not linking*"),
            (
                SANDBOX_PROFILE_STANDARD,
                "*Failed to create application wrapper*",
            ),
        ] {
            use_profile(&record, profile);
            expect_warning(warning);
            assert!(ensure(&record) == BinLauncher::NameTaken);
            assert_expected_warnings();
            record.edit(|r| r.bin_symlink = Some(path.clone()));
            assert!(installer.remove_bin_launcher(&record));
            if foreign_link {
                assert_eq!(util::read_link(&path).unwrap(), foreign_target);
            } else {
                assert_eq!(read_text(&path), FOREIGN_SCRIPT);
            }
        }
        std::fs::remove_file(&path).unwrap();
    }

    let launcher = ensure(&record);
    assert!(launcher == BinLauncher::Created(path.clone()));
    record.edit(|r| r.bin_symlink = launcher.path());
    installer.uninstall(&record, true, false).unwrap();
    assert!(!exists(&path));
}

// Issue #236: Categories restore to the bundled value. A record from before they were
// tracked keeps the line in its desktop file when another setting is edited.
pub fn test_desktop_categories() {
    let root = path!(util::user_data_dir(), "categories-fixture");
    let apps = path!(root, "apps");
    let _folder = AppsFolder::use_folder(&apps, &[&root]);
    let installer = Installer::new(InstallationRegistry::new());
    let mut record =
        InstallationRecord::new("categories-test", "Categories test", InstallMode::Portable);
    record.source_checksum = "categories-test".into();
    record.installed_path = path!(apps, "Fixture.AppImage");
    record.source_path = record.installed_path.clone();
    record.desktop_file = path!(root, "fixture.desktop");
    write_text(&record.installed_path, "fixture");
    write_text(
        &record.desktop_file,
        "[Desktop Entry]\nType=Application\nName=Fixture\nExec=true\nCategories=Graphics;\n",
    );
    let desktop_file = record.desktop_file.clone();
    let applied = |record: &InstallationRecord| {
        installer.apply_customizations(&Record::new(record.clone()));
        DesktopEntry::open(&desktop_file).categories
    };

    let mut legacy = round_trip(&record);
    assert!(legacy.original_categories.is_none());
    legacy.custom_keywords = Some("edited;".into());
    assert_eq!(applied(&legacy).as_deref(), Some("Graphics;"));

    record.original_categories = Some("Graphics;".into());
    record.custom_categories = Some("Utility;".into());
    assert_eq!(applied(&record).as_deref(), Some("Utility;"));
    record.custom_categories = None;
    assert_eq!(applied(&record).as_deref(), Some("Graphics;"));
    record.custom_categories = Some(CLEARED_VALUE.into());
    assert!(applied(&record).is_none());

    // A bundle without Categories: "" survives the registry and restores to none.
    // Custom values persist in custom.json, as the registry loads them.
    record.original_categories = Some("".into());
    record.custom_categories = Some("Utility;".into());
    let mut saved = round_trip(&record);
    saved.apply_history(record.to_custom_values_json().as_object().unwrap());
    record = saved;
    assert!(
        record.original_categories.as_deref() == Some("")
            && record.custom_categories.as_deref() == Some("Utility;")
    );
    assert_eq!(applied(&record).as_deref(), Some("Utility;"));
    record.custom_categories = None;
    assert!(applied(&record).is_none());
}

// Sidebar filter: only freedesktop main categories count; Audio and Video fold into AudioVideo.
pub fn test_main_categories() {
    let main = |categories| desktop_entry::main_categories(Some(categories));
    assert_eq!(
        main("Qt;KDE;Graphics;2DGraphics;RasterGraphics;"),
        ["Graphics"]
    );
    assert_eq!(main("Audio;Video;AudioVideo;Player;"), ["AudioVideo"]);
    assert_eq!(main(" Utility ;Office;Utility;"), ["Utility", "Office"]);
    assert!(main("GTK;GNOME;").is_empty());
    assert!(desktop_entry::main_categories(None).is_empty());
}

pub fn test_login_autostart() {
    let root = path!(util::user_data_dir(), "autostart-fixture");
    let autostart = path!(util::user_config_dir(), "autostart");
    mkdir(&root);
    mkdir(&autostart);
    let mut record =
        InstallationRecord::new("autostart-test", "Autostart test", InstallMode::Portable);
    record.installed_path = path!(root, "Clock.AppImage");
    record.desktop_file = path!(root, "clock.desktop");
    write_text(&record.installed_path, "fixture");
    write_text(
        &record.desktop_file,
        format!(
            "[Desktop Entry]\nType=Application\nName=Clock\nExec=\"{}\" --verbose %U\n",
            record.installed_path
        ),
    );
    let entry = app_autostart::entry_path(&record.desktop_file).unwrap();

    // The switch writes the menu Exec line with the login arguments, after the delay.
    record.autostart_enabled = true;
    record.custom_autostart_args = Some(r#"--hidden "two words""#.into());
    record.custom_autostart_delay = 5;
    app_autostart::sync_record(&record);
    let mut text = read_text(&entry);
    assert!(text.contains("X-AppManager-Autostart-User=true"));
    assert!(text.contains(r#"--verbose "--hidden" "two words""#));
    assert!(text.contains("sleep 5; exec") && !text.contains("%U"));
    assert!(!app_autostart::reconcile(&mut record));

    // The app's own entry wins. A temporary mount program fails at login.
    let mut own = path!(autostart, "clock.desktop");
    write_text(
        &own,
        "[Desktop Entry]\nType=Application\nName=Clock\nExec=/tmp/.mount_ClockXYZ/clock\n",
    );
    assert!(app_autostart::own_entry(&record) == OwnAutostart::Broken);
    write_text(
        &own,
        "[Desktop Entry]\nType=Application\nName=Clock\nHidden=true\nExec=/tmp/.mount_ClockXYZ/clock\n",
    );
    assert!(app_autostart::own_entry(&record) == OwnAutostart::None);
    util::remove(&own);
    own = path!(autostart, "Clock App.desktop");
    write_text(
        &own,
        format!(
            "[Desktop Entry]\nType=Application\nName=Clock\nExec=env A=1 \"{}\"\n",
            record.installed_path
        ),
    );
    assert!(app_autostart::own_entry(&record) == OwnAutostart::Enabled);
    assert!(app_autostart::reconcile(&mut record) && !record.autostart_enabled);
    assert!(!exists(&entry));
    util::remove(&own);

    // An entry removed outside AppManager turns the switch off.
    record.autostart_enabled = true;
    app_autostart::sync_record(&record);
    util::remove(&entry);
    assert!(app_autostart::reconcile(&mut record) && !record.autostart_enabled);

    // Sandboxed: sandbox-run keeps the switch's entry, rewritten for the sandbox.
    sandbox_config::apply_preset(&mut record, SANDBOX_PROFILE_STANDARD);
    write_text(
        &record.desktop_file,
        format!(
            "[Desktop Entry]\nType=Application\nName=Clock\nExec=/opt/app-manager sandbox-run --id=autostart-test \"--target={}\" -- %U\n",
            record.installed_path
        ),
    );
    record.autostart_enabled = true;
    app_autostart::sync_record(&record);
    assert!(read_text(&entry).contains("sandbox-run --id=autostart-test"));
    let home = sandbox_config::sandbox_home_path(&record);
    assert!(app_autostart::sync(&record.id, &home, &record.desktop_file));
    assert!(read_text(&entry).contains("X-AppManager-Autostart-User=true"));

    // The app's own sandboxed entry replaces it, and its removal ends both.
    let private_dir = app_autostart::private_dir(&home);
    mkdir(&private_dir);
    let private_entry = path!(private_dir, "clock.desktop");
    write_text(
        &private_entry,
        "[Desktop Entry]\nType=Application\nName=Clock\nExec=/tmp/.mount_x/clock --tray\n",
    );
    assert!(app_autostart::sync(&record.id, &home, &record.desktop_file));
    text = read_text(&entry);
    assert!(text.contains(r#""--tray""#) && !text.contains("X-AppManager-Autostart-User"));
    assert!(app_autostart::own_entry(&record) == OwnAutostart::Enabled);
    assert!(app_autostart::reconcile(&mut record) && !record.autostart_enabled);
    util::remove(&private_entry);
    assert!(!app_autostart::sync(
        &record.id,
        &home,
        &record.desktop_file
    ));
    assert!(!exists(&entry));

    // Uninstall removes the switch's entry too.
    record.autostart_enabled = true;
    app_autostart::sync_record(&record);
    assert!(exists(&entry));
    app_autostart::remove(&record.desktop_file);
    assert!(!exists(&entry));
}

// Moves one portable app with its side folders from old_base to new_base and
// checks that everything arrived. new_base may be on another filesystem.
fn migrate_fixture(old_base: &str, new_base: &str) {
    let _folder = AppsFolder::use_folder(old_base, &[new_base, old_base]);
    let registry = InstallationRegistry::new();
    let installed = path!(old_base, "Migrate.AppImage");
    let mut record = InstallationRecord::new("migrate-test", "Migrate", InstallMode::Portable);
    record.source_checksum = "migrate-test".into();
    record.installed_path = installed.clone();
    let suffixes = [".home", ".config", ".sandbox"];
    write_text(&installed, "fixture");
    for suffix in suffixes {
        mkdir(&format!("{installed}{suffix}/sub"));
        write_text(&format!("{installed}{suffix}/sub/data"), suffix);
    }
    let record = Record::new(record);
    registry.register(&record);

    path_migration_service::migrate(&registry, old_base, new_base, new_base, |_, _| {}).unwrap();
    registry.set_migration_in_progress(false);

    let moved = path!(new_base, "Migrate.AppImage");
    assert!(record.with(|r| r.installed_path == moved) && util::is_regular(&moved));
    for suffix in suffixes {
        assert_eq!(read_text(&format!("{moved}{suffix}/sub/data")), suffix);
        assert!(!exists(&format!("{installed}{suffix}")));
    }
    registry.unregister("migrate-test");
}

pub fn test_migration_side_folders() {
    let root = path!(util::user_data_dir(), "migration-fixture");
    migrate_fixture(&path!(root, "old"), &path!(root, "new"));
    // Another filesystem: GIO cannot rename a directory across, it has to be copied.
    let other = glib::mkdtemp("/dev/shm/appmanager-migrate-XXXXXX");
    let Some(other) = other else {
        skip("no second filesystem to move to");
        return;
    };
    std::fs::remove_dir(&other).unwrap();
    migrate_fixture(&path!(root, "old"), other.to_str().unwrap());
}
