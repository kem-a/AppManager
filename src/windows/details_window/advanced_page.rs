//! The Advanced Settings page: names, categories, icon, environment and extraction.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::desktop_entry::DesktopEntry;
use app_manager_core::i18n::gettext;
use app_manager_core::installation_record::{InstallMode, InstallationRecord};
use app_manager_core::util;
use gtk::glib;

use super::{DetailsWindow, Field, on_edit_end, sub_page};
use crate::utils::ui_utils::{self, flat_button};

const MAX_ENV_VARS: usize = 5;

/// A row of the environment group with its name and value as typed.
struct Variable {
    row: adw::ActionRow,
    text: Rc<RefCell<(String, String)>>,
}

impl DetailsWindow {
    pub(super) fn build_advanced_page(&self) -> adw::NavigationPage {
        let record = self.record();
        // Installed before Categories were tracked: the file still holds the bundled value.
        record.edit(|record| {
            if record.original_categories.is_none() && record.custom_categories.is_none() {
                let entry = DesktopEntry::open(&record.desktop_file);
                record.original_categories = Some(entry.categories.unwrap_or_default());
            }
        });

        let settings = adw::PreferencesGroup::builder()
            .title(gettext("App Settings"))
            .build();
        let name_row = self.field_row(
            &gettext("App Name"),
            "document-edit-symbolic",
            Field {
                effective: |record| Some(record.get_effective_name()),
                original: |record| record.original_name.clone(),
                custom: |record| &mut record.custom_name,
            },
        );
        // Keeps the display name in sync, so the app list reflects the edit.
        name_row.connect_changed(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| page
                .record()
                .edit(|record| record.name = record.get_effective_name())
        ));
        settings.add(&name_row);
        settings.add(&self.field_row(
            &gettext("App ID"),
            "application-x-executable-symbolic",
            Field {
                effective: InstallationRecord::get_effective_app_id,
                original: InstallationRecord::get_original_app_id,
                custom: |record| &mut record.custom_app_id,
            },
        ));
        settings.add(&self.field_row(
            &gettext("Keywords"),
            "system-search-symbolic",
            Field {
                effective: InstallationRecord::get_effective_keywords,
                original: |record| record.original_keywords.clone(),
                custom: |record| &mut record.custom_keywords,
            },
        ));
        settings.add(&self.field_row(
            &gettext("Categories"),
            "view-grid-symbolic",
            Field {
                effective: InstallationRecord::get_effective_categories,
                original: |record| record.original_categories.clone(),
                custom: |record| &mut record.custom_categories,
            },
        ));
        settings.add(&self.field_row(
            &gettext("Icon Name"),
            "image-x-generic-symbolic",
            Field {
                effective: InstallationRecord::get_effective_icon_name,
                original: |record| record.original_icon_name.clone(),
                custom: |record| &mut record.custom_icon_name,
            },
        ));
        settings.add(&self.field_row(
            &gettext("Startup WM Class"),
            "window-new-symbolic",
            Field {
                effective: InstallationRecord::get_effective_startup_wm_class,
                original: |record| record.original_startup_wm_class.clone(),
                custom: |record| &mut record.custom_startup_wm_class,
            },
        ));
        settings.add(&self.build_web_page_row());

        let extract_row = adw::ButtonRow::builder()
            .title(gettext("Extract AppImage…"))
            .sensitive(
                record.with(|record| record.mode == InstallMode::Portable && !record.is_terminal),
            )
            .build();
        extract_row.connect_activated(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |_| page.confirm_extraction()
        ));
        let extract = adw::PreferencesGroup::new();
        extract.add(&extract_row);

        let content = adw::PreferencesPage::new();
        content.add(&settings);
        content.add(&self.build_environment());
        content.add(&extract);
        sub_page(&content, &gettext("Advanced Settings"))
    }

    fn build_web_page_row(&self) -> adw::EntryRow {
        let row = self.field_row(
            &gettext("Web Page"),
            "web-browser-symbolic",
            Field {
                effective: InstallationRecord::get_effective_web_page,
                original: |record| record.original_web_page.clone(),
                custom: |record| &mut record.custom_web_page,
            },
        );
        let open = flat_button("external-link-symbolic", &gettext("Open Web Page"));
        open.set_visible(!util::strip(&row.text()).is_empty());
        open.connect_clicked(glib::clone!(
            #[weak]
            row,
            move |_| ui_utils::open_url(util::strip(&row.text()))
        ));
        row.add_suffix(&open);
        row.connect_changed(glib::clone!(
            #[weak(rename_to = page)]
            self,
            move |row| {
                open.set_visible(!util::strip(&row.text()).is_empty());
                page.sync_web_badge();
            }
        ));
        row
    }

    fn build_environment(&self) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title(gettext("Environment Variables"))
            .description(gettext("Set custom environment variables for this app"))
            .build();
        let add_row = adw::ButtonRow::builder()
            .title(gettext("Add Environment Variable"))
            .start_icon_name("list-add-symbolic")
            .build();
        group.add(&add_row);
        let variables: Rc<RefCell<Vec<Variable>>> = Rc::default();
        for variable in self
            .record()
            .with(|record| record.get_effective_env_vars(&[]))
        {
            if !util::strip(&variable).is_empty() {
                let (name, value) = variable.split_once('=').unwrap_or((&variable, ""));
                self.add_variable(&group, &add_row, &variables, name, value);
            }
        }
        add_row.connect_activated(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            group,
            move |add_row| page.add_variable(&group, add_row, &variables, "", "")
        ));
        group
    }

    fn add_variable(
        &self,
        group: &adw::PreferencesGroup,
        add_row: &adw::ButtonRow,
        variables: &Rc<RefCell<Vec<Variable>>>,
        name: &str,
        value: &str,
    ) {
        let text = Rc::new(RefCell::new((name.to_owned(), value.to_owned())));
        let content = gtk::Box::builder()
            .spacing(6)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(12)
            .margin_end(12)
            .hexpand(true)
            .build();
        let entry =
            |placeholder: &str, value: &str, part: fn(&mut (String, String)) -> &mut String| {
                let entry = gtk::Entry::builder()
                    .placeholder_text(placeholder)
                    .hexpand(true)
                    .text(value)
                    .build();
                entry.connect_changed(glib::clone!(
                    #[weak(rename_to = page)]
                    self,
                    #[strong]
                    text,
                    // The variables hold the rows.
                    #[weak]
                    variables,
                    move |entry| {
                        *part(&mut text.borrow_mut()) = entry.text().into();
                        page.store_variables(&variables.borrow());
                    }
                ));
                on_edit_end(
                    &entry,
                    glib::clone!(
                        #[weak(rename_to = page)]
                        self,
                        move || page.persist_unsaved_edits()
                    ),
                );
                entry
            };
        let name = entry(&gettext("NAME"), name, |text| &mut text.0);
        name.set_max_length(64);
        content.append(&name);
        let equals = gtk::Label::builder()
            .label("=")
            .css_classes(["dim-label"])
            .build();
        content.append(&equals);
        content.append(&entry(&gettext("value"), value, |text| &mut text.1));
        let delete = flat_button("user-trash-symbolic", &gettext("Remove Variable"));
        content.append(&delete);
        let row = adw::ActionRow::builder().activatable(false).build();
        row.set_child(Some(&content));
        delete.connect_clicked(glib::clone!(
            #[weak(rename_to = page)]
            self,
            #[weak]
            group,
            #[weak]
            add_row,
            #[weak]
            row,
            #[weak]
            variables,
            move |_| {
                variables.borrow_mut().retain(|other| other.row != row);
                group.remove(&row);
                page.store_variables(&variables.borrow());
                page.persist();
                add_row.set_visible(variables.borrow().len() < MAX_ENV_VARS);
            }
        ));

        // The add row stays last, and goes once the limit is reached.
        group.remove(add_row);
        group.add(&row);
        group.add(add_row);
        let mut variables = variables.borrow_mut();
        variables.push(Variable { row, text });
        add_row.set_visible(variables.len() < MAX_ENV_VARS);
    }

    /// In the record only; the desktop file is written when the edit ends.
    fn store_variables(&self, variables: &[Variable]) {
        let texts = variables.iter().filter_map(|variable| {
            let text = variable.text.borrow();
            let name = util::strip(&text.0);
            (!name.is_empty()).then(|| format!("{name}={}", text.1))
        });
        let texts = texts.collect();
        self.record()
            .edit(|record| record.custom_env_vars = Some(texts));
        self.imp().unsaved_edits.set(true);
    }
}
