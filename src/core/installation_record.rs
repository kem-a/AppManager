//! One installed app: what the AppImage brought, what the user changed, and what the
//! sandbox may do.

use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;

use crate::app_constants::{APPLICATION_ID, SANDBOX_PROFILE_OFF};
use crate::json::{self, Object};
use crate::sandbox_identity;
use crate::update_sources;
use crate::util;

/// The user explicitly cleared a property.
pub const CLEARED_VALUE: &str = "__CLEARED__";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InstallMode {
    #[default]
    Portable,
    Extracted,
}

impl InstallMode {
    pub fn parse(value: &str) -> Self {
        if util::down(value).contains("extracted") {
            InstallMode::Extracted
        } else {
            InstallMode::Portable
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            InstallMode::Portable => "portable",
            InstallMode::Extracted => "extracted",
        }
    }
}

/// Sandbox permissions. `profile` is "off" | "standard" | "strict" | "custom" | "apphub" |
/// "flathub"; None is treated as "off" and nothing is wrapped. The allow_* switches carry
/// the real state, the profile only labels which preset was last applied. Every switch reads
/// as a permission: true means the app IS allowed the thing, matching the UI switches
/// one-for-one. Honored only while sandbox_enabled ().
///
/// There is deliberately no microphone switch: one PulseAudio/PipeWire connection carries
/// capture and playback together, so allow_audio covers both and the UI says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    pub profile: Option<String>,
    /// Stable sandbox identity, generated once when sandboxing is first enabled and carried
    /// across upgrades: the compositor's security context and the sandbox cache dir are
    /// keyed by it, so it must never change under an app.
    pub app_id: Option<String>,
    pub allow_network: bool,
    /// Unfiltered session bus. Named "dbus" for serialization compatibility; the UI calls it
    /// "Full session bus" because that is what granting it means. System-bus permissions
    /// stay independent.
    pub allow_dbus: bool,
    pub allow_audio: bool,
    /// Legacy X11 access. Defaults on: without it any app pinned to X11 fails to start on a
    /// Wayland session.
    pub allow_x11: bool,
    /// The GPU device nodes. On by default: software rendering makes most apps unusable
    /// without materially improving isolation.
    pub allow_gpu: bool,
    /// Direct V4L2 camera device access: the /dev/video* nodes are bound into the sandbox.
    pub allow_camera: bool,
    /// Game controllers: /dev/input. Off by default: that tree carries keyboards and mice
    /// too, so granting it hands the app a keylogger.
    pub allow_input: bool,
    /// FIDO2/U2F security keys: only the hidraw nodes that declare the FIDO usage page, so
    /// keyboards and other HID devices stay out.
    pub allow_security_keys: bool,
    /// System-bus BlueZ access, for apps that talk to Bluetooth devices directly.
    pub allow_bluetooth: bool,
    /// org.freedesktop.Notifications access through the filtered session bus.
    pub allow_notifications: bool,
    /// StatusNotifierItem tray icons. Media controls are independent.
    pub allow_tray: bool,
    pub allow_media_controls: bool,
    pub allow_accessibility: bool,
    /// Reaches GeoClue2 on the system bus through the filtered proxy.
    pub allow_location: bool,
    pub allow_network_info: bool,
    /// Secret Service and KWallet. Off by default: neither separates apps, so this exposes
    /// every stored password, not just the app's own.
    pub allow_keyring: bool,
    /// GNOME Online Accounts plus the services a GOA-backed mail or calendar app needs:
    /// Evolution Data Server, Contacts, Settings and the keyring prompter. Off by default: it
    /// exposes every configured account and its personal data.
    pub allow_online_accounts: bool,
    /// Polkit, for "unlock with system authentication". Off by default: polkit identifies
    /// the caller by host pid, so this also shares host processes.
    pub allow_polkit: bool,
    /// The Screenshot portal. Off by default: after one approval, a full-screen capture
    /// needs no further confirmation.
    pub allow_screenshots: bool,
    /// The ScreenCast portal. Off by default: the desktop asks what to share, but can
    /// remember the answer.
    pub allow_screen_sharing: bool,
    pub share_processes: bool,
    pub share_ipc: bool,
    /// Flatpak's --allow=devel: debuggers, Wine and crash reporters trace their own
    /// processes. Imported from Flathub only.
    pub allow_devel: bool,
    pub allow_downloads: bool,
    pub allow_documents: bool,
    pub allow_desktop: bool,
    pub allow_pictures: bool,
    pub allow_videos: bool,
    pub allow_music: bool,
    /// The issue #37 "manual override": extra paths the app may read. An entry ending in
    /// ":rw" is granted write access too.
    pub extra_dirs: Vec<String>,
    pub read_only_dirs: Vec<String>,
    pub other_dirs: Vec<String>,
    pub display: Option<String>,
    /// User namespaces for the app's own sandbox: None (Chromium-based apps only), "on" or
    /// "off". See sandbox_bwrap::wants_own_sandbox. Not part of any profile: presets and
    /// templates neither set nor compare it.
    pub own_sandbox: Option<String>,
    /// None as bus mode retains legacy semantic switches and automatic own names.
    pub session_bus: Option<String>,
    pub system_bus: Option<String>,
    pub session_rules: Vec<String>,
    pub system_rules: Vec<String>,
    pub extra_devices: Vec<String>,
    pub media_names: Vec<String>,
}

impl Default for Sandbox {
    fn default() -> Self {
        Sandbox {
            profile: None,
            app_id: None,
            allow_network: true,
            allow_dbus: false,
            allow_audio: true,
            allow_x11: true,
            allow_gpu: true,
            allow_camera: false,
            allow_input: false,
            allow_security_keys: false,
            allow_bluetooth: false,
            allow_notifications: true,
            allow_tray: true,
            allow_media_controls: true,
            allow_accessibility: true,
            allow_location: false,
            allow_network_info: false,
            allow_keyring: false,
            allow_online_accounts: false,
            allow_polkit: false,
            allow_screenshots: false,
            allow_screen_sharing: false,
            share_processes: false,
            share_ipc: false,
            allow_devel: false,
            allow_downloads: true,
            allow_documents: false,
            allow_desktop: false,
            allow_pictures: false,
            allow_videos: false,
            allow_music: false,
            extra_dirs: Vec::new(),
            read_only_dirs: Vec::new(),
            other_dirs: Vec::new(),
            display: None,
            own_sandbox: None,
            session_bus: None,
            system_bus: None,
            session_rules: Vec::new(),
            system_rules: Vec::new(),
            extra_devices: Vec::new(),
            media_names: Vec::new(),
        }
    }
}

macro_rules! switches {
    ($($field:ident)*) => {
        impl Sandbox {
            /// Every switch except the folders.
            pub fn switches(&self) -> Vec<bool> {
                vec![$(self.$field),*]
            }

            /// The same with their registry keys.
            fn switches_mut(&mut self) -> Vec<(&'static str, &mut bool)> {
                vec![$((concat!("sandbox_", stringify!($field)), &mut self.$field)),*]
            }
        }
    };
}

switches! {
    allow_network allow_dbus allow_audio allow_x11 allow_gpu allow_camera allow_input
    allow_security_keys allow_bluetooth allow_notifications allow_tray allow_media_controls
    allow_accessibility allow_location allow_network_info allow_keyring allow_online_accounts
    allow_polkit allow_screenshots allow_screen_sharing share_processes share_ipc allow_devel
}

pub const FOLDERS: [&str; 6] = [
    "downloads",
    "documents",
    "desktop",
    "pictures",
    "videos",
    "music",
];

impl Sandbox {
    /// The switch of one of FOLDERS.
    pub fn folder_mut(&mut self, location: &str) -> Option<&mut bool> {
        Some(match location {
            "downloads" => &mut self.allow_downloads,
            "documents" => &mut self.allow_documents,
            "desktop" => &mut self.allow_desktop,
            "pictures" => &mut self.allow_pictures,
            "videos" => &mut self.allow_videos,
            "music" => &mut self.allow_music,
            _ => return None,
        })
    }

    fn texts_mut(&mut self) -> [(&'static str, &mut Option<String>); 4] {
        [
            ("sandbox_own_sandbox", &mut self.own_sandbox),
            ("sandbox_display", &mut self.display),
            ("sandbox_session_bus", &mut self.session_bus),
            ("sandbox_system_bus", &mut self.system_bus),
        ]
    }

    fn lists_mut(&mut self) -> [(&'static str, &mut Vec<String>); 7] {
        [
            ("sandbox_media_names", &mut self.media_names),
            ("sandbox_read_only_dirs", &mut self.read_only_dirs),
            ("sandbox_other_dirs", &mut self.other_dirs),
            ("sandbox_session_rules", &mut self.session_rules),
            ("sandbox_system_rules", &mut self.system_rules),
            ("sandbox_extra_devices", &mut self.extra_devices),
            ("sandbox_extra_dirs", &mut self.extra_dirs),
        ]
    }

    fn write(&self, object: &mut Object) {
        let mut copy = self.clone();
        let profile = self.profile.as_deref().unwrap_or(SANDBOX_PROFILE_OFF);
        object.insert("sandbox_profile".into(), profile.into());
        for (key, value) in copy.switches_mut() {
            object.insert(key.into(), (*value).into());
        }
        for location in FOLDERS {
            if let Some(allowed) = copy.folder_mut(location) {
                object.insert(format!("sandbox_allow_{location}"), (*allowed).into());
            }
        }
        for (key, value) in copy.texts_mut() {
            put_set(object, key, value);
        }
        for (key, list) in copy.lists_mut() {
            put_list(object, key, list);
        }
        put_set(object, "sandbox_app_id", &self.app_id);
    }

    /// Absent keys keep their default, so a record written by an older version simply stays
    /// unsandboxed.
    fn read(&mut self, object: &Object) {
        if !json::has(object, "sandbox_profile") {
            return;
        }
        self.profile = json::non_blank(object, "sandbox_profile");
        // Older records combined tray/media and used implicit legacy a11y/ownership.
        self.allow_media_controls = json::bool_or(object, "sandbox_allow_tray", self.allow_tray);
        self.allow_accessibility = !json::has(object, "sandbox_session_bus")
            || json::bool_or(object, "sandbox_allow_dbus", self.allow_dbus);
        for (key, value) in self.switches_mut() {
            *value = json::bool_or(object, key, *value);
        }
        for location in FOLDERS {
            if let Some(allowed) = self.folder_mut(location) {
                *allowed = json::bool_or(object, &format!("sandbox_allow_{location}"), *allowed);
            }
        }
        for (key, value) in self.texts_mut() {
            *value = json::opt_string(object, key);
        }
        for (key, list) in self.lists_mut() {
            *list = json::strings(object, key).unwrap_or_default();
        }
        self.app_id =
            json::non_blank(object, "sandbox_app_id").map(|id| util::strip(&id).to_owned());
    }
}

/// The AppHub catalog entry an app was matched with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppHubInfo {
    pub id: Option<String>,
    pub policy: Option<String>,
    pub policy_customized: bool,
    /// AppHub's developer name and link, and the app's AppHub page, shown on the details
    /// page.
    pub developer: Option<String>,
    pub developer_url: Option<String>,
    pub page_url: Option<String>,
    /// The catalog's download URL at the last match; the blue badge compares the update
    /// source with it.
    pub download_url: Option<String>,
}

/// The Flathub app matching this one, once looked up; the Flathub profile needs it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlathubInfo {
    pub id: Option<String>,
    pub checked: bool,
    /// Flathub has this app, found right after install and not yet looked at.
    pub notice: bool,
}

#[derive(Debug, Clone, Default)]
pub struct InstallationRecord {
    pub id: String,
    pub name: String,
    pub mode: InstallMode,
    pub source_checksum: String,
    pub source_path: String,
    pub installed_path: String,
    pub desktop_file: String,
    pub icon_path: Option<String>,
    pub bin_symlink: Option<String>,
    // Additional desktop entries installed from usr/share/applications/ inside the AppImage
    // (issue #106, multi-component apps like WPS Office). Custom env vars and command-line
    // args propagate to sub-entries too; these lists track files for cleanup on
    // uninstall/upgrade.
    pub extra_desktop_files: Vec<String>, // ~/.local/share/applications/<name>.desktop
    pub extra_icon_paths: Vec<String>,    // ~/.local/share/icons/<name>.<ext>
    pub extra_bin_symlinks: Vec<String>,  // ~/.local/bin/<sub-binary>
    /// Icon-theme files exported from the AppImage into ~/.local/share/icons/<theme>/...
    /// Flatpak exports $FLATPAK_ID* icons from the app to the host theme automatically; an
    /// AppImage needs its installer to do it, otherwise names the app resolves at runtime
    /// (e.g. the SNI tray icon "<app-id>-tray-symbolic") render as missing for the shell.
    /// Full destination paths, removed on uninstall so the theme doesn't go stale.
    pub theme_icon_paths: Vec<String>,
    pub installed_at: i64,
    pub updated_at: i64,
    /// Copy index for side-by-side installs of the same app. 0 means the primary install (no
    /// suffix); >=2 means a secondary copy shown as "Name N".
    pub copy_index: i32,
    pub version: Option<String>,
    /// From metainfo <summary> or the desktop Comment.
    pub description: Option<String>,
    pub appstream_id: Option<String>,
    pub appstream_checked: bool,
    pub apphub: AppHubInfo,
    pub flathub: FlathubInfo,
    pub last_modified: Option<String>, // HTTP headers, for change detection
    pub content_length: i64,
    /// The release tag, for apps without a version.
    pub last_release_tag: Option<String>,
    /// From the .upd_info section (e.g. gh-releases-zsync|owner|repo|latest|*.zsync). If set,
    /// the app uses zsync delta updates instead of full downloads.
    pub zsync_update_info: Option<String>,
    /// SHA-1 from the zsync file header: reliable update detection when the filename has no
    /// version (e.g. zen-x86_64.AppImage).
    pub zsync_sha1: Option<String>,
    /// Release tag a zsync update installed. Display only: no update check reads it.
    pub zsync_release_tag: Option<String>,
    /// size:mtime:inode of the portable AppImage when last read. A change means the file was
    /// replaced outside AppManager, e.g. by the app's own updater (issue #219).
    pub file_fingerprint: Option<String>,
    /// SHA-256 the user entered and Verify matched to this file (golden badge). Never carried
    /// to a new record, so an update, extraction or restore clears it.
    pub verified_sha256: Option<String>,

    // Original values captured from the AppImage's .desktop during install/update.
    /// The name AppManager assigns at install (base name, plus the " N" suffix for secondary
    /// copies); the restore target for custom_name.
    pub original_name: Option<String>,
    pub original_commandline_args: Option<String>,
    pub original_env_vars: Vec<String>,
    pub original_keywords: Option<String>,
    /// None: installed before Categories were tracked, "": the bundle ships none.
    pub original_categories: Option<String>,
    pub original_icon_name: Option<String>,
    pub original_startup_wm_class: Option<String>,
    pub original_update_link: Option<String>,
    pub original_web_page: Option<String>,
    /// Pristine Exec args of each action from the bundled .desktop, as "action_name=args".
    pub original_action_args: Vec<String>,
    /// "entry_name=NAME=VALUE", captured separately from application arguments.
    pub original_action_env_vars: Vec<String>,
    /// Pristine Exec args of each sub-entry, as "<installed_desktop_basename>=<args>"; used to
    /// re-apply custom env vars and command-line args to sub-entries on live edits without
    /// compounding previously-added args.
    pub original_sub_args: Vec<String>,
    pub original_sub_env_vars: Vec<String>,
    pub entry_exec: Option<String>,
    pub is_terminal: bool,

    // Custom values set by the user. None means use the original, CLEARED_VALUE means the user
    // cleared it.
    pub custom_name: Option<String>,
    pub custom_commandline_args: Option<String>,
    pub custom_keywords: Option<String>,
    pub custom_categories: Option<String>,
    pub custom_icon_name: Option<String>,
    pub custom_startup_wm_class: Option<String>,
    pub custom_update_link: Option<String>,
    /// Filename glob for release sources that publish several AppImages per architecture.
    pub update_asset_pattern: Option<String>,
    /// Release tag glob for repositories that publish several channels (desktop-v*, cli-v*).
    pub update_tag_pattern: Option<String>,
    pub custom_web_page: Option<String>,
    pub custom_app_id: Option<String>,
    // Switch overrides, "true" or "false". Only set when the user deviates from the default, so
    // they survive updates.
    /// The default comes from the bundled .desktop file at install/update.
    pub custom_no_display: Option<String>,
    /// The default is true (every app gets a bin symlink).
    pub custom_add_to_path: Option<String>,
    /// NAME=VALUE overrides. None uses the bundled defaults; an empty list clears them.
    pub custom_env_vars: Option<Vec<String>>,

    /// Login autostart (app_autostart). The switch lives only in the registry (a fresh install
    /// starts without it); the extra args and delay go to custom.json.
    pub autostart_enabled: bool,
    pub custom_autostart_args: Option<String>,
    pub custom_autostart_delay: i32,

    /// Whether to include pre-release versions when checking for updates (GitHub only).
    pub prerelease_enabled: bool,
    pub updates_enabled: bool,

    pub sandbox: Sandbox,
}

fn put_set(object: &mut Object, key: &str, value: &Option<String>) {
    if let Some(value) = value {
        object.insert(key.into(), value.as_str().into());
    }
}

fn put_list(object: &mut Object, key: &str, list: &[String]) {
    if !list.is_empty() {
        object.insert(key.into(), json::from_strings(list));
    }
}

fn effective(custom: &Option<String>, original: &Option<String>) -> Option<String> {
    match custom {
        Some(custom) if custom == CLEARED_VALUE => None,
        Some(custom) => Some(custom.clone()),
        None => original.clone(),
    }
}

fn merge_env_vars(merged: &mut Vec<String>, source: &[String]) {
    for entry in source {
        let Some((name, _)) = entry.split_once('=').filter(|(name, _)| !name.is_empty()) else {
            continue;
        };
        merged.retain(|old| old.split_once('=').map(|(old, _)| old) != Some(name));
        merged.push(entry.clone());
    }
}

impl InstallationRecord {
    pub fn new(id: &str, name: &str, mode: InstallMode) -> Self {
        InstallationRecord {
            id: id.to_owned(),
            name: name.to_owned(),
            mode,
            installed_at: util::real_time(),
            updates_enabled: true,
            ..Default::default()
        }
    }

    /// True when this record should be launched through the sandbox.
    pub fn sandbox_enabled(&self) -> bool {
        !matches!(
            self.sandbox.profile.as_deref(),
            None | Some("" | SANDBOX_PROFILE_OFF)
        )
    }

    pub fn is_self_app(&self) -> bool {
        self.original_startup_wm_class.as_deref() == Some(APPLICATION_ID)
            || util::basename(&self.desktop_file).strip_suffix(".desktop") == Some(APPLICATION_ID)
    }

    /// Copies the sandbox and what the stores know from another record. Used when an upgrade
    /// builds a fresh record for the same app: permissions the user granted must survive, and
    /// sandbox.app_id especially so.
    pub fn copy_sandbox_from(&mut self, other: &InstallationRecord) {
        self.sandbox = other.sandbox.clone();
        self.apphub = other.apphub.clone();
        self.flathub = other.flathub.clone();
    }

    /// The name given at install, never the user's own.
    pub fn installed_name(&self) -> &str {
        util::non_blank(self.original_name.as_deref())
            .and(self.original_name.as_deref())
            .unwrap_or(&self.name)
    }

    /// Never empty.
    pub fn get_effective_name(&self) -> String {
        match self.custom_name.as_deref() {
            Some(custom) if custom != CLEARED_VALUE && !util::strip(custom).is_empty() => {
                custom.to_owned()
            }
            _ => self.installed_name().to_owned(),
        }
    }

    pub fn get_effective_commandline_args(&self) -> Option<String> {
        effective(
            &self.custom_commandline_args,
            &self.original_commandline_args,
        )
    }

    pub fn get_effective_env_vars(&self, entry_env_vars: &[String]) -> Vec<String> {
        let mut merged = Vec::new();
        if self.custom_env_vars.is_none() {
            merge_env_vars(&mut merged, &self.original_env_vars);
        }
        merge_env_vars(&mut merged, entry_env_vars);
        merge_env_vars(
            &mut merged,
            self.custom_env_vars.as_deref().unwrap_or_default(),
        );
        merged
    }

    pub fn get_effective_keywords(&self) -> Option<String> {
        effective(&self.custom_keywords, &self.original_keywords)
    }

    pub fn get_effective_categories(&self) -> Option<String> {
        effective(&self.custom_categories, &self.original_categories)
    }

    fn has_zsync_info(&self) -> bool {
        util::non_blank(self.zsync_update_info.as_deref()).is_some()
    }

    pub fn has_update_source(&self, link: Option<&str>) -> bool {
        self.has_zsync_info()
            || link.is_some_and(|link| update_sources::is_http_url(util::strip(link)))
    }

    pub fn get_effective_icon_name(&self) -> Option<String> {
        effective(&self.custom_icon_name, &self.original_icon_name)
    }

    pub fn get_effective_startup_wm_class(&self) -> Option<String> {
        effective(
            &self.custom_startup_wm_class,
            &self.original_startup_wm_class,
        )
    }

    pub fn get_effective_update_link(&self) -> Option<String> {
        effective(&self.custom_update_link, &self.original_update_link)
    }

    /// Blue badge: from AppHub, and updates still come from the catalog's project (zsync info
    /// first, as the updater picks it). Records from before apphub.download_url only have the
    /// catalog URL as their original link.
    pub fn updates_from_apphub(&self) -> bool {
        if self.apphub.id.is_none() {
            return false;
        }
        let catalog = self
            .apphub
            .download_url
            .as_ref()
            .or(self.original_update_link.as_ref());
        let catalog = update_sources::normalize_update_url(catalog.map(String::as_str));
        let source = if self.has_zsync_info() {
            self.zsync_update_info.clone()
        } else {
            self.get_effective_update_link()
        };
        catalog.is_some() && catalog == update_sources::normalize_update_url(source.as_deref())
    }

    pub fn get_effective_web_page(&self) -> Option<String> {
        effective(&self.custom_web_page, &self.original_web_page)
    }

    /// The ID the app declares itself; AppHub's catalog ID wins.
    pub fn get_original_app_id(&self) -> Option<String> {
        self.apphub.id.clone().or_else(|| {
            sandbox_identity::declared_names_for(self)
                .into_iter()
                .next()
        })
    }

    pub fn get_effective_app_id(&self) -> Option<String> {
        effective(&self.custom_app_id, &self.get_original_app_id())
    }

    /// Whether there are any customizations worth keeping.
    pub fn has_custom_values(&self) -> bool {
        !self.updates_enabled
            || self.prerelease_enabled
            || self
                .clone()
                .custom_texts_mut()
                .iter()
                .any(|(_, value)| value.is_some())
            || self.custom_env_vars.is_some()
            || self.custom_autostart_delay > 0
            || !self.sandbox.extra_dirs.is_empty()
    }

    /// Stored in custom.json, only when set.
    fn custom_texts_mut(&mut self) -> [(&'static str, &mut Option<String>); 14] {
        [
            ("custom_name", &mut self.custom_name),
            ("custom_commandline_args", &mut self.custom_commandline_args),
            ("custom_keywords", &mut self.custom_keywords),
            ("custom_categories", &mut self.custom_categories),
            ("custom_icon_name", &mut self.custom_icon_name),
            ("custom_startup_wm_class", &mut self.custom_startup_wm_class),
            ("custom_update_link", &mut self.custom_update_link),
            ("update_asset_pattern", &mut self.update_asset_pattern),
            ("update_tag_pattern", &mut self.update_tag_pattern),
            ("custom_web_page", &mut self.custom_web_page),
            ("custom_app_id", &mut self.custom_app_id),
            ("custom_no_display", &mut self.custom_no_display),
            ("custom_add_to_path", &mut self.custom_add_to_path),
            ("custom_autostart_args", &mut self.custom_autostart_args),
        ]
    }

    /// Stored in the registry, "" when unset.
    fn texts_mut(&mut self) -> [(&'static str, &mut Option<String>); 23] {
        [
            ("icon_path", &mut self.icon_path),
            ("bin_symlink", &mut self.bin_symlink),
            ("version", &mut self.version),
            ("description", &mut self.description),
            ("appstream_id", &mut self.appstream_id),
            ("apphub_id", &mut self.apphub.id),
            ("apphub_policy", &mut self.apphub.policy),
            ("apphub_developer", &mut self.apphub.developer),
            ("apphub_developer_url", &mut self.apphub.developer_url),
            ("apphub_page_url", &mut self.apphub.page_url),
            ("apphub_download_url", &mut self.apphub.download_url),
            ("flathub_id", &mut self.flathub.id),
            ("last_modified", &mut self.last_modified),
            ("last_release_tag", &mut self.last_release_tag),
            ("entry_exec", &mut self.entry_exec),
            ("file_fingerprint", &mut self.file_fingerprint),
            ("original_name", &mut self.original_name),
            (
                "original_commandline_args",
                &mut self.original_commandline_args,
            ),
            ("original_keywords", &mut self.original_keywords),
            ("original_icon_name", &mut self.original_icon_name),
            (
                "original_startup_wm_class",
                &mut self.original_startup_wm_class,
            ),
            ("original_update_link", &mut self.original_update_link),
            ("original_web_page", &mut self.original_web_page),
        ]
    }

    /// Stored in the registry, left out when blank.
    fn sparse_texts_mut(&mut self) -> [(&'static str, &mut Option<String>); 4] {
        [
            ("zsync_update_info", &mut self.zsync_update_info),
            ("zsync_sha1", &mut self.zsync_sha1),
            ("zsync_release_tag", &mut self.zsync_release_tag),
            ("verified_sha256", &mut self.verified_sha256),
        ]
    }

    fn lists_mut(&mut self) -> [(&'static str, &mut Vec<String>); 9] {
        [
            ("original_env_vars", &mut self.original_env_vars),
            ("original_action_args", &mut self.original_action_args),
            (
                "original_action_env_vars",
                &mut self.original_action_env_vars,
            ),
            ("original_sub_args", &mut self.original_sub_args),
            ("original_sub_env_vars", &mut self.original_sub_env_vars),
            ("extra_desktop_files", &mut self.extra_desktop_files),
            ("extra_icon_paths", &mut self.extra_icon_paths),
            ("extra_bin_symlinks", &mut self.extra_bin_symlinks),
            ("theme_icon_paths", &mut self.theme_icon_paths),
        ]
    }

    fn flags_mut(&mut self) -> [(&'static str, &mut bool); 8] {
        [
            ("appstream_checked", &mut self.appstream_checked),
            (
                "apphub_policy_customized",
                &mut self.apphub.policy_customized,
            ),
            ("flathub_checked", &mut self.flathub.checked),
            ("flathub_notice", &mut self.flathub.notice),
            ("is_terminal", &mut self.is_terminal),
            ("prerelease_enabled", &mut self.prerelease_enabled),
            ("updates_enabled", &mut self.updates_enabled),
            ("autostart_enabled", &mut self.autostart_enabled),
        ]
    }

    /// The registry entry. The user's customizations are kept apart, see
    /// to_custom_values_json.
    pub fn to_json(&self) -> Value {
        let mut copy = self.clone();
        let mut object = Object::new();
        for (key, value) in [
            ("id", &self.id),
            ("name", &self.name),
            ("source_checksum", &self.source_checksum),
            ("source_path", &self.source_path),
            ("installed_path", &self.installed_path),
            ("desktop_file", &self.desktop_file),
        ] {
            object.insert(key.into(), value.as_str().into());
        }
        object.insert("mode".into(), self.mode.as_str().into());
        object.insert("installed_at".into(), self.installed_at.into());
        object.insert("updated_at".into(), self.updated_at.into());
        object.insert("copy_index".into(), self.copy_index.into());
        object.insert("content_length".into(), self.content_length.into());
        for (key, value) in copy.texts_mut() {
            object.insert(key.into(), value.take().unwrap_or_default().into());
        }
        for (key, value) in copy.sparse_texts_mut() {
            if util::non_blank(value.as_deref()).is_some() {
                put_set(&mut object, key, value);
            }
        }
        put_set(
            &mut object,
            "original_categories",
            &self.original_categories,
        );
        for (key, list) in copy.lists_mut() {
            put_list(&mut object, key, list);
        }
        for (key, value) in copy.flags_mut() {
            object.insert(key.into(), (*value).into());
        }
        // Active permissions, or an explicit user override including Off: keeping Off and its
        // special folders prevents defaults from undoing it.
        if self.sandbox_enabled() || self.apphub.policy_customized {
            self.sandbox.write(&mut object);
        }
        Value::Object(object)
    }

    pub fn from_json(object: &Object) -> Self {
        let text = |key| json::string_or(object, key, "");
        let mut record = InstallationRecord::new(
            &text("id"),
            &text("name"),
            InstallMode::parse(&text("mode")),
        );
        record.source_checksum = text("source_checksum");
        record.source_path = text("source_path");
        record.installed_path = text("installed_path");
        record.desktop_file = text("desktop_file");
        record.installed_at = json::int_or(object, "installed_at", 0);
        record.updated_at = json::int_or(object, "updated_at", 0);
        record.copy_index = json::int_or(object, "copy_index", 0) as i32;
        record.content_length = json::int_or(object, "content_length", 0);
        for (key, value) in record.texts_mut() {
            *value = json::non_empty(object, key);
        }
        for (key, value) in record.sparse_texts_mut() {
            *value = json::non_blank(object, key);
        }
        record.original_categories = json::opt_string(object, "original_categories");
        for (key, list) in record.lists_mut() {
            *list = json::strings(object, key).unwrap_or_default();
        }
        for (key, value) in record.flags_mut() {
            *value = json::bool_or(object, key, *value);
        }
        // Older records have no original_name; the stored name keeps the editable App Name
        // field a sensible restore target.
        if record.original_name.is_none() {
            record.original_name = Some(record.name.clone());
        }
        // Older names of two members
        if record.original_update_link.is_none() {
            record.original_update_link = json::non_empty(object, "update_link");
        }
        if record.original_web_page.is_none() {
            record.original_web_page = json::non_empty(object, "web_page");
        }
        // Registries from before custom.json
        for (key, value) in record.custom_texts_mut() {
            *value = json::opt_string(object, key);
        }
        record.custom_env_vars = json::strings(object, "custom_env_vars");
        record.sandbox.read(object);
        record
    }

    /// The installed name and every customization, for custom_values_store.
    pub fn to_custom_values_json(&self) -> Value {
        let mut object = Object::new();
        // The store keys entries by this member. The installed name, not the display name: a
        // custom name is one of the values stored here.
        object.insert("name".into(), self.installed_name().into());
        object.insert("updates_enabled".into(), self.updates_enabled.into());
        object.insert("prerelease_enabled".into(), self.prerelease_enabled.into());
        for (key, value) in self.clone().custom_texts_mut() {
            put_set(&mut object, key, value);
        }
        if let Some(env_vars) = &self.custom_env_vars {
            object.insert("custom_env_vars".into(), json::from_strings(env_vars));
        }
        if self.custom_autostart_delay > 0 {
            object.insert(
                "custom_autostart_delay".into(),
                self.custom_autostart_delay.into(),
            );
        }
        put_list(&mut object, "sandbox_extra_dirs", &self.sandbox.extra_dirs);
        Value::Object(object)
    }

    /// Applies stored customizations, without overwriting ones the record already has.
    pub fn apply_history(&mut self, object: &Object) {
        self.updates_enabled = json::bool_or(object, "updates_enabled", self.updates_enabled);
        self.prerelease_enabled =
            json::bool_or(object, "prerelease_enabled", self.prerelease_enabled);
        for (key, value) in self.custom_texts_mut() {
            if value.is_none() {
                *value = json::opt_string(object, key);
            }
        }
        if self.custom_env_vars.is_none() {
            self.custom_env_vars = json::strings(object, "custom_env_vars");
        }
        if self.custom_autostart_delay == 0 {
            self.custom_autostart_delay = json::int_or(object, "custom_autostart_delay", 0) as i32;
        }
        // Profiles/switches from older history must not override fresh defaults or store
        // templates. Only Special permissions folders are restored.
        if self.sandbox.extra_dirs.is_empty() {
            self.sandbox.extra_dirs =
                json::strings(object, "sandbox_extra_dirs").unwrap_or_default();
        }
    }

    pub fn mode_label(&self) -> &'static str {
        match self.mode {
            InstallMode::Portable => "Portable",
            InstallMode::Extracted => "Extracted",
        }
    }
}

/// A record shared between the registry, the windows and running jobs. An upgrade replaces
/// it, so two handles are equal only when they are the same record.
#[derive(Debug, Clone)]
pub struct Record(Arc<Mutex<InstallationRecord>>);

impl Record {
    pub fn new(record: InstallationRecord) -> Self {
        Record(Arc::new(Mutex::new(record)))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, InstallationRecord> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A copy of the current values.
    pub fn get(&self) -> InstallationRecord {
        self.lock().clone()
    }

    pub fn id(&self) -> String {
        self.lock().id.clone()
    }

    pub fn name(&self) -> String {
        self.lock().name.clone()
    }

    /// Reads under the lock: the closure must not touch the registry or this record.
    pub fn with<T>(&self, read: impl FnOnce(&InstallationRecord) -> T) -> T {
        read(&self.lock())
    }

    /// Writes under the lock, with the same rule.
    pub fn edit<T>(&self, write: impl FnOnce(&mut InstallationRecord) -> T) -> T {
        write(&mut self.lock())
    }
}

impl PartialEq for Record {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Record {}
