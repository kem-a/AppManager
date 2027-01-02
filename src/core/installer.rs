//! Installs, upgrades and removes AppImages.

mod desktop;
mod icons;
mod launchers;
mod portable;

use std::sync::Arc;

use gio::prelude::*;

pub use desktop::{resolve_exec_path, set_desktop_entry_property};
pub use icons::install_symbolic_icon;
pub use launchers::BinLauncher;
pub use portable::*;

use crate::app_constants::*;
use crate::app_image_metadata::AppImageMetadata;
use crate::apphub_policy::{self, AppHubPolicy, PolicyError};
use crate::desktop_entry::{self, DesktopEntry};
use crate::error::{Error, Kind, Result};
use crate::i18n::gettext;
use crate::installation_record::{InstallMode, InstallationRecord, Record};
use crate::installation_registry::{FileIdentity, InstallationRegistry};
use crate::util::{self, build_filename};
use crate::{
    app_autostart, app_image_assets, app_paths, bail, debug, file_utils, sandbox_config,
    sandbox_manifest, spawn, update_sources, warning,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallerError {
    /// The message is the architecture the AppImage is built for.
    IncompatibleArchitecture,
    /// The file could not be moved to the Trash; a permanent delete may still work.
    TrashFailed,
}

/// A fresh install's sandbox: the Preferences default, or an explicit pick.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SandboxChoice {
    #[default]
    Default,
    On,
    Off,
}

pub type PolicyFetch = Box<dyn Fn(&str, Option<&gio::Cancellable>) -> Result<String> + Send + Sync>;

pub struct Installer {
    registry: Arc<InstallationRegistry>,
    /// How to invoke AppManager itself.
    uninstall_prefix: Vec<String>,
    policy_fetch: Option<PolicyFetch>,
}

fn setting(key: &str) -> bool {
    gio::Settings::new(APPLICATION_ID).boolean(key)
}

fn move_file(from: &str, to: &str) -> Result<()> {
    gio::File::for_path(from).move_(
        &gio::File::for_path(to),
        gio::FileCopyFlags::NONE,
        gio::Cancellable::NONE,
        None,
    )?;
    Ok(())
}

fn error(kind: InstallerError, message: impl Into<String>) -> Error {
    Error::new(Kind::Installer(kind), message)
}

fn artifact_mismatch() -> Error {
    Error::new(
        Kind::Policy(PolicyError::ArtifactMismatch),
        gettext("The AppHub sandbox policy could not be matched to this download."),
    )
}

/// What a fresh or replaced installation is made from.
struct Request<'a> {
    old: Option<&'a InstallationRecord>,
    policy: Option<&'a AppHubPolicy>,
    sandbox: SandboxChoice,
}

impl Installer {
    pub fn new(registry: Arc<InstallationRegistry>) -> Self {
        Self::with_policy_fetch(registry, None)
    }

    pub fn with_policy_fetch(
        registry: Arc<InstallationRegistry>,
        policy_fetch: Option<PolicyFetch>,
    ) -> Self {
        Installer {
            registry,
            uninstall_prefix: resolve_uninstall_prefix(),
            policy_fetch,
        }
    }

    pub fn install(
        &self,
        file_path: &str,
        policy: Option<&AppHubPolicy>,
        sandbox: SandboxChoice,
    ) -> Result<Record> {
        self.install_sync(
            file_path,
            InstallMode::Portable,
            Request {
                old: None,
                policy,
                sandbox,
            },
        )
    }

    pub fn upgrade(
        &self,
        file_path: &str,
        old_record: &Record,
        policy: Option<&AppHubPolicy>,
    ) -> Result<Record> {
        let mode = old_record.with(|record| record.mode);
        self.reinstall(file_path, old_record, mode, policy)
    }

    /// Full install flow: checks the architecture, then upgrades an existing installation or
    /// installs. True beside the record when one was replaced. With `keep_both` an existing
    /// installation is never replaced: the app installs side by side as a numbered copy.
    pub fn install_or_upgrade(&self, file_path: &str, keep_both: bool) -> Result<(Record, bool)> {
        let metadata = AppImageMetadata::new(file_path)?;
        if !metadata.is_architecture_compatible() {
            return Err(error(
                InstallerError::IncompatibleArchitecture,
                metadata.architecture.unwrap_or("unknown"),
            ));
        }
        if !keep_both && let Some(existing) = self.detect_existing(file_path) {
            return Ok((self.upgrade(file_path, &existing, None)?, true));
        }
        let record = self.install(file_path, None, SandboxChoice::Default)?;
        Ok((record, false))
    }

    fn detect_existing(&self, path: &str) -> Option<Record> {
        let found = (|| {
            let checksum = file_utils::compute_checksum(path)?;
            let name = app_image_assets::with_temp_dir("appmgr-detect-", |temp| {
                let desktop = app_image_assets::extract_desktop_entry(path, temp)?;
                Ok(DesktopEntry::open(&desktop).name)
            })?;
            Ok(self
                .registry
                .detect_existing(path, &checksum, name.as_deref()))
        })();
        found.unwrap_or_else(|e: Error| {
            warning!("Failed to detect existing installation: {e}");
            None
        })
    }

    /// Registers a portable AppImage again with the settings of a record that is already gone:
    /// a file put back after it was deleted by hand, or the original after a failed extraction.
    /// Unlike upgrade () nothing is uninstalled.
    pub fn restore(&self, file_path: &str, old_record: &Record) -> Result<Record> {
        self.install_sync(
            file_path,
            InstallMode::Portable,
            Request {
                old: Some(&old_record.get()),
                policy: None,
                sandbox: SandboxChoice::Default,
            },
        )
    }

    pub fn reinstall(
        &self,
        file_path: &str,
        old_record: &Record,
        mode: InstallMode,
        policy: Option<&AppHubPolicy>,
    ) -> Result<Record> {
        // Validate the new AppImage before touching the old installation: if the new package is
        // corrupted or badly packed, the currently installed version stays untouched.
        validate_appimage(file_path)?;
        let old = old_record.get();

        // Resolve before uninstall: a policy/network failure must leave the old installation
        // usable. Uncatalogued upstream updates retain its policy.
        let mut resolved = None;
        if policy.is_some() || old.apphub.id.is_some() {
            let checksum = file_utils::compute_checksum(file_path)?;
            if policy.is_none() {
                resolved = AppHubPolicy::resolve(
                    None,
                    &checksum,
                    old.apphub.id.as_deref(),
                    None,
                    self.policy_fetch
                        .as_deref()
                        .map(|fetch| fetch as apphub_policy::Fetch),
                )?;
            }
            let expected = policy.or(resolved.as_ref()).and_then(|p| p.sha256.as_ref());
            if expected.is_some_and(|expected| *expected != checksum) {
                return Err(artifact_mismatch());
            }
        }
        let policy = policy.or(resolved.as_ref());

        if !keeps_permissions(&old) && !old.is_self_app() {
            if let Some(policy) = policy {
                // Refused before the uninstall, so the installed version stays. An app that
                // already runs unsandboxed just stays so.
                match &policy.sandbox_error {
                    None => validate_policy_install(mode)?,
                    Some(reason) if old.sandbox_enabled() => {
                        return Err(Error::new(
                            Kind::Policy(PolicyError::Unsupported),
                            reason.as_str(),
                        ));
                    }
                    Some(_) => {}
                }
            } else if let (Some(id), Some(template)) = (&old.apphub.id, &old.apphub.policy) {
                AppHubPolicy::parse(id, template)?;
                validate_policy_install(mode)?;
            }
        }

        // A portable install keeps its .home, .config and .sandbox folders: user data survives
        // upgrades, and extraction leaves it in place instead of trashing it.
        let preserve_portable = old.mode == InstallMode::Portable;
        match self.uninstall(old_record, false, preserve_portable) {
            // Some mounts have no Trash (e.g. /opt). The update goes on without one.
            Err(e) if e.kind == Kind::Installer(InstallerError::TrashFailed) => {
                self.uninstall(old_record, true, preserve_portable)?;
            }
            result => result?,
        }
        self.install_sync(
            file_path,
            mode,
            Request {
                old: Some(&old_record.get()),
                policy,
                sandbox: SandboxChoice::Default,
            },
        )
    }

    fn install_sync(&self, file_path: &str, mode: InstallMode, request: Request) -> Result<Record> {
        let metadata = AppImageMetadata::new(file_path)?;
        let expected = request.policy.and_then(|policy| policy.sha256.as_ref());
        if expected.is_some_and(|expected| *expected != metadata.checksum) {
            return Err(artifact_mismatch());
        }

        // Identical content may be installed side by side ("Keep Both"), so the registry id
        // gets a "-N" suffix when the checksum is already taken.
        let id = self.registry.unique_record_id(&metadata.checksum);
        // At once, so reconcile leaves the files of this install alone.
        self.registry.mark_in_flight(&id);

        let mut record = new_record(&id, mode, &metadata, &request);
        match self.install_files(file_path, &metadata, &mut record, &request) {
            Ok(()) => {
                let record = Record::new(record);
                self.registry.register(&record);
                // So file associations work
                update_desktop_database();
                Ok(record)
            }
            Err(e) => {
                self.registry.clear_in_flight(&id);
                self.cleanup_failed_installation(&record);
                Err(e)
            }
        }
    }

    fn install_files(
        &self,
        file_path: &str,
        metadata: &AppImageMetadata,
        record: &mut InstallationRecord,
        request: &Request,
    ) -> Result<()> {
        if record.mode == InstallMode::Portable {
            record.installed_path = metadata.path.clone();
            self.finalize_desktop_and_icon(record, metadata, &metadata.path, None, request)?;
            // The Preferences defaults for portable folders. Upgrades keep the folders they
            // have, and a sandboxed app never runs the runtime that reads them.
            if request.old.is_none() {
                if setting("portable-home-default") {
                    create_portable_home(record);
                }
                if setting("portable-config-default") {
                    create_portable_config(record);
                }
            }
        } else {
            self.install_extracted(metadata, record, request)?;
        }

        // Only delete the source after a successful installation. A portable install moved it; a
        // file restored in place is the installation itself.
        if file_path != record.installed_path {
            file_utils::delete_file_if_exists(file_path)?;
        }
        if record.mode == InstallMode::Portable {
            record.file_fingerprint = file_fingerprint(&record.installed_path);
        }
        Ok(())
    }

    fn install_extracted(
        &self,
        metadata: &AppImageMetadata,
        record: &mut InstallationRecord,
        request: &Request,
    ) -> Result<()> {
        let extracted_root = app_paths::extracted_root();
        util::mkdir_with_parents(&extracted_root, 0o755);
        let base_name = metadata.sanitized_basename();
        let dest = file_utils::unique_path(&build_filename(&[&extracted_root, &base_name]));

        let staging = file_utils::make_temp_dir(&extracted_root, &format!("{base_name}-extract-"))?;
        let unpacked = unpack(&metadata.path, &staging, &dest);
        file_utils::remove_dir_recursive(&staging);
        let app_run = unpacked.inspect_err(|_| file_utils::remove_dir_recursive(&dest))?;
        file_utils::ensure_executable(&app_run);
        let exec_target = binary_behind_apprun(&metadata.path, &dest, &app_run)
            .unwrap_or_else(|| app_run.clone());

        record.installed_path = dest;
        // The source AppImage's SHA-1 is the zsync update baseline. installed_path is now a
        // directory, so the updater cannot compute it later, and the caller deletes the source.
        match file_utils::compute_sha1(&metadata.path) {
            Ok(sha1) => record.zsync_sha1 = Some(sha1),
            Err(e) => {
                debug!("install_extracted: could not compute source SHA-1 baseline: {e}");
            }
        }
        self.finalize_desktop_and_icon(record, metadata, &exec_target, Some(&app_run), request)
    }

    fn finalize_desktop_and_icon(
        &self,
        record: &mut InstallationRecord,
        metadata: &AppImageMetadata,
        exec_target: &str,
        app_run: Option<&str>,
        request: &Request,
    ) -> Result<()> {
        app_image_assets::with_temp_dir("appmgr-", |temp| {
            self.finalize_in(temp, record, metadata, exec_target, app_run, request)
        })
    }

    fn finalize_in(
        &self,
        temp: &str,
        record: &mut InstallationRecord,
        metadata: &AppImageMetadata,
        exec_target: &str,
        app_run: Option<&str>,
        request: &Request,
    ) -> Result<()> {
        let is_upgrade = request.old.is_some();
        let mut assets_path = metadata.path.clone();
        let desktop_path = app_image_assets::extract_desktop_entry(&assets_path, temp)?;
        let icon_path = app_image_assets::extract_icon(&assets_path, temp)?;
        let app_run = match app_run {
            Some(app_run) => Some(app_run.to_owned()),
            None => app_image_assets::extract_apprun(&assets_path, temp),
        };
        let entry = DesktopEntry::open(&desktop_path);
        let desktop_id = util::basename(&desktop_path);
        let desktop_name = match util::non_blank(entry.name.as_deref()) {
            Some(name) => util::strip(name).to_owned(),
            None => metadata.display_name.clone(),
        };

        describe(
            record,
            &entry,
            &assets_path,
            temp,
            &desktop_id,
            &desktop_name,
        );
        let copy_suffix = self.assign_name(record, &desktop_name, is_upgrade);
        let installed = place_files(record, metadata, exec_target)?;
        if record.mode == InstallMode::Portable {
            assets_path = record.installed_path.clone();
        }

        let resolved_exec = entry
            .exec
            .as_deref()
            .and_then(|exec| desktop_entry::resolve_exec_from_desktop(exec, app_run.as_deref()));
        let resolved_exec = util::non_blank(resolved_exec.as_deref()).map(util::strip);

        // A secondary copy's icon must not overwrite the primary's.
        let icon_name = icons::derive_icon_name(entry.icon.as_deref(), &installed.slug);
        let icon_name = format!("{icon_name}{copy_suffix}");

        // AppManager installing itself: its icons go to the hicolor theme.
        let is_self_install = entry.startup_wm_class.as_deref() == Some(APPLICATION_ID);
        let extension = icons::detect_icon_extension(&icon_path);
        let stored_icon =
            build_filename(&[&app_paths::icons_dir(), &format!("{icon_name}{extension}")]);
        if is_self_install {
            install_symbolic_icon();
        } else {
            file_utils::file_copy(&icon_path, &stored_icon)?;
            record.theme_icon_paths =
                icons::install_theme_icons(&assets_path, temp, &desktop_id, entry.icon.as_deref());
        }

        record_originals(record, &entry, metadata, &icon_name, &desktop_id)?;
        apply_sandbox_choice(record, request)?;

        let contents = self.rewrite_desktop(
            &desktop_path,
            &installed.exec_path,
            record,
            Some(&icon_name),
        )?;

        // The bundled file name is kept for proper desktop integration. A secondary copy gets a
        // suffixed (and unique) one so it does not overwrite the primary's entry.
        let desktop_dir = app_paths::desktop_dir();
        let mut destination = build_filename(&[&desktop_dir, &desktop_id]);
        if !copy_suffix.is_empty() {
            let stem = desktop_id.strip_suffix(".desktop").unwrap_or(&desktop_id);
            destination = file_utils::unique_path(&build_filename(&[
                &desktop_dir,
                &format!("{stem}{copy_suffix}.desktop"),
            ]));
        }
        file_utils::ensure_parent(&destination);
        // The manifest's own-names come from desktop_file, and the manifest must exist before
        // an Exec line pointing at sandbox-run does.
        record.desktop_file = destination.clone();
        if record.sandbox_enabled() {
            migrate_portable_to_sandbox(record, false);
        }
        if !sandbox_config::sync_manifest(record, &self.registry.snapshot()) {
            bail!(gettext("Unable to write the sandbox manifest."));
        }
        util::set_contents(&destination, &contents)?;
        app_autostart::sync_record(record);
        record.icon_path = Some(if is_self_install {
            app_paths::main_icon_path()
        } else {
            stored_icon
        });

        if let Some(exec) = resolved_exec {
            record.entry_exec = Some(if record.mode == InstallMode::Extracted {
                desktop_entry::relativize_exec_to_installed(exec, &record.installed_path)
            } else {
                exec.to_owned()
            });
        }

        // Sub-entries of multi-component AppImages reference this name without the side-by-side
        // copy suffix.
        let primary_bin = if record.is_self_app() {
            "app-manager".to_owned()
        } else {
            resolved_exec.map_or(installed.slug, util::basename)
        };
        // Every app gets a command by default (improves compatibility), terminal apps always.
        record.bin_symlink = None;
        if record.is_terminal || record.custom_add_to_path.as_deref() != Some("false") {
            let name = format!("{primary_bin}{copy_suffix}");
            record.bin_symlink = self
                .create_bin_launcher(record, &installed.exec_path, &name)
                .path();
        }

        self.install_extra_desktop_entries(
            record,
            &desktop::Payload {
                exec_path: &installed.exec_path,
                assets_path: &assets_path,
                temp_root: temp,
                primary_bin: &primary_bin,
                desktop_path: &desktop_path,
            },
        );
        Ok(())
    }

    /// Sets the record's names and returns the suffix ("-2") a secondary copy puts on its files.
    fn assign_name(
        &self,
        record: &mut InstallationRecord,
        desktop_name: &str,
        is_upgrade: bool,
    ) -> String {
        // Secondary copies get a frozen "Name N" suffix. Fresh installs compute the next free
        // index; upgrades keep the carried one.
        if !is_upgrade {
            record.copy_index = self.registry.next_copy_index(desktop_name);
        }
        let secondary = record.copy_index >= 2;
        // Drives slugs and file names, and is the name custom_name restores to; record.name is
        // the display name.
        let naming_name = if secondary {
            format!("{desktop_name} {}", record.copy_index)
        } else {
            desktop_name.to_owned()
        };

        // History is keyed by the suffixed name, so secondary copies restore their own
        // customizations instead of inheriting the primary install's. It only fills in what is
        // unset, so values carried from the old record stay.
        record.name = naming_name.clone();
        self.registry.apply_history_to_record(record);
        // A custom name restored from history could collide with another install, so fresh
        // copies always start with the assigned name.
        if !is_upgrade && secondary {
            record.custom_name = None;
        }
        record.original_name = Some(naming_name);
        record.name = record.get_effective_name();

        if secondary {
            format!("-{}", record.copy_index)
        } else {
            String::new()
        }
    }

    /// Re-reads the version of a portable AppImage replaced outside AppManager, e.g. by the
    /// app's own updater (issue #219). Blocking: call off the main loop. Records without a
    /// fingerprint (older builds) are only examined when backfilling, so an update check never
    /// pays for re-reading every app.
    pub fn refresh_from_file(&self, record: &Record, backfill: bool) {
        let record = record.get();
        if record.mode != InstallMode::Portable {
            return;
        }
        let path = &record.installed_path;
        let Some(fingerprint) = file_fingerprint(path) else {
            return;
        };
        let old_fingerprint = record.file_fingerprint.as_deref();
        if old_fingerprint == Some(&fingerprint) || (old_fingerprint.is_none() && !backfill) {
            return;
        }
        let version = app_image_assets::with_temp_dir("refresh-", |temp| {
            let desktop = app_image_assets::extract_desktop_entry(path, temp)?;
            let entry = DesktopEntry::open(&desktop);
            Ok(entry.appimage_version.or_else(|| {
                app_image_assets::extract_version_from_metainfo(
                    path,
                    temp,
                    Some(&util::basename(&desktop)),
                    entry.name.as_deref(),
                )
            }))
        });
        match version {
            Ok(version) => self.registry.update_file_metadata(
                &FileIdentity {
                    id: &record.id,
                    path,
                    checksum: &record.source_checksum,
                    old_fingerprint,
                },
                &fingerprint,
                version.as_deref(),
            ),
            // Possibly still being written: retried on the next pass.
            Err(e) => debug!("Re-reading {path} failed: {e}"),
        }
    }

    pub fn uninstall(
        &self,
        record: &Record,
        permanently: bool,
        preserve_portable: bool,
    ) -> Result<()> {
        let current = record.get();
        // Unregister FIRST: the record is gone from the registry before the file is deleted, so
        // DirectoryMonitor won't see it as orphaned during the deletion.
        self.registry.mark_in_flight(&current.id);
        self.registry.unregister(&current.id);
        self.remove_files(record, &current, permanently, preserve_portable)
            .inspect_err(|_| self.registry.clear_in_flight(&current.id))
    }

    fn remove_files(
        &self,
        handle: &Record,
        record: &InstallationRecord,
        permanently: bool,
        preserve_portable: bool,
    ) -> Result<()> {
        let installed = &record.installed_path;
        if util::is_dir(installed) {
            file_utils::remove_dir_recursive(installed);
        } else if permanently {
            file_utils::delete_file_if_exists(installed)?;
        } else if file_utils::exists(installed)
            && let Err(e) = gio::File::for_path(installed).trash(gio::Cancellable::NONE)
        {
            // Registered again so the record is not lost while the user is asked.
            self.registry.register(handle);
            return Err(error(InstallerError::TrashFailed, e.message()));
        }
        app_autostart::remove(&record.desktop_file);
        self.remove_integration(record)?;

        // The app's own folders stay when the caller is upgrading a portable install. The
        // sandboxed home holds the same kind of user data, so it follows the same rule.
        if !preserve_portable {
            remove_portable_home(record, !permanently);
            remove_portable_config(record, !permanently);
            remove_sandbox_home(record, !permanently);
        }
        sandbox_manifest::remove(&record.id);
        if record.is_self_app() {
            icons::uninstall_symbolic_icon();
        }
        update_desktop_database();
        Ok(())
    }

    /// Desktop entries, icons and commands of the app and of its extra entries (issue #106).
    fn remove_integration(&self, record: &InstallationRecord) -> Result<()> {
        if !record.desktop_file.is_empty() {
            file_utils::delete_file_if_exists(&record.desktop_file)?;
        }
        if let Some(icon) = &record.icon_path {
            file_utils::delete_file_if_exists(icon)?;
        }
        // Only unlink what we created
        if let Some(link) = &record.bin_symlink
            && launchers::is_ours(link, record)
        {
            file_utils::delete_file_if_exists(link)?;
        }
        for path in record
            .extra_desktop_files
            .iter()
            .chain(&record.extra_icon_paths)
        {
            file_utils::delete_file_if_exists(path)?;
        }
        for path in &record.extra_bin_symlinks {
            if launchers::symlink_is_ours(path, &record.installed_path) {
                file_utils::delete_file_if_exists(path)?;
            }
        }
        icons::remove_theme_icons(record, &self.registry);
        Ok(())
    }

    fn cleanup_failed_installation(&self, record: &InstallationRecord) {
        let cleaned = (|| {
            let (installed, source) = (&record.installed_path, &record.source_path);
            // Only where a move or copy happened before the failure.
            if !installed.is_empty() && installed != source {
                if util::is_dir(installed) {
                    file_utils::remove_dir_recursive(installed);
                } else if file_utils::exists(installed) && !file_utils::exists(source) {
                    // A portable install moved its input here. Give it back rather than
                    // deleting the only copy.
                    move_file(installed, source)?;
                } else {
                    file_utils::delete_file_if_exists(installed)?;
                }
            }
            self.remove_integration(record)
        })();
        if let Err(e) = cleaned {
            warning!("Failed to cleanup after installation error: {e}");
        }
    }
}

/// Whether an upgrade keeps the app's own permissions instead of a store template: first
/// catalog recognition must not replace existing non-store permissions, including
/// configurations made by older builds. With the sandbox default off, an unsandboxed app stays
/// unsandboxed.
fn keeps_permissions(old: &InstallationRecord) -> bool {
    old.apphub.policy_customized || first_recognition_keeps(old)
}

fn first_recognition_keeps(old: &InstallationRecord) -> bool {
    old.apphub.id.is_none()
        && (old.sandbox.profile.is_some() || !setting("default-sandbox-enabled"))
}

/// The record of a new installation, with what an upgrade carries over from the old one.
fn new_record(
    id: &str,
    mode: InstallMode,
    metadata: &AppImageMetadata,
    request: &Request,
) -> InstallationRecord {
    let mut record = InstallationRecord::new(id, &metadata.display_name, mode);
    record.source_path = metadata.path.clone();
    record.source_checksum = metadata.checksum.clone();
    match request.old {
        Some(old) => {
            carry_over(&mut record, old);
            if request.policy.is_some() && first_recognition_keeps(old) {
                record.apphub.policy_customized = true;
            }
        }
        // Issue #239. A saved choice from history overrides this later.
        None => record.updates_enabled = setting("default-updates-enabled"),
    }

    if let Some(policy) = request.policy {
        let apphub = &mut record.apphub;
        apphub.id = Some(policy.app_id.clone());
        // An unusable template never replaces the one stored.
        if policy.json.is_some() {
            apphub.policy = policy.json.clone();
        }
        apphub.developer = policy.developer.clone();
        apphub.developer_url = policy.developer_url.clone();
        apphub.page_url = policy.page_url.clone();
        apphub.download_url = policy.download_url.clone();
        // AppHub packages without update info update from their catalog URL. It stays only when
        // the package declares no link (record_originals).
        record.original_update_link = policy.download_url.clone();
        // A direct-URL fingerprint belongs to the URL it was taken from.
        if request
            .old
            .is_some_and(|old| old.original_update_link != policy.download_url)
        {
            record.last_modified = None;
            record.content_length = 0;
        }
    } else if let Some(old) = request.old
        && old.apphub.id.is_some()
    {
        record.original_update_link = old.original_update_link.clone();
    }
    record
}

// Not carried over, on purpose:
//  - last_release_tag: the updater sets it after a release-based update. On other upgrade paths
//    (manual reinstall, zsync) a stale tag would make the next probe report "already current"
//    for a release never installed.
//  - zsync_sha1: set after a zsync update. Otherwise it stays unset and the next probe computes
//    it from the installed file.
//  - verified_sha256: a verification covers one file.
//  - original_*: read from the new AppImage's .desktop.
fn carry_over(record: &mut InstallationRecord, old: &InstallationRecord) {
    record.installed_at = old.installed_at;
    record.updated_at = util::real_time();
    record.copy_index = old.copy_index;
    record.last_modified = old.last_modified.clone();
    record.content_length = old.content_length;
    // A safety net: also read from the new AppImage.
    record.zsync_update_info = old.zsync_update_info.clone();

    record.custom_name = old.custom_name.clone();
    record.custom_commandline_args = old.custom_commandline_args.clone();
    record.custom_keywords = old.custom_keywords.clone();
    record.custom_categories = old.custom_categories.clone();
    record.custom_icon_name = old.custom_icon_name.clone();
    record.custom_startup_wm_class = old.custom_startup_wm_class.clone();
    record.custom_update_link = old.custom_update_link.clone();
    record.update_asset_pattern = old.update_asset_pattern.clone();
    record.update_tag_pattern = old.update_tag_pattern.clone();
    record.custom_web_page = old.custom_web_page.clone();
    record.custom_app_id = old.custom_app_id.clone();
    record.custom_no_display = old.custom_no_display.clone();
    record.custom_add_to_path = old.custom_add_to_path.clone();
    record.custom_env_vars = old.custom_env_vars.clone();
    record.autostart_enabled = old.autostart_enabled;
    record.custom_autostart_args = old.custom_autostart_args.clone();
    record.custom_autostart_delay = old.custom_autostart_delay;
    record.prerelease_enabled = old.prerelease_enabled;
    record.updates_enabled = old.updates_enabled;
    record.copy_sandbox_from(old);
}

/// Version, description and identity from the desktop entry, else the matching metainfo.
fn describe(
    record: &mut InstallationRecord,
    entry: &DesktopEntry,
    assets_path: &str,
    temp: &str,
    desktop_id: &str,
    name: &str,
) {
    record.appstream_id =
        app_image_assets::extract_appstream_id(assets_path, temp, desktop_id, Some(name));
    record.appstream_checked = true;
    record.version = entry.appimage_version.clone().or_else(|| {
        app_image_assets::extract_version_from_metainfo(
            assets_path,
            temp,
            Some(desktop_id),
            Some(name),
        )
    });
    record.description = util::non_blank(entry.comment.as_deref())
        .map(|comment| util::strip(comment).to_owned())
        .or_else(|| {
            app_image_assets::extract_summary_from_metainfo(
                assets_path,
                temp,
                Some(desktop_id),
                Some(name),
            )
        });
    record.is_terminal = entry.terminal;
}

struct Installed {
    exec_path: String,
    slug: String,
}

/// Moves the app to its final name.
fn place_files(
    record: &mut InstallationRecord,
    metadata: &AppImageMetadata,
    exec_target: &str,
) -> Result<Installed> {
    let naming_name = record.original_name.clone().unwrap_or_default();
    let mut slug = slugify_app_name(&naming_name);
    if slug.is_empty() {
        slug = util::down(&metadata.sanitized_basename());
    }

    if record.mode == InstallMode::Extracted {
        let old_path = record.installed_path.clone();
        record.installed_path = ensure_install_name(&old_path, &slug)?;
        let exec_path = match exec_target.strip_prefix(&old_path) {
            Some(inside) => format!("{}{inside}", record.installed_path),
            None => exec_target.to_owned(),
        };
        return Ok(Installed {
            exec_path,
            slug: derive_slug_from_path(&record.installed_path, true),
        });
    }

    // The runtime puts the file name into its mount path, and a colon there cuts
    // LD_LIBRARY_PATH-style lists (issue #272)
    let mut name = util::strip(&naming_name)
        .replace(['/', '\\', '\n', '\r'], " ")
        .replace(':', "_");
    if name.is_empty() {
        name = slug.clone();
    }
    if setting("sanitize-filenames-default") {
        let sanitized = file_utils::sanitize_appimage_filename(&name);
        if !sanitized.is_empty() {
            name = sanitized;
        }
    }
    record.installed_path = move_portable_to_applications(&record.installed_path, &name)?;
    let file_slug = slugify_app_name(&util::basename(&record.installed_path));
    Ok(Installed {
        exec_path: record.installed_path.clone(),
        slug: if file_slug.is_empty() {
            slug
        } else {
            file_slug
        },
    })
}

/// The original_* values: what a cleared customization goes back to.
fn record_originals(
    record: &mut InstallationRecord,
    entry: &DesktopEntry,
    metadata: &AppImageMetadata,
    icon_name: &str,
    desktop_id: &str,
) -> Result<()> {
    let mut homepage = entry.appimage_homepage.clone();
    let mut update_url = entry.appimage_update_url.clone();
    // Only zsync update info (gh-releases-zsync|... or zsync|...) means delta updates; anything
    // else in the section is a plain update URL.
    record.zsync_update_info = None;
    if let Some(info) = util::non_blank(metadata.update_info.as_deref()).map(util::strip) {
        if info.starts_with("gh-releases-zsync|") || info.starts_with("zsync|") {
            record.zsync_update_info = Some(info.to_owned());
            update_url = update_sources::normalize_update_url(Some(info));
            if util::non_blank(homepage.as_deref()).is_none() {
                homepage = update_url.clone();
            }
        } else {
            update_url = Some(info.to_owned());
        }
    }

    let parsed = desktop_entry::parse_exec(entry.exec.as_deref().unwrap_or(""))?;
    record.original_env_vars = parsed.env_vars;
    record.original_commandline_args = parsed.arguments;
    record.original_icon_name = Some(icon_name.to_owned());
    record.original_keywords = entry.keywords.clone();
    record.original_categories = Some(entry.categories.clone().unwrap_or_default());
    record.original_startup_wm_class = entry.startup_wm_class.clone().or_else(|| {
        let stem = desktop_id.strip_suffix(".desktop").unwrap_or(desktop_id);
        Some(stem.to_owned())
    });
    if util::non_blank(update_url.as_deref()).is_some() {
        record.original_update_link = update_url;
    }
    record.original_web_page = homepage;
    (record.original_action_args, record.original_action_env_vars) =
        desktop::capture_actions(entry);
    Ok(())
}

/// The installer's switch, else the Preferences default. AppHub downloads follow it too.
fn apply_sandbox_choice(record: &mut InstallationRecord, request: &Request) -> Result<()> {
    let is_upgrade = request.old.is_some();
    let sandbox_on = match request.sandbox {
        SandboxChoice::On => true,
        SandboxChoice::Off => false,
        SandboxChoice::Default => setting("default-sandbox-enabled"),
    };
    let sandbox_error = request
        .policy
        .and_then(|policy| policy.sandbox_error.as_ref());
    let template = match (&record.apphub.id, &record.apphub.policy) {
        (Some(id), Some(policy)) if !record.apphub.policy_customized && !record.is_self_app() => {
            Some((id.clone(), policy.clone()))
        }
        _ => None,
    };
    if let Some((id, policy)) = template {
        if !is_upgrade && !sandbox_on {
            // Sandbox off: the template stays for a later restore.
            record.sandbox.profile = Some(SANDBOX_PROFILE_OFF.to_owned());
            record.apphub.policy_customized = true;
        } else {
            validate_policy_install(record.mode)?;
            AppHubPolicy::parse(&id, &policy)?.apply(record);
        }
    } else if !is_upgrade
        && let Some(reason) = sandbox_error
        && !record.is_self_app()
    {
        // The listing's sandbox cannot be applied: install only with the sandbox off.
        if sandbox_on {
            return Err(Error::new(
                Kind::Policy(PolicyError::Unsupported),
                reason.as_str(),
            ));
        }
        // Own permissions from now on, so updates do not refuse it either.
        record.apphub.policy_customized = true;
    }

    // Special-folder history does not select a profile. original_startup_wm_class is known
    // here, which supports_record () uses to keep AppManager from sandboxing itself.
    if !is_upgrade
        && sandbox_on
        && record.sandbox.profile.is_none()
        && !record.apphub.policy_customized
        && app_paths::sandbox_available()
        && sandbox_config::supports_record(record)
    {
        sandbox_config::apply_preset(record, SANDBOX_PROFILE_STANDARD);
    }
    // Carried active settings may be unsupported after a mode change or self-installation. Drop
    // the profile rather than emit an Exec line pointing at a sandbox that will never work.
    if record.sandbox_enabled() && !sandbox_config::supports_record(record) {
        record.sandbox.profile = None;
    }
    Ok(())
}

/// The same extraction install_sync does, so a problem shows before anything is uninstalled.
fn validate_appimage(file_path: &str) -> Result<()> {
    app_image_assets::with_temp_dir("appmgr-validate-", |temp| {
        let desktop = app_image_assets::extract_desktop_entry(file_path, temp)?;
        let entry = DesktopEntry::open(&desktop);
        desktop_entry::parse_exec(entry.exec.as_deref().unwrap_or(""))?;
        app_image_assets::extract_icon(file_path, temp)?;
        Ok(())
    })
}

fn validate_policy_install(mode: InstallMode) -> Result<()> {
    if mode != InstallMode::Portable {
        bail!(gettext(
            "AppHub sandbox policies require a portable installation."
        ));
    }
    if !app_paths::sandbox_available() {
        bail!(gettext(
            "Install bubblewrap to apply the AppHub sandbox policy."
        ));
    }
    Ok(())
}

/// Unpacks the AppImage to `dest` and returns its AppRun.
fn unpack(appimage_path: &str, staging: &str, dest: &str) -> Result<String> {
    run_appimage_extract(appimage_path, staging)?;
    let mut root = build_filename(&[staging, SQUASHFS_ROOT_DIR]);
    if !file_utils::exists(&root) {
        bail!("AppImage extraction did not produce {SQUASHFS_ROOT_DIR}");
    }
    // Some AppImages create squashfs-root as a symlink (e.g. to AppDir): move the directory
    // itself.
    if util::is_symlink(&root) {
        let target = util::read_link(&root).map_err(|e| {
            Error::failed(format!(
                "Failed to resolve {SQUASHFS_ROOT_DIR} symlink: {}",
                e.message()
            ))
        })?;
        root = if util::is_absolute(&target) {
            target
        } else {
            build_filename(&[staging, &target])
        };
        debug!("{SQUASHFS_ROOT_DIR} is a symlink, resolved to: {root}");
    }
    if !util::is_dir(&root) {
        bail!("AppImage extraction did not produce a valid directory");
    }
    move_file(&root, dest)?;
    app_image_assets::ensure_apprun_present(dest)
}

fn run_appimage_extract(appimage_path: &str, working_dir: &str) -> Result<()> {
    file_utils::ensure_executable(appimage_path);
    let output = spawn::spawn_sync(
        Some(working_dir),
        &[appimage_path, "--appimage-extract"],
        None,
        glib::SpawnFlags::DEFAULT,
    )?;
    if output.status == 0 {
        return Ok(());
    }
    warning!("AppImage extract stdout: {}", output.stdout);
    warning!("AppImage extract stderr: {}", output.stderr);
    // DwarFS-based AppImages that the runtime cannot extract
    let root = build_filename(&[working_dir, SQUASHFS_ROOT_DIR]);
    util::mkdir_with_parents(&root, 0o755);
    if !app_image_assets::extract_all(appimage_path, &root) {
        bail!("AppImage self-extract failed");
    }
    Ok(())
}

/// The program AppRun starts (its BIN= line), where the desktop entry only names AppRun.
fn binary_behind_apprun(appimage_path: &str, dest: &str, app_run: &str) -> Option<String> {
    let exec = app_image_assets::with_temp_dir("appmgr-desktop-check-", |temp| {
        let desktop = app_image_assets::extract_desktop_entry(appimage_path, temp)?;
        Ok(DesktopEntry::open(&desktop).exec)
    });
    let exec = exec.unwrap_or_else(|e| {
        warning!("Failed to check desktop Exec for AppRun resolution: {e}");
        None
    });
    if !exec?.contains("AppRun") {
        return None;
    }
    let bin = desktop_entry::parse_bin_from_apprun(app_run).filter(|bin| !bin.is_empty())?;
    let path = build_filename(&[dest, &bin]);
    if !file_utils::exists(&path) {
        return None;
    }
    file_utils::ensure_executable(&path);
    debug!("Resolved exec from AppRun BIN={bin} to {path}");
    Some(path)
}

/// size:mtime:inode, or None when path is not a regular file.
pub fn file_fingerprint(path: &str) -> Option<String> {
    let info = gio::File::for_path(path)
        .query_info(
            "standard::type,standard::size,time::modified,time::modified-usec,unix::inode",
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        )
        .ok()?;
    if info.file_type() != gio::FileType::Regular {
        return None;
    }
    Some(format!(
        "{}:{}.{:06}:{}",
        info.size(),
        info.attribute_uint64("time::modified"),
        info.attribute_uint32("time::modified-usec"),
        info.attribute_uint64("unix::inode"),
    ))
}

fn slugify_app_name(name: &str) -> String {
    let mut slug = String::new();
    let mut last_was_separator = false;
    for ch in util::down(util::strip(name)).chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            slug.push(ch);
            last_was_separator = false;
            continue;
        }
        if !last_was_separator && !slug.is_empty() {
            slug.push('_');
        }
        last_was_separator = true;
    }
    slug
}

pub fn derive_slug_from_path(path: &str, is_extracted: bool) -> String {
    let name = util::basename(path);
    let stem = match name.rfind('.') {
        Some(dot) if dot > 0 && !is_extracted => &name[..dot],
        _ => &name,
    };
    util::down(stem)
}

/// Renames an extracted app's folder to its slug.
fn ensure_install_name(current: &str, slug: &str) -> Result<String> {
    let desired = build_filename(&[&util::dirname(current), slug]);
    if slug.is_empty() || desired == current {
        return Ok(current.to_owned());
    }
    if file_utils::exists(&desired) && derive_slug_from_path(current, true) != slug {
        return Ok(current.to_owned());
    }
    let target = file_utils::unique_path(&desired);
    if target != current {
        move_file(current, &target)?;
    }
    Ok(target)
}

fn move_portable_to_applications(source: &str, name: &str) -> Result<String> {
    let mut path = build_filename(&[&app_paths::ensure_applications_dir(), name]);
    // A file restored in its place has nothing to move.
    if source != path {
        path = file_utils::unique_path(&path);
        move_file(source, &path)?;
    }
    file_utils::ensure_executable(&path);
    Ok(path)
}

fn resolve_uninstall_prefix() -> Vec<String> {
    if let Some(id) = flatpak_app_id() {
        return vec!["flatpak".to_owned(), "run".to_owned(), id];
    }
    let resolved = util::non_blank(app_paths::current_executable_path().as_deref())
        .map(str::to_owned)
        .or_else(|| util::find_program("app-manager"))
        .unwrap_or_else(|| "app-manager".to_owned());
    vec![resolved]
}

fn flatpak_app_id() -> Option<String> {
    const INFO: &str = "/.flatpak-info";
    if !util::exists(INFO) {
        return None;
    }
    let id = util::getenv_stripped("FLATPAK_ID").or_else(|| {
        let info = crate::keyfile::load(INFO, glib::KeyFileFlags::NONE)
            .inspect_err(|e| warning!("Failed to read flatpak info: {}", e.message()))
            .ok()?;
        crate::keyfile::string(&info, "Application", "name")
    });
    util::non_blank(id.as_deref()).map(|id| util::strip(id).to_owned())
}

/// Updates the MIME database and desktop file cache so that file associations work.
pub fn update_desktop_database() {
    let output = spawn::spawn_sync(
        None,
        &["update-desktop-database", &app_paths::desktop_dir()],
        None,
        glib::SpawnFlags::SEARCH_PATH,
    );
    match output {
        Ok(output) if output.status == 0 => {}
        Ok(output) => debug!(
            "update-desktop-database returned non-zero exit status: {}",
            output.status
        ),
        // Not available on all systems
        Err(e) => debug!("Failed to run update-desktop-database: {}", e.message()),
    }
}
