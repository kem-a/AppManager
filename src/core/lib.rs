//! AppManager without its windows: installs, updates and sandboxes AppImages.

pub mod app_autostart;
pub mod app_constants;
pub mod app_image_assets;
pub mod app_image_metadata;
pub mod app_paths;
pub mod apphub_metainfo;
pub mod apphub_policy;
pub mod apphub_submission;
pub mod appimg_link;
pub mod appstream_identity;
pub mod background_update_service;
pub mod crypto;
pub mod custom_values_store;
pub mod desktop_entry;
pub mod directory_monitor;
pub mod error;
pub mod file_utils;
pub mod flathub_permissions;
pub mod fuse_support;
pub mod github_client;
pub mod hidden_folders;
pub mod http;
pub mod i18n;
pub mod installation_record;
pub mod installation_registry;
pub mod installer;
pub mod json;
pub mod keyfile;
pub mod log;
pub mod markup;
pub mod path_migration_service;
pub mod sandbox_bwrap;
pub mod sandbox_config;
pub mod sandbox_dbus_proxy;
pub mod sandbox_identity;
pub mod sandbox_launcher;
pub mod sandbox_manifest;
pub mod sandbox_mount;
pub mod sandbox_portal;
pub mod sandbox_runtime_dir;
pub mod sandbox_settings;
pub mod sandbox_suspend_guard;
pub mod sandbox_wayland;
#[cfg(have_libseccomp)]
pub mod seccomp_filter;
/// Built without libseccomp: no filter.
#[cfg(not(have_libseccomp))]
pub mod seccomp_filter {
    pub fn build_fd(_bluetooth: bool, _devel: bool, _userns: bool) -> i32 {
        -1
    }
}
pub mod signal;
pub mod spawn;
pub mod staged_updates;
pub mod startup_notification;
pub mod tls_session;
pub mod token_store;
pub mod update_log;
pub mod update_sources;
pub mod updater;
pub mod util;
pub mod version_utils;
pub mod wayland;

// Used by the logging macros.
pub use glib;
