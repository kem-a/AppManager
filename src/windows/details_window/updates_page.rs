//! The App Updates page: the switch, the update link with its filters, and the Test.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::{CLEARED_VALUE, InstallationRecord};
use app_manager_core::update_sources::{self, ReleaseSource};
use app_manager_core::util;
use gtk::glib;

use super::{DetailsWindow, Request, format_version, on_edit_end, sub_page};
use crate::utils::ui_utils::{WithClasses, flat_button};

/// Test, or Clear once an update is pending.
pub struct TestRow {
    row: adw::ActionRow,
    spinner: adw::Spinner,
    passed: gtk::Image,
    button: gtk::Button,
}

/// Whether the link names a project with releases, where the globs choose.
fn is_release_link(link: &str) -> bool {
    update_sources::normalize_update_url(Some(util::strip(link))).is_some_and(|url| {
        ReleaseSource::parse_github(&url, None, None).is_some()
            || ReleaseSource::parse_gitlab(&url, None, None).is_some()
    })
}

fn is_github_link(link: &str) -> bool {
    util::down(link).contains("github.com")
}

/// Only GitHub has the pre-release channel.
fn sync_prerelease_row(row: &adw::SwitchRow, link: &str) {
    let github = is_github_link(link);
    if !github {
        row.set_active(false);
    }
    row.set_visible(github);
}

impl DetailsWindow {
    pub(super) fn build_updates_page(&self) -> adw::NavigationPage {
        let record = self.record().get();
        let zsync = util::non_blank(record.zsync_update_info.as_deref());
        let link = record.get_effective_update_link().unwrap_or_default();

        let info_group = adw::PreferencesGroup::builder()
            .title(gettext("Update Links"))
            .description(format!(
                "{}\n\n{}",
                gettext(
                    "Update info lets AppManager fetch new builds for you. Paste the download link and AppManager will do the rest."
                ),
                gettext(
                    "Currently GitHub and GitLab URL formats are fully supported. Direct download links also work if the server provides Last-Modified or Content-Length headers."
                )
            ))
            .build();

        // The switch, with the pre-release channel below it.
        let enable_row = adw::SwitchRow::builder()
            .title(gettext("Enable App Updates"))
            .build();
        enable_row.add_prefix(&gtk::Image::from_icon_name(
            "software-update-available-symbolic",
        ));
        // These tags pick the channel themselves: the switch is locked and shows it.
        let channel_fixed = zsync.is_some_and(|info| {
            let tag = info.split('|').nth(3).map(util::strip);
            matches!(tag, Some("latest-pre" | "latest-all"))
        });
        let prerelease_row = adw::SwitchRow::builder()
            .title(gettext("Pre-Release Updates"))
            .subtitle(if channel_fixed {
                gettext("This app’s update information always includes pre-releases")
            } else {
                gettext("Include pre-release versions when checking for updates")
            })
            .active(channel_fixed || record.prerelease_enabled)
            .sensitive(!channel_fixed)
            .build();
        prerelease_row.add_prefix(&gtk::Image::from_icon_name("starred-symbolic"));
        prerelease_row.connect_active_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                let record = page.record();
                record.edit(|record| record.prerelease_enabled = row.is_active());
                page.registry().update(&record, true);
            }
        ));
        // gh-releases-zsync resolves through the GitHub releases API, so it can honor the
        // pre-release channel. A direct zsync URL points at a single fixed file and has no channel
        // to switch.
        prerelease_row.set_visible(match zsync {
            Some(info) => info.starts_with("gh-releases-zsync|"),
            None => is_github_link(&link),
        });
        let switches = adw::PreferencesGroup::new();
        switches.add(&enable_row);
        switches.add(&prerelease_row);

        // For zsync the link is read-only, so nothing follows typing.
        let link_row = self.build_link_row(zsync.is_none().then_some(&prerelease_row));
        if zsync.is_some() {
            link_row.set_sensitive(false);
            link_row.set_tooltip_text(Some(&gettext(
                "Update link is managed by the embedded zsync update mechanism",
            )));
        }
        // Pick a channel and one AppImage from GitHub or GitLab releases; zsync and direct links
        // name one file.
        let tag_row = self.build_glob_row(
            &i18n_f("Optional tag glob, for example %s", &["desktop-v*"]),
            &gettext(
                "Optional release tag pattern that picks one channel when a repository publishes several",
            ),
            "user-bookmarks-symbolic",
            |record| &mut record.update_tag_pattern,
        );
        let asset_row = self.build_glob_row(
            &i18n_f(
                "Optional glob, for example %s",
                &["oss-Bitwarden-*-x86_64.AppImage"],
            ),
            &gettext(
                "Optional filename pattern that picks one AppImage when a release has several",
            ),
            "edit-find-symbolic",
            |record| &mut record.update_asset_pattern,
        );
        let test_row = self.build_test_row();
        let details_group = adw::PreferencesGroup::builder()
            .title(gettext("Update Details"))
            .build();
        details_group.add(&link_row);
        details_group.add(&tag_row);
        details_group.add(&asset_row);
        details_group.add(&test_row);

        // The switch needs a usable link; pre-release and the test follow the switch.
        let has_zsync = zsync.is_some();
        let follow_link = glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            enable_row,
            #[weak]
            tag_row,
            #[weak]
            asset_row,
            move |link: &str| {
                page.sync_updates_switch(&enable_row, link);
                let release = !has_zsync && is_release_link(link);
                tag_row.set_visible(release);
                asset_row.set_visible(release);
            }
        );
        follow_link(&link_row.text());
        link_row.connect_changed(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                follow_link(&row.text());
                page.clear_test_result();
            }
        ));
        for row in [
            (!channel_fixed).then_some(prerelease_row.upcast_ref::<gtk::Widget>()),
            Some(test_row.upcast_ref()),
        ]
        .into_iter()
        .flatten()
        {
            enable_row
                .bind_property("active", row, "sensitive")
                .sync_create()
                .build();
        }
        enable_row.connect_active_notify(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                page.set_updates_label(row.is_active());
                // Locked "Off" only reflects a missing link; keep the stored preference.
                if row.is_sensitive() {
                    let record = page.record();
                    record.edit(|record| record.updates_enabled = row.is_active());
                    page.registry().update(&record, true);
                }
            }
        ));
        self.sync_update();

        let content = adw::PreferencesPage::new();
        content.add(&info_group);
        content.add(&switches);
        content.add(&details_group);
        sub_page(&content, &gettext("App Updates"))
    }

    fn sync_updates_switch(&self, row: &adw::SwitchRow, link: &str) {
        let (available, enabled) = self
            .record()
            .with(|record| (record.has_update_source(Some(link)), record.updates_enabled));
        // Sensitivity first: the notify handler skips saving while locked.
        row.set_sensitive(available);
        // Visible, not only on hover: why the switch is locked.
        row.set_subtitle(&if available {
            String::new()
        } else {
            gettext("Enter valid update link below")
        });
        row.set_active(available && enabled);
    }

    /// `prerelease_row` follows the link, unless zsync fixes it.
    fn build_link_row(&self, prerelease_row: Option<&adw::SwitchRow>) -> adw::EntryRow {
        let record = self.record().get();
        let row = adw::EntryRow::builder()
            .title(gettext("Update Link"))
            .text(record.get_effective_update_link().unwrap_or_default())
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("insert-link-symbolic"));
        let restore = flat_button("edit-undo-symbolic", &gettext("Restore Default"));
        restore.set_visible(record.custom_update_link.is_some());
        row.add_suffix(&restore);

        // Kept apart from the other edits: the record only takes the link when the edit ends, so a
        // save from another row must not drop it.
        let typed: Rc<RefCell<Option<String>>> = Rc::default();
        row.connect_changed(glib::clone!(
            #[strong]
            typed,
            #[strong(rename_to = prerelease_row)]
            prerelease_row.map(|row| row.downgrade()),
            move |row| {
                let link = row.text();
                typed.replace(Some(util::strip(&link).to_owned()));
                let prerelease_row = prerelease_row.as_ref().and_then(|row| row.upgrade());
                if let Some(prerelease_row) = prerelease_row {
                    sync_prerelease_row(&prerelease_row, &link);
                }
            }
        ));
        restore.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            row,
            #[strong]
            typed,
            move |restore| {
                page.set_update_link(None);
                let original = page
                    .record()
                    .with(|record| record.original_update_link.clone());
                row.set_text(&original.unwrap_or_default());
                typed.take();
                restore.set_visible(false);
            }
        ));
        let commit = glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            row,
            #[weak]
            restore,
            move || {
                let Some(link) = typed.take() else { return };
                let normalized = update_sources::normalize_update_url(Some(&link));
                let normalized = normalized.unwrap_or_else(|| link.clone());
                if normalized != link && !normalized.is_empty() {
                    row.set_text(&normalized);
                    typed.take();
                }
                let original = page
                    .record()
                    .with(|record| record.original_update_link.clone());
                let custom = if normalized == original.unwrap_or_default() {
                    None
                } else if normalized.is_empty() {
                    Some(CLEARED_VALUE.to_owned())
                } else {
                    Some(normalized)
                };
                restore.set_visible(custom.is_some());
                page.set_update_link(custom);
            }
        );
        on_edit_end(&row, commit);
        row
    }

    fn set_update_link(&self, custom: Option<String>) {
        self.record().edit(|record| {
            let old = record.get_effective_update_link();
            record.custom_update_link = custom;
            if record.get_effective_update_link() != old {
                // The stored Last-Modified/Content-Length describe the old address (issue #234).
                record.last_modified = None;
                record.content_length = 0;
            }
        });
        self.persist();
    }

    fn build_glob_row(
        &self,
        title: &str,
        tooltip: &str,
        icon: &str,
        glob: fn(&mut InstallationRecord) -> &mut Option<String>,
    ) -> adw::EntryRow {
        let text = glob(&mut self.record().get()).take();
        let row = adw::EntryRow::builder()
            .title(title)
            .tooltip_text(tooltip)
            .text(text.unwrap_or_default())
            .build();
        row.add_prefix(&gtk::Image::from_icon_name(icon));
        // Kept in the record while typing, so Test uses the typed glob; saved when the edit ends.
        row.connect_changed(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                let text = util::strip(&row.text()).to_owned();
                page.record()
                    .edit(|record| *glob(record) = Some(text).filter(|text| !text.is_empty()));
                page.imp().unsaved_edits.set(true);
                page.clear_test_result();
            }
        ));
        on_edit_end(
            &row,
            glib::clone!(
                #[weak(rename_to = page)]
                self,
                move || page.persist_unsaved_edits()
            ),
        );
        row
    }

    fn build_test_row(&self) -> adw::ActionRow {
        let row = adw::ActionRow::builder().use_markup(false).build();
        // Aligns the title with the other rows of the group.
        row.add_prefix(&gtk::Image::from_icon_name("view-refresh-symbolic"));
        let spinner = adw::Spinner::new();
        row.add_suffix(&spinner);
        let passed = gtk::Image::builder()
            .pixel_size(20)
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        row.add_suffix(&passed);
        // Same size as the Open button.
        let button = gtk::Button::builder()
            .valign(gtk::Align::Center)
            .build()
            .with_classes(["pill", "open-button"]);
        self.imp().pill_widths.add_widget(&button);
        button.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| {
                let available = page.imp().update.borrow().available;
                page.request(if available {
                    Request::ClearUpdate
                } else {
                    Request::CheckUpdate
                });
            }
        ));
        row.add_suffix(&button);
        // A reopened page starts without the previous result.
        self.imp().test.take();
        self.imp().test_row.replace(Some(TestRow {
            row: row.clone(),
            spinner,
            passed,
            button,
        }));
        row
    }

    /// Shows the animated checkmark after a Test that reached the release source, else the reason.
    pub fn set_test_result(&self, passed: bool, error: Option<&str>) {
        let result = if passed {
            Some(Ok(()))
        } else {
            error.map(|error| Err(error.to_owned()))
        };
        self.imp().test.replace(result);
        let image = {
            let row = self.imp().test_row.borrow();
            row.as_ref().map(|row| row.passed.clone())
        };
        let Some(image) = image else { return };
        // A fresh paintable replays the animation from the start.
        let svg = passed.then(|| gtk::Svg::from_resource("/com/github/AppManager/test-passed.svg"));
        if svg.is_some() {
            image.set_paintable(svg.as_ref());
        }
        self.sync_update();
        // Shown by now, so it is mapped while the page is on screen.
        if let (Some(svg), Some(clock), true) = (svg, image.frame_clock(), image.is_mapped()) {
            svg.set_frame_clock(&clock);
            svg.play();
        }
    }

    fn clear_test_result(&self) {
        if self.imp().test.borrow().is_some() {
            self.set_test_result(false, None);
        }
    }

    pub(super) fn sync_test_row(&self) {
        let imp = self.imp();
        let row = imp.test_row.borrow();
        let Some(TestRow {
            row,
            spinner,
            passed,
            button,
        }) = &*row
        else {
            return;
        };
        let busy = self.is_busy();
        let update = imp.update.borrow();
        let test = imp.test.borrow();
        // A check during an update would reset its progress.
        button.set_sensitive(!busy);
        spinner.set_visible(busy);
        passed.set_visible(matches!(*test, Some(Ok(()))) && !busy);
        let (title, label) = if update.available {
            (gettext("Update Available"), gettext("Clear"))
        } else {
            (gettext("Manual Update Link"), gettext("Test"))
        };
        row.set_title(&title);
        button.set_label(&label);
        let incoming = util::strip(update.incoming.as_deref().unwrap_or(""));
        let subtitle = match &*test {
            _ if update.available && !incoming.is_empty() => format_version(incoming),
            Some(Err(error)) if !busy => error.clone(),
            _ => String::new(),
        };
        row.set_subtitle(&subtitle);
    }
}
