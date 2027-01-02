//! The dialogs of the details page: removal, extraction and Get Info.

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::app_image_metadata::AppImageMetadata;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::InstallationRecord;
use app_manager_core::{app_image_assets, installer, update_sources, util, warning};
use gtk::{gdk, gio, glib};

use super::{DetailsWindow, Request};
use crate::utils::kwin_frames;
use crate::utils::ui_utils::WithClasses;
use crate::windows::app_image_info_window::{AppImageInfo, AppImageInfoWindow};

fn display_name(record: &InstallationRecord) -> glib::GString {
    let name = if record.name.is_empty() {
        util::basename(&record.installed_path)
    } else {
        record.name.clone()
    };
    glib::markup_escape_text(&name)
}

fn deletion_text(name: &str) -> String {
    i18n_f(
        "<b>%s</b> will be permanently deleted. This action cannot be undone.",
        &[name],
    )
}

impl DetailsWindow {
    pub(super) fn request_uninstall(&self, permanently: bool) {
        let page = self.clone();
        glib::spawn_future_local(async move {
            let record = page.record().get();
            // The sandboxed home counts too: for a sandboxed app it is all of the user data there
            // is, so removing it silently is the worst option.
            let has_data =
                installer::has_portable_folders(&record) || installer::has_sandbox_home(&record);
            let preserve_portable = if has_data {
                page.ask_for_data(&record, permanently).await
            } else if permanently {
                page.confirm_deletion(&record).await.then_some(false)
            } else {
                Some(false)
            };
            if let Some(preserve_portable) = preserve_portable {
                page.request(Request::Uninstall {
                    permanently,
                    preserve_portable,
                });
            }
        });
    }

    async fn confirm_deletion(&self, record: &InstallationRecord) -> bool {
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Delete Permanently?"))
            .body(deletion_text(&display_name(record)))
            .body_use_markup(true)
            .build();
        self.confirm_removal(&dialog, &gettext("Delete Permanently"), true)
            .await
    }

    /// Whether to keep the user data; None when cancelled.
    async fn ask_for_data(&self, record: &InstallationRecord, permanently: bool) -> Option<bool> {
        let name = display_name(record);
        let (heading, confirm, body, delete_title, delete_subtitle) = if permanently {
            (
                gettext("Delete Permanently?"),
                gettext("Delete Permanently"),
                deletion_text(&name),
                gettext("Delete All Data"),
                gettext("Permanently erase user data to save space"),
            )
        } else {
            (
                gettext("Move to Trash?"),
                gettext("Move to Trash"),
                i18n_f("<b>%s</b> will be moved to the Trash", &[&name]),
                gettext("Trash All Data"),
                gettext("Move user data to Trash along with the app"),
            )
        };
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build()
            .with_classes(["boxed-list"]);
        let add_choice = |title: &str, subtitle: &str| {
            let radio = gtk::CheckButton::builder()
                .valign(gtk::Align::Center)
                .build();
            let row = adw::ActionRow::builder()
                .title(title)
                .subtitle(subtitle)
                .activatable_widget(&radio)
                .build();
            row.add_prefix(&radio);
            list.append(&row);
            radio
        };
        let keep = add_choice(
            &gettext("Keep User Data"),
            &gettext("Allow restoring personal settings &amp; content"),
        );
        let delete = add_choice(&delete_title, &delete_subtitle);
        delete.set_group(Some(&keep));
        keep.set_active(true);

        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(body)
            .body_use_markup(true)
            .extra_child(&list)
            .build();
        // Moving to the Trash can be undone, so only deleting is destructive.
        self.confirm_removal(&dialog, &confirm, permanently)
            .await
            .then(|| keep.is_active())
    }

    async fn confirm_removal(
        &self,
        dialog: &adw::AlertDialog,
        confirm: &str,
        destructive: bool,
    ) -> bool {
        dialog.add_response("cancel", &gettext("Cancel"));
        dialog.add_response("delete", confirm);
        if destructive {
            dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        }
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("cancel"));
        dialog.connect_closed(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| page.sync_shift_held()
        ));
        kwin_frames::choose(dialog, Some(self)).await == "delete"
    }

    pub(super) fn confirm_extraction(&self) {
        let record = self.record().get();
        let mut body = gettext(
            "Extracting will unpack the application so it opens faster, but it will consume more disk space. This action cannot be reversed automatically.",
        );
        // The install drops the profile of an extracted record (sandbox_config::supports_record).
        if record.sandbox_enabled() {
            body += "\n\n";
            body += &gettext(
                "Only portable apps can be sandboxed. The extracted app runs without the sandbox, with full access to files and devices.",
            );
        }
        // Extraction keeps these folders, but nothing reads them afterwards.
        if installer::has_portable_folders(&record) || installer::has_sandbox_home(&record) {
            body += "\n\n";
            body += &gettext(
                "The app’s portable and sandbox folders stay where they are, but the extracted app does not use them.",
            );
        }
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Extract Application?"))
            .body(body)
            .build();
        dialog.add_response("cancel", &gettext("Cancel"));
        // Plain, not destructive: no data is lost (GNOME_HIG.md:1548)
        dialog.add_response("extract", &gettext("Extract"));
        dialog.set_close_response("cancel");
        dialog.set_default_response(Some("cancel"));
        let page = self.clone();
        glib::spawn_future_local(async move {
            if kwin_frames::choose(&dialog, Some(&page)).await == "extract" {
                page.request(Request::Extract);
            }
        });
    }

    /// The drop window's Get Info dialog, for the installed AppImage.
    pub(super) async fn show_info_window(&self) {
        let path = self.record().with(|record| record.installed_path.clone());
        // Hashing a large AppImage would stall the UI.
        let read = gio::spawn_blocking(move || {
            let metadata = AppImageMetadata::new(&path)
                .inspect_err(|e| warning!("Get Info failed for {path}: {e}"))
                .ok()?;
            let app_id = app_image_assets::extract_app_id(&path);
            Some((metadata, app_id))
        });
        let Ok(Some((metadata, declared_id))) = read.await else {
            return;
        };
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let record = self.record().get();
        // Origin as the file declares it, like the drop window. Its download link is not kept,
        // so fall back to the update link, then AppHub.
        let origin = [
            metadata.update_info.clone(),
            record.get_effective_update_link(),
        ]
        .iter()
        .filter_map(|link| update_sources::normalize_update_url(link.as_deref()))
        .find(|url| {
            glib::Uri::peek_scheme(url).is_some_and(|scheme| scheme == "https" || scheme == "http")
        })
        .or_else(|| record.apphub.id.is_some().then(|| gettext("AppHub")));
        // The user's App ID, then catalog IDs: Pinta's file only names Pinta.desktop.
        let app_id = if record.custom_app_id.is_some() {
            record.get_effective_app_id()
        } else {
            let catalog = record.apphub.id.clone().or(record.flathub.id.clone());
            catalog.or(declared_id)
        };
        let info = AppImageInfo {
            location: util::dirname(&record.installed_path),
            metadata,
            name: record.name,
            version: record.version,
            app_id,
            icon: self.icon_paintable(),
            origin,
        };
        AppImageInfoWindow::new(&window, &info).present();
    }

    fn icon_paintable(&self) -> Option<gdk::Paintable> {
        let icon = self.imp().ui.borrow().as_ref()?.icon.clone()?;
        let image = icon.child().and_downcast::<gtk::Image>()?;
        if let Some(paintable) = image.paintable() {
            return Some(paintable);
        }
        // Theme icons have no paintable of their own.
        let theme = gtk::IconTheme::for_display(&WidgetExt::display(&image));
        let icon = theme.lookup_icon(
            &image.icon_name()?,
            &[],
            96,
            image.scale_factor(),
            gtk::TextDirection::None,
            gtk::IconLookupFlags::empty(),
        );
        Some(icon.upcast())
    }
}
