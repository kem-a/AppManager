//! The filter sidebar and how it folds in a narrow window.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap};

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::desktop_entry::{self, DesktopEntry};
use app_manager_core::i18n::gettext;
use app_manager_core::installation_record::{InstallMode, InstallationRecord};
use gtk::{glib, pango};

use super::{Listed, MainWindow};
use crate::utils::ui_utils::{self, WithClasses};

/// Links in the sidebar.
const STORES: [&str; 3] = [
    "https://xlc-dev.github.io/apphub/",
    "https://pkgforge-dev.github.io/Anylinux-AppImages/",
    "https://portable-linux-apps.github.io//apps.html",
];

/// Shown for apps that declare no main category.
const OTHER: &str = "Other";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    /// Came from AppHub, kept across updates. The blue badge is `AutoVerified`.
    AppHub,
    ManuallyVerified,
    AutoVerified,
    Unverified,
    NotSandboxed,
    Extracted,
    UpdatesDisabled,
    PendingUpdates,
    Category(&'static str),
}

/// Rows of one section stand together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Origin,
    Categories,
    Trust,
    Updates,
}

#[derive(Default)]
pub struct Sidebar {
    filter: RefCell<Filter>,
    /// While rows are changed or selected here.
    syncing: Cell<bool>,
    /// Desktop file -> Categories for records installed before they were tracked.
    legacy_categories: RefCell<HashMap<String, String>>,
    breakpoint: OnceCell<adw::Breakpoint>,
    /// Of the content, and of the content beside the sidebar.
    min_widths: Cell<Option<(i32, i32)>>,
    folded: Cell<bool>,
    fold_waiting: Cell<bool>,
    fold_tick: RefCell<Option<gtk::TickCallbackId>>,
}

mod row_imp {
    use super::*;

    #[derive(Default)]
    pub struct FilterRow {
        pub filter: OnceCell<Filter>,
        pub(super) section: OnceCell<Section>,
        pub count: gtk::Label,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FilterRow {
        const NAME: &'static str = "AppManagerFilterRow";
        type Type = super::FilterRow;
        type ParentType = gtk::ListBoxRow;
    }

    impl ObjectImpl for FilterRow {}
    impl WidgetImpl for FilterRow {}
    impl ListBoxRowImpl for FilterRow {}
}

glib::wrapper! {
    /// A section change draws a separator or the Categories heading.
    pub struct FilterRow(ObjectSubclass<row_imp::FilterRow>)
        @extends gtk::ListBoxRow, gtk::Widget,
        @implements gtk::Accessible, gtk::Actionable, gtk::Buildable, gtk::ConstraintTarget;
}

impl FilterRow {
    fn new(filter: Filter, section: Section, title: &str, icon: &str) -> Self {
        let row: Self = glib::Object::new();
        let imp = row.imp();
        let _ = imp.filter.set(filter);
        let _ = imp.section.set(section);
        for class in ["dim-label", "caption", "numeric"] {
            imp.count.add_css_class(class);
        }
        let content = row_content(title, icon);
        content.append(&imp.count);
        row.set_child(Some(&content));
        row
    }

    fn filter(&self) -> &Filter {
        self.imp().filter.get().expect("set in new")
    }

    fn section(&self) -> Section {
        *self.imp().section.get().expect("set in new")
    }
}

fn row_content(title: &str, icon: &str) -> gtk::Box {
    let icon = ui_utils::symbolic_image(icon);
    icon.add_css_class("filter-icon");
    let title = gtk::Label::builder()
        .label(title)
        .css_classes(["filter-title"])
        .halign(gtk::Align::Start)
        .hexpand(true)
        .ellipsize(pango::EllipsizeMode::End)
        .build();
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    content.append(&icon);
    content.append(&title);
    content
}

fn heading(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .css_classes(["heading"])
        .halign(gtk::Align::Start)
        .margin_start(12)
        .margin_top(12)
        .margin_bottom(6)
        .build()
}

fn update_header(row: &gtk::ListBoxRow, before: Option<&gtk::ListBoxRow>) {
    let section = |row: &gtk::ListBoxRow| row.downcast_ref().map(FilterRow::section);
    let header: Option<gtk::Widget> = match (section(row), before.and_then(section)) {
        (_, None) => None,
        (current, previous) if current == previous => None,
        (Some(Section::Categories), _) => Some(heading(&gettext("Categories")).upcast()),
        _ => Some(gtk::Separator::new(gtk::Orientation::Horizontal).upcast()),
    };
    row.set_header(header.as_ref());
}

fn category_icon(category: &str) -> &'static str {
    match category {
        "AudioVideo" => "applications-multimedia-symbolic",
        "Development" => "applications-engineering-symbolic",
        "Education" => "emoji-objects-symbolic",
        "Game" => "applications-games-symbolic",
        "Graphics" => "applications-graphics-symbolic",
        "Network" => "network-workgroup-symbolic",
        "Office" => "x-office-document-symbolic",
        "Science" => "applications-science-symbolic",
        "Settings" => "preferences-system-symbolic",
        "System" => "applications-system-symbolic",
        "Utility" => "applications-utilities-symbolic",
        _ => "emoji-symbols-symbolic",
    }
}

fn category_label(category: &str) -> String {
    match category {
        "AudioVideo" => gettext("Audio & Video"),
        "Development" => gettext("Development"),
        "Education" => gettext("Education"),
        "Game" => gettext("Games"),
        "Graphics" => gettext("Graphics"),
        "Network" => gettext("Internet"),
        "Office" => gettext("Office"),
        "Science" => gettext("Science"),
        "Settings" => gettext("Settings"),
        "System" => gettext("System"),
        "Utility" => gettext("Utilities"),
        _ => gettext("Other"),
    }
}

impl MainWindow {
    /// The sidebar and its list of filters.
    pub(super) fn build_sidebar(&self) -> (adw::ToolbarView, gtk::ListBox) {
        let filter_list = gtk::ListBox::builder()
            .build()
            .with_classes(["navigation-sidebar"]);
        filter_list.set_header_func(update_header);
        let rows = [
            FilterRow::new(
                Filter::All,
                Section::Origin,
                &gettext("All"),
                "view-grid-symbolic",
            ),
            FilterRow::new(
                Filter::AppHub,
                Section::Origin,
                "AppHub",
                "system-software-install-symbolic",
            ),
            FilterRow::new(
                Filter::ManuallyVerified,
                Section::Trust,
                &gettext("Manually Verified"),
                "application-certificate-symbolic",
            ),
            FilterRow::new(
                Filter::AutoVerified,
                Section::Trust,
                &gettext("Auto Verified"),
                "object-select-symbolic",
            ),
            FilterRow::new(
                Filter::Unverified,
                Section::Trust,
                &gettext("Unverified"),
                "dialog-question-symbolic",
            ),
            FilterRow::new(
                Filter::NotSandboxed,
                Section::Trust,
                &gettext("Not Sandboxed"),
                "security-low-symbolic",
            ),
            FilterRow::new(
                Filter::Extracted,
                Section::Trust,
                &gettext("Extracted"),
                "folder-symbolic",
            ),
            FilterRow::new(
                Filter::UpdatesDisabled,
                Section::Updates,
                &gettext("Updates Disabled"),
                "action-unavailable-symbolic",
            ),
            FilterRow::new(
                Filter::PendingUpdates,
                Section::Updates,
                &gettext("Updates"),
                "software-update-available-symbolic",
            ),
        ];
        for row in &rows {
            filter_list.append(row);
        }
        // Only activation (click, Enter) picks a filter. Focus moves select rows too, e.g.
        // AdwBreakpointBin replaying focus when the sidebar unfolds.
        filter_list.connect_row_selected(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| window.sync_filter_selection()
        ));
        filter_list.connect_row_activated(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, row| {
                let Some(row) = row.downcast_ref::<FilterRow>() else {
                    return;
                };
                let ui = window.ui();
                window.imp().sidebar.filter.replace(row.filter().clone());
                window.sync_filter_selection();
                // The list is what a filter changes, so leave an open details page.
                ui.navigation.pop_to_page(&ui.root_page);
                if ui.split_view.is_collapsed() {
                    ui.split_view.set_show_sidebar(false);
                }
                window.refresh(false);
            }
        ));

        // Store links live in their own list: they open a URL and never become the filter.
        let stores = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build()
            .with_classes(["navigation-sidebar"]);
        let titles = [
            gettext("AppHub (Recommended)"),
            "Anylinux AppImages".into(),
            "Portable Linux Apps".into(),
        ];
        for (title, url) in titles.iter().zip(STORES) {
            let content = row_content(title, "external-link-symbolic");
            // The space a filter row has before its count
            content.set_margin_end(12);
            let row = gtk::ListBoxRow::builder()
                .child(&content)
                .tooltip_text(url)
                .build();
            stores.append(&row);
        }
        stores.connect_row_activated(|_, row| {
            let url = usize::try_from(row.index()).ok();
            if let Some(url) = url.and_then(|index| STORES.get(index)) {
                ui_utils::open_url(url);
            }
        });
        // Keep the store names whole: measured once styled, so it follows the translation and
        // text scale. The split view counts in sp.
        stores.connect_realize(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |stores| {
                let split_view = &window.ui().split_view;
                let (_, natural, _, _) = stores.measure(gtk::Orientation::Horizontal, -1);
                let px_per_sp = adw::LengthUnit::Sp.to_px(1.0, Some(&stores.settings()));
                let width = f64::from(natural) / px_per_sp;
                split_view.set_min_sidebar_width(split_view.min_sidebar_width().max(width));
            }
        ));

        let lists = gtk::Box::new(gtk::Orientation::Vertical, 0);
        lists.append(&filter_list);
        lists.append(&heading(&gettext("Find More AppImages")));
        lists.append(&stores);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&lists)
            .build();
        let sidebar = adw::ToolbarView::builder().content(&scroll).build();
        sidebar.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());

        let accent_icons = glib::clone!(
            #[weak]
            sidebar,
            move |settings: &gtk::gio::Settings| {
                if settings.boolean("sidebar-accent-icons") {
                    sidebar.add_css_class("accent-icons");
                } else {
                    sidebar.remove_css_class("accent-icons");
                }
            }
        );
        let settings = &self.imp().settings;
        accent_icons(settings);
        settings.connect_changed(Some("sidebar-accent-icons"), move |settings, _| {
            accent_icons(settings);
        });
        (sidebar, filter_list)
    }

    pub(super) fn filter(&self) -> Filter {
        self.imp().sidebar.filter.borrow().clone()
    }

    fn filter_rows(&self) -> Vec<FilterRow> {
        let mut rows = Vec::new();
        while let Some(row) = self.ui().filter_list.row_at_index(rows.len() as i32) {
            rows.push(row.downcast().expect("only filter rows"));
        }
        rows
    }

    /// Selects the row of the current filter.
    pub(super) fn sync_filter_selection(&self) {
        let sidebar = &self.imp().sidebar;
        if sidebar.syncing.get() || self.imp().ui.get().is_none() {
            return;
        }
        let filter = self.filter();
        let rows = self.filter_rows();
        let row = rows.iter().find(|row| *row.filter() == filter);
        let list = &self.ui().filter_list;
        if list.selected_row().as_ref() == row.map(|row| row.upcast_ref()) {
            return;
        }
        sidebar.syncing.set(true);
        list.select_row(row);
        sidebar.syncing.set(false);
    }

    /// The category rows and the counts. They ignore the search, so the sidebar always
    /// describes every app.
    pub(super) fn update_filter_rows(&self, records: &[Listed]) {
        let sidebar = &self.imp().sidebar;
        let list = &self.ui().filter_list;
        let mut found = BTreeMap::new();
        for (_, record) in records {
            for category in self.main_categories(record) {
                found
                    .entry((category == OTHER, category_key(category)))
                    .or_insert(category);
            }
        }
        let categories: Vec<&str> = found.into_values().collect();

        let rows = self.filter_rows();
        let shown = rows.iter().filter_map(|row| match row.filter() {
            Filter::Category(category) => Some(*category),
            _ => None,
        });
        if !shown.eq(categories.iter().copied()) {
            sidebar.syncing.set(true);
            for row in rows {
                if row.section() == Section::Categories {
                    list.remove(&row);
                }
            }
            for (index, category) in categories.into_iter().enumerate() {
                let row = FilterRow::new(
                    Filter::Category(category),
                    Section::Categories,
                    &category_label(category),
                    category_icon(category),
                );
                // After All and AppHub
                list.insert(&row, index as i32 + 2);
            }
            sidebar.syncing.set(false);
        }

        let filter = self.filter();
        let mut current_shown = false;
        for row in self.filter_rows() {
            let matching = records
                .iter()
                .filter(|(_, record)| self.matches_filter(record, row.filter()));
            let count = matching.count();
            row.imp().count.set_label(&count.to_string());
            // Like categories, an entry shows only while some app matches it.
            let visible = *row.filter() == Filter::All || count > 0;
            row.set_visible(visible);
            current_shown |= visible && *row.filter() == filter;
        }
        if !current_shown {
            sidebar.filter.replace(Filter::All);
        }
        self.sync_filter_selection();
    }

    pub(super) fn matches_filter(&self, record: &InstallationRecord, filter: &Filter) -> bool {
        let verified = record.verified_sha256.is_some();
        match filter {
            Filter::All => true,
            Filter::AppHub => record.apphub.id.is_some(),
            Filter::ManuallyVerified => verified,
            Filter::AutoVerified => !verified && record.updates_from_apphub(),
            Filter::Unverified => !verified && !record.updates_from_apphub(),
            Filter::NotSandboxed => !record.sandbox_enabled(),
            Filter::Extracted => record.mode == InstallMode::Extracted,
            Filter::UpdatesDisabled => {
                let link = record.get_effective_update_link();
                !record.updates_enabled || !record.has_update_source(link.as_deref())
            }
            Filter::PendingUpdates => self.is_pending_update(record),
            Filter::Category(category) => self.main_categories(record).contains(category),
        }
    }

    fn main_categories(&self, record: &InstallationRecord) -> Vec<&'static str> {
        let tracked = record.original_categories.is_some() || record.custom_categories.is_some();
        let main = if tracked || record.desktop_file.is_empty() {
            desktop_entry::main_categories(record.get_effective_categories().as_deref())
        } else {
            // Installed before Categories were tracked: the desktop file holds the bundled value.
            let mut legacy = self.imp().sidebar.legacy_categories.borrow_mut();
            let categories = legacy
                .entry(record.desktop_file.clone())
                .or_insert_with(|| {
                    let entry = DesktopEntry::open(&record.desktop_file);
                    entry.categories.unwrap_or_default()
                });
            desktop_entry::main_categories(Some(categories))
        };
        if main.is_empty() { vec![OTHER] } else { main }
    }

    /// A window with breakpoints may shrink below its content, and the header grows with the
    /// update state. Follow its minimum, and fold the sidebar before it squeezes the content.
    pub(super) fn update_size_limits(&self) {
        let sidebar = &self.imp().sidebar;
        let ui = self.ui();
        let Some(content) = ui.root_page.child() else {
            return;
        };
        let (min_width, ..) = content.measure(gtk::Orientation::Horizontal, -1);
        // Beside the content, the sidebar's header has the window buttons of that side. Without
        // them here the limit stays the same whether the sidebar is shown or not.
        let beside = min_width - start_buttons_width(&content);
        let widths = Some((min_width, beside));
        if sidebar.min_widths.replace(widths) == widths {
            return;
        }
        let (min_height, ..) = content.measure(gtk::Orientation::Vertical, -1);
        self.set_size_request(min_width, min_height);
        let condition = adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            f64::from(beside) + ui.split_view.max_sidebar_width(),
            adw::LengthUnit::Px,
        );
        if let Some(breakpoint) = sidebar.breakpoint.get() {
            breakpoint.set_condition(Some(&condition));
            return;
        }
        // Collapsing hides the sidebar behind the header toggle, unfolding restores the choice.
        let breakpoint = adw::Breakpoint::new(condition);
        breakpoint.connect_apply(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.fold_sidebar(true)
        ));
        breakpoint.connect_unapply(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| window.fold_sidebar(false)
        ));
        self.add_breakpoint(breakpoint.clone());
        let _ = sidebar.breakpoint.set(breakpoint);
    }

    /// Folded, it is an overlay that opens for a moment: only the choice beside the list counts.
    pub(super) fn remember_sidebar(&self, shown: bool) {
        let imp = self.imp();
        if !imp.sidebar.folded.get() && imp.settings.boolean("show-sidebar") != shown {
            let _ = imp.settings.set_boolean("show-sidebar", shown);
        }
    }

    /// Collapsing alone hides or shows the sidebar at once, so slide it with show-sidebar and
    /// change collapsed while it is out of sight.
    fn fold_sidebar(&self, fold: bool) {
        let sidebar = &self.imp().sidebar;
        let split_view = &self.ui().split_view;
        sidebar.folded.set(fold);
        sidebar.fold_waiting.set(false);
        if let Some(tick) = sidebar.fold_tick.take() {
            tick.remove();
        }
        // A narrow launch, or animations off: fold at once.
        if split_view.width() == 0 || !adw::is_animations_enabled(split_view) {
            self.set_collapsed_pinned(fold);
            split_view.set_show_sidebar(!fold && self.imp().settings.boolean("show-sidebar"));
            return;
        }
        // AdwBreakpointBin unmaps its child for a frame on a change, which would skip the slide.
        if split_view.is_mapped() {
            self.slide_sidebar();
        } else {
            sidebar.fold_waiting.set(true);
        }
    }

    pub(super) fn on_split_view_mapped(&self) {
        if self.imp().sidebar.fold_waiting.replace(false) {
            self.slide_sidebar();
        }
    }

    fn slide_sidebar(&self) {
        let split_view = &self.ui().split_view;
        if !self.imp().sidebar.folded.get() {
            self.set_collapsed_pinned(false);
            split_view.set_show_sidebar(self.imp().settings.boolean("show-sidebar"));
            return;
        }
        // Beside the content the slide widens it smoothly. After a big shrink the sidebar slides
        // out over the content instead.
        if !self.sidebar_fits() {
            self.set_collapsed_pinned(true);
            split_view.set_show_sidebar(false);
            return;
        }
        split_view.set_show_sidebar(false);
        let tick = split_view.add_tick_callback(glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move |split_view, _| {
                // Collapse once it is out, when the window outruns the slide, or when it is
                // shown again (F9): then it stays, as an overlay.
                let sliding = split_view.progress() > 0.001;
                if sliding && !split_view.shows_sidebar() && window.sidebar_fits() {
                    return glib::ControlFlow::Continue;
                }
                window.imp().sidebar.fold_tick.take();
                window.set_collapsed_pinned(true);
                glib::ControlFlow::Break
            }
        ));
        self.imp().sidebar.fold_tick.replace(Some(tick));
    }

    /// Uncollapsed, the split view must fit the window, and the sliding sidebar keeps its full
    /// width, which must fit beside the content.
    fn sidebar_fits(&self) -> bool {
        let split_view = &self.ui().split_view;
        let min_width = |widget: Option<gtk::Widget>| {
            widget.map_or(0, |widget| {
                widget.measure(gtk::Orientation::Horizontal, -1).0
            })
        };
        let view = min_width(Some(split_view.clone().upcast()));
        let beside = min_width(split_view.content()) + min_width(split_view.sidebar());
        split_view
            .ancestor(adw::BreakpointBin::static_type())
            .is_none_or(|bin| bin.width() >= view.max(beside))
    }

    /// pin-sidebar keeps show-sidebar as it is while collapsed changes.
    fn set_collapsed_pinned(&self, collapsed: bool) {
        let split_view = &self.ui().split_view;
        split_view.set_pin_sidebar(true);
        split_view.set_collapsed(collapsed);
        split_view.set_pin_sidebar(false);
    }
}

/// The window buttons at the start of a header bar, with the gap after them.
fn start_buttons_width(widget: &gtk::Widget) -> i32 {
    const GAP: i32 = 6;
    if let Some(buttons) = widget.downcast_ref::<gtk::WindowControls>() {
        let shown = buttons.side() == gtk::PackType::Start && !buttons.is_empty();
        let (width, ..) = buttons.measure(gtk::Orientation::Horizontal, -1);
        return if shown { width + GAP } else { 0 };
    }
    let mut total = 0;
    let mut child = widget.first_child();
    while let Some(current) = child {
        total += start_buttons_width(&current);
        child = current.next_sibling();
    }
    total
}

fn category_key(category: &str) -> glib::CollationKey {
    glib::CollationKey::from(category_label(category))
}
