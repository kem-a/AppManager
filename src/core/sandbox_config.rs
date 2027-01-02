//! The permission model behind the "Privacy & Security" page: presets, the rules for
//! deciding which preset a set of toggles corresponds to, and the paths the sandbox
//! occupies. Persisting the permissions is sandbox_manifest's job; turning them into a
//! command line is sandbox_bwrap's.
//!
//! Every toggle reads as a permission, so true always means "the app is allowed this",
//! matching the UI switches one-for-one.

use std::collections::{BTreeSet, HashSet};

use gio::prelude::*;

use crate::app_constants::*;
use crate::app_paths;
use crate::apphub_policy::AppHubPolicy;
use crate::bail;
use crate::debug;
use crate::error::Result;
use crate::installation_record::{FOLDERS, InstallMode, InstallationRecord, Record, Sandbox};
use crate::sandbox_bwrap;
use crate::sandbox_dbus_proxy::{
    EVOLUTION_DATASERVER_NAMESPACE, KEYRING_NAMES, ONLINE_ACCOUNTS_NAMES,
};
use crate::sandbox_identity;
use crate::sandbox_manifest;
use crate::util;

/// Applies a named preset's permissions to the record and stamps the profile. "custom" and
/// "off" carry no permissions of their own, so they only set the label.
///
/// Both real presets keep hardware acceleration on: software rendering makes apps unusably
/// slow without materially improving isolation.
pub fn apply_preset(record: &mut InstallationRecord, profile: &str) {
    match profile {
        SANDBOX_PROFILE_STANDARD => apply_toggles(&mut record.sandbox, true),
        SANDBOX_PROFILE_STRICT => apply_toggles(&mut record.sandbox, false),
        _ => {}
    }
    record.sandbox.profile = Some(profile.to_owned());
}

/// The two presets differ only in whether the "convenience" permissions are granted;
/// everything else is fixed. `open` selects Standard over Strict.
///
/// Desktop integration (tray, media controls, accessibility) is baseline: both presets keep
/// it, and AppHub templates can state otherwise. It is not part of what Strict removes.
fn apply_toggles(sandbox: &mut Sandbox, open: bool) {
    *sandbox = Sandbox {
        allow_network: open,
        allow_audio: open,
        allow_x11: open,
        allow_notifications: open,
        allow_downloads: open,
        allow_tray: true,
        allow_media_controls: true,
        allow_accessibility: true,
        allow_gpu: true,
        // One display per session: in a Wayland session no XWayland socket, through which an
        // app could read and control other X11 windows.
        display: open.then(|| "wayland-or-x11".to_owned()),
        // Not part of a preset. Special folders supplement every preset and template.
        profile: sandbox.profile.take(),
        app_id: sandbox.app_id.take(),
        own_sandbox: sandbox.own_sandbox.take(),
        extra_dirs: std::mem::take(&mut sandbox.extra_dirs),
        media_names: std::mem::take(&mut sandbox.media_names),
        // Everything else is off in both.
        ..Sandbox::default()
    };
}

/// The preset whose permissions match the record's current state, or "custom" when none does.
/// Never returns "off": callers decide that from sandbox_enabled ().
pub fn detect_profile(record: &InstallationRecord) -> &'static str {
    if matches_apphub(record) {
        SANDBOX_PROFILE_APPHUB
    } else if matches(&record.sandbox, true) {
        SANDBOX_PROFILE_STANDARD
    } else if matches(&record.sandbox, false) {
        SANDBOX_PROFILE_STRICT
    } else {
        SANDBOX_PROFILE_CUSTOM
    }
}

fn downloaded_policy(record: &InstallationRecord) -> Option<Result<AppHubPolicy>> {
    let (id, policy) = (record.apphub.id.as_ref()?, record.apphub.policy.as_ref()?);
    Some(AppHubPolicy::parse(id, policy))
}

pub fn has_apphub_profile(record: &InstallationRecord) -> bool {
    matches!(downloaded_policy(record), Some(Ok(_)))
}

pub fn restore_apphub_profile(record: &mut InstallationRecord) -> Result<()> {
    match downloaded_policy(record) {
        Some(policy) => policy?.apply(record),
        None => bail!("No downloaded AppHub profile"),
    }
    Ok(())
}

fn same_set(a: &[String], b: &[String]) -> bool {
    a.iter().collect::<HashSet<_>>() == b.iter().collect()
}

fn matches_apphub(record: &InstallationRecord) -> bool {
    let Some(Ok(policy)) = downloaded_policy(record).filter(|_| record.sandbox_enabled()) else {
        return false;
    };
    let mut expected = InstallationRecord {
        is_terminal: record.is_terminal,
        original_name: record.original_name.clone(),
        desktop_file: record.desktop_file.clone(),
        appstream_id: record.appstream_id.clone(),
        original_startup_wm_class: record.original_startup_wm_class.clone(),
        copy_index: record.copy_index,
        custom_app_id: record.custom_app_id.clone(),
        ..InstallationRecord::new(&record.id, &record.name, record.mode)
    };
    policy.apply(&mut expected);
    let (actual, wanted) = (&record.sandbox, &expected.sandbox);
    let full = |bus: &Option<String>| bus.as_deref() == Some("full");
    actual.switches() == wanted.switches()
        && FOLDERS
            .iter()
            .all(|folder| folder_access(record, folder) == folder_access(&expected, folder))
        && actual.display == wanted.display
        && full(&actual.system_bus) == full(&wanted.system_bus)
        && same_set(&actual.other_dirs, &wanted.other_dirs)
        && same_set(&actual.session_rules, &wanted.session_rules)
        && same_set(&actual.system_rules, &wanted.system_rules)
        && same_set(&actual.extra_devices, &wanted.extra_devices)
        && same_set(
            &sandbox_identity::media_names_for(record),
            &sandbox_identity::media_names_for(&expected),
        )
}

fn matches(sandbox: &Sandbox, open: bool) -> bool {
    let mut expected = sandbox.clone();
    apply_toggles(&mut expected, open);
    expected == *sandbox && sandbox.extra_dirs.is_empty()
}

/// Path of the app's persistent sandboxed home. Mirrors the existing <installed_path>.home /
/// .config convention.
///
/// An explicit path outside the AppImage's own portable-home names is required:
/// <installed_path>.home would be adopted by the AppImage runtime as a portable home,
/// silently flipping AppManager's own portable .home toggle.
pub fn sandbox_home_path(record: &InstallationRecord) -> String {
    format!("{}.sandbox", record.installed_path)
}

/// 0 no access, 1 read only, 2 read and write. `location` is one of FOLDERS or "home".
pub fn folder_access(record: &InstallationRecord, location: &str) -> i32 {
    let has = |list: &[String], value: &str| list.iter().any(|entry| entry == value);
    // The whole home is a template token, not one of the XDG folder flags.
    if location == "home" {
        let others = &record.sandbox.other_dirs;
        return if has(others, "home:rw") {
            2
        } else {
            has(others, "home:ro").into()
        };
    }
    let allowed = record
        .sandbox
        .clone()
        .folder_mut(location)
        .is_some_and(|allowed| *allowed);
    match (allowed, has(&record.sandbox.read_only_dirs, location)) {
        (false, _) => 0,
        (true, true) => 1,
        (true, false) => 2,
    }
}

pub fn set_folder_access(record: &mut InstallationRecord, location: &str, access: i32) {
    let sandbox = &mut record.sandbox;
    if location == "home" {
        // Keep the other tokens (removable media, xdg-run, theming paths).
        sandbox
            .other_dirs
            .retain(|entry| entry != "home:ro" && entry != "home:rw");
        if access != 0 {
            sandbox
                .other_dirs
                .push(if access == 1 { "home:ro" } else { "home:rw" }.to_owned());
        }
        return;
    }
    if let Some(allowed) = sandbox.folder_mut(location) {
        *allowed = access != 0;
    }
    sandbox.read_only_dirs.retain(|name| name != location);
    if access == 1 {
        sandbox.read_only_dirs.push(location.to_owned());
    }
}

const SYSTEM_SERVICES: [&str; 3] = ["bluetooth", "location", "network-information"];

fn switch<'a>(sandbox: &'a mut Sandbox, service: &str) -> Option<&'a mut bool> {
    Some(match service {
        "notifications" => &mut sandbox.allow_notifications,
        "system-tray" => &mut sandbox.allow_tray,
        "media-controls" => &mut sandbox.allow_media_controls,
        "accessibility" => &mut sandbox.allow_accessibility,
        "bluetooth" => &mut sandbox.allow_bluetooth,
        "location" => &mut sandbox.allow_location,
        "network-information" => &mut sandbox.allow_network_info,
        "keyring" => &mut sandbox.allow_keyring,
        "online-accounts" => &mut sandbox.allow_online_accounts,
        "system-authentication" => &mut sandbox.allow_polkit,
        "screenshots" => &mut sandbox.allow_screenshots,
        "screen-sharing" => &mut sandbox.allow_screen_sharing,
        _ => return None,
    })
}

pub fn service_has_full_bus(record: &InstallationRecord, service: &str) -> bool {
    if SYSTEM_SERVICES.contains(&service) {
        return record.sandbox.system_bus.as_deref() == Some("full");
    }
    record.sandbox.allow_dbus && !matches!(service, "accessibility" | "system-authentication")
}

pub fn service_enabled(record: &InstallationRecord, service: &str) -> bool {
    if service_has_full_bus(record, service) {
        return true;
    }
    if switch(&mut record.sandbox.clone(), service).is_some_and(|enabled| *enabled) {
        return true;
    }
    // The switch alone for these. A full system bus or an imported rule reaches polkit, but
    // only the switch shares the host pids it checks. A rule for the whole portal grants far
    // more than a screenshot or screen sharing.
    if matches!(
        service,
        "accessibility" | "system-authentication" | "screenshots" | "screen-sharing"
    ) {
        return false;
    }
    let rules = if SYSTEM_SERVICES.contains(&service) {
        &record.sandbox.system_rules
    } else {
        &record.sandbox.session_rules
    };
    rules
        .iter()
        .any(|rule| !rule.starts_with("see:") && service_rule_matches(service, rule))
}

fn service_rule_matches(service: &str, rule: &str) -> bool {
    let Some((_, name)) = rule.split_once(':') else {
        return false;
    };
    match service {
        "notifications" => {
            matches!(
                name,
                "org.freedesktop.Notifications" | "org.gtk.Notifications"
            )
        }
        "system-tray" => {
            name == "org.kde.StatusNotifierWatcher"
                || name.starts_with("org.kde.StatusNotifierItem-")
        }
        "media-controls" => name.starts_with("org.mpris.MediaPlayer2."),
        "bluetooth" => name == "org.bluez",
        "location" => name == "org.freedesktop.GeoClue2",
        "network-information" => name == "org.freedesktop.NetworkManager",
        "keyring" => KEYRING_NAMES.contains(&name),
        "online-accounts" => ONLINE_ACCOUNTS_NAMES.contains(&name) || is_evolution_name(name),
        "system-authentication" => name == "org.freedesktop.PolicyKit1",
        _ => false,
    }
}

fn is_evolution_name(name: &str) -> bool {
    name.strip_prefix(EVOLUTION_DATASERVER_NAMESPACE)
        .is_some_and(|rest| rest.starts_with('.'))
}

/// The inverse of the AppHub export (apphub_submission::sandbox_policy_json): a bus rule that
/// stands for a switch turns the switch on and leaves the list, so only access no switch
/// covers stays additional. Contacts or Settings alone do not mean Online accounts, and
/// login1 stays as written (decided 2026-11-26). Returns true when the record changed.
pub fn adopt_imported_rules(record: &mut InstallationRecord) -> bool {
    let mut services: BTreeSet<&str> = record
        .sandbox
        .session_rules
        .iter()
        .filter_map(|rule| session_rule_service(rule))
        .collect();
    services.extend(
        record
            .sandbox
            .system_rules
            .iter()
            .filter_map(|rule| match rule.as_str() {
                "talk:org.bluez" => Some("bluetooth"),
                "talk:org.freedesktop.GeoClue2" => Some("location"),
                "talk:org.freedesktop.NetworkManager" => Some("network-information"),
                "talk:org.freedesktop.PolicyKit1" => Some("system-authentication"),
                _ => None,
            }),
    );
    for service in &services {
        set_service_access(record, service, true);
    }
    // The export writes processes "full" for System authentication, which shares them itself.
    if services.contains("system-authentication") {
        record.sandbox.share_processes = false;
    }
    !services.is_empty()
}

/// The service whose switch a session "talk:" rule stands for.
pub fn session_rule_service(rule: &str) -> Option<&'static str> {
    match rule.strip_prefix("talk:")? {
        "org.freedesktop.Notifications" => Some("notifications"),
        "org.kde.StatusNotifierWatcher" => Some("system-tray"),
        "org.gnome.OnlineAccounts" => Some("online-accounts"),
        name if KEYRING_NAMES.contains(&name) => Some("keyring"),
        name if is_evolution_name(name) => Some("online-accounts"),
        _ => None,
    }
}

/// Replaces the rules additional_session_rules lists. The stored rules it hides (switch, media
/// player and own-name grants) stay as they are.
pub fn set_additional_session_rules(record: &mut InstallationRecord, rules: &[String]) {
    let shown = additional_session_rules(record);
    let kept = &mut record.sandbox.session_rules;
    kept.retain(|rule| !shown.contains(rule));
    for rule in rules {
        if !kept.contains(rule) {
            kept.push(rule.clone());
        }
    }
}

/// Session rules worth listing as additional access, the ones the details page edits. A legacy
/// v1 template spells the desktop baseline out as exact rules; those that the Notifications
/// switch or the automatic tray, MPRIS and app identity grants already give are left out.
/// Leaving them out changes no runtime grant, since any session rule brings the automatic
/// identity along.
pub fn additional_session_rules(record: &InstallationRecord) -> Vec<String> {
    let rules = record.sandbox.session_rules.iter();
    rules
        .filter(|rule| !session_rule_covered(record, rule))
        .cloned()
        .collect()
}

/// Whether a switch or an automatic grant already gives what a session rule asks.
pub fn session_rule_covered(record: &InstallationRecord, rule: &str) -> bool {
    let (access, name) = rule.split_once(':').unwrap_or(("", rule));
    let talk = matches!(access, "see" | "talk");
    let named = |names: Vec<String>| names.iter().any(|known| known == name);
    (talk && name == "org.freedesktop.Notifications" && service_enabled(record, "notifications"))
        || (talk && name == "org.kde.StatusNotifierWatcher" && record.sandbox.allow_tray)
        || (record.sandbox.allow_media_controls && named(sandbox_identity::media_names_for(record)))
        || (access == "own"
            && (named(sandbox_identity::own_names_for(record))
                || record.apphub.id.as_deref() == Some(name)))
}

pub fn set_service_access(record: &mut InstallationRecord, service: &str, allowed: bool) {
    let sandbox = &mut record.sandbox;
    if service == "media-controls" && sandbox.media_names.is_empty() {
        let own = sandbox
            .session_rules
            .iter()
            .filter_map(|rule| rule.strip_prefix("own:"));
        sandbox.media_names = own
            .filter(|name| name.starts_with("org.mpris.MediaPlayer2."))
            .map(str::to_owned)
            .collect();
    }
    if let Some(enabled) = switch(sandbox, service) {
        *enabled = allowed;
    }
    // A user override replaces equivalent imported rules, rather than leaving an invisible
    // grant behind an Off switch. Unrelated rules stay intact.
    let rules = if SYSTEM_SERVICES.contains(&service) || service == "system-authentication" {
        &mut sandbox.system_rules
    } else {
        &mut sandbox.session_rules
    };
    rules.retain(|rule| !service_rule_matches(service, rule));
}

/// Whether this record can actually be sandboxed. EXTRACTED installs are excluded for now: the
/// engine mounts a single AppImage file, and an extracted AppDir would need a different
/// (read-only bind) path that is not implemented.
pub fn supports_record(record: &InstallationRecord) -> bool {
    record.mode == InstallMode::Portable
        && !util::strip(&record.installed_path).is_empty()
        && !record.is_self_app()
}

/// Resolves a path to its real location, following symlinks.
///
/// Granting a symlink itself is useless and actively harmful: bwrap resolves the bind source
/// to its target but creates the destination at the literal path, so mounting onto a symlink
/// that sits inside an already-bound read-only parent fails outright and the app never starts.
/// Binding the target directly both works and makes the symlink inside that parent resolve.
///
/// Returns the input unchanged when it cannot be resolved (e.g. it does not exist yet), since
/// the "-try" bind will simply skip it.
pub fn canonicalize(path: &str) -> String {
    util::resolve(path)
}

// What the sandbox provides itself at the top of $XDG_RUNTIME_DIR, plus the raw sockets behind
// its filtered ones: the session bus, the a11y bus and systemd's private socket each give the
// app the whole desktop.
const RESERVED_RUNTIME_ENTRIES: [&str; 6] = [
    "bus",
    "pulse",
    "Xauthority",
    "pulse-client.conf",
    "at-spi",
    "systemd",
];

const MODES: [&str; 3] = ["ro", "rw", "create"];

/// Splits a "path[:ro|:rw|:create]" entry; `fallback` is the mode of a bare path.
pub fn split_mode<'a>(entry: &'a str, fallback: &'static str) -> (&'a str, &'static str) {
    for mode in MODES {
        if let Some(path) = entry
            .strip_suffix(mode)
            .and_then(|path| path.strip_suffix(':'))
        {
            return (path, mode);
        }
    }
    (entry, fallback)
}

// "<prefix>/<path>[:mode]" with a path that stays below its base.
fn token_path<'a>(token: &'a str, prefix: &str) -> Option<(&'a str, &'static str)> {
    let spec = util::strip(token).strip_prefix(prefix)?.strip_prefix('/')?;
    let (path, mode) = split_mode(spec, "rw");
    let valid = path
        .split('/')
        .all(|part| !matches!(part, "" | "." | "..") && !part.contains(':'));
    valid.then_some((path, mode))
}

/// The path below $XDG_RUNTIME_DIR a Flatpak "xdg-run/<path>[:ro|:rw|:create]" grant names,
/// with its mode (rw when unstated), or None when it is not one or would reach a reserved
/// entry, AppManager's runtime files or another sandbox's.
pub fn runtime_grant(token: &str) -> Option<(&str, &'static str)> {
    let (path, mode) = token_path(token, "xdg-run")?;
    let first = path.split('/').next().unwrap_or_default();
    let reserved = RESERVED_RUNTIME_ENTRIES.contains(&first)
        || first.starts_with("wayland-")
        || first.starts_with("pipewire-")
        || first
            .strip_prefix(DATA_DIRNAME)
            .is_some_and(|r| r.is_empty() || r.starts_with('-'));
    (!reserved).then_some((path, mode))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseDir {
    Config,
    Data,
}

impl BaseDir {
    pub fn name(self) -> &'static str {
        match self {
            BaseDir::Config => "config",
            BaseDir::Data => "data",
        }
    }

    /// The host's XDG home.
    pub fn host_dir(self) -> String {
        match self {
            BaseDir::Config => util::user_config_dir(),
            BaseDir::Data => util::user_data_dir(),
        }
    }
}

/// The path below the host's XDG config or data home a Flatpak
/// "xdg-config/<path>[:ro|:rw|:create]" or "xdg-data/<path>" grant names, with its base and
/// mode (rw when unstated), or None when it is not one. The login entries and AppManager's own
/// data stay out: app_autostart mirrors the first, and the second holds the sandbox's own
/// rules.
pub fn base_dir_grant(token: &str) -> Option<(&str, BaseDir, &'static str)> {
    let (base, reserved, (path, mode)) = if let Some(grant) = token_path(token, "xdg-config") {
        (BaseDir::Config, "autostart", grant)
    } else {
        (BaseDir::Data, DATA_DIRNAME, token_path(token, "xdg-data")?)
    };
    (path.split('/').next() != Some(reserved)).then_some((path, base, mode))
}

/// Whether `path` is `dir` or lies in it.
pub fn is_within(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The shared theming path that holds `path`.
pub fn shared_appearance_root(path: &str) -> Option<String> {
    sandbox_bwrap::host_appearance_paths()
        .into_iter()
        .find(|shared| is_within(path, shared))
}

// Folders and sockets that hand an app the host rather than its files: shared temp folders
// (tmux keeps a socket in /tmp that runs commands), the raw session and system bus, systemd,
// system-wide container sockets, and what the sandbox builds itself.
const REFUSED_TREES: [&str; 14] = [
    "/tmp",
    "/var/tmp",
    "/run/user",
    "/run/dbus",
    "/run/systemd",
    "/run/docker",
    "/run/docker.sock",
    "/run/containerd",
    "/run/podman",
    "/run/libvirt",
    "/run/flatpak",
    "/run/app-manager-home",
    "/proc",
    "/dev",
];

/// Whether a resolved path is one no AppHub template or Flathub listing may grant. Folders the
/// user picks are not checked. A folder that holds the home would replace the private one, and
/// whole /run, /var and /sys hold mount points and nodes the sandbox sets up itself.
pub fn refused_path(path: &str) -> bool {
    let home = util::home_dir();
    for home in [&home, &canonicalize(&home)] {
        if path == "/" || is_within(home, path) {
            return true;
        }
        if is_within(path, home) {
            return false;
        }
    }
    REFUSED_TREES.iter().any(|tree| is_within(path, tree))
        || matches!(path, "/run" | "/var" | "/sys")
}

/// A granted-folder entry without its ":rw" access suffix.
pub fn strip_access_suffix(entry: &str) -> &str {
    let entry = util::strip(entry);
    entry.strip_suffix(":rw").unwrap_or(entry)
}

/// Folders the user granted to every sandboxed app, in the same "path[:rw]" form as a record's
/// own extra dirs. Empty entries are dropped so a stale GSettings value cannot turn into a
/// bind of "".
pub fn global_extra_dirs() -> Vec<String> {
    let settings = gio::Settings::new(APPLICATION_ID);
    let entries = settings.strv("sandbox-global-dirs");
    entries
        .iter()
        .map(|entry| util::strip(entry).to_owned())
        .filter(|e| !e.is_empty())
        .collect()
}

/// Writes a record's manifest, or removes it when the record is not sandboxed. Single entry
/// point so callers never have to think about which of the two they want.
///
/// `existing` is only needed to keep two records from being handed the same sandbox app id;
/// pass the registry contents where they are at hand.
pub fn sync_manifest(record: &mut InstallationRecord, existing: &[InstallationRecord]) -> bool {
    if record.sandbox_enabled() {
        sandbox_identity::ensure_app_id(record, existing);
        sandbox_manifest::write_for_record(record)
    } else {
        sandbox_manifest::remove(&record.id);
        !sandbox_manifest::exists(&record.id)
    }
}

/// Rewrites the manifest of every sandboxed record and drops the file of any record that is no
/// longer sandboxed.
///
/// Called at startup so a change to the manifest format or to what a permission implies
/// reaches apps that were sandboxed by an older build. Writing them is cheap, a few hundred
/// bytes each, and the launcher reads the file fresh on every launch, so the next start picks
/// it up.
///
/// Returns true when a record was modified (an app id was assigned to one that had none, or
/// imported rules became switches) and the registry therefore needs persisting. Without that
/// the id would be generated afresh on every start, and the Wayland security context keyed by
/// it would stop identifying the app.
pub fn refresh_all(records: &[Record]) -> bool {
    // Sorted so that, if two apps of the same name both need an id, which one gets the "_2"
    // suffix does not depend on the order of the list.
    let mut ordered = records.to_vec();
    ordered.sort_by_key(Record::id);

    let mut changed = false;
    let mut live = HashSet::new();
    for record in &ordered {
        // Records imported by an older build still hold rules a switch now stands for.
        changed |= record.edit(adopt_imported_rules);
        let current = record.get();
        if !current.sandbox_enabled() {
            sandbox_manifest::remove(&current.id);
            continue;
        }
        if util::non_blank(current.sandbox.app_id.as_deref()).is_none() {
            let existing: Vec<_> = records.iter().map(Record::get).collect();
            record.edit(|record| sandbox_identity::ensure_app_id(record, &existing));
            changed = true;
        }
        record.with(sandbox_manifest::write_for_record);
        live.insert(format!("{}{SANDBOX_MANIFEST_SUFFIX}", current.id));
    }

    // Drop files left behind by records that vanished without an uninstall (a hand-edited
    // registry, a restored backup), so the directory cannot grow without bound. ".args" files
    // come from unreleased test builds of the first sandbox implementation and are never read
    // again.
    let dir = app_paths::sandbox_dir();
    for name in util::read_dir_names(&dir).unwrap_or_default() {
        if name.ends_with(".args")
            || (name.ends_with(SANDBOX_MANIFEST_SUFFIX) && !live.contains(&name))
        {
            util::remove(&util::build_filename(&[&dir, &name]));
            debug!("Removed orphaned sandbox file {name}");
        }
    }
    changed
}
