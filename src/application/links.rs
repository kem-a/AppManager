//! `appimg://install?url=…&sha256=…` links: a download with integrity checks that ends in the
//! normal installation.

use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::appimg_link::{AppimgLink, Download, Progress};
use app_manager_core::error::{Error, Result};
use app_manager_core::file_utils;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::{debug, util};
use gtk::{gio, glib};

use super::Application;
use super::quick_install::Source;
use super::window_lock::WindowLock;
use crate::utils::ui_utils::{self, WithClasses};
use crate::windows::dialog_window::DialogWindow;
use crate::windows::drop_window::DropWindow;

/// Where the download shows.
#[derive(Clone)]
enum View {
    Installer(DropWindow),
    /// With the drop window switched off: the dialog that then becomes the install prompt.
    Dialog(DialogWindow, gtk::ProgressBar),
}

fn fraction(progress: &Progress) -> Option<f64> {
    let total = progress.total_bytes()?;
    Some(progress.received_bytes() as f64 / total as f64)
}

fn status(progress: &Progress) -> String {
    if progress.checking_policy() {
        return gettext("Checking AppHub sandbox policy…");
    }
    let received = ui_utils::format_size(progress.received_bytes());
    if let Some(total) = progress.total_bytes() {
        i18n_f(
            "Downloading %s of %s",
            &[&received, &ui_utils::format_size(total)],
        )
    } else if progress.received_bytes() > 0 {
        i18n_f("Downloading %s", &[&received])
    } else {
        gettext("Starting…")
    }
}

impl View {
    fn show_progress(&self, progress: &Progress) {
        match self {
            View::Installer(window) => {
                window.set_download_progress(fraction(progress), &status(progress));
            }
            View::Dialog(_, bar) => match fraction(progress) {
                Some(fraction) => bar.set_fraction(fraction),
                None => bar.pulse(),
            },
        }
    }
}

impl Application {
    /// Shows only the installer, never the app list.
    pub(super) fn open_link(&self, uri: &str) {
        let link = match AppimgLink::parse(uri) {
            Ok(link) => link,
            Err(e) => return self.present_error(&gettext("Invalid Install Link"), &e.message),
        };
        // One click can arrive as a burst of launches (seen on Plasma).
        let Some(lock) = WindowLock::acquire(&link.url) else {
            debug!("Install window already open for {}, ignoring", link.url);
            return;
        };
        let folder = match file_utils::create_temp_dir("appimg-download-") {
            Ok(folder) => folder,
            Err(e) => return self.present_error(&gettext("Download Failed"), &e.message),
        };
        let folders = &self.imp().download_dirs;
        folders.borrow_mut().insert(folder.clone());

        let cancellable = gio::Cancellable::new();
        let view = if self.settings().boolean("skip-drop-window") {
            self.download_dialog(&link, &cancellable)
        } else {
            let destination = util::build_filename(&[&folder, &link.filename]);
            let name = link.display_name();
            let window = DropWindow::for_download(self, &destination, name, &cancellable);
            window.present();
            View::Installer(window)
        };
        // The window may be the only one, and closing it only cancels.
        let (app, hold) = (self.clone(), self.hold());
        glib::spawn_future_local(async move {
            let _hold = hold;
            app.run_download(Arc::new(link), folder, cancellable, view, lock)
                .await;
        });
    }

    fn download_dialog(&self, link: &AppimgLink, cancellable: &gio::Cancellable) -> View {
        let icon = gtk::Image::builder()
            .icon_name("application-x-executable")
            .pixel_size(64)
            .build();
        // Over the lower edge of the icon, and no wider.
        let progress = gtk::ProgressBar::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::End)
            .width_request(64)
            .build()
            .with_classes(["download-progress"]);
        let overlay = gtk::Overlay::builder()
            .child(&icon)
            .halign(gtk::Align::Center)
            .build();
        overlay.add_overlay(&progress);

        let parent = self.active_window();
        let dialog = DialogWindow::new(self, parent.as_ref(), &gettext("Downloading"));
        dialog.append_body(&overlay);
        dialog.append_body(&ui_utils::bold_label(link.display_name()));
        // The buttons of the install prompt that follows, so the window keeps its shape.
        dialog
            .add_open_option("run", &gettext("Run"))
            .set_sensitive(false);
        dialog
            .add_option("install", &gettext("Install"), false)
            .set_sensitive(false);
        dialog.add_option("cancel", &gettext("Cancel"), true);
        // Still connected as the prompt, when there is nothing left to cancel.
        dialog.connect_close_request(glib::clone!(
            #[strong]
            cancellable,
            move |_| {
                cancellable.cancel();
                glib::Propagation::Proceed
            }
        ));
        dialog.present();
        View::Dialog(dialog, progress)
    }

    async fn run_download(
        &self,
        link: Arc<AppimgLink>,
        folder: String,
        cancellable: gio::Cancellable,
        view: View,
        // Dropped when the download fails, so the link can be tried again.
        lock: WindowLock,
    ) {
        // The download thread only counts; the window polls.
        let polling = glib::timeout_add_local(
            Duration::from_millis(200),
            glib::clone!(
                #[strong]
                link,
                #[strong]
                view,
                move || {
                    view.show_progress(&link.progress);
                    glib::ControlFlow::Continue
                }
            ),
        );
        let (task, source, target) = (cancellable.clone(), link.clone(), folder.clone());
        let work = move || source.download(&target, Some(&task));
        let download: Result<Download> = gio::spawn_blocking(work)
            .await
            .unwrap_or_else(|_| Err(Error::failed(gettext("Download failed"))));
        polling.remove();

        // Cancelled by closing the window, perhaps right after the last byte.
        let error = match download {
            _ if cancellable.is_cancelled() => None,
            Err(e) => Some(e),
            Ok(download) => {
                match view {
                    View::Installer(window) => {
                        lock.release_with(&window);
                        window.download_completed(
                            &download.path,
                            &link.url,
                            download.sandbox_policy,
                            download.policy_error,
                        );
                    }
                    View::Dialog(dialog, _) => {
                        lock.release_with(&dialog);
                        self.prompt_quick_install(Source::Download(Box::new(download)), &dialog);
                    }
                }
                return;
            }
        };
        file_utils::remove_dir_recursive(&folder);
        self.imp().download_dirs.borrow_mut().remove(&folder);
        if let Some(error) = error {
            match view {
                View::Installer(window) => window.download_failed(&error.message),
                View::Dialog(dialog, _) => {
                    dialog.close();
                    self.present_error(&gettext("Download Failed"), &error.message);
                }
            }
        }
    }
}
