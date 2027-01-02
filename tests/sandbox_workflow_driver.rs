//! Runs the production download and install paths without GTK, one step per start, for the
//! Python suites. Prints the resulting record as JSON.

use app_manager_core::appimg_link::AppimgLink;
use app_manager_core::error::Result;
use app_manager_core::installer::{PolicyFetch, SandboxChoice};
use app_manager_tests::prelude::*;
use gio::prelude::*;

struct Driver {
    registry: Arc<InstallationRegistry>,
    installer: Installer,
}

/// Ends the driver with this exit status.
struct Exit(i32);

impl From<error::Error> for Exit {
    fn from(error: error::Error) -> Self {
        eprintln!("Workflow failed: {error}");
        Exit(1)
    }
}

type Step = std::result::Result<Record, Exit>;

/// A folder that goes away with this value.
struct Scratch(String);

impl Drop for Scratch {
    fn drop(&mut self) {
        file_utils::remove_dir_recursive(&self.0);
    }
}

fn scratch(prefix: &str) -> Result<Scratch> {
    file_utils::create_temp_dir(prefix).map(Scratch)
}

fn policy_for(detail: &str, file: &str) -> std::result::Result<AppHubPolicy, Exit> {
    let checksum = file_utils::compute_checksum(file)?;
    AppHubPolicy::from_detail(detail, None, &checksum)?.ok_or(Exit(2))
}

impl Driver {
    fn record(&self, id: &str) -> Step {
        self.registry.lookup(id).ok_or_else(|| {
            eprintln!("No scratch installation matches record {id}");
            Exit(2)
        })
    }

    fn save(&self, record: Record) -> Step {
        self.registry.update(&record, false);
        let all = self.registry.snapshot();
        let mut copy = record.get();
        let synced = sandbox_config::sync_manifest(&mut copy, &all);
        record.edit(|r| *r = copy);
        if synced { Ok(record) } else { Err(Exit(1)) }
    }

    fn install(&self, path: &str, policy: Option<&AppHubPolicy>) -> Step {
        let choice = SandboxChoice::Default;
        Ok(self.installer.install(path, policy, choice)?)
    }

    fn install_link(&self, link: &str) -> Step {
        let link = AppimgLink::parse(link)?;
        let dir = scratch("workflow-input-")?;
        let download = link.download(&dir.0, None)?;
        self.install(&download.path, download.sandbox_policy.as_ref())
    }

    fn cycle(&mut self, step: &str, id: &str, detail: Option<&str>) -> Step {
        let mut record = self.record(id)?;
        let keep_settings = step != "upgrade-policy";
        if keep_settings {
            record.edit(|r| {
                r.sandbox.allow_network_info = true;
                r.apphub.policy_customized = true;
                r.sandbox.profile = Some(sandbox_config::detect_profile(r).into());
            });
            record = self.save(record)?;
        }
        let input = scratch("workflow-upgrade-")?;
        let path = path!(input.0, "upgrade.AppImage");
        let before = record.get();
        file_utils::file_copy(&before.installed_path, &path)?;
        let mut policy = None;
        if let Some(detail) = detail {
            let detail = read_text(detail);
            if step == "cycle-fetch-policy" {
                let fetch: PolicyFetch = Box::new(move |_, _| Ok(detail.clone()));
                self.installer = Installer::with_policy_fetch(self.registry.clone(), Some(fetch));
            } else {
                policy = Some(policy_for(&detail, &path)?);
            }
        }
        let record = self.installer.upgrade(&path, &record, policy.as_ref())?;
        let after = record.get();
        assert_eq!(after.sandbox.app_id, before.sandbox.app_id);
        assert!(!keep_settings || after.sandbox.allow_network_info);
        self.registry.update(&record, false);
        Ok(record)
    }

    fn trash_restore(&self, id: &str, fresh: bool) -> Step {
        let record = self.record(id)?;
        let installed_path = record.with(|r| r.installed_path.clone());
        // A restore must not bring the verification back.
        record.edit(|r| r.verified_sha256 = Some(r.source_checksum.clone()));
        self.installer.uninstall(&record, false, false)?;
        let trashed = file_utils::find_in_trash(&installed_path).ok_or(Exit(1))?;
        // As the Undo toast does; "fresh" is the call it used to make.
        if fresh {
            return self.install(&trashed, None);
        }
        Ok(self.installer.restore(&trashed, &record)?)
    }

    fn step(&mut self, args: &[&str]) -> Step {
        match args {
            ["install-link", link] => self.install_link(link),
            ["install-file", path] => self.install(path, None),
            ["install-policy", path, detail] => {
                let policy = policy_for(&read_text(detail), path)?;
                self.install(path, Some(&policy))
            }
            ["restore-apphub", id] => {
                let record = self.record(id)?;
                if record.with(|r| r.apphub.id.is_none()) {
                    return Err(Exit(2));
                }
                record.edit(sandbox_config::restore_apphub_profile)?;
                self.save(record)
            }
            ["set-service", id, service, state @ ("on" | "off")] => {
                let record = self.record(id)?;
                record.edit(|r| {
                    sandbox_config::set_service_access(r, service, *state == "on");
                    r.apphub.policy_customized = true;
                });
                self.save(record)
            }
            ["grant-folder", id, folder] if folder.starts_with("/tmp/") => {
                let record = self.record(id)?;
                // Special permissions folders supplement the profile; like the UI,
                // they do not mark an AppHub record as customized.
                record.edit(|r| r.sandbox.extra_dirs = strings![format!("{folder}:rw")]);
                self.save(record)
            }
            ["cycle", id] => self.cycle("cycle", id, None),
            [
                step @ ("cycle-policy" | "cycle-fetch-policy" | "upgrade-policy"),
                id,
                detail,
            ] => self.cycle(step, id, Some(detail)),
            ["trash-restore", id] => self.trash_restore(id, false),
            ["trash-restore", id, how] => self.trash_restore(id, *how == "fresh"),
            ["uninstall-all"] => {
                for record in self.registry.list() {
                    self.installer.uninstall(&record, true, false)?;
                }
                assert!(self.registry.list().is_empty());
                Err(Exit(0))
            }
            _ => Err(Exit(2)),
        }
    }
}

fn main() {
    let scratch_dir = |name: &str| util::getenv(name).filter(|path| path.starts_with("/tmp/"));
    let (Some(apps), Some(_)) = (
        scratch_dir("APP_MANAGER_TEST_APPS_DIR"),
        scratch_dir("XDG_DATA_HOME"),
    ) else {
        eprintln!(
            "Workflow driver requires explicit scratch applications and data directories under /tmp"
        );
        std::process::exit(2);
    };
    let settings = gio::Settings::new(APPLICATION_ID);
    settings.set_string("applications-dir", &apps).unwrap();
    settings
        .set_boolean("default-sandbox-enabled", true)
        .unwrap();
    if let Some(global) = util::getenv("APP_MANAGER_TEST_GLOBAL_DIR") {
        let global = format!("{global}:rw");
        settings
            .set_strv("sandbox-global-dirs", [global.as_str()].as_slice())
            .unwrap();
    }
    let registry = InstallationRegistry::new();
    let mut driver = Driver {
        installer: Installer::new(registry.clone()),
        registry,
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let status = match driver.step(&args) {
        Ok(record) => {
            println!("{}", record.with(InstallationRecord::to_json));
            0
        }
        Err(Exit(status)) => status,
    };
    gio::Settings::sync();
    std::process::exit(status);
}
