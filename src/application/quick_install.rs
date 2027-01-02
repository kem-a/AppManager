//! The install prompt that replaces the drop window when that is switched off.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use app_manager_core::app_image_metadata::AppImageMetadata;
use app_manager_core::appimg_link::Download;
use app_manager_core::error::Error;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::Record;
use app_manager_core::installer::SandboxChoice;
use app_manager_core::{app_image_assets, app_paths, warning};
use gtk::glib;

use super::Application;
use super::window_lock::WindowLock;
use crate::utils::ui_utils;
use crate::windows::dialog_window::DialogWindow;
use crate::windows::install_flow::{self, AppDetails, Relation, StandaloneRun};

pub enum Source {
    File(String),
    /// From an appimg:// link, with what AppHub says about it.
    Download(Box<Download>),
}

impl Source {
    fn path(&self) -> &str {
        match self {
            Source::File(path) => path,
            Source::Download(download) => &download.path,
        }
    }

    /// Matched the official AppHub catalog.
    fn is_from_apphub(&self) -> bool {
        matches!(self, Source::Download(download) if download.sandbox_policy.is_some())
    }
}

impl Application {
    pub(super) fn quick_install(&self, path: &str, lock: WindowLock) {
        let dialog = DialogWindow::new(self, self.active_window().as_ref(), "");
        lock.release_with(&dialog);
        self.prompt_quick_install(Source::File(path.to_owned()), &dialog);
    }

    /// Turns `dialog` into the prompt, or into the reason why the file cannot be installed.
    pub(super) fn prompt_quick_install(&self, source: Source, dialog: &DialogWindow) {
        let refuse = |title: &str, message: &str| {
            dialog.reset(title);
            install_flow::add_error(dialog, message);
            dialog.add_option("close", &gettext("Close"), false);
            dialog.present();
        };
        let metadata = match AppImageMetadata::new(source.path()) {
            Ok(metadata) => metadata,
            Err(e) => {
                warning!("Failed to read AppImage metadata: {e}");
                return refuse(&gettext("Cannot Read AppImage"), &e.message);
            }
        };
        if !app_image_assets::check_compatibility(source.path()) {
            return refuse(
                &gettext("Incompatible AppImage"),
                &gettext(
                    "This AppImage is incompatible or corrupted. Missing required files (AppRun, .desktop, or icon).",
                ),
            );
        }
        if !metadata.is_architecture_compatible() {
            let unknown = gettext("unknown");
            let architecture = metadata.architecture.unwrap_or(&unknown);
            let message = i18n_f(
                "This app is built for %s and cannot run here",
                &[architecture],
            );
            return refuse(&gettext("Architecture Mismatch"), &message);
        }

        let details = AppDetails::read(&metadata);
        let existing =
            self.registry()
                .detect_existing(source.path(), &metadata.checksum, Some(&details.name));
        match existing {
            Some(existing) => self.prompt_replace(source, dialog, &details, existing),
            None => self.prompt_install(source, dialog, &details),
        }
        dialog.present();
    }

    fn prompt_install(&self, source: Source, dialog: &DialogWindow, details: &AppDetails) {
        dialog.reset(&install_flow::install_question(&details.name));
        // As the drop window's shield; AppManager never sandboxes itself.
        if app_paths::sandbox_available()
            && !details.is_self
            && self.settings().boolean("default-sandbox-enabled")
        {
            dialog.set_title_prefix(&ui_utils::sandbox_indicator());
        }
        let from_apphub = source.is_from_apphub();
        let icon = ui_utils::load_icon_from_appimage(source.path());
        let badge = from_apphub.then_some("verify-ok-symbolic");
        dialog.append_body(&install_flow::prompt_icon(icon.and_upcast_ref(), badge));
        if !from_apphub {
            let text = install_flow::unverified_text(&details.name);
            dialog.append_body(&ui_utils::bold_label(&text));
        }
        let text = gettext("Install the AppImage to add it to your applications");
        dialog.append_body(&ui_utils::dim_label(&text));
        // Run keeps the dialog open, so the app can still be installed afterwards.
        dialog.add_open_option("run", &gettext("Run"));
        dialog.add_option("install", &gettext("Install"), from_apphub);
        dialog.add_option("cancel", &gettext("Cancel"), !from_apphub);

        let run: Rc<RefCell<Option<StandaloneRun>>> = Rc::default();
        dialog.connect_close_request(glib::clone!(
            #[strong]
            run,
            move |_| {
                if let Some(run) = run.take() {
                    run.revert(false);
                }
                glib::Propagation::Proceed
            }
        ));
        let path = source.path().to_owned();
        dialog.connect_option_selected(move |option| {
            if option == "run" {
                let mut run = run.borrow_mut();
                run.get_or_insert_with(|| StandaloneRun::new(&path))
                    .launch();
            }
        });
        self.install_on(dialog, source, vec![("install", None)]);
    }

    fn prompt_replace(
        &self,
        source: Source,
        dialog: &DialogWindow,
        details: &AppDetails,
        existing: Record,
    ) {
        let installed = existing.get();
        dialog.reset(&install_flow::replace_question(&installed.name));
        let icon = ui_utils::load_record_icon(&installed)
            .or_else(|| ui_utils::load_icon_from_appimage(source.path()));
        let badge = source.is_from_apphub().then_some("verify-ok-symbolic");
        dialog.append_body(&install_flow::prompt_icon(icon.and_upcast_ref(), badge));
        let version = details.version.as_deref();
        let relation = Relation::of(&installed, version);
        install_flow::add_replace_prompt(dialog, &installed, version, relation);
        let options = vec![("replace", Some(existing)), ("keep-both", None)];
        self.install_on(dialog, source, options);
    }

    /// Each option installs over its record, or beside what is there.
    fn install_on(
        &self,
        dialog: &DialogWindow,
        source: Source,
        options: Vec<(&'static str, Option<Record>)>,
    ) {
        let source = RefCell::new(Some(source));
        let app = self.downgrade();
        dialog.connect_option_selected(move |option| {
            let chosen = options.iter().find(|(id, _)| *id == option);
            let (Some((_, existing)), Some(app)) = (chosen, app.upgrade()) else {
                return;
            };
            let Some(source) = source.take() else { return };
            // The dialog closes now and may be the last window.
            let (existing, hold) = (existing.clone(), app.hold());
            glib::spawn_future_local(async move {
                let _hold = hold;
                app.run_quick_install(source, existing).await;
            });
        });
    }

    async fn run_quick_install(&self, source: Source, existing: Option<Record>) {
        let title = if existing.is_some() {
            gettext("Successfully Updated")
        } else {
            gettext("Successfully Installed")
        };
        let result = match source {
            Source::File(path) => {
                install_flow::install(self, &path, existing, None, SandboxChoice::Default).await
            }
            // A failed AppHub check is reported here, not at the download.
            Source::Download(download) => match download.policy_error {
                Some(message) => Err(Error::failed(message)),
                None => {
                    let (path, policy) = (download.path, download.sandbox_policy);
                    let sandbox = SandboxChoice::Default;
                    install_flow::install(self, &path, existing, policy, sandbox).await
                }
            },
        };
        let parent = self.active_window();
        match result {
            Ok(record) => {
                install_flow::installed_dialog(self, parent.as_ref(), &title, &record.get())
                    .present();
            }
            Err(e) => install_flow::present_failure(self, parent.as_ref(), &e.message),
        }
    }
}
