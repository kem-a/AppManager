//! Core regression cases. A few arguments print proxy rules for the Python suites instead.

#![allow(clippy::field_reassign_with_default, clippy::useless_vec)]

use app_manager_core::apphub_policy::PolicyError;
use app_manager_core::error::{Error, Kind, Result};
use app_manager_core::sandbox_bwrap::SandboxBwrap;
use app_manager_core::sandbox_dbus_proxy::*;
use app_manager_tests::prelude::*;

mod apphub;
mod crypto;
mod files;
mod flathub;
mod identity;
mod installer;
mod permissions;
mod registry;
mod sandbox;
mod updates;
mod wayland;

fn fixture_record() -> InstallationRecord {
    let mut r = InstallationRecord::new("fixture", "Fixture", InstallMode::Portable);
    r.source_checksum = "fixture".into();
    r.source_path = "/tmp/input.AppImage".into();
    r.installed_path = "/tmp/Fixture.AppImage".into();
    r.desktop_file = "/tmp/Fixture.desktop".into();
    r.appstream_id = Some("org.example.Fixture".into());
    r.appstream_checked = true;
    sandbox_config::apply_preset(&mut r, SANDBOX_PROFILE_STANDARD);
    r
}

fn policy_fixture(music: bool) -> String {
    let access = if music { "full" } else { "none" };
    let filesystem = if music {
        r#"[{"location":"music","access":"read-only"}]"#
    } else {
        "[]"
    };
    format!(
        "{{\"network\":\"{access}\",\"audio\":\"{access}\",\"display\":\"wayland-or-x11\",\"processes\":\"isolated\",\
        \"ipc\":false,\"filesystem\":{filesystem},\"devices\":[\"gpu\"],\
        \"sessionBus\":{{\"access\":\"none\",\"rules\":[]}},\"systemBus\":{{\"access\":\"none\",\"rules\":[]}}}}"
    )
}

fn desktop_policy_fixture() -> String {
    policy_fixture(true).replace(
        "{\"network\":",
        "{\"version\":2,\"desktopServices\":{\"notifications\":true,\"media-controls\":true,\
        \"accessibility\":true,\"system-tray\":false},\
        \"ownership\":{\"mediaPlayers\":[\"org.mpris.MediaPlayer2.Gapless\"]},\"network\":",
    )
}

/// Applies a Flathub permission object and returns what was skipped.
fn flathub(id: &str, permissions: &str, record: &mut InstallationRecord) -> Vec<String> {
    FlathubPermissions::parse(id, &flathub::flathub_fixture(permissions))
        .unwrap()
        .apply(record)
}

fn apply_policy(id: &str, policy: &str, record: &mut InstallationRecord) {
    AppHubPolicy::parse(id, policy).unwrap().apply(record);
}

fn write_manifest(record: &InstallationRecord, manifest: &SandboxManifest) {
    write_text(
        &app_paths::sandbox_manifest_file(&record.id),
        manifest.to_data(&record.name),
    );
}

fn read_manifest(record: &InstallationRecord) -> SandboxManifest {
    SandboxManifest::read(&record.id).expect("a readable manifest")
}

fn compose(builder: &mut SandboxBwrap, args: &[&str]) -> Option<Vec<String>> {
    let args: Vec<_> = args.iter().map(Into::into).collect();
    let argv = builder.compose("/tmp/Fixture.AppImage", &args)?;
    Some(
        argv.into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect(),
    )
}

fn setenv_value<'a>(argv: &'a [String], name: &str) -> Option<&'a str> {
    let at = argv
        .windows(2)
        .position(|pair| pair[0] == "--setenv" && pair[1] == name)?;
    argv.get(at + 2).map(String::as_str)
}

/// Index of the first of these argument sequences.
fn argv_find(argv: &[String], wanted: &[&str]) -> Option<usize> {
    argv.windows(wanted.len()).position(|part| part == wanted)
}

fn argv_find_last(argv: &[String], wanted: &[&str]) -> Option<usize> {
    argv.windows(wanted.len()).rposition(|part| part == wanted)
}

/// A generated file the sandbox gets through --ro-bind-data.
fn bound_data(argv: &[String], suffix: &str) -> String {
    let at = argv
        .windows(3)
        .position(|part| part[0] == "--ro-bind-data" && part[2].ends_with(suffix))
        .unwrap();
    let mut buffer = [0u8; 4096];
    let fd = argv[at + 1].parse().unwrap();
    // SAFETY: reads into the buffer, at most its size.
    let count = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
    assert!(count > 0);
    String::from_utf8(buffer[..count as usize].to_vec()).unwrap()
}

/// The rules of the manifest a record gives.
fn record_rules(record: &InstallationRecord) -> Vec<String> {
    session_rules(&SandboxManifest::from_record(record), 0)
}

fn printed_rules(args: &[&str]) -> Option<Vec<String>> {
    Some(match args {
        ["--desktop-service-rules", rest @ ..] => {
            let mut r = fixture_record();
            r.appstream_id = Some("com.github.neithern.g4music".into());
            AppHubPolicy::parse("com.github.neithern.g4music", &desktop_policy_fixture())
                .unwrap()
                .apply(&mut r);
            if rest == ["off"] {
                r.sandbox.session_rules = strings![
                    "talk:org.freedesktop.Notifications",
                    "own:org.mpris.MediaPlayer2.Gapless",
                ];
                sandbox_config::set_service_access(&mut r, "notifications", false);
                sandbox_config::set_service_access(&mut r, "media-controls", false);
            }
            record_rules(&r)
        }
        ["--apphub-proxy-rules"] => {
            let policy = policy_fixture(false).replacen(
                "\"none\",\"rules\":[]",
                "\"filtered\",\"rules\":[{\"name\":\"org.freedesktop.NetworkManager\",\"access\":\"talk\"},\
                {\"name\":\"org.example.App\",\"access\":\"own\"},{\"name\":\"org.example.Visible\",\"access\":\"see\"}]",
                usize::MAX,
            );
            let mut record = fixture_record();
            AppHubPolicy::parse("org.example.App", &policy)
                .unwrap()
                .apply(&mut record);
            let manifest = SandboxManifest {
                session_bus_access: record.sandbox.session_bus.unwrap_or_default(),
                session_rules: record.sandbox.session_rules,
                ..Default::default()
            };
            session_rules(&manifest, 0)
        }
        ["--network-info-rules"] => network_info_rules(),
        ["--polkit-rules"] => polkit_rules(),
        ["--automatic-rules"] => [
            logind_rules(),
            screen_lock_rules(),
            idle_inhibit_rules(),
            app_menu_rules(),
            file_manager_rules(),
        ]
        .concat(),
        _ => return None,
    })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Some(rules) = printed_rules(&args) {
        for rule in rules {
            println!("{rule}");
        }
        return;
    }
    let root = isolate("appmanager-core");
    let status = run(&[
        ("/files/recursive-delete", files::test_recursive_delete),
        ("/files/read-only-squashfs", files::test_read_only_squashfs),
        ("/files/read-only-dwarfs", files::test_read_only_dwarfs),
        ("/files/hidden-folders", files::test_hidden_folders),
        ("/identity/self", identity::test_self_identity),
        ("/apphub/badge-source", identity::test_apphub_badge_source),
        ("/installer/bin-launchers", installer::test_bin_launchers),
        ("/autostart/login-switch", installer::test_login_autostart),
        ("/installer/categories", installer::test_desktop_categories),
        ("/desktop/main-categories", installer::test_main_categories),
        ("/identity/appstream", identity::test_appstream_identity),
        ("/identity/custom-app-id", identity::test_custom_app_id),
        (
            "/permissions/persistence",
            permissions::test_permission_persistence,
        ),
        ("/permissions/keyring", permissions::test_keyring_permission),
        (
            "/permissions/online-accounts",
            permissions::test_online_accounts_permission,
        ),
        (
            "/permissions/screenshots",
            permissions::test_screenshot_permission,
        ),
        (
            "/permissions/screen-sharing",
            permissions::test_screen_sharing_permission,
        ),
        (
            "/permissions/location-portal",
            permissions::test_location_portal,
        ),
        (
            "/permissions/home-folder",
            permissions::test_home_folder_access,
        ),
        (
            "/permissions/settings-portal",
            permissions::test_settings_portal,
        ),
        (
            "/permissions/gtk-settings-fonts",
            permissions::test_gtk_settings_fonts,
        ),
        (
            "/permissions/settings-seed",
            permissions::test_settings_seed,
        ),
        (
            "/permissions/system-authentication",
            permissions::test_system_authentication,
        ),
        (
            "/permissions/lock-and-sleep-events",
            permissions::test_lock_and_sleep_events,
        ),
        (
            "/permissions/security-keys",
            permissions::test_security_keys,
        ),
        (
            "/permissions/gpu-driver-modules",
            permissions::test_gpu_driver_modules,
        ),
        ("/permissions/history", permissions::test_sandbox_history),
        ("/identity/backfill-guard", identity::test_backfill_guard),
        (
            "/compatibility/chromium-cache",
            sandbox::test_chromium_cache,
        ),
        ("/compatibility/own-sandbox", sandbox::test_own_sandbox),
        (
            "/sandbox/host-state-hidden",
            sandbox::test_host_state_hidden,
        ),
        ("/sandbox/link-opener", sandbox::test_link_opener),
        ("/apphub/policy", apphub::test_apphub_policy),
        ("/apphub/desktop-services", apphub::test_desktop_services),
        (
            "/apphub/additional-session-rules",
            apphub::test_additional_session_rules,
        ),
        (
            "/apphub/catalog-binding",
            apphub::test_apphub_catalog_binding,
        ),
        ("/apphub/imported-switches", apphub::test_imported_switches),
        ("/apphub/export-round-trip", apphub::test_export_round_trip),
        ("/apphub/custom-bus-rules", apphub::test_custom_bus_rules),
        (
            "/permissions/preset-display",
            permissions::test_preset_display,
        ),
        (
            "/apphub/export-custom-grants",
            apphub::test_export_custom_grants,
        ),
        ("/apphub/template-paths", apphub::test_apphub_template_paths),
        (
            "/apphub/install-link-encoding",
            apphub::test_install_link_encoding,
        ),
        ("/apphub/invalid-policy", apphub::test_apphub_invalid_policy),
        ("/flathub/permissions", flathub::test_flathub_permissions),
        ("/flathub/commit", flathub::test_flathub_commit),
        ("/flathub/grants", flathub::test_flathub_grants),
        ("/flathub/grants-bound", flathub::test_imported_grants_bound),
        (
            "/flathub/grant-removed",
            flathub::test_imported_grant_removed,
        ),
        (
            "/sandbox/suspend-scope-name",
            sandbox::test_suspend_scope_name,
        ),
        (
            "/migration/side-folders",
            installer::test_migration_side_folders,
        ),
        ("/updates/version-compare", updates::test_version_compare),
        (
            "/updates/direct-first-check",
            updates::test_direct_url_first_check,
        ),
        ("/updates/asset-ambiguity", updates::test_asset_ambiguity),
        (
            "/updates/asset-pattern-history",
            updates::test_asset_pattern_history,
        ),
        (
            "/updates/tag-pattern-selection",
            updates::test_tag_pattern_selection,
        ),
        ("/identity/ownable-names", identity::test_ownable_names),
        ("/registry/renamed-app", registry::test_renamed_app_identity),
        (
            "/registry/superseded-update",
            registry::test_superseded_record_update,
        ),
        ("/registry/verified-sha256", registry::test_verified_sha256),
        (
            "/registry/invalid-utf8",
            registry::test_registry_refuses_invalid_utf8,
        ),
        (
            "/sandbox/manifest-by-target",
            sandbox::test_manifest_by_target,
        ),
        ("/crypto/token", crypto::test_crypto),
        ("/wayland/security-context", wayland::test_security_context),
        (
            "/wayland/startup-notification",
            wayland::test_startup_notification,
        ),
    ]);
    file_utils::remove_dir_recursive(&root);
    std::process::exit(status);
}
