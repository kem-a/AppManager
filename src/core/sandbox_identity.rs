//! The identity a sandboxed app presents on D-Bus.
//!
//! Two names matter and they are not the same thing:
//!
//!  - The **app id** (io.appmanager.sandboxed.<Slug>) is ours. It is what the compositor's
//!    Wayland security context tags the app's connection with, so it must be stable for the
//!    life of the installation: a changing id makes the compositor see a different client
//!    after every upgrade, and any per-app policy keyed on it stops applying. It is generated
//!    once, stored on the record, and carried across upgrades.
//!
//!  - The **own names** are the app's own: the bus names it would claim if it were not
//!    sandboxed. They have to be allowed through the proxy or the app cannot register itself
//!    at all: a GApplication whose name request is denied concludes it is not the primary
//!    instance and exits.

use crate::app_constants::SANDBOX_APP_ID_PREFIX;
use crate::apphub_policy::valid_media_name;
use crate::installation_record::InstallationRecord;
use crate::util;
use crate::{debug, warning};

/// Assigns record.sandbox.app_id if it does not have one yet. `existing` only avoids handing
/// two records the same id, which would make two apps present the compositor the same
/// identity. Pass the whole registry where it is available.
pub fn ensure_app_id(record: &mut InstallationRecord, existing: &[InstallationRecord]) {
    if util::non_blank(record.sandbox.app_id.as_deref()).is_some() {
        return;
    }
    let taken = |id: &str| {
        existing
            .iter()
            .any(|other| other.id != record.id && other.sandbox.app_id.as_deref() == Some(id))
    };
    let base = format!("{SANDBOX_APP_ID_PREFIX}.{}", slug_for(&record.name));
    let mut candidate = base.clone();
    let mut n = 2;
    while taken(&candidate) {
        candidate = format!("{base}_{n}");
        n += 1;
    }
    if !is_valid_app_id(&candidate) {
        // An invalid id would be rejected by the compositor's security context, so never
        // store one. Only a name past the length limit gets here.
        warning!("Sandbox: generated app id \"{candidate}\" is not valid, falling back");
        candidate = format!("{SANDBOX_APP_ID_PREFIX}.app");
    }
    debug!("Sandbox: assigned app id {candidate} to {}", record.name);
    record.sandbox.app_id = Some(candidate);
}

/// The last element of an app id, derived from the app's display name: every byte outside
/// [A-Za-z0-9_] becomes "_", and a leading digit is prefixed, because an app-id element may
/// not start with one.
pub fn slug_for(name: &str) -> String {
    let slug: String = name
        .bytes()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c as char
            } else {
                '_'
            }
        })
        .collect();
    match slug.as_bytes().first() {
        None => "app".into(),
        Some(first) if first.is_ascii_digit() => format!("a{slug}"),
        Some(_) => slug,
    }
}

// Dot-separated elements of [A-Za-z0-9_-], none empty or starting with a digit.
fn valid_elements(name: &str) -> Option<Vec<&str>> {
    let elements: Vec<&str> = name.split('.').collect();
    let valid = name.len() <= 255
        && elements.iter().all(|element| {
            element
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                && element
                    .bytes()
                    .next()
                    .is_some_and(|first| !first.is_ascii_digit())
        });
    valid.then_some(elements)
}

/// The flatpak application-id rules, kept as the shape of a well-formed app id: at least
/// three elements, "-" only in the last one.
pub fn is_valid_app_id(id: &str) -> bool {
    valid_elements(id).is_some_and(|elements| {
        elements.len() >= 3
            && !elements[..elements.len() - 1]
                .iter()
                .any(|e| e.contains('-'))
    })
}

fn add_unique(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|known| known == name) {
        names.push(name.to_owned());
    }
}

/// The bus names the sandbox lets the app own: the declared ones and the App ID the user set.
pub fn own_names_for(record: &InstallationRecord) -> Vec<String> {
    let mut names = declared_names_for(record);
    if let Some(custom) = record
        .custom_app_id
        .as_deref()
        .filter(|id| is_ownable_bus_name(id))
    {
        add_unique(&mut names, custom);
    }
    names
}

/// The bus names an AppImage declares for itself, taken from its desktop entry's file name
/// and matched bundled AppStream metadata. GApplication conventionally uses these as the
/// identity it will try to claim. Empty when nothing name-like can be derived, in which case
/// the app simply gets no --own rule.
pub fn declared_names_for(record: &InstallationRecord) -> Vec<String> {
    let mut names = Vec::new();
    let desktop = util::basename(util::strip(&record.desktop_file));
    let desktop = strip_copy_suffix(desktop_stem(&desktop), record.copy_index);
    let appstream = desktop_stem(util::strip(record.appstream_id.as_deref().unwrap_or("")));
    let wm_class = record.original_startup_wm_class.as_deref().unwrap_or("");
    for name in [desktop, appstream, wm_class] {
        if is_ownable_bus_name(name) {
            add_unique(&mut names, name);
        }
    }
    names
}

fn desktop_stem(name: &str) -> &str {
    name.strip_suffix(".desktop").unwrap_or(name)
}

pub fn media_names_for(record: &InstallationRecord) -> Vec<String> {
    let mut names = Vec::new();
    for name in record
        .sandbox
        .media_names
        .iter()
        .filter(|name| valid_media_name(name))
    {
        add_unique(&mut names, name);
    }
    for name in automatic_media_names(record) {
        add_unique(&mut names, &name);
    }
    names
}

/// The player names every app with Media controls gets, declared or not.
pub fn automatic_media_names(record: &InstallationRecord) -> Vec<String> {
    const PREFIX: &str = "org.mpris.MediaPlayer2.";
    let mut suffixes = Vec::new();
    // Players commonly publish under a name derived from the application ID (Gapless:
    // org.mpris.MediaPlayer2.com.github.neithern.g4music), which a declared display-name entry
    // alone would not cover. Grant both.
    for identity in own_names_for(record) {
        let leaf = identity.rsplit('.').next().unwrap_or_default().to_owned();
        suffixes.extend([identity, leaf]);
    }
    // Display names are a common player suffix (Gapless), independent of the application ID
    // (g4music). Secondary copies use the same suffix.
    let mut title = record.original_name.as_deref().unwrap_or(&record.name);
    if record.copy_index >= 2 {
        title = title
            .strip_suffix(&format!(" {}", record.copy_index))
            .unwrap_or(title);
    }
    suffixes.push(
        title
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .collect(),
    );
    let mut names = Vec::new();
    for name in suffixes.iter().map(|suffix| format!("{PREFIX}{suffix}")) {
        if valid_media_name(&name) {
            add_unique(&mut names, &name);
        }
    }
    names
}

// A side-by-side copy's desktop file is "<name>-N", or "<name>-N-i" when unique_path () had
// to step aside, but the app inside still claims <name>.
fn strip_copy_suffix(stem: &str, copy_index: i32) -> &str {
    if copy_index < 2 {
        return stem;
    }
    let marker = format!("-{copy_index}");
    if let Some(name) = stem.strip_suffix(&marker) {
        return name;
    }
    if let Some((head, tail)) = stem.rsplit_once('-')
        && !tail.is_empty()
        && tail.bytes().all(|c| c.is_ascii_digit())
        && let Some(name) = head.strip_suffix(&marker)
    {
        return name;
    }
    stem
}

// Names no app gets to claim through us, whatever its desktop entry is called. Owning one of
// these on the real session bus would let a sandboxed app impersonate the service and read
// what other apps send it. And in xdg-dbus-proxy an own rule also lets the app call the name
// and everything below it, so a name the AppImage picked for itself must not cover a host
// service that runs commands, changes settings or reads files for its callers.
const RESERVED_NAME_PREFIXES: [&str; 26] = [
    "org.freedesktop.DBus",
    "org.freedesktop.portal",
    "org.freedesktop.impl.portal",
    "org.freedesktop.Notifications",
    "org.freedesktop.secrets",
    "org.freedesktop.systemd1",
    "org.freedesktop.Flatpak",
    "org.kde.StatusNotifierWatcher",
    "org.a11y.",
    "org.gnome.Shell",
    "org.gnome.Mutter",
    "org.gnome.SessionManager",
    "org.gnome.SettingsDaemon",
    "org.gnome.Terminal",
    "org.gnome.keyring",
    "org.gnome.OnlineAccounts",
    "org.gnome.evolution.dataserver",
    "org.gtk.vfs",
    "org.kde.KWin",
    "org.kde.plasmashell",
    "org.kde.krunner",
    "org.kde.konsole",
    "org.kde.kded",
    "org.kde.klauncher",
    "org.kde.kwalletd",
    "ca.desrt.dconf",
];

/// Whether `name` is a well-known bus name an app may be allowed to own: valid D-Bus syntax,
/// at least three elements (flatpak's rule for app ids, so the "name.*" grant never spans a
/// whole vendor namespace), and neither one of the reserved services nor a parent namespace
/// of one.
pub fn is_ownable_bus_name(name: &str) -> bool {
    // Both ways: "name.*" is granted too, so a parent of a reserved name would cover it just
    // the same.
    let parent = format!("{name}.");
    valid_elements(name).is_some_and(|elements| elements.len() >= 3)
        && !RESERVED_NAME_PREFIXES
            .iter()
            .any(|reserved| name.starts_with(reserved) || reserved.starts_with(&parent))
}
