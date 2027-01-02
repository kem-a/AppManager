//! The app list and grid: rows, cells, sorting and the view options.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Duration;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::app_constants::APPLICATION_ID;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::installation_record::{InstallMode, InstallationRecord, Record};
use app_manager_core::{file_utils, util, warning};
use gtk::{gdk, gio, glib, pango};

use super::sidebar::Filter;
use super::{Listed, MainWindow, state_key};
use crate::utils::{
    animated_app_view,
    ui_utils::{self, WithClasses},
};

/// Sizes of the Nautilus icon view (small, small-plus, medium) and of the badge on them.
const GRID_SIZES: [(&str, i32, i32); 3] =
    [("small", 48, 16), ("medium", 64, 20), ("large", 96, 24)];
const MEDIUM: usize = 1;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum View {
    #[default]
    List,
    Grid,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum SortField {
    /// The most recently updated or installed first.
    #[default]
    Recent,
    Name,
    Size,
}

/// The order of names and of sizes is remembered on its own.
#[derive(Debug, Clone, Copy, Default)]
struct Sort {
    field: SortField,
    name_ascending: bool,
    size_ascending: bool,
}

impl Sort {
    /// The state of the action "sort".
    fn value(self) -> &'static str {
        match self.field {
            SortField::Recent => "default",
            SortField::Name if self.name_ascending => "name-asc",
            SortField::Name => "name-desc",
            SortField::Size if self.size_ascending => "size-asc",
            SortField::Size => "size-desc",
        }
    }

    fn with_value(mut self, value: &str) -> Self {
        self.field = match value {
            "name-asc" | "name-desc" => SortField::Name,
            "size-asc" | "size-desc" => SortField::Size,
            _ => SortField::Recent,
        };
        match self.field {
            SortField::Recent => {}
            SortField::Name => self.name_ascending = value == "name-asc",
            SortField::Size => self.size_ascending = value == "size-asc",
        }
        self
    }
}

#[derive(Default)]
pub struct AppList {
    view: Cell<View>,
    /// The view to return to from fullscreen.
    windowed_view: Cell<View>,
    /// An index of `GRID_SIZES`.
    grid_size: Cell<usize>,
    sort: Cell<Sort>,
    sizes: RefCell<HashMap<String, i64>>,
    /// The apps in the grid, in order.
    grid_records: RefCell<Vec<Record>>,
}

impl AppList {
    pub fn load(&self, settings: &gio::Settings) {
        self.view
            .set(match settings.string("app-list-view-mode").as_str() {
                "grid" => View::Grid,
                _ => View::List,
            });
        let size = settings.string("app-grid-icon-size");
        let index = GRID_SIZES.iter().position(|(name, ..)| *name == size);
        self.grid_size.set(index.unwrap_or(MEDIUM));
        self.sort.set(Sort {
            field: match settings.string("app-list-sort-mode").as_str() {
                "name" => SortField::Name,
                "size" => SortField::Size,
                _ => SortField::Recent,
            },
            name_ascending: settings.boolean("app-list-sort-name-ascending"),
            size_ascending: settings.boolean("app-list-sort-size-ascending"),
        });
    }

    /// Bytes on disk, -1 when unknown.
    fn size(&self, record: &InstallationRecord) -> i64 {
        if util::strip(&record.installed_path).is_empty() {
            return -1;
        }
        let measure = || {
            file_utils::get_path_size(&record.installed_path).unwrap_or_else(|e| {
                warning!("Failed to calculate size for {}: {e}", record.name);
                -1
            })
        };
        let mut sizes = self.sizes.borrow_mut();
        *sizes.entry(size_key(record)).or_insert_with(measure)
    }

    /// Measures the app again on the next refresh.
    pub fn forget_size(&self, record: &InstallationRecord) {
        self.sizes.borrow_mut().remove(&size_key(record));
    }

    fn formatted_size(&self, record: &InstallationRecord) -> Option<String> {
        let size = self.size(record);
        (size > 0).then(|| ui_utils::format_size(size))
    }
}

/// The path and file fingerprint change when the app is upgraded (in-app or through AppManager),
/// so a cached size from the previous file is never reused.
fn size_key(record: &InstallationRecord) -> String {
    format!(
        "{}|{}|{}",
        state_key(record),
        record.installed_path,
        record.file_fingerprint.as_deref().unwrap_or("")
    )
}

/// A titled group with a list for app rows.
pub fn list_group() -> (adw::PreferencesGroup, gtk::ListBox) {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build()
        .with_classes(["boxed-list"]);
    let group = adw::PreferencesGroup::new();
    group.add(&list);
    (group, list)
}

/// The app name, behind a shield when the app is sandboxed.
fn name_box(name: &gtk::Label, sandboxed: bool) -> gtk::Box {
    let name_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    if sandboxed {
        let shield = ui_utils::sandbox_indicator();
        shield.set_pixel_size(14);
        name_box.append(&shield);
    }
    name_box.append(name);
    name_box
}

fn app_icon(record: &InstallationRecord, pixel_size: i32) -> gtk::Image {
    util::non_blank(record.icon_path.as_deref())
        .and_then(|path| ui_utils::load_app_icon(path, pixel_size))
        .unwrap_or_else(|| {
            gtk::Image::builder()
                .icon_name("application-x-executable-symbolic")
                .pixel_size(pixel_size)
                .build()
        })
}

fn update_dot(css_class: &str) -> gtk::Label {
    gtk::Label::builder()
        .label("●")
        .css_classes([css_class])
        .tooltip_text(gettext("Update available"))
        .build()
}

fn updated_or_installed_at(record: &InstallationRecord) -> i64 {
    if record.updated_at > 0 {
        record.updated_at
    } else {
        record.installed_at
    }
}

#[derive(Debug, Clone, Copy)]
enum Event {
    Imported,
    Updated,
    Installed,
}

fn time_label(record: &InstallationRecord, importing: bool) -> Option<String> {
    let event = if importing {
        Event::Imported
    } else if record.updated_at > 0 {
        Event::Updated
    } else {
        Event::Installed
    };
    let timestamp = updated_or_installed_at(record);
    if timestamp <= 0 {
        return None;
    }
    let seconds = (util::real_time() - timestamp).max(0) / 1_000_000;
    let ago = |unit: i64| (seconds / unit).to_string();
    Some(if seconds < 60 {
        match event {
            Event::Imported => gettext("Imported just now"),
            Event::Updated => gettext("Updated just now"),
            Event::Installed => gettext("Installed just now"),
        }
    } else if seconds < 3600 {
        let minutes = ago(60);
        match event {
            Event::Imported => i18n_f("Imported %d min ago", &[&minutes]),
            Event::Updated => i18n_f("Updated %d min ago", &[&minutes]),
            Event::Installed => i18n_f("Installed %d min ago", &[&minutes]),
        }
    } else if seconds < 86400 {
        let hours = ago(3600);
        match event {
            Event::Imported => i18n_f("Imported %d hours ago", &[&hours]),
            Event::Updated => i18n_f("Updated %d hours ago", &[&hours]),
            Event::Installed => i18n_f("Installed %d hours ago", &[&hours]),
        }
    } else {
        let days = ago(86400);
        match event {
            Event::Imported => i18n_f("Imported %d days ago", &[&days]),
            Event::Updated => i18n_f("Updated %d days ago", &[&days]),
            Event::Installed => i18n_f("Installed %d days ago", &[&days]),
        }
    })
}

/// A spinner over the dimmed icon for 3 seconds, as on the details page.
fn show_launch_spinner(overlay: &gtk::Overlay) {
    let Some(icon) = overlay.child().and_downcast::<gtk::Image>() else {
        return;
    };
    if overlay
        .last_child()
        .is_some_and(|child| child.is::<adw::Spinner>())
    {
        return;
    }
    let size = icon.pixel_size() / 2;
    let spinner = adw::Spinner::builder()
        .width_request(size)
        .height_request(size)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .build();
    icon.set_opacity(0.3);
    overlay.add_overlay(&spinner);
    let overlay = overlay.downgrade();
    glib::timeout_add_local_once(Duration::from_secs(3), move || {
        if let Some(overlay) = overlay.upgrade() {
            overlay.remove_overlay(&spinner);
            icon.set_opacity(1.0);
        }
    });
}

impl MainWindow {
    fn apps(&self) -> &AppList {
        &self.imp().apps
    }

    pub(super) fn forget_size(&self, record: &InstallationRecord) {
        self.apps().forget_size(record);
    }

    /// Fills the list or the grid with the apps that match the filter and the search.
    pub(super) fn populate(&self, records: Vec<Listed>, animate: bool) {
        let (apps, ui) = (self.apps(), self.ui());
        let grid = apps.view.get() == View::Grid;
        ui.animated_list.begin_reorder(animate && !grid);
        for list in [&ui.updates_list, &ui.others_list] {
            list.remove_all();
        }

        let only_self =
            !records.is_empty() && records.iter().all(|(_, record)| record.is_self_app());
        let filter = self.filter();
        let query = self.imp().search.borrow().clone();
        let mut listed = records;
        listed.retain(|(_, record)| {
            self.matches_filter(record, &filter) && record.name.to_lowercase().contains(&query)
        });
        {
            let mut sizes = apps.sizes.borrow_mut();
            let keys: Vec<String> = listed.iter().map(|(_, record)| size_key(record)).collect();
            sizes.retain(|key, _| keys.contains(key));
        }

        // The empty page has a button of its own.
        ui.import_hint.set_visible(only_self && !listed.is_empty());
        let title = gettext("My Apps");
        ui.title.set_text(&match listed.len() {
            0 => title,
            count => format!("{title} ({count})"),
        });
        ui.title_bar.set_visible(!listed.is_empty());
        if listed.is_empty() {
            self.show_empty_state(!query.is_empty() || filter != Filter::All);
            return;
        }

        // Apps with pending updates come first, keeping the sort order. An updated app stays
        // there until its ring has collapsed.
        let (updates, others): (Vec<Listed>, Vec<Listed>) = self
            .sorted(listed)
            .into_iter()
            .partition(|(_, record)| self.is_pending_update(record));
        if grid {
            ui.stack.set_visible_child_name("grid");
            ui.grid.remove_all();
            let all = || updates.iter().chain(&others);
            for (_, record) in all() {
                ui.grid.append(&self.build_grid_cell(record));
            }
            let records = all().map(|(record, _)| record.clone()).collect();
            apps.grid_records.replace(records);
        } else {
            ui.stack.set_visible_child_name("list");
            ui.updates_group.set_title(&format!(
                "{} ({})",
                gettext("Pending Updates"),
                updates.len()
            ));
            ui.others_group.set_title(&if updates.is_empty() {
                String::new()
            } else {
                gettext("Updated Recently")
            });
            for (group, list, records) in [
                (&ui.updates_group, &ui.updates_list, updates),
                (&ui.others_group, &ui.others_list, others),
            ] {
                group.set_visible(!records.is_empty());
                for (record, data) in records {
                    list.append(&self.build_row(record, &data));
                }
            }
        }
    }

    /// No apps at all invites an install; a search or filter that matches nothing says so,
    /// without the install hint.
    fn show_empty_state(&self, no_results: bool) {
        let ui = self.ui();
        let (icon, title, description) = if no_results {
            (
                "edit-find-symbolic",
                gettext("No Results Found"),
                gettext("Try a different search or filter"),
            )
        } else {
            (
                APPLICATION_ID,
                gettext("No Apps Installed"),
                gettext("Drop AppImages onto this window or open them to install"),
            )
        };
        ui.empty_state.set_icon_name(Some(icon));
        ui.empty_state.set_title(&title);
        ui.empty_state.set_description(Some(&description));
        ui.empty_state_install.set_visible(!no_results);
        ui.stack.set_visible_child_name("empty");
    }

    fn sorted(&self, records: Vec<Listed>) -> Vec<Listed> {
        let apps = self.apps();
        let sort = apps.sort.get();
        let mut keyed: Vec<(glib::CollationKey, i64, Listed)> = records
            .into_iter()
            .map(|listed| {
                let number = match sort.field {
                    SortField::Size => apps.size(&listed.1),
                    _ => updated_or_installed_at(&listed.1),
                };
                (glib::CollationKey::from(&listed.1.name), number, listed)
            })
            .collect();
        keyed.sort_by(|a, b| match sort.field {
            SortField::Name if sort.name_ascending => a.0.cmp(&b.0),
            SortField::Name => b.0.cmp(&a.0),
            SortField::Size if sort.size_ascending => a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)),
            _ => b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)),
        });
        keyed.into_iter().map(|(_, _, listed)| listed).collect()
    }

    fn build_row(&self, record: Record, data: &InstallationRecord) -> adw::ActionRow {
        let key = state_key(data);
        let failure = self.update_failure(&key);
        let row = adw::ActionRow::builder()
            .activatable(true)
            .tooltip_text(failure.as_deref().unwrap_or(""))
            .build();
        row.upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label(&data.name)]);
        let extracted = data.mode == InstallMode::Extracted;
        if extracted {
            row.add_css_class("extracted-app");
        }

        let name = gtk::Label::builder()
            .label(&data.name)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        let name_box = name_box(&name, data.sandbox_enabled());
        name_box.add_css_class("title");
        let texts = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .build();
        texts.append(&name_box);

        // A failed update shows its reason in place of size and date, not only on hover.
        let details = [
            self.apps().formatted_size(data),
            time_label(data, self.imp().importing.get()),
        ];
        let details = details.into_iter().flatten().collect::<Vec<_>>();
        let subtitle = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["subtitle", "dim-label"])
            .build();
        if let Some(failure) = &failure {
            subtitle.set_label(failure);
        } else if extracted {
            // Bold: the details badge for it is plain.
            let mode = format!("<b>{}</b>", glib::markup_escape_text(&gettext("extracted")));
            let details = details
                .iter()
                .map(|detail| glib::markup_escape_text(detail).to_string());
            let parts: Vec<String> = details.chain([mode]).collect();
            subtitle.set_markup(&parts.join(" · "));
        } else {
            subtitle.set_label(&details.join(" · "));
        }
        let text = subtitle.text();
        if !text.is_empty() {
            texts.append(&subtitle);
            row.upcast_ref::<gtk::Widget>()
                .update_property(&[gtk::accessible::Property::Description(&text)]);
        }
        row.add_prefix(&texts);

        let icon = gtk::Overlay::builder().child(&app_icon(data, 48)).build();
        if let Some(badge) = ui_utils::app_badge(data, 16) {
            icon.add_overlay(&badge);
        }
        // add_prefix prepends, so the icon goes last to be first.
        row.add_prefix(&icon);

        let suffix = gtk::Box::builder()
            .spacing(6)
            .valign(gtk::Align::Center)
            .build();
        if let Some(indicator) = self.take_update_indicator(&key) {
            indicator.set_halign(gtk::Align::Center);
            indicator.set_valign(gtk::Align::Center);
            indicator.remove_css_class("grid-update-progress");
            suffix.append(&indicator);
        } else if self.has_pending_update(&key) {
            let dot = update_dot("update-indicator");
            dot.set_valign(gtk::Align::Center);
            suffix.append(&dot);
        }
        let arrow = gtk::Image::builder()
            .icon_name("go-next-symbolic")
            .css_classes(["dim-label"])
            .build();
        suffix.append(&arrow);
        row.add_suffix(&suffix);

        animated_app_view::set_app_id(&row, &key);
        row.connect_activated(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.show_details(&record)
        ));
        row
    }

    fn build_grid_cell(&self, record: &InstallationRecord) -> gtk::Box {
        let (_, icon_size, badge_size) = GRID_SIZES[self.apps().grid_size.get()];
        // Nautilus: icon + 2 * 18 inside 6px padding. Here 4px of each side padding goes to the
        // name, which shares its line with the shield.
        let width = icon_size + 2 * (18 + 4);
        let key = state_key(record);

        let icon = gtk::Overlay::builder()
            .child(&app_icon(record, icon_size))
            .halign(gtk::Align::Center)
            .margin_bottom(6)
            .build();
        if let Some(indicator) = self.take_update_indicator(&key) {
            indicator.set_halign(gtk::Align::End);
            indicator.set_valign(gtk::Align::End);
            indicator.add_css_class("grid-update-progress");
            icon.add_overlay(&indicator);
        } else if self.has_pending_update(&key) {
            let dot = update_dot("grid-update-indicator");
            dot.set_halign(gtk::Align::End);
            dot.set_valign(gtk::Align::End);
            icon.add_overlay(&dot);
        } else if let Some(badge) = ui_utils::app_badge(record, badge_size) {
            // Same corner as the update state, which takes precedence while shown.
            icon.add_overlay(&badge);
        }

        let no_hyphens = pango::AttrList::new();
        no_hyphens.insert(pango::AttrInt::new_insert_hyphens(false));
        let name = gtk::Label::builder()
            .label(&record.name)
            .ellipsize(pango::EllipsizeMode::End)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .lines(2)
            .attributes(&no_hyphens)
            .justify(gtk::Justification::Center)
            .halign(gtk::Align::Center)
            .build();
        let name_box = name_box(&name, record.sandbox_enabled());
        name_box.set_halign(gtk::Align::Center);
        // Long names wrap instead of widening every column.
        let name_clamp = adw::Clamp::builder()
            .unit(adw::LengthUnit::Px)
            .maximum_size(width)
            .tightening_threshold(width)
            .child(&name_box)
            .build();

        let cell = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .width_request(width)
            .tooltip_text(self.update_failure(&key).unwrap_or_default())
            .build();
        cell.append(&icon);
        cell.append(&name_clamp);
        if let Some(size) = self.apps().formatted_size(record) {
            let size = gtk::Label::builder()
                .label(size)
                .css_classes(["dim-label", "caption"])
                .halign(gtk::Align::Center)
                .build();
            cell.append(&size);
        }
        cell
    }

    pub(super) fn on_grid_child_activated(&self, child: &gtk::FlowBoxChild) {
        let index = usize::try_from(child.index()).unwrap_or(usize::MAX);
        let record = self.apps().grid_records.borrow().get(index).cloned();
        let Some(record) = record else { return };
        let keyboard = WidgetExt::display(self)
            .default_seat()
            .and_then(|seat| seat.keyboard());
        let shift = keyboard.is_some_and(|keyboard| {
            keyboard
                .modifier_state()
                .contains(gdk::ModifierType::SHIFT_MASK)
        });
        if !shift {
            return self.show_details(&record);
        }
        ui_utils::launch_desktop_file(&record.with(|record| record.desktop_file.clone()));
        let icon = child.child().and_then(|cell| cell.first_child());
        if let Some(icon) = icon.and_downcast::<gtk::Overlay>() {
            show_launch_spinner(&icon);
        }
    }

    // View options

    /// The main part toggles list and grid view, the dropdown holds the sort options and the
    /// grid icon size.
    pub(super) fn build_view_button(&self) -> adw::SplitButton {
        let popover = gtk::PopoverMenu::from_model(Some(&sort_menu()));
        popover.add_child(&icon_size_row(), "icon-size");
        let button = adw::SplitButton::builder()
            // The hint line makes the bar taller in grid view.
            .valign(gtk::Align::Start)
            .popover(&popover)
            .dropdown_tooltip(gettext("Sort Apps"))
            .build()
            .with_classes(["flat"]);
        button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                let (view, name) = match window.apps().view.get() {
                    View::List => (View::Grid, "grid"),
                    View::Grid => (View::List, "list"),
                };
                let settings = &window.imp().settings;
                let _ = settings.set_string("app-list-view-mode", name);
                window.set_view(view);
            }
        ));
        button
    }

    fn set_view(&self, view: View) {
        if self.apps().view.replace(view) != view {
            self.sync_view_button();
            self.sync_grid_zoom_actions();
            self.refresh(true);
        }
    }

    pub(super) fn show_fullscreen_view(&self, fullscreen: bool) {
        let apps = self.apps();
        if fullscreen {
            apps.windowed_view.set(apps.view.get());
            self.set_view(View::Grid);
        } else {
            self.set_view(apps.windowed_view.get());
        }
    }

    pub(super) fn sync_view_button(&self) {
        let ui = self.ui();
        let grid = self.apps().view.get() == View::Grid;
        let (icon, tooltip) = if grid {
            ("view-list-symbolic", gettext("List View"))
        } else {
            ("view-grid-symbolic", gettext("Grid View"))
        };
        ui.view_button.set_icon_name(icon);
        ui.view_button.set_tooltip_text(Some(&tooltip));
        ui.launch_hint.set_visible(grid);
    }

    pub(super) fn step_grid_icon_size(&self, step: isize) {
        let size = &self.apps().grid_size;
        size.set(
            size.get()
                .saturating_add_signed(step)
                .min(GRID_SIZES.len() - 1),
        );
        let (name, ..) = GRID_SIZES[size.get()];
        let _ = self.imp().settings.set_string("app-grid-icon-size", name);
        self.sync_grid_zoom_actions();
        self.refresh(true);
    }

    /// The buttons grey out at either end and in list view.
    pub(super) fn sync_grid_zoom_actions(&self) {
        let size = self.apps().grid_size.get();
        let grid = self.apps().view.get() == View::Grid;
        for (name, possible) in [
            ("grid-zoom-out", size > 0),
            ("grid-zoom-in", size < GRID_SIZES.len() - 1),
        ] {
            let action = self.imp().actions.lookup_action(name);
            if let Some(action) = action.and_downcast::<gio::SimpleAction>() {
                action.set_enabled(grid && possible);
            }
        }
    }

    pub(super) fn add_sort_action(&self) {
        let action = gio::SimpleAction::new_stateful(
            "sort",
            Some(glib::VariantTy::STRING),
            &self.apps().sort.get().value().to_variant(),
        );
        action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |action, value| {
                let Some(value) = value else { return };
                let sort = &window.apps().sort;
                sort.set(sort.get().with_value(value.str().unwrap_or("")));
                action.set_state(value);
                window.save_sort();
                window.refresh(false);
            }
        ));
        self.imp().actions.add_action(&action);
    }

    fn save_sort(&self) {
        let settings = &self.imp().settings;
        let sort = self.apps().sort.get();
        let field = match sort.field {
            SortField::Recent => "default",
            SortField::Name => "name",
            SortField::Size => "size",
        };
        let _ = settings.set_string("app-list-sort-mode", field);
        let _ = settings.set_boolean("app-list-sort-size-ascending", sort.size_ascending);
        let _ = settings.set_boolean("app-list-sort-name-ascending", sort.name_ascending);
    }
}

fn sort_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    let icon_size = gio::MenuItem::new(None, None);
    icon_size.set_attribute_value("custom", Some(&"icon-size".to_variant()));
    let section = gio::Menu::new();
    section.append_item(&icon_size);
    menu.append_section(None, &section);
    let sections = [
        vec![(gettext("Default"), "win.sort::default")],
        vec![
            (gettext("Name (A–Z)"), "win.sort::name-asc"),
            (gettext("Name (Z–A)"), "win.sort::name-desc"),
        ],
        vec![
            (gettext("Size (Smallest First)"), "win.sort::size-asc"),
            (gettext("Size (Largest First)"), "win.sort::size-desc"),
        ],
    ];
    for items in sections {
        let section = gio::Menu::new();
        for (label, action) in items {
            section.append(Some(&label), Some(action));
        }
        menu.append_section(None, &section);
    }
    menu
}

/// "Icon Size" with zoom out and in buttons, as in Nautilus.
fn icon_size_row() -> gtk::Box {
    let row = gtk::Box::builder().spacing(6).margin_start(12).build();
    let label = gtk::Label::builder()
        .label(gettext("Icon Size"))
        .hexpand(true)
        .xalign(0.0)
        .build();
    row.append(&label);
    for (icon, tooltip, action) in [
        (
            "zoom-out-symbolic",
            gettext("Zoom Out"),
            "win.grid-zoom-out",
        ),
        ("zoom-in-symbolic", gettext("Zoom In"), "win.grid-zoom-in"),
    ] {
        let button = gtk::Button::builder()
            .icon_name(icon)
            .tooltip_text(tooltip)
            .action_name(action)
            .build()
            .with_classes(["flat", "circular"]);
        row.append(&button);
    }
    row
}
