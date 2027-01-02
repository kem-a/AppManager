//! Icons, labels, launchers and small widgets used by several windows.

use std::cell::RefCell;
use std::collections::HashMap;

use adw::prelude::*;
use app_manager_core::error::Result;
use app_manager_core::i18n::gettext;
use app_manager_core::installation_record::InstallationRecord;
use app_manager_core::{app_image_assets, debug, file_utils, spawn, util, warning};
use gtk::{gdk, gdk_pixbuf, gio, glib, pango};

/// Adwaita icon name, Breeze symbolic name. Breeze lacks the first ones, so GTK draws its red
/// image-missing or a full-color icon. Adwaita first keeps GNOME as it is.
const ICON_FALLBACKS: [(&str, &str); 13] = [
    (
        "preferences-system-notifications-symbolic",
        "notifications-symbolic",
    ),
    (
        "auth-smartcard-symbolic",
        "drive-removable-media-usb-pendrive-symbolic",
    ),
    ("bluetooth-active-symbolic", "network-bluetooth-symbolic"),
    ("screen-shared-symbolic", "select-rectangular-symbolic"),
    ("display-projector-symbolic", "view-presentation-symbolic"),
    ("web-browser-symbolic", "internet-web-browser-symbolic"),
    (
        "preferences-desktop-appearance-symbolic",
        "preferences-desktop-theme-global-symbolic",
    ),
    ("system-software-install-symbolic", "install-symbolic"),
    (
        "application-certificate-symbolic",
        "view-certificate-import-symbolic",
    ),
    ("x-office-document-symbolic", "applications-office-symbolic"),
    ("video-display-symbolic", "monitor-symbolic"),
    ("input-gaming-symbolic", "applications-games-symbolic"),
    ("image-x-generic-symbolic", "view-preview-symbolic"),
];

const FALLBACK_APP_ICON: &str = "application-x-executable";

thread_local! {
    // Saves reading an icon from disk on every refresh of the list.
    static TEXTURES: RefCell<HashMap<String, gdk::Texture>> = RefCell::default();
}

pub fn symbolic_image(name: &str) -> gtk::Image {
    match ICON_FALLBACKS.iter().find(|(adwaita, _)| *adwaita == name) {
        Some((adwaita, breeze)) => {
            gtk::Image::from_gicon(&gio::ThemedIcon::from_names(&[adwaita, breeze]))
        }
        None => gtk::Image::from_icon_name(name),
    }
}

/// Not css_classes () in a builder: that replaces the classes a widget gives itself, such as
/// "image-button".
pub trait WithClasses {
    fn with_classes<const N: usize>(self, classes: [&str; N]) -> Self;
}

impl<W: IsA<gtk::Widget>> WithClasses for W {
    fn with_classes<const N: usize>(self, classes: [&str; N]) -> Self {
        for class in classes {
            self.add_css_class(class);
        }
        self
    }
}

/// A flat icon button, centered as row suffixes need it.
pub fn flat_button(icon: &str, tooltip: &str) -> gtk::Button {
    gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .build()
        .with_classes(["flat"])
}

/// `image`, with the tooltip also as its accessible name.
fn labelled(image: &gtk::Image, label: &str) {
    image.set_tooltip_text(Some(label));
    image.update_property(&[gtk::accessible::Property::Label(label)]);
}

pub fn sandbox_indicator() -> gtk::Image {
    let image = gtk::Image::builder()
        .icon_name("security-high-symbolic")
        .pixel_size(16)
        .valign(gtk::Align::Center)
        .css_classes(["sandbox-indicator"])
        .build();
    labelled(&image, &gettext("Sandboxed"));
    image
}

/// Checkmark for the bottom-right corner of an app icon: gold once the user verified its
/// SHA256, blue while an AppHub app updates from the catalog's project, else none.
pub fn app_badge(record: &InstallationRecord, pixel_size: i32) -> Option<gtk::Image> {
    let verified = record.verified_sha256.is_some();
    if !verified && !record.updates_from_apphub() {
        return None;
    }
    let (icon, label) = if verified {
        ("verify-gold", gettext("SHA256 Verified"))
    } else {
        ("verify-ok-symbolic", gettext("From AppHub"))
    };
    let image = gtk::Image::builder()
        .icon_name(icon)
        .pixel_size(pixel_size)
        .halign(gtk::Align::End)
        .valign(gtk::Align::End)
        .css_classes(["accent-badge"])
        .build();
    labelled(&image, &label);
    Some(image)
}

/// Runs `action` on Esc, from idle: destroying the window inside its own controller crashes
/// GTK.
pub fn on_escape(
    window: &(impl IsA<gtk::Window> + IsA<gtk::Widget>),
    action: impl Fn(&gtk::Window) + 'static,
) {
    let action = std::rc::Rc::new(action);
    let trigger = gtk::KeyvalTrigger::new(gdk::Key::Escape, gdk::ModifierType::empty());
    let callback = gtk::CallbackAction::new(move |widget, _| {
        if let Some(window) = widget.downcast_ref::<gtk::Window>().cloned() {
            let action = action.clone();
            glib::idle_add_local_once(move || action(&window));
        }
        glib::Propagation::Stop
    });
    let shortcuts = gtk::ShortcutController::new();
    shortcuts.add_shortcut(gtk::Shortcut::new(Some(trigger), Some(callback)));
    window.upcast_ref::<gtk::Widget>().add_controller(shortcuts);
}

/// Esc closes the window through close (), so close_request guards still run.
pub fn close_on_escape(window: &(impl IsA<gtk::Window> + IsA<gtk::Widget>)) {
    on_escape(window, |window| window.close());
}

/// Blocking: extracts from the AppImage.
pub fn load_icon_from_appimage(path: &str) -> Option<gdk::Texture> {
    app_image_assets::with_temp_dir("appmgr-icon-", |folder| {
        load_icon_texture(&app_image_assets::extract_icon(path, folder)?)
    })
    .inspect_err(|e| warning!("Icon extraction error: {e}"))
    .ok()
}

/// A texture made from an SVG file has its often tiny intrinsic size and looks blurry when
/// scaled up, so SVGs are drawn large. Raster icons keep their own resolution.
fn load_icon_texture(path: &str) -> Result<gdk::Texture> {
    if file_utils::detect_image_extension(path) != ".svg" {
        return Ok(gdk::Texture::from_filename(path)?);
    }
    let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_size(path, 512, 512)?;
    let format = if pixbuf.has_alpha() {
        gdk::MemoryFormat::R8g8b8a8
    } else {
        gdk::MemoryFormat::R8g8b8
    };
    let stride = pixbuf.rowstride() as usize;
    let texture = gdk::MemoryTexture::new(
        pixbuf.width(),
        pixbuf.height(),
        format,
        &pixbuf.read_pixel_bytes(),
        stride,
    );
    Ok(texture.upcast())
}

/// An installed app's icon: from the theme when it knows the name, else from the file.
pub fn load_app_icon(path: &str, pixel_size: i32) -> Option<gtk::Image> {
    let basename = util::basename(path);
    let name = match basename.rsplit_once('.') {
        Some((name, _)) if !name.is_empty() => name,
        _ => &basename,
    };
    let themed = gdk::Display::default()
        .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(name));
    let image = if themed {
        gtk::Image::from_icon_name(name)
    } else {
        gtk::Image::from_paintable(Some(&cached_texture(path)?))
    };
    image.set_pixel_size(pixel_size);
    Some(image)
}

fn cached_texture(path: &str) -> Option<gdk::Texture> {
    if let Some(texture) = TEXTURES.with_borrow(|cache| cache.get(path).cloned()) {
        return Some(texture);
    }
    if !util::exists(path) {
        debug!("Icon file does not exist: {path}");
        return None;
    }
    let texture = gdk::Texture::from_filename(path)
        .inspect_err(|e| warning!("Failed to load icon from file {path}: {e}"))
        .ok()?;
    TEXTURES.with_borrow_mut(|cache| cache.insert(path.to_owned(), texture.clone()));
    Some(texture)
}

/// The icon file of a record, also when it only moved to another data folder.
pub fn load_record_icon(record: &InstallationRecord) -> Option<gdk::Texture> {
    let path = util::non_blank(record.icon_path.as_deref())?;
    let flat = util::build_filename(&[&util::user_data_dir(), "icons", &util::basename(path)]);
    let path = [path, flat.as_str()]
        .into_iter()
        .find(|path| util::exists(path))?;
    gdk::Texture::from_filename(path)
        .inspect_err(|e| warning!("Failed to load record icon: {e}"))
        .ok()
}

/// An image of the texture, or the generic app icon.
pub fn app_image(texture: Option<&impl IsA<gdk::Paintable>>, pixel_size: i32) -> gtk::Image {
    let image = gtk::Image::builder()
        .pixel_size(pixel_size)
        .halign(gtk::Align::Center)
        .build();
    match texture {
        Some(texture) => image.set_paintable(Some(texture)),
        None => image.set_icon_name(Some(FALLBACK_APP_ICON)),
    }
    image
}

/// Decimal units as in Files, so an app shows its real file size.
pub fn format_size(bytes: i64) -> String {
    match u64::try_from(bytes) {
        Ok(bytes) if bytes > 0 => glib::format_size(bytes).to_string(),
        _ => "0 B".into(),
    }
}

pub fn open_folder(path: &str, parent: Option<&gtk::Window>) {
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
    let path = path.to_owned();
    launcher.launch(parent, gio::Cancellable::NONE, move |result| {
        if let Err(e) = result {
            warning!("Failed to open folder {path}: {e}");
        }
    });
}

pub fn reveal_file(path: &str, parent: &gtk::Window) {
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
    let path = path.to_owned();
    let window = parent.clone();
    launcher.open_containing_folder(Some(parent), gio::Cancellable::NONE, move |result| {
        if let Err(e) = result {
            warning!("Failed to reveal file {path}: {e}");
            open_folder(&util::dirname(&path), Some(&window));
        }
    });
}

/// The command that opens a terminal at `dir`, None without a known terminal. Each one needs
/// its own option: the working directory alone fails for terminals that hand the request to a
/// running instance.
fn terminal_command(dir: &str) -> Option<Vec<String>> {
    // Those without one open in the working directory.
    let terminals: [(&str, &[&str]); 12] = [
        ("xdg-terminal-exec", &[]),
        ("ptyxis", &["--new-window", "--working-directory={}"]),
        ("kgx", &["--working-directory={}"]),
        ("gnome-terminal", &["--working-directory={}"]),
        ("konsole", &["--workdir", "{}"]),
        ("xfce4-terminal", &["--working-directory={}"]),
        ("tilix", &["--working-directory={}"]),
        ("alacritty", &["--working-directory", "{}"]),
        ("kitty", &["--directory", "{}"]),
        ("foot", &["--working-directory={}"]),
        ("wezterm", &["start", "--cwd", "{}"]),
        ("xterm", &[]),
    ];
    terminals.iter().find_map(|(name, arguments)| {
        let mut command = vec![util::find_program(name)?];
        command.extend(arguments.iter().map(|argument| argument.replace("{}", dir)));
        Some(command)
    })
}

pub fn terminal_available() -> bool {
    terminal_command("").is_some()
}

pub fn open_terminal(dir: &str) {
    let Some(command) = terminal_command(dir) else {
        warning!("No terminal emulator found to open {dir}");
        return;
    };
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    if let Err(e) = spawn::spawn_in(dir, &command) {
        warning!("Failed to launch terminal: {e}");
    }
}

pub fn open_url(url: &str) {
    if let Err(e) = gio::AppInfo::launch_default_for_uri(url, gio::AppLaunchContext::NONE) {
        warning!("Failed to open URL {url}: {e}");
    }
}

/// A row whose texts are no markup, such as names and paths.
pub fn plain_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder().use_markup(false).build();
    // Not in the builder: it notifies about the title before the markup is off.
    row.set_title(title);
    row.set_subtitle(subtitle);
    row
}

/// Starts an installed app through its desktop file. Whether it was started.
pub fn launch_desktop_file(path: &str) -> bool {
    if util::non_blank(Some(path)).is_none() {
        return false;
    }
    let Some(app) = gio_unix::DesktopAppInfo::from_filename(path) else {
        return false;
    };
    app.launch(&[], gio::AppLaunchContext::NONE)
        .inspect_err(|e| warning!("Launch error: {e}"))
        .is_ok()
}

/// Centered text that wraps, as the dialogs show it.
pub fn wrapped_label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .halign(gtk::Align::Center)
        .justify(gtk::Justification::Center)
        .build()
}

/// The same in bold.
pub fn bold_label(text: &str) -> gtk::Label {
    let label = wrapped_label("");
    label.set_markup(&format!("<b>{}</b>", glib::markup_escape_text(text)));
    label
}

/// The same, less prominent.
pub fn dim_label(text: &str) -> gtk::Label {
    let label = wrapped_label(text);
    label.add_css_class("dim-label");
    label
}
