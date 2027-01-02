//! The on-disk sandbox description of one app, and the only thing the launcher knows about
//! it: <data_dir>/sandbox/<record-id>.sandbox, a GKeyFile.
//!
//! Why a manifest of permissions rather than a ready-made argument list: the bwrap command
//! line cannot be composed ahead of time. It depends on things only known at launch: which
//! session sockets exist, which camera nodes are plugged in, the per-launch instance id, the
//! numbers of the file descriptors carrying generated files. So the GUI writes intent here,
//! and sandbox_bwrap turns intent into argv each time the app starts.
//!
//! The launcher's contract, unchanged from the first sandbox implementation:
//!   - manifest absent  -> the sandbox was turned off and only the .desktop Exec line is
//!     stale; launch the app plainly.
//!   - manifest present but the tooling it needs is missing -> refuse (exit 3). The user
//!     believes this app is contained; starting it unconfined is worse than not starting it.

use std::collections::HashSet;

use glib::KeyFileFlags;

use crate::app_constants::*;
use crate::app_paths;
use crate::apphub_policy::valid_media_name;
use crate::installation_record::{FOLDERS, InstallMode, InstallationRecord};
use crate::keyfile;
use crate::sandbox_config::{self, canonicalize, is_within, split_mode};
use crate::sandbox_identity;
use crate::util;
use crate::{debug, warning};

const GROUP_SANDBOX: &str = "Sandbox";
const GROUP_PERMISSIONS: &str = "Permissions";
const GROUP_FILESYSTEM: &str = "Filesystem";

#[derive(Debug, Clone)]
pub struct SandboxManifest {
    pub version: i32,
    pub app_id: String,
    pub profile: String,
    /// The AppImage to mount. Held explicitly rather than derived from the launcher's --target,
    /// which for a sub-entry of a multi-component AppImage is a ~/.local/bin symlink and must
    /// stay unresolved to keep ARGV0 dispatch working.
    pub appimage: String,
    /// Persistent per-app home, bound over the real $HOME path inside the sandbox.
    pub home: String,
    /// The installed desktop entry, whose Exec line a mirrored login entry reuses.
    pub desktop_file: String,
    /// Terminal apps skip --new-session, which would break job control for them.
    pub terminal: bool,

    pub network: bool,
    pub audio: bool,
    pub x11: bool,
    pub gpu: bool,
    pub camera: bool,
    pub input: bool,
    pub security_keys: bool,
    pub bluetooth: bool,
    pub notifications: bool,
    pub tray: bool,
    pub media_controls: bool,
    pub accessibility: bool,
    pub media_names: Vec<String>,
    pub location: bool,
    pub network_info: bool,
    pub keyring: bool,
    pub online_accounts: bool,
    pub polkit: bool,
    pub screenshots: bool,
    pub screen_sharing: bool,
    pub full_session_bus: bool,
    pub imported_policy: bool,
    pub display: String,
    pub share_processes: bool,
    pub share_ipc: bool,
    pub devel: bool,
    /// "auto" (Chromium-based apps only), "on" or "off".
    pub own_sandbox: String,
    pub session_bus_access: String,
    pub system_bus_access: String,
    pub session_rules: Vec<String>,
    pub system_rules: Vec<String>,
    pub extra_devices: Vec<String>,

    pub xdg_dirs: Vec<String>,
    pub extra_dirs: Vec<String>,
    /// The record's own NAME=VALUE environment variables. They have to travel in here: the
    /// .desktop Exec line sets them for the launcher process, and the sandbox starts from
    /// --clearenv, so anything not re-stated is lost.
    pub env: Vec<String>,
    /// Bus names the app may claim through the proxy. See sandbox_identity.
    pub own_names: Vec<String>,
}

impl Default for SandboxManifest {
    fn default() -> Self {
        SandboxManifest {
            version: SANDBOX_MANIFEST_VERSION,
            app_id: String::new(),
            profile: SANDBOX_PROFILE_CUSTOM.into(),
            appimage: String::new(),
            home: String::new(),
            desktop_file: String::new(),
            terminal: false,
            network: false,
            audio: false,
            x11: false,
            gpu: true,
            camera: false,
            input: false,
            security_keys: false,
            bluetooth: false,
            notifications: false,
            tray: false,
            media_controls: false,
            accessibility: false,
            media_names: Vec::new(),
            location: false,
            network_info: false,
            keyring: false,
            online_accounts: false,
            polkit: false,
            screenshots: false,
            screen_sharing: false,
            full_session_bus: false,
            imported_policy: false,
            display: "legacy".into(),
            share_processes: false,
            share_ipc: false,
            devel: false,
            own_sandbox: "auto".into(),
            session_bus_access: "legacy".into(),
            system_bus_access: "legacy".into(),
            session_rules: Vec::new(),
            system_rules: Vec::new(),
            extra_devices: Vec::new(),
            xdg_dirs: Vec::new(),
            extra_dirs: Vec::new(),
            env: Vec::new(),
            own_names: Vec::new(),
        }
    }
}

enum Field<'a> {
    Text(&'a mut String),
    Flag(&'a mut bool),
    List(&'a mut Vec<String>),
}

impl SandboxManifest {
    /// Every key but the version, in file order. A key missing from a file keeps its default.
    fn fields(&mut self) -> [(&'static str, &'static str, Field<'_>); 42] {
        use Field::{Flag, List, Text};
        [
            (GROUP_SANDBOX, "app-id", Text(&mut self.app_id)),
            (GROUP_SANDBOX, "profile", Text(&mut self.profile)),
            (GROUP_SANDBOX, "appimage", Text(&mut self.appimage)),
            (GROUP_SANDBOX, "home", Text(&mut self.home)),
            (GROUP_SANDBOX, "desktop-file", Text(&mut self.desktop_file)),
            (GROUP_SANDBOX, "terminal", Flag(&mut self.terminal)),
            (
                GROUP_SANDBOX,
                "imported-policy",
                Flag(&mut self.imported_policy),
            ),
            (GROUP_PERMISSIONS, "display", Text(&mut self.display)),
            (
                GROUP_PERMISSIONS,
                "share-processes",
                Flag(&mut self.share_processes),
            ),
            (GROUP_PERMISSIONS, "share-ipc", Flag(&mut self.share_ipc)),
            (GROUP_PERMISSIONS, "devel", Flag(&mut self.devel)),
            (
                GROUP_PERMISSIONS,
                "own-sandbox",
                Text(&mut self.own_sandbox),
            ),
            (
                GROUP_PERMISSIONS,
                "session-bus-access",
                Text(&mut self.session_bus_access),
            ),
            (
                GROUP_PERMISSIONS,
                "system-bus-access",
                Text(&mut self.system_bus_access),
            ),
            (
                GROUP_PERMISSIONS,
                "session-rules",
                List(&mut self.session_rules),
            ),
            (
                GROUP_PERMISSIONS,
                "system-rules",
                List(&mut self.system_rules),
            ),
            (
                GROUP_PERMISSIONS,
                "extra-devices",
                List(&mut self.extra_devices),
            ),
            (GROUP_PERMISSIONS, "network", Flag(&mut self.network)),
            (GROUP_PERMISSIONS, "audio", Flag(&mut self.audio)),
            (GROUP_PERMISSIONS, "x11", Flag(&mut self.x11)),
            (GROUP_PERMISSIONS, "gpu", Flag(&mut self.gpu)),
            (GROUP_PERMISSIONS, "camera", Flag(&mut self.camera)),
            (GROUP_PERMISSIONS, "input", Flag(&mut self.input)),
            (
                GROUP_PERMISSIONS,
                "security-keys",
                Flag(&mut self.security_keys),
            ),
            (GROUP_PERMISSIONS, "bluetooth", Flag(&mut self.bluetooth)),
            (
                GROUP_PERMISSIONS,
                "notifications",
                Flag(&mut self.notifications),
            ),
            (GROUP_PERMISSIONS, "tray", Flag(&mut self.tray)),
            (
                GROUP_PERMISSIONS,
                "media-controls",
                Flag(&mut self.media_controls),
            ),
            (
                GROUP_PERMISSIONS,
                "accessibility",
                Flag(&mut self.accessibility),
            ),
            (
                GROUP_PERMISSIONS,
                "media-names",
                List(&mut self.media_names),
            ),
            (GROUP_PERMISSIONS, "location", Flag(&mut self.location)),
            (
                GROUP_PERMISSIONS,
                "network-info",
                Flag(&mut self.network_info),
            ),
            (GROUP_PERMISSIONS, "keyring", Flag(&mut self.keyring)),
            (
                GROUP_PERMISSIONS,
                "online-accounts",
                Flag(&mut self.online_accounts),
            ),
            (GROUP_PERMISSIONS, "polkit", Flag(&mut self.polkit)),
            (
                GROUP_PERMISSIONS,
                "screenshots",
                Flag(&mut self.screenshots),
            ),
            (
                GROUP_PERMISSIONS,
                "screen-sharing",
                Flag(&mut self.screen_sharing),
            ),
            (
                GROUP_PERMISSIONS,
                "full-session-bus",
                Flag(&mut self.full_session_bus),
            ),
            (GROUP_FILESYSTEM, "xdg-dirs", List(&mut self.xdg_dirs)),
            (GROUP_FILESYSTEM, "extra", List(&mut self.extra_dirs)),
            (GROUP_SANDBOX, "env", List(&mut self.env)),
            (GROUP_SANDBOX, "own-names", List(&mut self.own_names)),
        ]
    }

    /// The manifest that describes a record's current permissions.
    pub fn from_record(record: &InstallationRecord) -> Self {
        let sandbox = &record.sandbox;
        let or = |value: &Option<String>, fallback: &str| {
            value.clone().unwrap_or_else(|| fallback.to_owned())
        };

        let mut xdg_dirs = Vec::new();
        for location in FOLDERS {
            match sandbox_config::folder_access(record, location) {
                0 => {}
                1 => xdg_dirs.push(format!("{location}:ro")),
                _ => xdg_dirs.push(location.to_owned()),
            }
        }
        // A template's folder paths ("~/…" or absolute) are bound like custom folders.
        let mut template_paths = Vec::new();
        for entry in &sandbox.other_dirs {
            // Custom folders are "path" (read-only) or "path:rw".
            let token = entry.strip_suffix(":ro").unwrap_or(entry);
            if token.starts_with("~/") {
                template_paths.push(format!("{}{}", util::home_dir(), &token[1..]));
            } else if token.starts_with('/') {
                template_paths.push(token.to_owned());
            } else {
                xdg_dirs.push(entry.clone());
            }
        }

        let mut manifest = SandboxManifest {
            version: SANDBOX_MANIFEST_VERSION,
            app_id: or(&sandbox.app_id, ""),
            profile: or(&sandbox.profile, SANDBOX_PROFILE_CUSTOM),
            appimage: record.installed_path.clone(),
            home: sandbox_config::sandbox_home_path(record),
            desktop_file: record.desktop_file.clone(),
            terminal: record.is_terminal,
            network: sandbox.allow_network,
            audio: sandbox.allow_audio,
            x11: sandbox.allow_x11,
            gpu: sandbox.allow_gpu,
            camera: sandbox.allow_camera,
            input: sandbox.allow_input,
            security_keys: sandbox.allow_security_keys,
            bluetooth: sandbox.allow_bluetooth,
            notifications: sandbox.allow_notifications,
            tray: sandbox.allow_tray,
            media_controls: sandbox.allow_media_controls,
            accessibility: sandbox.allow_accessibility,
            media_names: sandbox_identity::media_names_for(record),
            location: sandbox.allow_location,
            network_info: sandbox.allow_network_info,
            keyring: sandbox.allow_keyring,
            online_accounts: sandbox.allow_online_accounts,
            polkit: sandbox.allow_polkit,
            screenshots: sandbox.allow_screenshots,
            screen_sharing: sandbox.allow_screen_sharing,
            full_session_bus: sandbox.allow_dbus,
            imported_policy: sandbox.session_bus.is_some() || sandbox.system_bus.is_some(),
            display: or(&sandbox.display, "legacy"),
            // Polkit looks the caller's pid up on the host. A namespaced pid names another
            // process there, and the check fails.
            share_processes: sandbox.share_processes || sandbox.allow_polkit,
            share_ipc: sandbox.share_ipc,
            devel: sandbox.allow_devel,
            own_sandbox: or(&sandbox.own_sandbox, "auto"),
            session_bus_access: or(&sandbox.session_bus, "legacy"),
            system_bus_access: or(&sandbox.system_bus, "legacy"),
            session_rules: sandbox.session_rules.clone(),
            system_rules: sandbox.system_rules.clone(),
            extra_devices: sandbox.extra_devices.clone(),
            xdg_dirs,
            extra_dirs: extra_dirs(record, &template_paths),
            env: record
                .get_effective_env_vars(&[])
                .into_iter()
                .filter(|entry| entry.contains('='))
                .collect(),
            own_names: Vec::new(),
        };
        // Application identity is automatic whenever a session proxy is in play: GApplication
        // registration and single-instance handoff need it even when no service is declared.
        // Its absence is what made some apps crash once a desktop service opened the filtered
        // bus.
        if manifest.notifications
            || manifest.tray
            || manifest.media_controls
            || manifest.accessibility
            || manifest.keyring
            || manifest.online_accounts
            || manifest.screenshots
            || manifest.screen_sharing
            || !manifest.session_rules.is_empty()
        {
            manifest.own_names = sandbox_identity::own_names_for(record);
            if let Some(id) = &record.apphub.id
                && sandbox_identity::is_ownable_bus_name(id)
                && !manifest.own_names.contains(id)
            {
                manifest.own_names.push(id.clone());
            }
        }
        manifest
    }

    /// Serializes to GKeyFile text.
    pub fn to_data(&self, app_name: &str) -> String {
        let file = glib::KeyFile::new();
        file.set_integer(GROUP_SANDBOX, "version", self.version);
        for (group, key, field) in self.clone().fields() {
            match field {
                Field::Text(value) => file.set_string(group, key, value),
                Field::Flag(value) => file.set_boolean(group, key, *value),
                Field::List(values) => keyfile::set_list(&file, group, key, values),
            }
        }
        let comment = format!(
            " Generated by AppManager for {app_name} - regenerated on every permission\n change. Edits are overwritten."
        );
        if let Err(e) = file.set_comment(None, None, &comment) {
            debug!("No comment in the sandbox manifest: {e}");
        }
        file.to_data().to_string()
    }

    /// Reads a record's manifest, or None when it is absent, unreadable, or written by a newer
    /// AppManager than this one. None means "not sandboxed" to the launcher, so an unreadable
    /// manifest is deliberately never guessed at: refusing to launch is handled one level up,
    /// where the file's mere existence is checked separately.
    pub fn read(record_id: &str) -> Option<Self> {
        let path = app_paths::sandbox_manifest_file(record_id);
        let file = keyfile::load(&path, KeyFileFlags::KEEP_COMMENTS)
            .inspect_err(|e| debug!("No sandbox manifest at {path}: {e}"))
            .ok()?;
        let Ok(version) = file.integer(GROUP_SANDBOX, "version") else {
            warning!("Sandbox manifest {path} has no version");
            return None;
        };
        if !(1..=SANDBOX_MANIFEST_VERSION).contains(&version) {
            warning!(
                "Sandbox manifest {path} is version {version}, this build understands {SANDBOX_MANIFEST_VERSION}"
            );
            return None;
        }

        let mut manifest = SandboxManifest {
            version,
            ..Default::default()
        };
        for (group, key, field) in manifest.fields() {
            match field {
                Field::Text(value) => {
                    if let Some(text) = keyfile::string(&file, group, key) {
                        *value = text;
                    }
                }
                Field::Flag(value) => *value = file.boolean(group, key).unwrap_or(*value),
                Field::List(values) => *values = keyfile::list(&file, group, key),
            }
        }
        // Older formats had one switch for tray and media, and accessibility was implied.
        let old = |key: &str, implied: bool| {
            file.boolean(GROUP_PERMISSIONS, key)
                .unwrap_or(version < 3 && implied)
        };
        manifest.media_controls = old("media-controls", manifest.tray);
        manifest.accessibility = old(
            "accessibility",
            manifest.session_bus_access == "legacy" || manifest.full_session_bus,
        );

        const DISPLAYS: [&str; 5] = ["legacy", "none", "wayland", "x11", "wayland-or-x11"];
        const BUS_ACCESS: [&str; 4] = ["legacy", "none", "filtered", "full"];
        if !DISPLAYS.contains(&manifest.display.as_str())
            || !["auto", "on", "off"].contains(&manifest.own_sandbox.as_str())
            || !BUS_ACCESS.contains(&manifest.session_bus_access.as_str())
            || !BUS_ACCESS.contains(&manifest.system_bus_access.as_str())
            || (manifest.imported_policy && version < 2)
            || !manifest.session_rules.iter().all(|rule| valid_rule(rule))
            || !manifest.system_rules.iter().all(|rule| valid_rule(rule))
        {
            warning!("Sandbox manifest {path} contains an unsupported policy value");
            return None;
        }
        const DEVICES: [&str; 4] = ["usb", "serial", "optical", "kvm"];
        if !manifest
            .extra_devices
            .iter()
            .all(|device| DEVICES.contains(&device.as_str()))
        {
            warning!("Sandbox manifest {path} contains an unsupported device category");
            return None;
        }
        if !manifest
            .media_names
            .iter()
            .all(|name| valid_media_name(name))
        {
            warning!("Sandbox manifest {path} contains an invalid media ownership name");
            return None;
        }
        if manifest.media_controls && manifest.media_names.is_empty() {
            let name = util::basename(&manifest.appimage);
            let mut legacy = InstallationRecord::new(record_id, &name, InstallMode::Portable);
            if let Some(name) = manifest.own_names.first() {
                legacy.desktop_file = format!("{name}.desktop");
            }
            manifest.media_names = sandbox_identity::media_names_for(&legacy);
        }
        Some(manifest)
    }

    /// Whether the manifest asks for anything that needs a filtered bus: one of the proxied
    /// services, or a bus name the app has to be able to claim. With full_session_bus on, the
    /// real session socket is bound instead; the system bus can still need its own filtered
    /// proxy.
    pub fn needs_bus_proxy(&self) -> bool {
        self.needs_session_bus() || self.needs_system_bus()
    }

    /// own_names is what keeps an ordinary app on a session bus. Without it a Strict profile
    /// (every service toggle off) would get no bus at all, and no bus means no
    /// DBUS_SESSION_BUS_ADDRESS under --clearenv.
    pub fn needs_session_bus(&self) -> bool {
        !self.full_session_bus
            && (self.notifications
                || self.tray
                || self.media_controls
                || (self.version >= 3 && self.accessibility)
                || self.keyring
                || self.online_accounts
                || self.screenshots
                || self.screen_sharing
                || self.location
                || !self.own_names.is_empty()
                || !self.session_rules.is_empty())
    }

    /// Whether a system proxy is needed: always for logind's sleep notices, unless a store
    /// template asked for no system bus. Then only BlueZ, GeoClue2, network information or
    /// polkit still need one.
    pub fn needs_system_bus(&self) -> bool {
        self.system_bus_access != "full"
            && (self.system_bus_access != "none"
                || self.bluetooth
                || self.location
                || self.network_info
                || self.polkit
                || !self.system_rules.is_empty())
    }
}

// The folders to bind, resolved. The app's own first, then the ones granted to every sandboxed
// app, so a folder listed in both keeps the app's own access mode.
fn extra_dirs(record: &InstallationRecord, template_paths: &[String]) -> Vec<String> {
    let mut requested = record.sandbox.extra_dirs.clone();
    // A template does not reach AppManager's own folders: an app could rewrite its own sandbox
    // there. Parents of them are fine, the bwrap step hides them inside.
    let installed = if record.installed_path.is_empty() {
        "/"
    } else {
        record.installed_path.as_str()
    };
    let own = [
        canonicalize(&util::dirname(installed)),
        canonicalize(&util::build_filename(&[
            &util::user_data_dir(),
            DATA_DIRNAME,
        ])),
        canonicalize(&util::build_filename(&[
            &util::user_cache_dir(),
            DATA_DIRNAME,
        ])),
    ];
    for entry in template_paths {
        let path = canonicalize(split_mode(entry, "ro").0);
        if own.iter().any(|dir| is_within(&path, dir)) {
            warning!(
                "Sandbox: template folder {path} is inside AppManager's own folders, not granted"
            );
        } else if sandbox_config::refused_path(&path) {
            warning!("Sandbox: template folder {path} reaches past the sandbox, not granted");
        } else {
            requested.push(entry.clone());
        }
    }
    requested.extend(sandbox_config::global_extra_dirs());

    let mut extras = Vec::new();
    let mut seen = HashSet::new();
    for entry in &requested {
        let entry = util::strip(entry);
        if entry.is_empty() {
            continue;
        }
        // Resolve here as well as when the UI stores it, so entries written by an older build
        // are corrected too. See sandbox_config::canonicalize.
        let (path, mode) = split_mode(entry, "ro");
        let path = canonicalize(path);
        if seen.insert(path.clone()) {
            extras.push(if mode == "ro" {
                path
            } else {
                format!("{path}:{mode}")
            });
        }
    }
    // Parents first, so a folder inside a granted one keeps its own access (more specific wins).
    extras.sort_by_key(|entry| entry.matches('/').count());
    extras
}

/// Writes a record's manifest. Returns false (and leaves any previous file in place) when the
/// record has no installed path to sandbox.
pub fn write_for_record(record: &InstallationRecord) -> bool {
    if util::strip(&record.installed_path).is_empty() {
        warning!(
            "Refusing to write a sandbox manifest for {}: no installed path",
            record.name
        );
        return false;
    }
    let path = app_paths::sandbox_manifest_file(&record.id);
    let content = SandboxManifest::from_record(record).to_data(&record.name);
    if let Err(e) = util::set_contents(&path, &content) {
        warning!("Failed to write sandbox manifest {path}: {e}");
        return false;
    }
    // 0600: the manifest names every folder the app may reach.
    util::chmod(&path, 0o600);
    debug!("Wrote sandbox manifest for {} to {path}", record.name);
    true
}

/// A "see|talk|own:name" bus rule, the form a manifest accepts. "name.*" stands for the names
/// below a service's own (Zen takes org.mozilla.zen.<profile>), never for everything of a
/// vendor.
pub fn valid_rule(rule: &str) -> bool {
    let Some((access, mut name)) = rule.split_once(':') else {
        return false;
    };
    if let Some(parent) = name.strip_suffix(".*") {
        name = parent;
        if name.split('.').count() < 3 {
            return false;
        }
    }
    if !matches!(access, "see" | "talk" | "own")
        || !gio::dbus_is_name(name)
        || name.starts_with(':')
    {
        return false;
    }
    // Every media player's name at once would let the app pose as any of them.
    access != "own"
        || (sandbox_identity::is_ownable_bus_name(name) && rule != "own:org.mpris.MediaPlayer2.*")
}

/// Whether a record has a manifest on disk. The launcher checks this before deciding between
/// "not sandboxed" and "sandboxed but unreadable".
pub fn exists(record_id: &str) -> bool {
    util::exists(&app_paths::sandbox_manifest_file(record_id))
}

/// The id of the manifest that covers `target`: the AppImage itself or a link to it (a
/// sub-entry's ~/.local/bin name). A record id changes with every update, so a launcher copied
/// before one names an id that has no manifest any more. Reads only the path, so a manifest
/// this build cannot use still counts and the launch fails closed.
pub fn find_id_for_target(target: &str) -> Option<String> {
    let wanted = canonicalize(target);
    let dir = app_paths::sandbox_dir();
    for name in util::read_dir_names(&dir)? {
        let Some(id) = name.strip_suffix(SANDBOX_MANIFEST_SUFFIX) else {
            continue;
        };
        let path = util::build_filename(&[&dir, &name]);
        let Ok(file) = keyfile::load(&path, KeyFileFlags::NONE) else {
            continue;
        };
        let appimage = keyfile::string(&file, GROUP_SANDBOX, "appimage").unwrap_or_default();
        let appimage = util::strip(&appimage);
        if !appimage.is_empty() && canonicalize(appimage) == wanted {
            return Some(id.to_owned());
        }
    }
    None
}

/// Removes a record's manifest. Safe to call when it never existed.
pub fn remove(record_id: &str) {
    let path = app_paths::sandbox_manifest_file(record_id);
    if util::exists(&path) && util::remove(&path) != 0 {
        debug!(
            "Failed to remove sandbox manifest for {record_id}: {}",
            util::errno_text()
        );
    }
}
