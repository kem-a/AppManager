//! Plasma only: KWin draws the title bars of AppManager's windows and dialogs
//! (docs/kde-look.md, Phase 2). kwin_decoration makes the request, because libadwaita windows
//! always draw their own. Dialogs are shown as separate windows, because KWin cannot
//! frame a sheet inside a window.

use adw::prelude::*;
use gtk::glib::translate::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::ffi::c_uint;

use super::kwin_decoration;
use crate::windows::app_image_info_window::AppImageInfoWindow;
use crate::windows::dialog_window::DialogWindow;
use crate::windows::drop_window::DropWindow;

// Set on header bars whose title this module hid
const HID_TITLE: &str = "kwin-hid-title";

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static DIALOG_PARENT: RefCell<Option<gtk::Window>> = const { RefCell::new(None) };
}

/// Call before the first window: frames cannot be taken off open windows.
pub fn enable() {
    if super::plasma_look::on_plasma() {
        ACTIVE.set(init());
    }
}

fn init() -> bool {
    let Some(display) = gdk::Display::default() else {
        return false;
    };
    if !kwin_decoration::init(&display, on_mode) {
        return false;
    }
    // Windows are listed as they are created, before they are shown
    gtk::Window::toplevels().connect_items_changed(|list, position, _, added| {
        for i in position..position + added {
            if let Some(window) = list.item(i).and_downcast::<gtk::Window>() {
                watch(&window);
            }
        }
    });
    add_map_hook();
    true
}

/// Use instead of dialog.present (parent). On Plasma the dialog gets no parent, so libadwaita
/// shows it as its own window, which on_realize makes transient for and modal to the parent's
/// window.
pub fn present_dialog(dialog: &impl IsA<adw::Dialog>, parent: Option<&impl IsA<gtk::Widget>>) {
    let Some(parent) = parent.filter(|_| ACTIVE.get()) else {
        dialog.present(parent);
        return;
    };
    DIALOG_PARENT.set(parent.root().and_downcast::<gtk::Window>());
    dialog.present(None::<&gtk::Widget>);
    DIALOG_PARENT.set(None);
}

/// Presents the alert and waits for the chosen response.
pub async fn choose(
    dialog: &adw::AlertDialog,
    parent: Option<&impl IsA<gtk::Widget>>,
) -> glib::GString {
    let response = gio::GioFuture::new(dialog, |dialog, _, response| {
        let response = Cell::new(Some(response));
        dialog.connect_response(None, move |_, chosen| {
            if let Some(response) = response.take() {
                response.resolve(chosen.into());
            }
        });
    });
    present_dialog(dialog, parent);
    response.await
}

fn watch(window: &gtk::Window) {
    // It hides its window buttons on purpose, and its download and install flows do not
    // expect a close from a KWin frame.
    if window.is::<DialogWindow>() {
        return;
    }
    // KWin shows maximize on every resizable window, GNOME hides it on modal ones. These two
    // have no use for it, so they keep their size.
    if window.is::<DropWindow>() || window.is::<AppImageInfoWindow>() {
        window.set_resizable(false);
    }
    window.connect_realize(on_realize);
    window.connect_map(kwin_decoration::request);
    window.connect_title_notify(|window| {
        update_header_bars(window.upcast_ref(), window.has_css_class("kwin-frame"));
    });
}

fn on_realize(window: &gtk::Window) {
    let Some(parent) = DIALOG_PARENT.with_borrow(Clone::clone) else {
        return;
    };
    if !window.has_css_class("dialog-window") {
        return;
    }
    window.set_transient_for(Some(&parent));
    window.set_modal(true);
    // libadwaita titles an alert with its heading, which the alert shows too
    if window
        .child()
        .is_some_and(|child| child.is::<adw::AlertDialog>())
    {
        let mut top = parent;
        while let Some(next) = top.transient_for() {
            top = next;
        }
        window.set_title(top.title().as_deref());
    }
}

fn on_mode(window: &gtk::Window, kwin_draws: bool) {
    // KWin also hides its bar on maximized windows (BorderlessMaximizedWindows).
    // The window buttons are then in a panel applet, so a framed window stays
    // as it is.
    if !kwin_draws {
        return;
    }
    // Undecorated drops GTK's 12px resize margin, which would lie over KWin's bar
    window.set_decorated(false);
    window.add_css_class("kwin-frame");
    update_header_bars(window.upcast_ref(), true);
}

// Header bars shown after KWin answered, such as pushed pages
fn add_map_hook() {
    let widget_type = gtk::Widget::static_type().into_glib();
    // SAFETY: plain GObject calls. The class is loaded first, because at
    // startup no widget may exist yet to register the signal.
    unsafe {
        glib::gobject_ffi::g_type_class_ref(widget_type);
        let signal = glib::gobject_ffi::g_signal_lookup(c"map".as_ptr(), widget_type);
        glib::gobject_ffi::g_signal_add_emission_hook(
            signal,
            0,
            Some(on_widget_map),
            std::ptr::null_mut(),
            None,
        );
    }
}

unsafe extern "C" fn on_widget_map(
    _hint: *mut glib::gobject_ffi::GSignalInvocationHint,
    _n_values: c_uint,
    values: *const glib::gobject_ffi::GValue,
    _data: glib::ffi::gpointer,
) -> glib::ffi::gboolean {
    // SAFETY: the first value is the widget being mapped
    let value = unsafe { &*(values as *const glib::Value) };
    if let Some(bar) = value
        .get::<gtk::Widget>()
        .ok()
        .and_downcast::<adw::HeaderBar>()
    {
        let framed = bar
            .root()
            .is_some_and(|root| root.has_css_class("kwin-frame"));
        update_header_bar(&bar, framed);
    }
    glib::ffi::GTRUE
}

fn update_header_bars(widget: &gtk::Widget, framed: bool) {
    if let Some(bar) = widget.downcast_ref::<adw::HeaderBar>() {
        update_header_bar(bar, framed);
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        update_header_bars(&widget, framed);
        child = widget.next_sibling();
    }
}

// While KWin draws its bar, a header bar shows neither window buttons nor the
// title KWin's bar already shows
fn update_header_bar(bar: &adw::HeaderBar, framed: bool) {
    bar.set_decoration_layout(framed.then_some(":"));
    let caption = bar
        .root()
        .and_downcast::<gtk::Window>()
        .filter(|_| framed)
        .and_then(|window| window.title());
    let repeats = caption.is_some() && bar.title_widget().is_none() && header_title(bar) == caption;
    // SAFETY: HID_TITLE only ever holds a bool
    unsafe {
        if repeats && bar.shows_title() {
            bar.set_show_title(false);
            bar.set_data(HID_TITLE, true);
        } else if !repeats && bar.steal_data::<bool>(HID_TITLE).is_some() {
            bar.set_show_title(true);
        }
    }
    // A title widget can hold more than the title (Preferences: search)
    if let Some(title_widget) = bar.title_widget() {
        fade_window_titles(&title_widget, caption.as_deref());
    }
}

fn fade_window_titles(widget: &gtk::Widget, caption: Option<&str>) {
    if let Some(title) = widget.downcast_ref::<adw::WindowTitle>() {
        let repeats = caption.is_some_and(|c| title.title() == c && title.subtitle().is_empty());
        title.set_opacity(if repeats { 0.0 } else { 1.0 });
    }
    let mut child = widget.first_child();
    while let Some(widget) = child {
        fade_window_titles(&widget, caption);
        child = widget.next_sibling();
    }
}

// The title libadwaita shows in a header bar without a title widget
fn header_title(bar: &adw::HeaderBar) -> Option<glib::GString> {
    if let Some(page) = bar
        .ancestor(adw::NavigationPage::static_type())
        .and_downcast::<adw::NavigationPage>()
    {
        return Some(page.title());
    }
    if let Some(dialog) = bar
        .ancestor(adw::Dialog::static_type())
        .and_downcast::<adw::Dialog>()
    {
        return Some(dialog.title());
    }
    bar.root()
        .and_downcast::<gtk::Window>()
        .and_then(|window| window.title())
}
