//! The small prompt of the quick install: a title, a body and a column of buttons.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::glib;

use crate::application::Application;
use crate::utils::ui_utils;

/// Responses that leave a prompt without acting. Esc presses the one present.
const CANCEL_RESPONSES: [&str; 5] = ["cancel", "stop", "done", "dismiss", "close"];

type OptionHandler = Rc<dyn Fn(&str)>;

struct Parts {
    title: gtk::Label,
    title_box: gtk::Box,
    body: gtk::Box,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct DialogWindow {
        pub(super) parts: OnceCell<Parts>,
        /// The buttons, in the body once there is one.
        pub(super) actions: RefCell<Option<gtk::Box>>,
        pub(super) cancel_button: RefCell<Option<gtk::Button>>,
        pub(super) option_handlers: RefCell<Vec<OptionHandler>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DialogWindow {
        const NAME: &'static str = "AppManagerDialogWindow";
        type Type = super::DialogWindow;
        type ParentType = adw::Window;
    }

    impl ObjectImpl for DialogWindow {}
    impl WidgetImpl for DialogWindow {}
    impl WindowImpl for DialogWindow {}
    impl AdwWindowImpl for DialogWindow {}
}

glib::wrapper! {
    pub struct DialogWindow(ObjectSubclass<imp::DialogWindow>)
        @extends adw::Window, gtk::Window, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl DialogWindow {
    pub fn new(app: &Application, parent: Option<&gtk::Window>, title: &str) -> Self {
        let window: Self = glib::Object::builder()
            .property("application", app)
            .property("modal", parent.is_some())
            .property("resizable", false)
            .property("destroy-with-parent", parent.is_some())
            .property("transient-for", parent)
            .property("width-request", 220)
            .property("default-width", 280)
            .property("title", title)
            .build();

        let label = gtk::Label::builder()
            .label(title)
            .css_classes(["title-4"])
            .build();
        let title_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        title_box.append(&label);
        let header = adw::HeaderBar::builder()
            .show_end_title_buttons(false)
            .show_start_title_buttons(false)
            .margin_top(20)
            .title_widget(&title_box)
            .build();
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .hexpand(true)
            .build();
        let clamp = adw::Clamp::builder()
            .margin_top(20)
            .margin_bottom(20)
            .margin_start(20)
            .margin_end(20)
            .maximum_size(280)
            .tightening_threshold(220)
            .child(&body)
            .build();
        let view = adw::ToolbarView::builder().content(&clamp).build();
        view.add_top_bar(&header);
        window.set_content(Some(&view));
        let _ = window.imp().parts.set(Parts {
            title: label,
            title_box,
            body,
        });

        ui_utils::on_escape(&window, |window| {
            let dialog = window.downcast_ref::<Self>();
            let button = dialog.and_then(|dialog| dialog.imp().cancel_button.borrow().clone());
            match button.filter(gtk::Button::is_sensitive) {
                Some(button) => button.emit_clicked(),
                None => window.close(),
            }
        });
        window
    }

    fn parts(&self) -> &Parts {
        self.imp().parts.get().expect("set in new")
    }

    pub fn append_body(&self, widget: &impl IsA<gtk::Widget>) {
        self.parts().body.append(widget);
    }

    /// Shown before the title, such as the sandbox shield. reset () removes it.
    pub fn set_title_prefix(&self, prefix: &impl IsA<gtk::Widget>) {
        self.parts().title_box.prepend(prefix);
    }

    /// Makes room for the next step of a flow: a new title, no body and no buttons.
    pub fn reset(&self, title: &str) {
        let parts = self.parts();
        self.set_title(Some(title));
        parts.title.set_text(title);
        while let Some(prefix) = parts.title.prev_sibling() {
            parts.title_box.remove(&prefix);
        }
        self.imp().actions.take();
        self.imp().cancel_button.take();
        self.set_default_widget(None::<&gtk::Widget>);
        while let Some(child) = parts.body.first_child() {
            parts.body.remove(&child);
        }
    }

    /// Called with the id of the button that was clicked, before the window closes.
    pub fn connect_option_selected(&self, handler: impl Fn(&str) + 'static) {
        let handlers = &self.imp().option_handlers;
        handlers.borrow_mut().push(Rc::new(handler));
    }

    /// Adds a button. The default one is highlighted, focused and activated by Return.
    pub fn add_option(&self, id: &'static str, label: &str, is_default: bool) -> gtk::Button {
        self.add_button(id, label, is_default, true)
    }

    /// Adds a button that leaves the dialog open.
    pub fn add_open_option(&self, id: &'static str, label: &str) -> gtk::Button {
        self.add_button(id, label, false, false)
    }

    fn add_button(
        &self,
        id: &'static str,
        label: &str,
        is_default: bool,
        close: bool,
    ) -> gtk::Button {
        let imp = self.imp();
        let actions = imp.actions.borrow_mut().take().unwrap_or_else(|| {
            let actions = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(12)
                .hexpand(true)
                .build();
            self.append_body(&actions);
            actions
        });
        let button = gtk::Button::builder()
            .label(label)
            .hexpand(true)
            .height_request(40)
            .build();
        actions.append(&button);
        imp.actions.replace(Some(actions));
        if is_default {
            button.add_css_class("suggested-action");
            self.set_default_widget(Some(&button));
            GtkWindowExt::set_focus(self, Some(&button));
        }
        if CANCEL_RESPONSES.contains(&id) {
            imp.cancel_button.replace(Some(button.clone()));
        }
        button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                let handlers = window.imp().option_handlers.borrow().clone();
                for handler in handlers {
                    handler(id);
                }
                if close {
                    window.close();
                }
            }
        ));
        button
    }
}
