//! Flathub's published permissions for an app, translated into the sandbox model. The match rests
//! on the id the AppImage declares about itself, which anyone can copy, so this is only ever offered
//! as a suggestion the user confirms.

use std::collections::BTreeMap;
use std::sync::Arc;

use soup::prelude::*;

use crate::app_constants::*;
use crate::app_paths;
use crate::apphub_policy;
use crate::debug;
use crate::error::{Error, Result};
use crate::http;
use crate::i18n::i18n_f;
use crate::installation_record::InstallationRecord;
use crate::installation_registry::InstallationRegistry;
use crate::keyfile;
use crate::sandbox_bwrap::{self, SSH_AGENT_TOKEN};
use crate::sandbox_config::{self, BaseDir, canonicalize, folder_access, is_within, split_mode};
use crate::sandbox_dbus_proxy;
use crate::sandbox_identity;
use crate::sandbox_manifest::{self, SandboxManifest};
use crate::tls_session;
use crate::util;

/// The repository flatpak installs from. flathub.org's own API leaves out the system bus and the
/// features (checked 2026-12-17).
pub const REPO_BASE: &str = "https://dl.flathub.org/repo/";

pub struct FlathubPermissions {
    pub app_id: String,
    metadata: glib::KeyFile,
}

// SAFETY: this holds the only reference to the key file and only reads it.
unsafe impl Send for FlathubPermissions {}

// Folder tokens and their widest mode, without the mode.
type Grants = BTreeMap<String, &'static str>;

const USER_FOLDERS: [(&str, &str); 6] = [
    ("downloads", "xdg-download"),
    ("documents", "xdg-documents"),
    ("desktop", "xdg-desktop"),
    ("pictures", "xdg-pictures"),
    ("videos", "xdg-videos"),
    ("music", "xdg-music"),
];
const REMOVABLE_MEDIA: [&str; 3] = ["/media", "/mnt", "/run/media"];

/// The first of `ids` Flathub knows, or None when it knows none.
pub fn lookup(ids: &[String]) -> Result<Option<FlathubPermissions>> {
    let session = http::session(30);
    for id in ids.iter().filter(|id| apphub_policy::valid_id(id)) {
        let found = tls_session::with_session(|| {
            // Every app has an x86_64 build, and the permissions are not per architecture.
            let head = format!("refs/heads/app/{id}/x86_64/stable");
            let Some(head) = fetch(&session, &head)? else {
                return Ok(None);
            };
            let head = util::text(&head);
            let checksum = head.lines().next().unwrap_or_default();
            if !util::regex_match_simple("^[0-9a-f]{64}$", checksum) {
                return Err(Error::failed("Unexpected Flathub reference"));
            }
            let (dir, name) = checksum.split_at(2);
            let commit = fetch(&session, &format!("objects/{dir}/{name}.commit"))?
                .ok_or_else(|| Error::failed("Missing Flathub commit"))?;
            FlathubPermissions::parse(id, &commit_metadata(&commit, checksum)?).map(Some)
        })?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

// None when the repository has no such file, as for an app Flathub does not list.
fn fetch(session: &soup::Session, path: &str) -> Result<Option<glib::Bytes>> {
    let message = http::message("GET", &format!("{REPO_BASE}{path}"))?;
    let bytes = session.send_and_read(&message, gio::Cancellable::NONE)?;
    let host = message.uri().and_then(|uri| uri.host());
    match http::status(&message) {
        404 => Ok(None),
        200 if host.as_deref() == Some("dl.flathub.org") => Ok(Some(bytes)),
        status => Err(Error::failed(i18n_f(
            "Unable to retrieve Flathub permissions (HTTP %u)",
            &[&status.to_string()],
        ))),
    }
}

/// The build's metadata from an OSTree commit object, which is named by its SHA-256.
pub fn commit_metadata(commit: &glib::Bytes, checksum: &str) -> Result<String> {
    if util::sha256(commit) != checksum {
        return Err(Error::failed("Flathub commit does not match its checksum"));
    }
    let kind = glib::VariantTy::new("(a{sv}aya(say)sstayay)").expect("a valid type string");
    let root = glib::Variant::from_bytes_with_type(commit, kind);
    util::variant_lookup(&root.child_value(0), "xa.metadata")
        .and_then(|value| value.get::<String>())
        .ok_or_else(|| Error::failed("Flathub commit has no metadata"))
}

/// After a fresh install, flags the record when Flathub has the app, so the details page can point
/// at the Flathub profile once. Runs in the background and stays silent offline: the profile is
/// still there to pick later.
pub fn check_new_install(registry: &Arc<InstallationRegistry>, record: &InstallationRecord) {
    if !should_check(record) {
        return;
    }
    let registry = registry.clone();
    let (ids, id) = (candidate_ids(record), record.id.clone());
    let checksum = record.source_checksum.clone();
    std::thread::spawn(move || match lookup(&ids) {
        Ok(found) => {
            glib::idle_add_once(move || {
                registry.set_flathub_result(&id, &checksum, found.map(|found| found.app_id));
            });
        }
        // Left unchecked, so the details page can try again later.
        Err(e) => debug!("Flathub check for {id} failed: {e}"),
    });
}

/// Whether a lookup could offer anything. For an AppHub app it is only a second choice.
pub fn should_check(record: &InstallationRecord) -> bool {
    !record.flathub.checked
        && app_paths::sandbox_available()
        && sandbox_config::supports_record(record)
        && !candidate_ids(record).is_empty()
}

// Release channels upstreams append to their id while Flathub lists the plain one: GIMP's AppImage
// is org.gimp.GIMP.Stable, Flathub's org.gimp.GIMP.
const CHANNEL_SUFFIXES: [&str; 4] = [".Stable", ".Devel", ".Nightly", ".Beta"];

/// The ids to try on Flathub, in order: AppHub's catalog id, those the app declares (desktop file,
/// matched AppStream id, window class), then the declared ones without a channel suffix, as long as
/// a three-part id remains. An App ID the user set is exact, so it is the only one tried.
pub fn candidate_ids(record: &InstallationRecord) -> Vec<String> {
    if record.custom_app_id.is_some() {
        return record.get_effective_app_id().into_iter().collect();
    }
    let own_names = sandbox_identity::own_names_for(record);
    let plain = own_names.iter().flat_map(|id| {
        let plain = CHANNEL_SUFFIXES
            .iter()
            .filter_map(move |suffix| id.strip_suffix(suffix));
        plain
            .filter(|plain| plain.split('.').count() >= 3)
            .map(str::to_owned)
    });
    let all = record
        .apphub
        .id
        .iter()
        .cloned()
        .chain(own_names.iter().cloned())
        .chain(plain);
    let mut ids: Vec<String> = Vec::new();
    for id in all {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// After an App ID edit: drops a match the new id does not give, so it is looked up again.
pub fn app_id_changed(record: &mut InstallationRecord) {
    if record
        .flathub
        .id
        .as_ref()
        .is_some_and(|id| candidate_ids(record).contains(id))
    {
        return;
    }
    record.flathub = Default::default();
    // The permissions stay, but they came from another app's listing.
    if record.sandbox.profile.as_deref() == Some(SANDBOX_PROFILE_FLATHUB) {
        record.sandbox.profile = Some(SANDBOX_PROFILE_CUSTOM.into());
    }
}

impl FlathubPermissions {
    /// `data` is the "metadata" keyfile of a Flatpak build.
    pub fn parse(app_id: &str, data: &str) -> Result<Self> {
        let metadata = keyfile::parse(data, glib::KeyFileFlags::NONE)?;
        Ok(FlathubPermissions {
            app_id: app_id.to_owned(),
            metadata,
        })
    }

    fn list(&self, key: &str) -> Vec<String> {
        keyfile::list(&self.metadata, "Context", key)
    }

    /// Replaces the record's permissions with Flathub's and returns the Flatpak options that are
    /// not granted, spelled as on the flatpak command line. What Flathub lists is granted as listed,
    /// except what would hand the app the host itself (sandbox_config::refused_path,
    /// HOST_CONTROL_NAMES). Special folders the user added survive, as they do with every preset.
    pub fn apply(&self, record: &mut InstallationRecord) -> Vec<String> {
        let mut skipped = Vec::new();
        let old = record.sandbox.clone();
        let folders = USER_FOLDERS.map(|(folder, _)| folder_access(record, folder));
        sandbox_config::apply_preset(record, SANDBOX_PROFILE_STRICT);
        let sandbox = &mut record.sandbox;
        sandbox.media_names.clear();
        // Every Flatpak reaches these through portals, so a manifest that lists nothing says
        // nothing: keep the current choice, and add what it lists.
        sandbox.allow_screenshots = old.allow_screenshots;
        sandbox.allow_screen_sharing = old.allow_screen_sharing;
        sandbox.allow_location = old.allow_location;
        sandbox.allow_network_info = old.allow_network_info;
        sandbox.allow_keyring = old.allow_keyring;
        sandbox.allow_camera = old.allow_camera;

        // --share=ipc is X11 shared-memory boilerplate in nearly every manifest; apps run without it
        // here, so it is dropped rather than reported.
        sandbox.allow_network = self.list("shared").iter().any(|share| share == "network");

        let mut grants = Grants::new();
        let sockets = self.list("sockets");
        let has = |name: &str| sockets.iter().any(|socket| socket == name);
        let display = match (has("wayland"), has("x11"), has("fallback-x11")) {
            (true, true, _) => None,
            (true, false, true) => Some("wayland-or-x11"),
            (true, false, false) => Some("wayland"),
            (false, false, false) => Some("none"),
            (false, _, _) => Some("x11"),
        };
        sandbox.display = display.map(str::to_owned);
        sandbox.allow_x11 = !matches!(display, Some("wayland" | "none"));
        for socket in &sockets {
            match socket.as_str() {
                "wayland" | "x11" | "fallback-x11" => {}
                "pulseaudio" => sandbox.allow_audio = true,
                "session-bus" => sandbox.allow_dbus = true,
                "system-bus" => sandbox.system_bus = Some("full".into()),
                "cups" => add_grant(&mut grants, "/run/cups/cups.sock", "ro"),
                "pcsc" => add_grant(&mut grants, "/run/pcscd/pcscd.comm", "ro"),
                "gpg-agent" => add_grant(&mut grants, "xdg-run/gnupg/S.gpg-agent", "ro"),
                "ssh-auth" => add_grant(&mut grants, SSH_AGENT_TOKEN, "ro"),
                _ => skipped.push(format!("--socket={socket}")),
            }
        }

        // Every Flatpak reaches these through portals or the a11y bus, so Flathub never lists them;
        // keep the desktop baseline AppHub templates start from.
        let desktop = !record.is_terminal && display != Some("none");
        sandbox.allow_notifications = desktop;
        sandbox.allow_tray = desktop;
        sandbox.allow_media_controls = desktop;
        sandbox.allow_accessibility = desktop;

        sandbox.allow_gpu = false;
        let mut extra_devices: Vec<String> = Vec::new();
        let mut add_device = |device: &str| {
            if !extra_devices.iter().any(|extra| extra == device) {
                extra_devices.push(device.to_owned());
            }
        };
        for device in self.list("devices") {
            match device.as_str() {
                "dri" => sandbox.allow_gpu = true,
                "input" => sandbox.allow_input = true,
                "kvm" | "usb" => add_device(&device),
                // All means all: every device switch the page has, plus every raw device class the
                // sandbox can bind.
                "all" => {
                    sandbox.allow_gpu = true;
                    sandbox.allow_camera = true;
                    sandbox.allow_input = true;
                    sandbox.allow_security_keys = true;
                    ["usb", "serial", "optical", "kvm"]
                        .into_iter()
                        .for_each(&mut add_device);
                }
                // Fallbacks for Flatpak versions without the narrower device.
                "if:all:!has-input-device" | "if:all:!has-usb-device" => {}
                _ => skipped.push(format!("--device={device}")),
            }
        }
        sandbox.extra_devices = extra_devices;

        for feature in self.list("features") {
            match feature.as_str() {
                "bluetooth" => sandbox.allow_bluetooth = true,
                "devel" => sandbox.allow_devel = true,
                "multiarch" => {} // 32-bit programs always run
                _ => skipped.push(format!("--allow={feature}")),
            }
        }

        let (lists_folder, paths) = self.apply_filesystems(record, &mut grants);
        // An app that opens files through the file portal lists no folder, and there is no such
        // portal here: keep the folders it has.
        if !lists_folder {
            for ((folder, _), access) in USER_FOLDERS.iter().zip(folders) {
                sandbox_config::set_folder_access(record, folder, access);
            }
        }
        add_paths(record, &mut grants, paths, &mut skipped);
        let mut other_dirs: Vec<_> = grants
            .iter()
            .map(|(name, mode)| format!("{name}:{mode}"))
            .collect();
        other_dirs.sort();
        record.sandbox.other_dirs = other_dirs;

        self.apply_buses(record, &mut skipped);
        for device in keyfile::list(&self.metadata, "USB Devices", "enumerable-devices") {
            skipped.push(format!("--usb={device}"));
        }
        record.sandbox.profile = Some(SANDBOX_PROFILE_FLATHUB.into());
        skipped
    }

    // Grants the named folders. Returns whether it listed any of the user's own folders, and the
    // paths, which are judged once the wider grants are known.
    fn apply_filesystems(
        &self,
        record: &mut InstallationRecord,
        grants: &mut Grants,
    ) -> (bool, Vec<String>) {
        let mut lists_folder = false;
        let mut paths = Vec::new();
        for entry in self.list("filesystems") {
            let (spec, mode) = split_mode(&entry, "rw");
            if let Some((folder, _)) = USER_FOLDERS.iter().find(|(_, flatpak)| *flatpak == spec) {
                lists_folder = true;
                let access = if mode == "ro" { 1 } else { 2 };
                let access = access.max(folder_access(record, folder));
                sandbox_config::set_folder_access(record, folder, access);
                continue;
            }
            let locations: &[&str] = match spec {
                "xdg-public-share" => &["public-share"],
                "xdg-templates" => &["templates"],
                "home" | "~" => &["home"],
                "/media" | "/mnt" | "/run/media" => &["removable-media"],
                // The closest grant there is: the user's own files and mounted drives.
                "host" => &["home", "removable-media"],
                // Every sandbox reads the host's /usr and /etc at their own paths.
                "host-os" | "host-etc" => continue,
                // Sound binds this socket.
                "xdg-run/pipewire-0" => {
                    record.sandbox.allow_audio = true;
                    continue;
                }
                _ => &[],
            };
            if !locations.is_empty() {
                lists_folder |= locations.contains(&"home");
                for location in locations {
                    add_grant(grants, location, if mode == "ro" { "ro" } else { "rw" });
                }
            } else if let Some((path, mode)) = sandbox_config::runtime_grant(&entry) {
                add_grant(grants, &format!("xdg-run/{path}"), mode);
            } else if let Some((path, base, mode)) = sandbox_config::base_dir_grant(&entry) {
                // Shared theming is readable without a grant of its own.
                let host = util::build_filename(&[&base.host_dir(), path]);
                if mode != "ro" || sandbox_config::shared_appearance_root(&host).is_none() {
                    add_grant(grants, &format!("xdg-{}/{path}", base.name()), mode);
                }
            } else if spec != "xdg-config/autostart" && spec != "~/.config/autostart" {
                // app_autostart mirrors the app's own login entries to the host.
                paths.push(entry);
            }
        }
        (lists_folder, paths)
    }

    // The bus policy of one group as "talk:name" rules.
    fn bus_rules(&self, group: &str) -> Vec<String> {
        let access = |name: &String| keyfile::string(&self.metadata, group, name);
        let names = keyfile::keys(&self.metadata, group);
        names
            .iter()
            .filter_map(|name| Some(format!("{}:{name}", access(name)?)))
            .collect()
    }

    /// Turns names that stand for a switch into that switch, as for AppHub templates, and keeps the
    /// others as rules of their own.
    fn apply_buses(&self, record: &mut InstallationRecord, skipped: &mut Vec<String>) {
        let mut session = Vec::new();
        if !record.sandbox.allow_dbus {
            for rule in self.bus_rules("Session Bus Policy") {
                let name = rule.split_once(':').map_or("", |(_, name)| name);
                if rule.starts_with("own:") && apphub_policy::valid_media_name(name) {
                    record.sandbox.allow_media_controls = true;
                    record.sandbox.media_names.push(name.to_owned());
                } else if SCREENSHOT_NAMES.contains(&name) {
                    record.sandbox.allow_screenshots = true;
                } else if !CALL_ONLY_NAMES.contains(&name)
                    && !BROADCAST_ONLY_NAMES.contains(&name)
                    && !name.starts_with("org.freedesktop.DBus")
                    && !name.starts_with("org.a11y.")
                {
                    session.push(rule);
                }
            }
        }
        let mut system = Vec::new();
        if record.sandbox.system_bus.as_deref() != Some("full") {
            for rule in self.bus_rules("System Bus Policy") {
                // The service's own sub-names come with its switch.
                let plain = rule.strip_suffix(".*").unwrap_or(&rule);
                const SWITCHES: [&str; 3] = [
                    "talk:org.freedesktop.NetworkManager",
                    "talk:org.freedesktop.GeoClue2",
                    "talk:org.bluez",
                ];
                system.push(if SWITCHES.contains(&plain) {
                    plain.to_owned()
                } else {
                    rule
                });
            }
        }
        record.sandbox.session_rules = session.clone();
        record.sandbox.system_rules = system;
        sandbox_config::adopt_imported_rules(record);

        // All names asked for: a switch does not bring every name it replaces along.
        let system = std::mem::take(&mut record.sandbox.system_rules);
        record.sandbox.session_rules.clear();
        // Judge each name against the rules the proxy will actually build, so one a switch brings
        // along is neither kept nor reported.
        let manifest = SandboxManifest::from_record(record);
        let granted = sandbox_dbus_proxy::session_rules(&manifest, 0);
        record.sandbox.session_rules =
            kept_rules(session, &granted, "--", &HOST_CONTROL_NAMES, skipped);
        let granted = sandbox_dbus_proxy::system_rules(&manifest);
        record.sandbox.system_rules = kept_rules(system, &granted, "--system-", &[], skipped);
    }
}

// A repeated grant keeps its widest mode.
fn add_grant(grants: &mut Grants, name: &str, mode: &'static str) {
    let rank = |mode: &str| {
        ["ro", "rw", "create"]
            .iter()
            .position(|known| *known == mode)
    };
    let current = grants.entry(name.to_owned()).or_insert(mode);
    if rank(mode) > rank(current) {
        *current = mode;
    }
}

/// Grants the single paths as template tokens ("~/…" below the home), parents first. A path that a
/// wider writable grant already covers gets none of its own: the app could put a link in its place
/// there, and the next launch would follow it.
fn add_paths(
    record: &InstallationRecord,
    grants: &mut Grants,
    mut paths: Vec<String>,
    skipped: &mut Vec<String>,
) {
    let home = util::home_dir();
    // What the app reaches so far, with true for writable.
    let mut reachable: Vec<(String, bool)> = sandbox_bwrap::host_appearance_paths()
        .into_iter()
        .map(|path| (path, false))
        .collect();
    for entry in sandbox_config::global_extra_dirs()
        .iter()
        .chain(&record.sandbox.extra_dirs)
    {
        let writable = util::strip(entry).ends_with(":rw");
        reachable.push((
            sandbox_config::strip_access_suffix(entry).to_owned(),
            writable,
        ));
    }
    if let Some(mode) = grants.get("home") {
        reachable.push((home.clone(), *mode != "ro"));
    }
    if let Some(mode) = grants.get("removable-media") {
        reachable.extend(REMOVABLE_MEDIA.map(|dir| (dir.to_owned(), *mode != "ro")));
    }
    for (folder, _) in USER_FOLDERS {
        let access = folder_access(record, folder);
        if access > 0
            && let Some((_, requested)) = sandbox_bwrap::xdg_dir_path(folder)
        {
            reachable.push((requested, access == 2));
        }
    }
    paths.sort_by_key(|path| path.split('/').count());
    for entry in paths {
        let (spec, mode) = split_mode(&entry, "rw");
        let path = host_path(spec);
        let Some(path) = path.filter(|path| !sandbox_config::refused_path(&canonicalize(path)))
        else {
            skipped.push(format!("--filesystem={entry}"));
            continue;
        };
        if reachable
            .iter()
            .any(|(dir, writable)| (*writable || mode == "ro") && is_within(&path, dir))
        {
            continue;
        }
        let token = match path.strip_prefix(&format!("{home}/")) {
            Some(below) => format!("~/{below}"),
            None => path.clone(),
        };
        add_grant(grants, &token, mode);
        reachable.push((path, mode != "ro"));
    }
}

// The host path a Flatpak filesystem entry names; None for what has none here.
fn host_path(spec: &str) -> Option<String> {
    let path = if let Some(below) = spec.strip_prefix("~/") {
        util::build_filename(&[&util::home_dir(), below])
    } else if spec.starts_with('/') {
        spec.to_owned()
    } else if spec == "xdg-config" {
        BaseDir::Config.host_dir()
    } else if spec == "xdg-data" {
        BaseDir::Data.host_dir()
    } else {
        USER_FOLDERS.iter().find_map(|(folder, flatpak)| {
            let below = spec
                .strip_prefix(flatpak)
                .filter(|below| below.starts_with('/'))?;
            let (_, requested) = sandbox_bwrap::xdg_dir_path(folder)?;
            Some(requested + below)
        })?
    };
    let trimmed = path.trim_end_matches('/');
    let path = if trimmed.is_empty() { "/" } else { trimmed };
    let valid = path[1..]
        .split('/')
        .all(|part| !matches!(part, "" | "." | ".."));
    valid.then(|| path.to_owned())
}

// Reached by every app through narrower --call rules that cover what apps use.
const CALL_ONLY_NAMES: [&str; 5] = [
    "com.canonical.AppMenu.Registrar",
    "com.canonical.AppMenu.Registrar.*",
    "org.gnome.ScreenSaver",
    "org.freedesktop.ScreenSaver",
    "org.freedesktop.FileManager1",
];

// Desktop screenshot APIs that refuse third-party callers since 2021. Apps still listing them (GIMP)
// take screenshots through the portal instead, which the Screenshots switch grants.
const SCREENSHOT_NAMES: [&str; 2] = ["org.gnome.Shell.Screenshot", "org.kde.kwin.Screenshot"];

// KDE's settings-change interfaces. Their signals come from connections that own no such name, and
// xdg-dbus-proxy passes a broadcast only from a name the app may talk to, so the grant does nothing
// under Flatpak either. Apps read kdeglobals, part of the shared theming, at startup instead.
const BROADCAST_ONLY_NAMES: [&str; 2] = ["org.kde.kconfig.notify", "org.kde.KGlobalSettings"];

// Session services that run programs on the host or widen the app's own rights, and do nothing for an
// AppImage otherwise: only a Flatpak build calls Flatpak's own, GVfs is switched off here, and
// settings go to a private file.
const HOST_CONTROL_NAMES: [&str; 6] = [
    "org.freedesktop.Flatpak",
    "org.freedesktop.systemd1",
    "org.freedesktop.impl.portal",
    "org.kde.klauncher",
    "org.gtk.vfs",
    "ca.desrt.dconf",
];

fn kept_rules(
    rules: Vec<String>,
    granted_rules: &[String],
    prefix: &str,
    refused: &[&str],
    skipped: &mut Vec<String>,
) -> Vec<String> {
    let mut kept = Vec::new();
    for rule in rules {
        let (access, name) = rule.split_once(':').unwrap_or((&rule, ""));
        if granted(granted_rules, access, name) {
            continue;
        }
        let host_control = refused.iter().any(|service| name.starts_with(service));
        if !host_control && sandbox_manifest::valid_rule(&rule) {
            kept.push(rule);
        } else {
            skipped.push(format!("{prefix}{access}-name={name}"));
        }
    }
    kept
}

// As in xdg-dbus-proxy: owning implies talking, and "name.*" covers every name below it but not the
// name itself.
fn granted(rules: &[String], access: &str, name: &str) -> bool {
    rules.iter().any(|rule| {
        let target = rule
            .strip_prefix("--own=")
            .or_else(|| rule.strip_prefix("--talk=").filter(|_| access == "talk"));
        target.is_some_and(|target| {
            target == name
                || target
                    .strip_suffix('*')
                    .is_some_and(|root| root.ends_with('.') && name.starts_with(root))
        })
    })
}
