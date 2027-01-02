//! Asks before a sandbox profile replaces the settings in use.

use std::collections::BTreeSet;

use adw::prelude::*;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::InstallationRecord;
use app_manager_core::{sandbox_bwrap, sandbox_config};

use super::DetailsWindow;
use crate::utils::kwin_frames;
use crate::utils::ui_utils::{WithClasses, plain_row};

/// From most to least strict, then none.
pub const DISPLAYS: [&str; 5] = ["wayland", "wayland-or-x11", "legacy", "x11", "none"];

pub fn display_labels() -> [String; 5] {
    [
        gettext("Wayland"),
        gettext("Wayland or X11"),
        gettext("Legacy"),
        gettext("X11"),
        gettext("None"),
    ]
}

pub fn display_index(record: &InstallationRecord) -> usize {
    let sandbox = &record.sandbox;
    let display = sandbox.display.as_deref().unwrap_or(if sandbox.allow_x11 {
        "legacy"
    } else {
        "wayland"
    });
    let legacy = 2;
    DISPLAYS
        .iter()
        .position(|name| *name == display)
        .unwrap_or(legacy)
}

/// A setting that would change: title, before, after.
type Change = (String, String, String);

fn on_off(on: bool) -> String {
    if on { gettext("On") } else { gettext("Off") }
}

/// The sockets a Flathub listing brings along, by name; any other token as it is.
pub fn grant_title(token: &str) -> String {
    match token {
        "/run/cups/cups.sock:ro" => gettext("Printing"),
        "/run/pcscd/pcscd.comm:ro" => gettext("Smart Cards"),
        "xdg-run/gnupg/S.gpg-agent:ro" => gettext("GPG Keys"),
        _ if token.strip_suffix(":ro") == Some(sandbox_bwrap::SSH_AGENT_TOKEN) => {
            gettext("SSH Keys")
        }
        _ => token.to_owned(),
    }
}

/// Folder, device and media player tokens; home access has its own row.
fn grant_tokens(record: &InstallationRecord) -> Vec<String> {
    let sandbox = &record.sandbox;
    let folders = sandbox.other_dirs.iter();
    folders
        .filter(|token| !token.starts_with("home:"))
        .chain(&sandbox.extra_devices)
        .chain(&sandbox.media_names)
        .cloned()
        .collect()
}

fn changes(now: &InstallationRecord, then: &InstallationRecord) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut add = |title: String, before: String, after: String| {
        if before != after {
            changes.push((title, before, after));
        }
    };
    let switches = |record: &InstallationRecord| {
        let sandbox = &record.sandbox;
        [
            (gettext("Network"), sandbox.allow_network),
            (gettext("Sound"), sandbox.allow_audio),
            (gettext("Full Session Bus"), sandbox.allow_dbus),
            (
                gettext("Full System Bus"),
                sandbox.system_bus.as_deref() == Some("full"),
            ),
            (gettext("Hardware Acceleration"), sandbox.allow_gpu),
            (gettext("Camera"), sandbox.allow_camera),
            (gettext("Game Controllers"), sandbox.allow_input),
            (gettext("Security Keys"), sandbox.allow_security_keys),
            (gettext("Host Process Access"), sandbox.share_processes),
            (gettext("Host IPC Access"), sandbox.share_ipc),
            (gettext("Process Tracing"), sandbox.allow_devel),
        ]
    };
    for ((title, before), (_, after)) in switches(now).into_iter().zip(switches(then)) {
        add(title, on_off(before), on_off(after));
    }
    let display = |record| display_labels()[display_index(record)].clone();
    add(gettext("Display"), display(now), display(then));

    for (service, title) in [
        ("notifications", gettext("Notifications")),
        ("accessibility", gettext("Accessibility")),
        ("location", gettext("Location")),
        ("network-information", gettext("Network Information")),
        ("online-accounts", gettext("Online Accounts")),
        ("keyring", gettext("Keyring")),
        ("system-authentication", gettext("System Authentication")),
        ("screenshots", gettext("Screenshots")),
        ("screen-sharing", gettext("Screen Sharing")),
        ("bluetooth", gettext("Bluetooth")),
    ] {
        let state = |record| on_off(sandbox_config::service_enabled(record, service));
        add(title, state(now), state(then));
    }

    for (folder, title) in [
        ("home", gettext("Home")),
        ("downloads", gettext("Downloads")),
        ("documents", gettext("Documents")),
        ("desktop", gettext("Desktop")),
        ("pictures", gettext("Pictures")),
        ("videos", gettext("Videos")),
        ("music", gettext("Music")),
    ] {
        let state = |record| match sandbox_config::folder_access(record, folder) {
            0 => gettext("Off"),
            1 => gettext("Read-only"),
            _ => gettext("Read and write"),
        };
        add(title, state(now), state(then));
    }

    // Imported grants and bus names have no switch of their own, so they go by manifest token or
    // bus rule, each kind compared on its own.
    let kinds: [fn(&InstallationRecord) -> Vec<String>; 3] = [
        grant_tokens,
        sandbox_config::additional_session_rules,
        |record| record.sandbox.system_rules.clone(),
    ];
    for tokens in kinds {
        let (before, after) = (tokens(now), tokens(then));
        let all: BTreeSet<&String> = before.iter().chain(&after).collect();
        for token in all {
            let state = |tokens: &[String]| on_off(tokens.contains(token));
            add(grant_title(token), state(&before), state(&after));
        }
    }
    changes
}

fn list(rows: impl IntoIterator<Item = (String, Option<String>)>) -> gtk::ListBox {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build()
        .with_classes(["boxed-list"]);
    for (title, subtitle) in rows {
        list.append(&plain_row(&title, &subtitle.unwrap_or_default()));
    }
    list
}

fn heading(text: &str, class: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .halign(gtk::Align::Start)
        .css_classes([class])
        .build()
}

impl DetailsWindow {
    /// Lists what a Flathub listing would change, and what of it is `skipped`.
    pub(super) async fn confirm_flathub(
        &self,
        preview: &InstallationRecord,
        skipped: Vec<String>,
        app_id: &str,
    ) -> bool {
        let body = i18n_f(
            "Flathub lists these permissions for %s. AppManager cannot confirm that this AppImage is the same app, so review them before applying. Flatpak apps also open files through a desktop portal the sandbox does not provide, so file access may need adjusting.",
            &[app_id],
        );
        let changes = changes(&self.record().get(), preview);
        // Asked even with nothing to change: applying still switches the profile to Flathub, so
        // the page shows where these settings come from.
        self.confirm_changes(
            changes,
            skipped,
            &gettext("Flathub Permissions"),
            Some(&body),
        )
        .await
    }

    /// Lists how the settings would change to match `preview`. With nothing to change there is
    /// nothing to ask.
    pub(super) async fn confirm_profile(&self, preview: &InstallationRecord, name: &str) -> bool {
        let changes = changes(&self.record().get(), preview);
        let title = i18n_f("Switch to the %s Profile?", &[name]);
        changes.is_empty()
            || self
                .confirm_changes(changes, Vec::new(), &title, None)
                .await
    }

    async fn confirm_changes(
        &self,
        changes: Vec<Change>,
        skipped: Vec<String>,
        title: &str,
        body: Option<&str>,
    ) -> bool {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        if changes.is_empty() {
            let text = gettext("The current settings already match");
            content.append(&heading(&text, "dim-label"));
        } else {
            content.append(&heading(&gettext("Changes"), "heading"));
            let rows = changes.into_iter();
            content.append(&list(rows.map(|(title, before, after)| {
                (title, Some(format!("{before} → {after}")))
            })));
        }
        if !skipped.is_empty() {
            content.append(&heading(&gettext("Not Applied"), "heading"));
            content.append(&list(skipped.into_iter().map(|option| (option, None))));
        }
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(360)
            .child(&content)
            .build();
        let dialog = adw::AlertDialog::new(Some(title), body);
        dialog.set_extra_child(Some(&scroller));
        dialog.add_response("cancel", &gettext("Cancel"));
        dialog.add_response("apply", &gettext("Apply"));
        dialog.set_response_appearance("apply", adw::ResponseAppearance::Suggested);
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("cancel"));
        kwin_frames::choose(&dialog, Some(self)).await == "apply"
    }
}
