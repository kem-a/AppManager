use glib::prelude::*;

use super::*;

/// Permission objects in the shape flathub.org's API returned them in (2026-10-27), as the
/// metadata keyfile of the build.
pub fn flathub_fixture(permissions: &str) -> String {
    let permissions: Value = serde_json::from_str(permissions).unwrap();
    let metadata = glib::KeyFile::new();
    metadata.set_string("Application", "name", "fixture");
    for (key, node) in permissions.as_object().unwrap() {
        if node.is_null() {
            continue;
        }
        if key.ends_with("-bus") {
            let group = if key == "system-bus" {
                "System Bus Policy"
            } else {
                "Session Bus Policy"
            };
            for (access, names) in node.as_object().unwrap() {
                for name in names.as_array().unwrap() {
                    metadata.set_string(group, name.as_str().unwrap(), access);
                }
            }
            continue;
        }
        let values: Vec<String> = node
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        keyfile::set_list(&metadata, "Context", key, &values);
    }
    metadata.to_data().to_string()
}

pub fn test_flathub_permissions() {
    let mut karere = fixture_record();
    karere.sandbox.extra_dirs = strings!("/tmp/saved-theme:rw");
    let mut skipped = flathub(
        "io.github.tobagin.karere",
        r#"{"session-bus":{"talk":["org.kde.StatusNotifierWatcher","org.freedesktop.Notifications"]},"shared":["ipc","network"],"devices":["all"],"filesystems":["xdg-download"],"sockets":["fallback-x11","pulseaudio","wayland"]}"#,
        &mut karere,
    );
    assert!(skipped.is_empty());
    assert!(
        karere.sandbox_enabled()
            && karere.sandbox.profile.as_deref() == Some(SANDBOX_PROFILE_FLATHUB)
    );
    assert!(
        karere.sandbox.allow_network && karere.sandbox.allow_audio && !karere.sandbox.share_ipc
    );
    assert!(
        karere.sandbox.display.as_deref() == Some("wayland-or-x11") && karere.sandbox.allow_x11
    );
    assert!(
        karere.sandbox.allow_gpu
            && karere.sandbox.allow_camera
            && karere.sandbox.allow_input
            && karere.sandbox.allow_security_keys
    );
    // device=all also brings every raw device class, once each, and the
    // manifest accepts them all.
    assert!(karere.sandbox.extra_devices.len() == 4);
    for category in ["usb", "serial", "optical", "kvm"] {
        assert!(
            has(&karere.sandbox.extra_devices, category)
                && has(
                    &SandboxManifest::from_record(&karere).extra_devices,
                    category
                )
        );
    }
    let mut all_and_kvm = fixture_record();
    flathub(
        "org.example.Emulator",
        r#"{"sockets":["wayland"],"devices":["kvm","all","usb"]}"#,
        &mut all_and_kvm,
    );
    assert!(all_and_kvm.sandbox.extra_devices.len() == 4);
    assert!(
        sandbox_config::folder_access(&karere, "downloads") == 2
            && karere.sandbox.allow_notifications
    );
    assert!(has(&karere.sandbox.extra_dirs, "/tmp/saved-theme:rw"));
    assert!(has(
        &SandboxManifest::from_record(&karere).xdg_dirs,
        "downloads"
    ));

    let mut code = fixture_record();
    skipped = flathub(
        "com.visualstudio.code",
        r#"{"devices":["all"],"filesystems":["host"],"shared":["ipc","network"],"session-bus":{"talk":["org.freedesktop.Flatpak","org.freedesktop.Notifications","org.kde.kwalletd5","com.canonical.AppMenu.Registrar","com.canonical.AppMenu.Registrar.*","org.freedesktop.secrets","org.kde.kwalletd6"]},"sockets":["fallback-x11","pulseaudio","ssh-auth","wayland"]}"#,
        &mut code,
    );
    assert!(
        skipped.len() == 1
            && skipped[0] == "--talk-name=org.freedesktop.Flatpak"
            && has(&code.sandbox.other_dirs, "ssh-agent:ro")
    );
    assert!(
        code.sandbox.allow_keyring
            && !code.sandbox.allow_dbus
            && code.sandbox.session_rules.is_empty()
    );
    assert!(
        has(&code.sandbox.other_dirs, "home:rw")
            && has(&code.sandbox.other_dirs, "removable-media:rw")
    );

    let mut gapless = fixture_record();
    skipped = flathub(
        "com.github.neithern.g4music",
        r#"{"devices":["dri"],"shared":["ipc","network"],"filesystems":["xdg-music","xdg-run/gvfs"],"sockets":["fallback-x11","pulseaudio","wayland"],"session-bus":{"own":["org.mpris.MediaPlayer2.Gapless"],"talk":["org.gtk.vfs.*"]}}"#,
        &mut gapless,
    );
    assert!(has(&skipped, "--talk-name=org.gtk.vfs.*") && skipped.len() == 1);
    assert!(has(&gapless.sandbox.other_dirs, "xdg-run/gvfs:rw"));
    assert!(
        has(
            &gapless.sandbox.media_names,
            "org.mpris.MediaPlayer2.Gapless"
        ) && gapless.sandbox.allow_media_controls
    );
    assert!(
        sandbox_config::folder_access(&gapless, "music") == 2
            && sandbox_config::folder_access(&gapless, "downloads") == 0
    );
    assert!(gapless.sandbox.allow_gpu && !gapless.sandbox.allow_camera);

    // Names without a switch become rules of their own.
    let mut teams = fixture_record();
    skipped = flathub(
        "com.github.IsmaelMartinez.teams_for_linux",
        r#"{"shared":["ipc","network"],"sockets":["fallback-x11","pulseaudio","wayland"],"devices":["all"],"filesystems":["home","xdg-run/pipewire-0"],"session-bus":{"talk":["org.kde.StatusNotifierWatcher","org.freedesktop.Notifications","org.gtk.Notifications","org.freedesktop.ScreenSaver","org.freedesktop.PowerManagement","org.gnome.SessionManager","com.canonical.Unity"]}}"#,
        &mut teams,
    );
    assert!(
        teams.sandbox.allow_audio && skipped.is_empty() && teams.sandbox.session_rules.len() == 4
    );
    for name in [
        "org.gtk.Notifications",
        "org.freedesktop.PowerManagement",
        "org.gnome.SessionManager",
        "com.canonical.Unity",
    ] {
        assert!(has(&teams.sandbox.session_rules, &format!("talk:{name}")));
    }
    // Sound binds the PipeWire socket, so asking for it turns Sound on.
    let mut silent = fixture_record();
    skipped = flathub(
        "org.example.Silent",
        r#"{"sockets":["wayland"],"filesystems":["xdg-run/pipewire-0:ro"]}"#,
        &mut silent,
    );
    assert!(silent.sandbox.allow_audio && skipped.is_empty());

    // Names a switch brings along count as applied once the switch is on.
    let mut convey = fixture_record();
    skipped = flathub(
        "net.donnybeelo.Convey",
        r#"{"devices":["dri"],"filesystems":["xdg-desktop"],"session-bus":{"talk":["org.gnome.evolution.dataserver.*","org.gnome.keyring.SystemPrompter","org.gnome.Contacts","org.gnome.OnlineAccounts","org.gnome.Settings"]},"sockets":["fallback-x11","pulseaudio","wayland"],"shared":["ipc","network"]}"#,
        &mut convey,
    );
    // The keyring prompter turns Keyring on: Convey does not start without it.
    assert!(
        skipped.is_empty() && convey.sandbox.allow_online_accounts && convey.sandbox.allow_keyring
    );
    let mut mission = fixture_record();
    skipped = flathub(
        "io.missioncenter.MissionCenter",
        r#"{"sockets":["wayland"],"session-bus":{"talk":["org.freedesktop.Flatpak","org.gnome.Settings"]}}"#,
        &mut mission,
    );
    assert!(
        has(&mission.sandbox.session_rules, "talk:org.gnome.Settings")
            && has(&skipped, "--talk-name=org.freedesktop.Flatpak")
    );
    assert!(!mission.sandbox.allow_online_accounts);
    // A channel suffix is tried without it, after the declared ids (GIMP's
    // AppImage is org.gimp.GIMP.Stable, Flathub's org.gimp.GIMP).
    let mut gimp = fixture_record();
    gimp.appstream_id = None;
    gimp.desktop_file = "/tmp/org.gimp.GIMP.Stable.desktop".into();
    gimp.original_startup_wm_class = Some("gimp".into());
    let gimp_ids = flathub_permissions::candidate_ids(&gimp);
    assert!(
        gimp_ids.len() == 2
            && gimp_ids[0] == "org.gimp.GIMP.Stable"
            && gimp_ids[1] == "org.gimp.GIMP"
    );
    let mut plain = fixture_record();
    plain.appstream_id = None;
    plain.desktop_file = "/tmp/io.github.tobagin.karere.desktop".into();
    assert!(flathub_permissions::candidate_ids(&plain).len() == 1);
    let mut short_id = fixture_record();
    short_id.appstream_id = None;
    // Three parts are the minimum for an id; the channel suffix is not cut below that.
    short_id.desktop_file = "/tmp/org.example.Devel.desktop".into();
    assert!(flathub_permissions::candidate_ids(&short_id).len() == 1);
    short_id.desktop_file = "/tmp/org.Devel.desktop".into();
    assert!(flathub_permissions::candidate_ids(&short_id).is_empty());
    // A repackage that declares no reverse-DNS id has nothing to look up.
    let mut bare = fixture_record();
    bare.appstream_id = None;
    bare.desktop_file = "/tmp/gimp.desktop".into();
    bare.original_startup_wm_class = Some("gimp".into());
    assert!(flathub_permissions::candidate_ids(&bare).is_empty());
    // An App ID the user set is exact: nothing declared is tried besides it.
    bare.custom_app_id = Some("com.github.IsmaelMartinez.teams_for_linux".into());
    let exact = flathub_permissions::candidate_ids(&bare);
    assert!(exact.len() == 1 && Some(&exact[0]) == bare.custom_app_id.as_ref());
    gimp.custom_app_id = Some("org.example.Other".into());
    assert!(flathub_permissions::candidate_ids(&gimp).len() == 1);
    gimp.custom_app_id = Some(CLEARED_VALUE.into());
    assert!(flathub_permissions::candidate_ids(&gimp).is_empty());
    // A changed ID drops the old match and its profile label, an equal one keeps both.
    gimp.flathub.id = Some("org.gimp.GIMP".into());
    gimp.flathub.checked = true;
    gimp.sandbox.profile = Some(SANDBOX_PROFILE_FLATHUB.into());
    gimp.custom_app_id = Some("org.gimp.GIMP".into());
    flathub_permissions::app_id_changed(&mut gimp);
    assert!(
        gimp.flathub.id.as_deref() == Some("org.gimp.GIMP")
            && gimp.flathub.checked
            && gimp.sandbox.profile.as_deref() == Some(SANDBOX_PROFILE_FLATHUB)
    );
    gimp.custom_app_id = None;
    flathub_permissions::app_id_changed(&mut gimp);
    assert!(gimp.flathub.id.as_deref() == Some("org.gimp.GIMP"));
    gimp.custom_app_id = Some("org.example.Other".into());
    flathub_permissions::app_id_changed(&mut gimp);
    assert!(
        gimp.flathub.id.is_none()
            && !gimp.flathub.checked
            && gimp.sandbox.profile.as_deref() == Some(SANDBOX_PROFILE_CUSTOM)
    );
    // An AppHub app is looked up by its catalog ID, also when its file declares
    // none (Pinta), and the match raises no notice: it has a profile already.
    bare.custom_app_id = None;
    bare.apphub.id = Some("com.github.PintaProject.Pinta".into());
    let listed = flathub_permissions::candidate_ids(&bare);
    assert!(listed.len() == 1 && Some(&listed[0]) == bare.apphub.id.as_ref());
    bare.desktop_file = "/tmp/com.github.PintaProject.Pinta.desktop".into();
    assert!(flathub_permissions::candidate_ids(&bare).len() == 1);
    let registry = InstallationRegistry::new();
    let bare = Record::new(bare);
    let id = bare.id();
    registry.register(&bare);
    let found = Some("com.github.PintaProject.Pinta".to_owned());
    let checksum = bare.get().source_checksum;
    registry.set_flathub_result(&id, &checksum, found.clone());
    let result = bare.get().flathub;
    assert!(result.id == found && result.checked && !result.notice);
    bare.edit(|r| r.apphub.id = None);
    registry.set_flathub_result(&id, &checksum, found);
    assert!(bare.get().flathub.notice);
    registry.unregister(&id);

    // GIMP: the retired desktop screenshot APIs ask for the Screenshots switch,
    // and "Show in folder" reaches every app; only GVfs stays out.
    let mut gimp_template = fixture_record();
    assert!(!gimp_template.sandbox.allow_screenshots);
    skipped = flathub(
        "org.gimp.GIMP",
        r#"{"sockets":["fallback-x11","wayland"],"session-bus":{"talk":["com.canonical.AppMenu.Registrar","org.kde.kwin.Screenshot","org.gtk.vfs.*","org.gnome.Shell.Screenshot","org.freedesktop.FileManager1"]}}"#,
        &mut gimp_template,
    );
    assert!(skipped.len() == 1 && skipped[0] == "--talk-name=org.gtk.vfs.*");
    assert!(gimp_template.sandbox.allow_screenshots);

    // Every app hears screen-lock and wake notices (Planify) and may inhibit
    // idle (Plex), so neither screen-saver name is skipped.
    let mut planify = fixture_record();
    skipped = flathub(
        "io.github.alainm23.planify",
        r#"{"sockets":["wayland"],"session-bus":{"talk":["org.gnome.ScreenSaver","org.freedesktop.ScreenSaver"]}}"#,
        &mut planify,
    );
    assert!(skipped.is_empty());
    // KDE's broadcast-only settings names grant nothing anywhere (ZapZap, 2026-11-02).
    let mut zapzap = fixture_record();
    skipped = flathub(
        "com.rtosta.zapzap",
        r#"{"shared":["ipc","network"],"sockets":["fallback-x11","pulseaudio","wayland"],"session-bus":{"talk":["com.canonical.AppMenu.Registrar","org.kde.kconfig.notify","org.kde.KGlobalSettings","org.kde.StatusNotifierWatcher","org.freedesktop.Notifications"]},"devices":["all"],"filesystems":["xdg-documents","xdg-pictures","xdg-config/kdeglobals:ro","xdg-download"]}"#,
        &mut zapzap,
    );
    assert!(skipped.is_empty());
    let mut obsidian = fixture_record();
    skipped = flathub(
        "md.obsidian.Obsidian",
        r#"{"sockets":["wayland"],"session-bus":{"own":["org.freedesktop.StatusNotifierItem-2-1"]}}"#,
        &mut obsidian,
    );
    assert!(skipped.is_empty());

    // Runtime-dir grants (2026-11-02): Nextcloud's file-manager socket and
    // Obsidian's Discord IPC folder; a repeated path keeps its widest mode.
    let mut nextcloud = fixture_record();
    skipped = flathub(
        "com.nextcloud.desktopclient.nextcloud",
        r#"{"shared":["ipc","network"],"filesystems":["xdg-run/Nextcloud:ro","xdg-run/Nextcloud:create","xdg-config/kdeglobals:ro","host"],"session-bus":{"talk":["org.freedesktop.Notifications","org.freedesktop.secrets","org.kde.kwalletd5","org.kde.StatusNotifierWatcher","org.kde.KGlobalSettings","com.canonical.AppMenu.Registrar","org.kde.kconfig.notify","org.kde.kwalletd6"],"own":["com.nextcloudgmbh.Nextcloud"]},"sockets":["fallback-x11","wayland"],"devices":["dri"]}"#,
        &mut nextcloud,
    );
    assert!(
        skipped.is_empty()
            && has(
                &nextcloud.sandbox.session_rules,
                "own:com.nextcloudgmbh.Nextcloud"
            )
    );
    assert!(
        has(&nextcloud.sandbox.other_dirs, "xdg-run/Nextcloud:create")
            && !has(&nextcloud.sandbox.other_dirs, "xdg-run/Nextcloud:ro")
    );
    assert!(has(
        &SandboxManifest::from_record(&nextcloud).xdg_dirs,
        "xdg-run/Nextcloud:create"
    ));
    let mut obsidian_now = fixture_record();
    skipped = flathub(
        "md.obsidian.Obsidian",
        r#"{"shared":["ipc","network"],"devices":["dri"],"filesystems":["home","/media","xdg-run/gnupg:ro","/mnt","/run/media","~/.local/share/fonts:ro","xdg-run/app/com.discordapp.Discord:create"],"session-bus":{"own":["org.freedesktop.StatusNotifierItem-2-1"],"talk":["org.kde.StatusNotifierWatcher","org.freedesktop.secrets","org.kde.kwalletd6"]},"sockets":["fallback-x11","pulseaudio","ssh-auth","wayland"]}"#,
        &mut obsidian_now,
    );
    assert!(skipped.is_empty() && has(&obsidian_now.sandbox.other_dirs, "ssh-agent:ro"));
    assert!(has(
        &obsidian_now.sandbox.other_dirs,
        "xdg-run/app/com.discordapp.Discord:create"
    ));
    // Entries the sandbox provides itself, or that reach past it, are refused.
    let mut reserved = fixture_record();
    skipped = flathub(
        "org.example.Reserved",
        r#"{"sockets":["wayland"],"filesystems":["xdg-run/bus","xdg-run/pipewire-0:ro","xdg-run/app-manager/m3","xdg-run/../home"]}"#,
        &mut reserved,
    );
    assert!(skipped.len() == 3 && reserved.sandbox.other_dirs.is_empty());
    assert_eq!(
        sandbox_config::runtime_grant("xdg-run/gvfs"),
        Some(("gvfs", "rw"))
    );
    assert_eq!(
        sandbox_config::runtime_grant("xdg-run/app/com.discordapp.Discord:create"),
        Some(("app/com.discordapp.Discord", "create"))
    );
    for token in [
        "xdg-run",
        "xdg-run/",
        "xdg-run/a//b",
        "xdg-run/./a",
        "xdg-run/wayland-0",
        "xdg-run/pulse/native",
        "xdg-run/at-spi/bus",
        "xdg-run/systemd/private",
        "xdg-run/app-manager-locks",
        "xdg-run/a:b",
        "home:rw",
        "downloads",
    ] {
        assert!(sandbox_config::runtime_grant(token).is_none());
    }

    // Paths every sandbox already reaches count as applied: read-only shared
    // theming (Obsidian's fonts, KDE's kdeglobals) and the app's special folders.
    // Writing a theming folder needs its own grant (Inkscape's GTK 3 bookmarks).
    let mut themed = fixture_record();
    themed.sandbox.extra_dirs = strings!(path!(util::home_dir(), "Projects") + ":rw");
    skipped = flathub(
        "org.example.Themed",
        r#"{"sockets":["wayland"],"filesystems":["~/.local/share/fonts:ro","xdg-config/gtk-3.0","xdg-data/icons/hicolor:ro","~/Projects/notes","~/.ssh:ro","xdg-run/gnupg:ro","xdg-config/kdeglobals:ro"]}"#,
        &mut themed,
    );
    assert!(
        !has(&skipped, "--filesystem=xdg-config/gtk-3.0")
            && !has(&skipped, "--filesystem=xdg-data/icons/hicolor:ro")
    );
    assert!(has(&themed.sandbox.other_dirs, "xdg-config/gtk-3.0:rw"));
    assert!(
        !has(&themed.sandbox.other_dirs, "xdg-data/icons/hicolor:ro")
            && !has(&themed.sandbox.other_dirs, "xdg-config/kdeglobals:ro")
    );
    assert!(!has(&skipped, "--filesystem=~/Projects/notes"));
    assert!(
        has(&themed.sandbox.other_dirs, "~/.ssh:ro")
            && !has(&skipped, "--filesystem=xdg-run/gnupg:ro")
    );
    assert!(has(&themed.sandbox.other_dirs, "xdg-run/gnupg:ro"));
    assert!(!has(&skipped, "--filesystem=xdg-config/kdeglobals:ro"));
    // ~/.local/share/fonts is the shared fonts folder only while XDG_DATA_HOME is the default.
    let default_data = util::user_data_dir() == path!(util::home_dir(), ".local", "share");
    assert!((has(&themed.sandbox.other_dirs, "~/.local/share/fonts:ro")) != default_data);
    // Inkscape as flathub.org listed it on 2026-12-05: host becomes the home and
    // removable media, and its GTK 3 folder a writable grant of its own.
    let mut inkscape = fixture_record();
    skipped = flathub(
        "org.inkscape.Inkscape",
        r#"{"sockets":["wayland","x11"],"devices":["dri"],"filesystems":["xdg-config/gtk-3.0","xdg-run/gvfsd","host","xdg-run/gvfs"],"shared":["ipc","network"],"session-bus":{"talk":["org.gtk.vfs.*"]}}"#,
        &mut inkscape,
    );
    for token in [
        "home:rw",
        "removable-media:rw",
        "xdg-config/gtk-3.0:rw",
        "xdg-run/gvfs:rw",
        "xdg-run/gvfsd:rw",
    ] {
        assert!(has(&inkscape.sandbox.other_dirs, token));
    }
    assert!(inkscape.sandbox.other_dirs.len() == 5);
    for entry in skipped {
        assert!(!entry.starts_with("--filesystem="));
    }
    assert!(has(
        &SandboxManifest::from_record(&inkscape).xdg_dirs,
        "xdg-config/gtk-3.0:rw"
    ));
    // A granted home does not cover folders under the XDG homes, since the app reads
    // its own there: each is a grant. AppManager's own data and the cache stay
    // closed. A repeated path keeps its widest mode.
    let mut based = fixture_record();
    skipped = flathub(
        "org.example.Based",
        r#"{"sockets":["wayland"],"filesystems":["home","xdg-config/autostart","xdg-data/app-manager/sandbox","xdg-cache/app-manager:ro","xdg-config/../.ssh","xdg-data/applications","xdg-config/MuseScore","xdg-cache/thumbnails:ro","xdg-data/icons:ro","xdg-data/icons:create"]}"#,
        &mut based,
    );
    assert!(skipped.len() == 4 && has(&skipped, "--filesystem=xdg-data/app-manager/sandbox"));
    assert!(
        has(&based.sandbox.other_dirs, "xdg-config/MuseScore:rw")
            && has(&based.sandbox.other_dirs, "xdg-data/applications:rw")
    );
    assert!(
        has(&based.sandbox.other_dirs, "xdg-data/icons:create")
            && has(&based.sandbox.other_dirs, "home:rw")
    );
    assert!(based.sandbox.other_dirs.len() == 4);
    assert_eq!(
        base_dir_grant("xdg-config/gtk-3.0"),
        Some(("gtk-3.0", "config", "rw"))
    );
    assert_eq!(
        base_dir_grant("xdg-data/fonts/x:ro"),
        Some(("fonts/x", "data", "ro"))
    );
    for token in [
        "xdg-config",
        "xdg-config/",
        "xdg-config/gtk-3.0//b",
        "xdg-data/./fonts",
        "xdg-data/fonts:b",
        "xdg-config/autostart",
        "xdg-data/app-manager",
        "xdg-cache/thumbnails",
        "xdg-config/gtk-3.0/../autostart",
        "xdg-run/gvfs",
        "xdg-download",
        "home:rw",
    ] {
        assert!(sandbox_config::base_dir_grant(token).is_none());
    }
    // A granted home reaches everything under it.
    let mut homed = fixture_record();
    skipped = flathub(
        "org.example.Homed",
        r#"{"sockets":["wayland"],"filesystems":["home","~/.ssh:ro"]}"#,
        &mut homed,
    );
    assert!(skipped.is_empty());

    // Portal-backed switches keep the user's choice: Gradia's screenshots work
    // through the portal although Flathub lists nothing for them.
    let mut gradia = fixture_record();
    gradia.sandbox.allow_screenshots = true;
    let gradia_json = r#"{"sockets":["fallback-x11","wayland"],"devices":["dri"],"filesystems":["xdg-pictures"],"shared":["ipc","network"],"session-bus":null}"#;
    flathub("be.alexandervanhee.gradia", gradia_json, &mut gradia);
    assert!(
        gradia.sandbox.allow_screenshots && sandbox_config::folder_access(&gradia, "pictures") == 2
    );
    let mut fresh_gradia = fixture_record();
    flathub("be.alexandervanhee.gradia", gradia_json, &mut fresh_gradia);
    assert!(!fresh_gradia.sandbox.allow_screenshots);

    // Null sections (as Plex and GNOME Maps return them) grant nothing.
    let mut plex = fixture_record();
    flathub(
        "tv.plex.PlexDesktop",
        r#"{"devices":null,"filesystems":null,"session-bus":null,"shared":["network"],"sockets":["x11"]}"#,
        &mut plex,
    );
    assert!(
        plex.sandbox.display.as_deref() == Some("x11")
            && !plex.sandbox.allow_gpu
            && !plex.sandbox.allow_audio
            && plex.sandbox.other_dirs.is_empty()
    );

    // The Flathub label sticks even when the permissions equal a preset, and any
    // later edit relabels from the permissions alone.
    let mut standard = fixture_record();
    flathub(
        "org.example.Standard",
        r#"{"shared":["network"],"sockets":["wayland","fallback-x11","pulseaudio"],"devices":["dri"],"filesystems":["xdg-download"]}"#,
        &mut standard,
    );
    assert!(
        standard.sandbox.profile.as_deref() == Some(SANDBOX_PROFILE_FLATHUB)
            && standard.sandbox_enabled()
    );
    assert!(sandbox_config::detect_profile(&standard) == SANDBOX_PROFILE_STANDARD);
    assert!(SandboxManifest::from_record(&standard).profile == SANDBOX_PROFILE_FLATHUB);

    // The Flathub match and its notice survive a save and an update, and are
    // absent by default.
    let mut noticed = fixture_record();
    assert!(!noticed.flathub.notice && !noticed.flathub.checked && noticed.flathub.id.is_none());
    noticed.flathub.id = Some("io.github.tobagin.karere".into());
    noticed.flathub.checked = true;
    noticed.flathub.notice = true;
    let saved = round_trip(&noticed);
    assert!(
        saved.flathub.notice
            && saved.flathub.checked
            && saved.flathub.id.as_deref() == Some("io.github.tobagin.karere")
    );
    let mut updated = fixture_record();
    updated.copy_sandbox_from(&saved);
    assert!(
        updated.flathub.notice
            && updated.flathub.checked
            && updated.flathub.id.as_deref() == Some("io.github.tobagin.karere")
    );
    assert!(!flathub_permissions::should_check(&updated));
    let mut missing = fixture_record();
    missing.flathub.checked = true;
    assert!(round_trip(&missing).flathub.id.is_none());
}

fn base_dir_grant(token: &str) -> Option<(&str, &str, &str)> {
    sandbox_config::base_dir_grant(token).map(|(path, base, mode)| (path, base.name(), mode))
}

pub fn test_flathub_commit() {
    let metadata = glib::VariantDict::new(None);
    metadata.insert("xa.metadata", "[Context]\nfeatures=devel;\n");
    let none: &[u8] = &[];
    let commit = glib::Variant::tuple_from_iter([
        metadata.end(),
        none.to_variant(),
        Vec::<(String, Vec<u8>)>::new().to_variant(),
        "".to_variant(),
        "".to_variant(),
        0u64.to_variant(),
        none.to_variant(),
        none.to_variant(),
    ])
    .data_as_bytes();
    let checksum = util::sha256(&commit);
    let text = flathub_permissions::commit_metadata(&commit, &checksum).unwrap();
    assert_eq!(text, "[Context]\nfeatures=devel;\n");
    let reversed: String = checksum.chars().rev().collect();
    assert!(flathub_permissions::commit_metadata(&commit, &reversed).is_err());
}

// What Flathub lists is granted as listed, except what would hand over the host.
pub fn test_flathub_grants() {
    let home = util::home_dir();
    // Chrome as published on 2026-12-17, the system bus its API never returned included.
    let mut chrome = fixture_record();
    let mut skipped = flathub(
        "com.google.Chrome",
        r#"{"shared":["ipc","network"],"sockets":["cups","pcsc","pulseaudio","wayland","x11"],"devices":["all"],"filesystems":["host-etc","~/.config/kioslaverc","xdg-music","/run/.heim_org.h5l.kcm-socket","~/.config/dconf:ro","xdg-run/pipewire-0"],"session-bus":{"own":["org.mpris.MediaPlayer2.chromium.*"],"talk":["org.freedesktop.Notifications","org.freedesktop.ScreenSaver","ca.desrt.dconf","org.gnome.SessionManager","org.a11y.Bus"]},"system-bus":{"talk":["org.freedesktop.Avahi","org.freedesktop.UPower","org.bluez"]}}"#,
        &mut chrome,
    );
    assert!(skipped.len() == 1 && skipped[0] == "--talk-name=ca.desrt.dconf");
    assert!(chrome.sandbox.allow_bluetooth && chrome.sandbox.allow_audio);
    assert!(
        chrome.sandbox.system_rules.len() == 2
            && has(&chrome.sandbox.system_rules, "talk:org.freedesktop.Avahi")
            && has(&chrome.sandbox.system_rules, "talk:org.freedesktop.UPower")
    );
    assert!(
        chrome.sandbox.session_rules.len() == 1
            && chrome.sandbox.session_rules[0] == "talk:org.gnome.SessionManager"
    );
    for token in [
        "/run/cups/cups.sock:ro",
        "/run/pcscd/pcscd.comm:ro",
        "~/.config/kioslaverc:rw",
        "/run/.heim_org.h5l.kcm-socket:rw",
    ] {
        assert!(has(&chrome.sandbox.other_dirs, token));
    }
    // Reading the shared dconf folder needs no grant.
    let default_config = util::user_config_dir() == path!(home, ".config");
    assert!(chrome.sandbox.other_dirs.len() == if default_config { 4 } else { 5 });
    let mut m = SandboxManifest::from_record(&chrome);
    assert!(has(
        &m.extra_dirs,
        &(path!(home, ".config", "kioslaverc") + ":rw")
    ));
    assert!(has(
        &sandbox_dbus_proxy::system_rules(&m),
        "--talk=org.freedesktop.UPower"
    ));

    // Names with a switch turn it on and are not listed as missing; login1 stays
    // as asked, as for AppHub templates.
    let mut system = fixture_record();
    skipped = flathub(
        "org.example.System",
        r#"{"sockets":["wayland"],"features":["bluetooth","devel","multiarch","canbus"],"system-bus":{"talk":["org.freedesktop.NetworkManager","org.freedesktop.NetworkManager.*","org.freedesktop.GeoClue2","org.freedesktop.PolicyKit1","org.freedesktop.login1"]}}"#,
        &mut system,
    );
    assert!(skipped.len() == 1 && skipped[0] == "--allow=canbus");
    assert!(
        system.sandbox.allow_network_info
            && system.sandbox.allow_location
            && system.sandbox.allow_polkit
    );
    assert!(system.sandbox.allow_bluetooth && system.sandbox.allow_devel);
    assert!(
        system.sandbox.system_rules.len() == 1
            && system.sandbox.system_rules[0] == "talk:org.freedesktop.login1"
    );
    let saved = round_trip(&system);
    assert!(saved.sandbox.allow_devel && SandboxManifest::from_record(&saved).devel);
    let mut updated = fixture_record();
    updated.copy_sandbox_from(&saved);
    assert!(
        updated.sandbox.allow_devel
            && sandbox_config::detect_profile(&updated) == SANDBOX_PROFILE_CUSTOM
    );
    sandbox_config::apply_preset(&mut updated, SANDBOX_PROFILE_STANDARD);
    assert!(
        !updated.sandbox.allow_devel
            && sandbox_config::detect_profile(&updated) == SANDBOX_PROFILE_STANDARD
    );

    // The host's temp folders (tmux keeps a socket in /tmp that runs commands), raw
    // buses, system container sockets and whole system trees stay out, also for
    // AppHub templates; so do the services that run programs on the host.
    let mut refused = fixture_record();
    skipped = flathub(
        "org.example.Refused",
        r#"{"sockets":["wayland"],"filesystems":["/tmp","/tmp/app:create","/var/tmp","/run/user:ro","/run/docker.sock","/sys:ro","/var:ro","/","~/../x"],"session-bus":{"talk":["org.freedesktop.Flatpak","org.freedesktop.systemd1","org.gtk.vfs.*"]}}"#,
        &mut refused,
    );
    assert!(
        skipped.len() == 12
            && refused.sandbox.other_dirs.is_empty()
            && refused.sandbox.session_rules.is_empty()
    );
    let mut template = fixture_record();
    template.sandbox.other_dirs = strings!("/run/docker.sock:rw", "~/.config:rw");
    expect_warning("*template folder /run/docker.sock reaches past the sandbox*");
    m = SandboxManifest::from_record(&template);
    assert_expected_warnings();
    assert!(
        m.extra_dirs.len() == 1
            && m.extra_dirs[0] == sandbox_config::canonicalize(&path!(home, ".config")) + ":rw"
    );

    // Single paths: "create" is kept, a path a wider writable grant covers gets none
    // of its own, one under a read-only grant does. Login entries are mirrored.
    let mut paths = fixture_record();
    skipped = flathub(
        "org.example.Paths",
        r#"{"sockets":["wayland"],"filesystems":["~/.steam/root","~/.steam","~/Saves:create","~/Library:ro","~/Library/cache","xdg-config/autostart:create","xdg-data/umu:create","xdg-config/openvr:ro","/srv:ro"]}"#,
        &mut paths,
    );
    assert!(skipped.is_empty());
    for token in [
        "~/.steam:rw",
        "~/Saves:create",
        "~/Library:ro",
        "~/Library/cache:rw",
        "xdg-data/umu:create",
        "xdg-config/openvr:ro",
        "/srv:ro",
    ] {
        assert!(has(&paths.sandbox.other_dirs, token));
    }
    assert!(paths.sandbox.other_dirs.len() == 7);
    m = SandboxManifest::from_record(&paths);
    assert!(
        has(&m.extra_dirs, &(path!(home, "Saves") + ":create"))
            && has(&m.xdg_dirs, "xdg-data/umu:create")
    );
    // Such an app opens its files through the portal Flatpak has, so it keeps the
    // folders it was given; one that lists a folder gets what it lists.
    assert!(
        sandbox_config::folder_access(&paths, "downloads") == 2
            && sandbox_config::folder_access(&paths, "music") == 0
    );
    flathub(
        "org.example.Paths",
        r#"{"sockets":["wayland"],"filesystems":["xdg-music:ro"]}"#,
        &mut paths,
    );
    assert!(
        sandbox_config::folder_access(&paths, "downloads") == 0
            && sandbox_config::folder_access(&paths, "music") == 1
    );
}

pub fn test_imported_grants_bound() {
    if app_paths::bwrap_path().is_none() {
        skip("bubblewrap not installed");
        return;
    }
    let root = path!(util::dirname(&util::user_data_dir()), "grants");
    mkdir(&root);
    let mut m = SandboxManifest::default();
    m.app_id = "org.example.GrantTest".into();
    m.appimage = path!(root, "apps", "Fixture");
    m.home = format!("{}.sandbox", m.appimage);
    let made = path!(root, "made", "here");
    m.extra_dirs = strings!(format!("{made}:create"));
    m.xdg_dirs = strings!("ssh-agent:ro");
    // Any existing file stands for the agent's socket.
    // SAFETY: no other thread reads the environment here.
    unsafe { std::env::set_var("SSH_AUTH_SOCK", "/etc/passwd") };
    let argv = sandbox::argv_for(&m, &root);
    assert!(util::is_dir(&made) && argv_find(&argv, &["--bind-try", &made, &made]).is_some());
    let agent = argv_find(&argv, &["--ro-bind", "/etc/passwd"]).unwrap();
    assert!(argv_find(&argv, &["--setenv", "SSH_AUTH_SOCK", &argv[agent + 2]]).is_some());
    assert!(argv_find(&argv, &["--dev-bind-try", "/dev/fuse"]).is_none());

    // Every device permission on means every device, but never the other terminals,
    // the shared memory or, with Sound off, the sound cards.
    m.gpu = true;
    m.camera = true;
    m.input = true;
    m.security_keys = true;
    m.extra_devices = strings!("usb", "serial", "optical", "kvm");
    m.xdg_dirs = vec![];
    let argv = sandbox::argv_for(&m, &root);
    assert_eq!(
        argv_find(&argv, &["--dev-bind-try", "/dev/fuse"]).is_some(),
        exists("/dev/fuse")
    );
    for path in ["/dev/pts", "/dev/ptmx", "/dev/tty1", "/dev/shm", "/dev/snd"] {
        assert!(argv_find(&argv, &["--dev-bind-try", path]).is_none());
    }
    assert!(argv_find(&argv, &["--ro-bind", "/etc/passwd"]).is_none());
    // SAFETY: as above.
    unsafe { std::env::remove_var("SSH_AUTH_SOCK") };
    file_utils::remove_dir_recursive(&root);
}

pub fn test_imported_grant_removed() {
    let mut r = fixture_record();
    flathub(
        "org.example.Fixture",
        r#"{"sockets":["wayland","cups"],"devices":["all"],"filesystems":["home","~/.steam"],"session-bus":{"own":["org.mpris.MediaPlayer2.chromium.*"]},"system-bus":{"talk":["org.freedesktop.UDisks2","org.freedesktop.login1"]}}"#,
        &mut r,
    );
    // One grant goes, the others stay, and it is gone from what the launcher reads.
    r.sandbox
        .system_rules
        .retain(|entry| entry != "talk:org.freedesktop.UDisks2");
    r.sandbox
        .other_dirs
        .retain(|entry| entry != "/run/cups/cups.sock:ro");
    r.sandbox.extra_devices.retain(|entry| entry != "usb");
    r.sandbox
        .media_names
        .retain(|entry| entry != "org.mpris.MediaPlayer2.chromium.*");
    let m = SandboxManifest::from_record(&round_trip(&r));
    assert!(m.system_rules.len() == 1 && m.system_rules[0] == "talk:org.freedesktop.login1");
    assert!(
        m.extra_dirs.is_empty() && has(&m.xdg_dirs, "home:rw") && r.sandbox.other_dirs.len() == 1
    );
    assert!(m.extra_devices.len() == 3 && !has(&m.extra_devices, "usb"));
    assert!(
        r.sandbox.media_names.is_empty()
            && !has(&m.media_names, "org.mpris.MediaPlayer2.chromium.*")
    );
    // Names made from the app's own stay: they come with Media controls.
    for name in sandbox_identity::automatic_media_names(&r) {
        assert!(has(&m.media_names, &name));
    }
    assert!(sandbox_config::detect_profile(&r) == SANDBOX_PROFILE_CUSTOM);
}
