use std::cmp::Ordering::{Equal, Greater, Less};
use std::sync::mpsc;

use app_manager_core::updater::{self, ReleaseAsset, ReleaseInfo, UpdateStatus, Updater};
use soup::prelude::*;

use super::*;

pub fn test_version_compare() {
    let compare = |a: &str, b: &str| version_utils::compare(Some(a), Some(b));
    assert_eq!(compare("2.0.0", "2.0.0-beta1"), Greater);
    assert_eq!(compare("v2.0.0-beta2", "2.0.0-beta1"), Greater);
    assert_eq!(compare("2.0.0-rc1", "2.0.0-beta3"), Greater);
    assert_eq!(compare("2.0.0-alpha", "2.0.0"), Less);
    assert_eq!(compare("2.0.1-beta1", "2.0.0"), Greater);
    // Suffixes that are not pre-release markers stay ignored, as before.
    assert_eq!(compare("1.2.3-x86_64", "1.2.3"), Equal);
    assert_eq!(compare("1.2.3.AppImage", "1.2.3"), Equal);
    assert_eq!(compare("1.2.3-amd64", "v1.2.3"), Equal);
    assert_eq!(compare("1.2.3", "1.2.4"), Less);
    assert_eq!(version_utils::compare(None, Some("1.0")), Less);
    // Issue #260: CI run ids and timestamps exceed 32 bits.
    assert_eq!(compare("development-53687091200", "0.36.0-dev"), Greater);
    assert_eq!(
        compare("development-53687091200", "development-53687091199"),
        Greater
    );
    assert_eq!(
        compare("1.0.0-dev.53687091200", "1.0.0-dev.53687091199"),
        Greater
    );
    // A leading zero is not octal.
    assert_eq!(compare("2026.08.26", "2026.07.30"), Greater);
}

/// Serves one file with headers for the direct link check, until the loop quits.
fn serve(file: String) -> (u16, glib::MainLoop, std::thread::JoinHandle<()>) {
    let context = glib::MainContext::new();
    let main_loop = glib::MainLoop::new(Some(&context), false);
    let quit = main_loop.clone();
    let (sender, receiver) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        // The server and accepted connections attach to the thread-default context.
        context
            .with_thread_default(|| {
                let server: soup::Server = glib::Object::new();
                server.add_handler(None, move |_, message, _, _| {
                    message.set_status(200, None);
                    let headers = message.response_headers().unwrap();
                    headers.replace("Last-Modified", "Tue, 17 Nov 2026 10:00:00 GMT");
                    message.set_response(
                        Some("application/octet-stream"),
                        soup::MemoryUse::Copy,
                        &std::fs::read(&file).unwrap(),
                    );
                });
                server
                    .listen_local(0, soup::ServerListenOptions::IPV4_ONLY)
                    .unwrap();
                sender.send(server.uris()[0].port() as u16).unwrap();
                main_loop.run();
                ServerExt::disconnect(&server);
            })
            .unwrap();
    });
    (receiver.recv().unwrap(), quit, thread)
}

// Issue #234: without a stored baseline, a direct URL file that differs from the installed
// AppImage is an update; the same file becomes the baseline.
pub fn test_direct_url_first_check() {
    let dir = util::user_data_dir();
    let image = path!(dir, "Direct.AppImage");
    let served = path!(dir, "served.AppImage");
    write_text(&image, "installed build");
    write_text(&served, "installed build");
    let (port, server, thread) = serve(served.clone());

    let registry = InstallationRegistry::new();
    let installer = Arc::new(Installer::new(registry.clone()));
    let updater = Updater::new(registry.clone(), installer);
    let mut record = InstallationRecord::new("direct-url", "Direct", InstallMode::Portable);
    record.source_checksum = "direct-url".into();
    record.installed_path = image;
    record.custom_update_link = Some(format!("http://127.0.0.1:{port}/Direct.AppImage"));
    let record = Record::new(record);
    registry.register(&record);
    let forget_baseline = || {
        record.edit(|r| {
            r.last_modified = None;
            r.content_length = 0;
        });
    };
    let baseline = || record.with(|r| r.content_length);

    // The server has the installed file: its headers become the baseline.
    assert!(!updater.probe_single(&record, None).has_update());
    assert_eq!(baseline(), 15);

    // A newer build was published before the link was set.
    forget_baseline();
    write_text(&served, "newer build, larger");
    assert!(updater.probe_single(&record, None).has_update());
    assert_eq!(baseline(), 0);

    // Another build of the same size: its bytes differ.
    write_text(&served, "same size build");
    assert!(updater.probe_single(&record, None).has_update());
    assert_eq!(baseline(), 0);

    // An update follows the same rule: same file, no download, baseline stored.
    write_text(&served, "installed build");
    let status = updater.update_single(&record, None).status;
    assert!(matches!(status, UpdateStatus::Skipped(_)));
    assert_eq!(baseline(), 15);

    server.quit();
    thread.join().unwrap();
    registry.unregister("direct-url");
}

fn release_with(tag: &str, names: &[&str], pattern: Option<&str>) -> ReleaseInfo {
    let assets = names
        .iter()
        .filter(|name| pattern.is_none_or(|p| updater::matches_pattern(p, name)))
        .map(|name| ReleaseAsset {
            name: name.to_string(),
            download_url: format!("https://example.org/{name}"),
            api_url: None,
        })
        .collect();
    ReleaseInfo {
        tag_name: Some(tag.into()),
        version: Some(tag.into()),
        prerelease: false,
        assets,
    }
}

pub fn test_asset_ambiguity() {
    let ambiguity = updater::asset_ambiguity;
    let bitwarden = [
        "bit-Bitwarden-2026.11.0-x86_64.AppImage",
        "oss-Bitwarden-2026.11.0-x86_64.AppImage",
        "latest-linux.yml",
    ];
    // Two builds of one app pass the identity check alike, so an update must not pick one.
    let release = release_with("desktop-v2026.11.0", &bitwarden, None);
    let message = ambiguity(&release, None, "x86_64").unwrap();
    assert!(message.contains(bitwarden[1]) && message.contains("desktop-v2026.11.0"));
    let pattern = Some("oss-Bitwarden-*-x86_64.AppImage");
    let filtered = release_with("desktop-v2026.11.0", &bitwarden, pattern);
    assert!(filtered.assets.len() == 1 && ambiguity(&filtered, pattern, "x86_64").is_none());
    // A CLI release has no matching asset, so the release search moves past it.
    let cli = release_with("cli-v2026.11.1", &["bw-linux-2026.11.1.zip"], pattern);
    assert!(cli.assets.is_empty());
    let pattern = Some("*-x86_64.AppImage");
    let message = ambiguity(&release_with("v1", &bitwarden, pattern), pattern, "x86_64");
    assert!(message.unwrap().contains("*-x86_64.AppImage"));
    // One file per architecture, untagged x86_64 builds and other-architecture files stay
    // unambiguous.
    let without_pattern =
        |names: &[&str], arch| ambiguity(&release_with("v1", names, None), None, arch);
    let usual = [
        "App-1.0-anylinux-x86_64.AppImage",
        "App-1.0-anylinux-aarch64.AppImage",
        "App-1.0-anylinux-x86_64.AppImage.zsync",
    ];
    assert!(without_pattern(&usual, "x86_64").is_none());
    assert!(without_pattern(&usual, "aarch64").is_none());
    let obsidian = ["Obsidian-1.15.1.AppImage", "Obsidian-1.15.1-arm64.AppImage"];
    assert!(without_pattern(&obsidian, "x86_64").is_none());
    assert!(without_pattern(&["One.AppImage", "Two.AppImage"], "x86_64").is_some());
    // Only wrong-architecture files: the update fails on architecture, not ambiguity.
    assert!(without_pattern(&bitwarden, "aarch64").is_none());
    // A tagged x86_64 file outranks an untagged one, as before.
    let release = release_with("v1", &["App.AppImage", "App-x86_64.AppImage"], None);
    let (ranked, top) = updater::select_assets(&release.assets, "x86_64");
    assert!(top == 1 && ranked[0].name == "App-x86_64.AppImage");
}

pub fn test_asset_pattern_history() {
    let mut record = InstallationRecord::new("pattern-id", "Bitwarden", InstallMode::Portable);
    record.original_name = Some("Bitwarden".into());
    assert!(!record.has_custom_values());
    record.update_asset_pattern = Some("oss-Bitwarden-*-x86_64.AppImage".into());
    // Saved to custom.json, so it survives an uninstall and reinstall.
    assert!(record.has_custom_values());
    let restore = |record: &InstallationRecord| {
        let mut restored = InstallationRecord::new("other-id", "Bitwarden", InstallMode::Portable);
        restored.apply_history(record.to_custom_values_json().as_object().unwrap());
        restored
    };
    assert_eq!(
        restore(&record).update_asset_pattern.as_deref(),
        Some("oss-Bitwarden-*-x86_64.AppImage")
    );
    record.update_tag_pattern = Some("desktop-v*".into());
    assert_eq!(
        restore(&record).update_tag_pattern.as_deref(),
        Some("desktop-v*")
    );
}

pub fn test_tag_pattern_selection() {
    // bitwarden/clients: four channels, AppImages only in desktop releases. desktop-v3
    // renamed its files.
    let releases = json!([
        {"tag_name": "desktop-v4", "prerelease": true, "assets": ["oss-Bitwarden-4-x86_64.AppImage"]},
        {"tag_name": "cli-v3", "prerelease": false, "assets": ["bw-linux-3.zip"]},
        {"tag_name": "desktop-v3", "prerelease": false, "assets": ["Bitwarden-3-x86_64.AppImage"]},
        {"tag_name": "web-v2", "prerelease": false, "assets": []},
        {"tag_name": "desktop-v2", "prerelease": false,
         "assets": ["bit-Bitwarden-2-x86_64.AppImage", "oss-Bitwarden-2-x86_64.AppImage"]},
    ]);
    // Mirrors parse_github_release: the asset pattern filters files before the release is
    // chosen.
    let find = |tags: Option<&str>, prereleases| {
        updater::find_release(
            releases.as_array().unwrap(),
            |release| {
                let names: Vec<&str> = release["assets"]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                let pattern = Some("oss-Bitwarden-*-x86_64.AppImage");
                let mut info = release_with(release["tag_name"].as_str()?, &names, pattern);
                info.prerelease = release["prerelease"].as_bool()?;
                Some(info)
            },
            prereleases,
            tags,
        )
    };
    let tag = |tags, prereleases| find(tags, prereleases).unwrap().unwrap().tag_name.unwrap();
    // Without a tag glob the renamed release is skipped and desktop-v2 looks current.
    assert_eq!(tag(None, false), "desktop-v2");
    // With one, the channel's newest release is chosen, so its missing AppImage is reported.
    let release = find(Some("desktop-v*"), false).unwrap().unwrap();
    assert!(release.tag_name.as_deref() == Some("desktop-v3") && release.assets.is_empty());
    assert_eq!(tag(Some("desktop-v*"), true), "desktop-v4");
    assert_eq!(tag(Some("cli-v*"), false), "cli-v3");
    let error = find(Some("mobile-v*"), false).unwrap_err();
    assert!(error.message.contains("mobile-v*"));
}
