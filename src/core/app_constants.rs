pub const APPLICATION_ID: &str = "com.github.AppManager";
pub const APPLICATION_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REGISTRY_FILENAME: &str = "installations.json";
pub const UPDATES_LOG_FILENAME: &str = "updates.log";
pub const STAGED_UPDATES_FILENAME: &str = "staged-updates.json";
pub const CUSTOM_VALUES_FILENAME: &str = "custom.json";
pub const DATA_DIRNAME: &str = "app-manager";
pub const APPLICATIONS_DIRNAME: &str = "Applications";
pub const EXTRACTED_DIRNAME: &str = ".installed";
pub const SQUASHFS_ROOT_DIR: &str = "squashfs-root";
pub const LOCAL_BIN_DEFAULT_DIRNAME: &str = ".local/bin";

// Sandbox profile names stored in InstallationRecord.sandbox_profile.
pub const SANDBOX_PROFILE_OFF: &str = "off";
pub const SANDBOX_PROFILE_STANDARD: &str = "standard";
pub const SANDBOX_PROFILE_STRICT: &str = "strict";
pub const SANDBOX_PROFILE_CUSTOM: &str = "custom";
pub const SANDBOX_PROFILE_APPHUB: &str = "apphub";
pub const SANDBOX_PROFILE_FLATHUB: &str = "flathub";

// Per-app sandbox manifests: <data_dir>/<SANDBOX_DIRNAME>/<record-id><SANDBOX_MANIFEST_SUFFIX>
pub const SANDBOX_DIRNAME: &str = "sandbox";
pub const SANDBOX_MANIFEST_SUFFIX: &str = ".sandbox";

// Manifest format revision. Bumped when a key's meaning changes; the launcher refuses a
// manifest from a future version rather than guessing.
pub const SANDBOX_MANIFEST_VERSION: i32 = 4;

// Prefix of the generated per-app sandbox identity: its Wayland security-context app id
// and the key of its cache dir, e.g. io.appmanager.sandboxed.Inkscape.
pub const SANDBOX_APP_ID_PREFIX: &str = "io.appmanager.sandboxed";

// Sandbox engine name reported to a Wayland compositor through security-context-v1.
// Deliberately not "org.flatpak": we are not flatpak.
pub const SANDBOX_ENGINE_NAME: &str = "io.appmanager";

// CLI verb used by the generated .desktop Exec lines and bin wrappers to re-enter
// AppManager as the sandbox launcher. See sandbox_launcher.
pub const SANDBOX_RUN_VERB: &str = "sandbox-run";

// How often the background daemon looks at the clock, in seconds. Short because GLib
// timers do not advance during suspend (issue #141), and a tick is one comparison.
pub const DAEMON_CHECK_INTERVAL: u32 = 600;

// Seconds after resume before an update check, so the network can reconnect.
pub const RESUME_CHECK_DELAY: u32 = 10;
