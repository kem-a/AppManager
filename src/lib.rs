//! The application and its windows.

mod application;
pub mod utils;
pub mod windows;

use gtk::prelude::*;

/// The style sheets and icons. Call before the first window.
pub fn register_resources() {
    gtk::gio::resources_register_include!("app-manager.gresource").expect("built by build.rs");
}

pub fn run() -> i32 {
    register_resources();
    i32::from(application::Application::new().run().get())
}
