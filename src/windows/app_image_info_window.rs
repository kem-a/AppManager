//! Get Info: name, icon and grouped properties of an AppImage, after the appimageinfo tool.

use std::cell::RefCell;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::app_image_assets::{self, AppImageFormat};
use app_manager_core::app_image_metadata::AppImageMetadata;
use app_manager_core::i18n::{gettext, i18n_f};
use app_manager_core::util;
use gtk::{gdk, glib};

use crate::utils::ui_utils;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct AppImageInfoWindow {
        pub toasts: adw::ToastOverlay,
        pub copied_toast: RefCell<Option<adw::Toast>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AppImageInfoWindow {
        const NAME: &'static str = "AppManagerAppImageInfoWindow";
        type Type = super::AppImageInfoWindow;
        type ParentType = adw::Window;
    }

    impl ObjectImpl for AppImageInfoWindow {}
    impl WidgetImpl for AppImageInfoWindow {}
    impl WindowImpl for AppImageInfoWindow {}
    impl AdwWindowImpl for AppImageInfoWindow {}
}

glib::wrapper! {
    pub struct AppImageInfoWindow(ObjectSubclass<imp::AppImageInfoWindow>)
        @extends adw::Window, gtk::Window, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

/// What the callers know about the AppImage.
pub struct AppImageInfo {
    pub metadata: AppImageMetadata,
    pub name: String,
    pub version: Option<String>,
    pub app_id: Option<String>,
    pub icon: Option<gdk::Paintable>,
    /// Where the AppImage came from: a folder, the download URL or "AppHub".
    pub location: String,
    /// Where it is published (project or site), None when unknown.
    pub origin: Option<String>,
}

fn group(title: &str) -> adw::PreferencesGroup {
    adw::PreferencesGroup::builder().title(title).build()
}

fn property_row(title: &str, value: &str) -> adw::ActionRow {
    // The query of a URL has '&'.
    let row = ui_utils::plain_row(title, value);
    row.set_subtitle_selectable(true);
    row.add_css_class("property");
    row
}

impl AppImageInfoWindow {
    pub fn new(parent: &impl IsA<gtk::Window>, info: &AppImageInfo) -> Self {
        let window: Self = glib::Object::builder()
            .property("application", parent.application())
            .property("transient-for", parent)
            .property("modal", true)
            .property("title", gettext("AppImage Info"))
            .property("default-width", 400)
            .property("default-height", 640)
            .property("destroy-with-parent", true)
            .build();
        window.build_ui(info);
        ui_utils::close_on_escape(&window);
        window
    }

    fn build_ui(&self, info: &AppImageInfo) {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let clamp = adw::Clamp::builder()
            .maximum_size(340)
            .margin_top(12)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .child(&content)
            .build();
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();
        let view = adw::ToolbarView::builder().content(&scrolled).build();
        view.add_top_bar(&adw::HeaderBar::new());
        let toasts = &self.imp().toasts;
        toasts.set_child(Some(&view));
        self.set_content(Some(toasts));

        let icon = ui_utils::app_image(info.icon.as_ref(), 96);
        icon.set_margin_top(12);
        content.append(&icon);
        let name = gtk::Label::builder()
            .label(&info.name)
            .css_classes(["title-1"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .halign(gtk::Align::Center)
            .build();
        content.append(&name);
        if let Some(version) = util::non_blank(info.version.as_deref()) {
            let version = gtk::Label::builder()
                .label(i18n_f("Version %s", &[version]))
                .css_classes(["dim-label"])
                .build();
            content.append(&version);
        }

        let metadata = &info.metadata;
        let unknown = gettext("Unknown");
        let general = group(&gettext("General"));
        general.set_margin_top(12);
        if let Some(app_id) = &info.app_id {
            general.add(&self.copy_row(&gettext("App ID"), app_id));
        }
        let size = std::fs::metadata(&metadata.path).map_or(0, |file| file.len() as i64);
        let format = match app_image_assets::detect_format(&metadata.path) {
            Some(AppImageFormat::Squashfs) => "SquashFS",
            Some(AppImageFormat::Dwarfs) => "DwarFS",
            None => &unknown,
        };
        for (title, value) in [
            (gettext("File"), util::basename(&metadata.path).as_str()),
            (gettext("Location"), &info.location),
            (gettext("Origin"), info.origin.as_ref().unwrap_or(&unknown)),
            (gettext("Size"), &ui_utils::format_size(size)),
            (gettext("Type"), format),
            (
                gettext("Architecture"),
                metadata.architecture.unwrap_or(&unknown),
            ),
        ] {
            general.add(&property_row(&title, value));
        }
        content.append(&general);

        if let Some(filesystem) = filesystem_group(&metadata.path) {
            content.append(&filesystem);
        }

        let integrity = group(&gettext("Integrity"));
        integrity.add(&self.copy_row(&gettext("SHA-256"), &metadata.checksum));
        content.append(&integrity);

        let updates = group(&gettext("Updates"));
        match util::non_blank(metadata.update_info.as_deref()) {
            Some(update_info) => {
                let (kind, link) = match update_info.split_once('|') {
                    Some((kind, link)) => (kind, Some(link)),
                    None => (update_info, None),
                };
                updates.add(&property_row(&gettext("Update Type"), kind));
                if let Some(link) = link {
                    updates.add(&property_row(&gettext("Update Link"), link));
                }
            }
            None => {
                let missing = gettext("Not available");
                updates.add(&property_row(&gettext("Update Info"), &missing));
            }
        }
        content.append(&updates);
    }

    fn copy_row(&self, title: &str, value: &str) -> adw::ActionRow {
        let row = property_row(title, value);
        let button = ui_utils::flat_button("edit-copy-symbolic", &gettext("Copy"));
        let value = value.to_owned();
        let copied = gettext("Copied to clipboard");
        button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                window.clipboard().set_text(&value);
                // The overlay queues toasts: repeated copies would line up the same one.
                let toast = adw::Toast::new(&copied);
                let previous = window.imp().copied_toast.replace(Some(toast.clone()));
                if let Some(previous) = previous {
                    previous.dismiss();
                }
                window.imp().toasts.add_toast(toast);
            }
        ));
        row.add_suffix(&button);
        row
    }
}

/// What unsquashfs tells about the payload. None for DwarFS.
fn filesystem_group(path: &str) -> Option<adw::PreferencesGroup> {
    let stat = app_image_assets::read_squashfs_stat(path)?;
    let group = group(&gettext("Filesystem"));
    let mut found = false;
    for line in stat.lines().map(util::strip) {
        for key in [
            "Compression",
            "Block size",
            "Filesystem size",
            "Number of inodes",
            "Number of fragments",
        ] {
            let Some(value) = line.strip_prefix(key).map(util::strip) else {
                continue;
            };
            if !value.is_empty() {
                let size = (key == "Filesystem size").then(|| filesystem_size(value));
                group.add(&property_row(key, size.as_deref().unwrap_or(value)));
                found = true;
            }
            break;
        }
    }
    found.then_some(group)
}

/// unsquashfs prints "N bytes (N Kbytes / N Mbytes)"; one readable unit is enough.
fn filesystem_size(value: &str) -> String {
    match util::parse_int64(value.split(' ').next().unwrap_or(value)) {
        bytes if bytes > 0 => ui_utils::format_size(bytes),
        _ => value.to_owned(),
    }
}
