//! Update sources and downloads against the server of tests/github_update_test.py, which
//! stands in for github.com behind a proxy.

use app_manager_core::error::Result;
use app_manager_core::installer::{PolicyFetch, SandboxChoice};
use app_manager_core::update_sources::UpdateSource;
use app_manager_core::updater::{self, UpdateStatus, Updater};
use app_manager_core::{bail, error};
use app_manager_tests::prelude::*;
use gio::prelude::*;
use soup::prelude::SessionExt;

fn validate() {
    let matches = updater::matches_pattern;
    let plain = "Bilance-1.1.2-x86_64.AppImage";
    let anylinux = "Bilance-1.1.2-anylinux-x86_64.AppImage";
    assert!(matches("Bilance-*[0-9]-x86_64.AppImage", plain));
    assert!(!matches("Bilance-*[0-9]-x86_64.AppImage", anylinux));
    assert!(matches("Bilance-*-anylinux-x86_64.AppImage", anylinux));
    assert!(!matches("Bilance-*-anylinux-x86_64.AppImage", plain));
    assert!(matches(
        "Bilance-*[0-9]-x86_64.AppImage.zsync",
        "Bilance-1.1.2-x86_64.AppImage.zsync"
    ));
    assert!(!matches(
        "Bilance-*[0-9]-x86_64.AppImage",
        "Bilance-1.1.x-x86_64.AppImage"
    ));
    assert!(matches("App-[ab]?.AppImage", "App-a2.AppImage"));
    assert!(!matches("App-[!ab]?.AppImage", "App-a2.AppImage"));
    assert!(matches("App-[[:digit:]].AppImage", "App-2.AppImage"));
    assert!(matches("App-\\[2\\].AppImage", "App-[2].AppImage"));
    assert!(matches("*.AppImage", "App-x86_64.AppImage"));
    assert!(updater::is_github_asset_url(
        "https://api.github.com/repos/owner/repo/releases/assets/42"
    ));
    for url in [
        "http://api.github.com/repos/o/r/releases/assets/42",
        "https://api.github.com.evil.test/repos/o/r/releases/assets/42",
        "https://evil.github.com/repos/o/r/releases/assets/42",
        "https://api.github.com:444/repos/o/r/releases/assets/42",
        "https://user@api.github.com/repos/o/r/releases/assets/42",
        "https://api.github.com/repos/o/r/releases/assets/not-an-id",
    ] {
        assert!(!updater::is_github_asset_url(url), "{url}");
    }
}

/// A catalog policy for one file, and the fetch that always answers with it.
fn catalog(url: &str, file: &str) -> Result<(AppHubPolicy, PolicyFetch)> {
    let sha = file_utils::compute_checksum(file)?;
    let detail = json!({
        "app": {
            "id": "org.example.Test", "status": "current",
            "sandbox": {
                "network": "none", "audio": "none", "display": "wayland",
                "processes": "isolated", "ipc": false, "filesystem": [], "devices": [],
                "sessionBus": {"access": "none", "rules": []},
                "systemBus": {"access": "none", "rules": []},
            },
            "latestRelease": {"artifacts": [{"url": url, "sha256": sha, "installable": true}]},
        },
    })
    .to_string();
    let fetch: PolicyFetch = Box::new(move |_, _| Ok(detail.clone()));
    let policy = AppHubPolicy::resolve(
        Some(url),
        &sha,
        Some("org.example.Test"),
        None,
        Some(&*fetch),
    )?;
    Ok((policy.expect("a policy"), fetch))
}

fn drive(args: &[&str]) -> Result<()> {
    let [proxy, cert, mode, info, files @ ..] = args else {
        bail!("usage: github-update-test PROXY CERT MODE INFO [FILE...]");
    };
    let (mode, info) = (*mode, *info);
    let (proxy, cert) = (proxy.to_string(), cert.to_string());
    let sessions = move || {
        let session = soup::Session::new();
        let resolver = gio::SimpleProxyResolver::new(Some(&proxy), [""; 0]);
        SessionExt::set_proxy_resolver(&session, Some(&resolver));
        session.set_tls_database(Some(&gio::TlsFileDatabase::new(&cert).unwrap()));
        session
    };
    let settings = gio::Settings::new(APPLICATION_ID);
    let apps = path!(util::user_data_dir(), "Applications");
    settings.set_string("applications-dir", &apps).unwrap();
    for key in [
        "default-sandbox-enabled",
        "portable-home-default",
        "portable-config-default",
    ] {
        settings.set_boolean(key, false).unwrap();
    }
    mkdir(&apps);
    let registry = InstallationRegistry::new();
    let installer = Arc::new(Installer::new(registry.clone()));
    let install = |installer: &Installer, policy: Option<&AppHubPolicy>| {
        installer.install(files[0], policy, SandboxChoice::Default)
    };
    let updater = Updater::with_sessions(registry.clone(), installer.clone(), sessions);

    match mode {
        "apphub-link" => {
            // The catalog lists only the first build, so the upgrade is uncatalogued.
            let (policy, fetch) = catalog(info, files[0])?;
            let installer = Installer::with_policy_fetch(registry, Some(fetch));
            // The default is off, so the AppHub template must not apply.
            let mut record = install(&installer, Some(&policy))?;
            let print = |prefix: &str, record: &Record| {
                let record = record.get();
                println!(
                    "{prefix}link={}\n{prefix}sandboxed={}",
                    record.original_update_link.as_deref().unwrap_or_default(),
                    record.sandbox_enabled()
                );
            };
            print("", &record);
            if let Some(newer) = files.get(1) {
                record = installer.upgrade(newer, &record, None)?;
                print("upgraded_", &record);
            }
            return Ok(());
        }
        "apphub-recognize" => {
            // A plain install whose update the catalog lists: it stays unsandboxed.
            let (policy, fetch) = catalog(info, files[1])?;
            let installer = Installer::with_policy_fetch(registry, Some(fetch));
            let record = install(&installer, None)?;
            let record = installer.upgrade(files[1], &record, Some(&policy))?.get();
            println!(
                "apphub_id={}\nsandboxed={}",
                record.apphub.id.as_deref().unwrap_or_default(),
                record.sandbox_enabled()
            );
            return Ok(());
        }
        mode if mode.starts_with("direct") => {
            let record = install(&installer, None)?;
            record.edit(|r| r.original_update_link = Some(info.into()));
            if mode == "direct-update" {
                // A stale baseline makes the update path download the file.
                record.edit(|r| r.last_modified = Some("Thu, 01 Jan 2026 00:00:00 GMT".into()));
                let result = updater.update_single(&record, None);
                println!(
                    "skipped={}\nlast_modified={}",
                    matches!(result.status, UpdateStatus::Skipped(_)),
                    record.get().last_modified.unwrap_or_default()
                );
                return Ok(());
            }
            let probe = updater.probe_single(&record, None);
            println!(
                "has_update={}\nbaseline={}",
                probe.has_update(),
                record.with(|r| r.content_length > 0)
            );
            return Ok(());
        }
        "upgrade" => {
            let record = install(&installer, None)?;
            let set_info = |record: &Record| {
                record.edit(|r| r.zsync_update_info = Some(info.into()));
            };
            set_info(&record);
            assert!(updater.probe_single(&record, None).has_update());
            let result = updater.update_single(&record, None);
            if result.status != UpdateStatus::Updated {
                bail!(result.message);
            }
            let updated = result.record.get();
            assert_eq!(updated.last_release_tag.as_deref(), Some("v2.0"));
            assert_eq!(updated.version.as_deref(), Some("2.0"));
            // The fixture has no ELF update section, unlike an upstream AppImage.
            set_info(&result.record);
            assert!(!updater.probe_single(&result.record, None).has_update());
            println!("updated");
            return Ok(());
        }
        _ => {}
    }

    let mut record = InstallationRecord::new("test", "PrivateTest", InstallMode::Portable);
    record.installed_path = "/nonexistent/PrivateTest.AppImage".into();
    record.version = Some("1.0".into());
    record.prerelease_enabled = mode == "prerelease-download";
    if mode.starts_with("embedded") {
        record.zsync_update_info = Some(info.into());
    } else {
        record.original_update_link = Some(info.into());
    }
    let run = updater.run(None);
    let source = run.resolve_source(&record)?.expect("a source");
    // The names of the Vala classes, which the suite looks for.
    let name = match &source {
        UpdateSource::Zsync { .. } => "ZsyncDirectSource",
        UpdateSource::Direct { .. } => "DirectUrlSource",
        UpdateSource::Release(source) if source.is_github() => "GithubSource",
        UpdateSource::Release(_) => "GitlabSource",
    };
    println!("source=AppManagerCore{name}");
    if let UpdateSource::Zsync { url, .. } = &source {
        println!("zsync={url}");
    }
    if mode.ends_with("source") {
        return Ok(());
    }
    let UpdateSource::Release(source) = source else {
        panic!("not a release source");
    };
    let release = run
        .fetch_latest_release(&source, record.prerelease_enabled)?
        .expect("a release");
    println!(
        "tag={}\nassets={}",
        release.tag_name.unwrap_or_default(),
        release.assets.len()
    );
    if mode.ends_with("inspect") {
        return Ok(());
    }
    let mut asset = release.assets.into_iter().next().expect("an asset");
    if mode == "unsafe-name" {
        asset.name = "../../safe.AppImage".into();
    }
    if mode == "untrusted-host" {
        asset.download_url = "https://evil.github.com/file.AppImage".into();
        asset.api_url = None;
    }
    let cancellable = gio::Cancellable::new();
    if mode == "cancel" {
        cancellable.cancel();
    }
    let download = updater
        .run(Some(&cancellable))
        .download_release_asset(&Record::new(record), &asset)?;
    println!(
        "filename={}\nsha256={}",
        util::basename(&download.path),
        file_utils::compute_checksum(&download.path)?
    );
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|mode| mode == "validate") {
        return validate();
    }
    // The tokens in the environment count only with the setting on.
    gio::Settings::new(APPLICATION_ID)
        .set_boolean("github-token-enabled", true)
        .unwrap();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let Err(error::Error { message, .. }) = drive(&args) {
        eprintln!("{message}");
        std::process::exit(1);
    }
}
