//! Desktop files as AppManager writes them: Exec lines, the Uninstall action, and keeping a
//! sandboxed app's entries behind sandbox-run.

use std::collections::{HashMap, HashSet};

use super::{Installer, launchers};
use crate::app_constants::{APPLICATION_ID, SANDBOX_RUN_VERB};
use crate::desktop_entry::{self, DesktopEntry};
use crate::error::Result;
use crate::i18n::{gettext, locale_code};
use crate::installation_record::{CLEARED_VALUE, InstallationRecord, Record};
use crate::keyfile::{self, DESKTOP_GROUP};
use crate::util::{self, build_filename};
use crate::{
    app_autostart, app_image_assets, app_paths, debug, file_utils, sandbox_config, warning,
};

const UNINSTALL_GROUP: &str = "Desktop Action Uninstall";

fn escape_env_token(token: &str) -> String {
    file_utils::escape_exec_arg(token).replace('%', "%%")
}

fn env_prefix(variables: &[String]) -> String {
    if variables.is_empty() {
        return String::new();
    }
    // An absolute helper path: an old installation may have created ~/.local/bin/env.
    let mut prefix = String::from("/usr/bin/env -- ");
    for variable in variables.iter().filter(|variable| variable.contains('=')) {
        prefix.push_str(&format!("\"{}\" ", escape_env_token(variable)));
    }
    prefix
}

/// The values stored as "entry=value" for one entry.
fn values_for<'a>(stored: &'a [String], entry: &str) -> impl Iterator<Item = &'a str> {
    stored
        .iter()
        .filter_map(move |pair| pair.strip_prefix(entry)?.strip_prefix('='))
}

fn entry_env_vars(stored: &[String], entry: &str) -> Vec<String> {
    values_for(stored, entry).map(str::to_owned).collect()
}

/// The portion of custom_commandline_args the user added beyond the root entry's default args
/// (original_commandline_args). The root's defaults (e.g. %F) belong only to the primary Exec;
/// appending them to entries that have their own field codes would duplicate them. Root default
/// tokens are removed wherever they appear (not just as a prefix), so inserting custom args
/// before or after %F yields the same result. "" when the user set no custom args.
fn user_added_args(record: &InstallationRecord) -> String {
    let custom = match util::non_blank(record.custom_commandline_args.as_deref()) {
        Some(custom) if custom != CLEARED_VALUE => util::strip(custom),
        _ => return String::new(),
    };
    let original = util::strip(record.original_commandline_args.as_deref().unwrap_or(""));
    if original.is_empty() {
        return custom.to_owned();
    }
    without_tokens(custom, original)
}

/// `args` without the tokens that also stand in `dropped`.
fn without_tokens(args: &str, dropped: &str) -> String {
    let dropped: HashSet<&str> = dropped.split(' ').map(util::strip).collect();
    let kept: Vec<&str> = args
        .split(' ')
        .map(util::strip)
        .filter(|token| !token.is_empty() && !dropped.contains(token))
        .collect();
    kept.join(" ")
}

fn is_plain_exec_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&c)
}

/// Whether a shell would read the line as one command of plain words: anything special sits
/// inside double quotes, with $ and ` escaped there.
fn exec_line_is_plain(exec: &str) -> bool {
    let mut quoted = false;
    let mut bytes = exec.bytes();
    while let Some(c) = bytes.next() {
        match c {
            b'"' => quoted = !quoted,
            _ if !quoted => {
                if c != b' ' && !is_plain_exec_char(c) {
                    return false;
                }
            }
            b'\\' => {
                if !matches!(bytes.next(), Some(b'\\' | b'"' | b'$' | b'`')) {
                    return false;
                }
            }
            b'$' | b'`' => return false,
            _ => {}
        }
    }
    !quoted
}

fn quote_exec_text(text: &str) -> String {
    if text.bytes().all(is_plain_exec_char) {
        text.to_owned()
    } else {
        format!("\"{}\"", file_utils::escape_exec_arg(text))
    }
}

/// The line with each word quoted for a shell. KDE hands an Exec with shell syntax to /bin/sh,
/// which would run what an AppImage put behind our launcher next to it, outside the sandbox.
/// GLib splits the line without a shell, so its words are kept and the app gets the same
/// arguments. Field codes stay outside the quotes, where launchers expand them.
fn quote_exec_line(exec: &str) -> Result<String> {
    let words = util::shell_parse(exec)?;
    let words: Vec<String> = words.iter().map(|word| quote_exec_word(word)).collect();
    Ok(words.join(" "))
}

fn quote_exec_word(word: &str) -> String {
    if word.is_empty() {
        return "\"\"".to_owned();
    }
    let bytes = word.as_bytes();
    let mut quoted = String::new();
    let mut text_start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let is_code = bytes[i] == b'%'
            && bytes
                .get(i + 1)
                .is_some_and(|next| next.is_ascii_alphabetic() || *next == b'%');
        if is_code {
            quoted.push_str(&quote_exec_text(&word[text_start..i]));
            quoted.push_str(&word[i..i + 2]);
            i += 2;
            text_start = i;
        } else {
            i += 1;
        }
    }
    quoted.push_str(&quote_exec_text(&word[text_start..]));
    quoted
}

/// Each action's own Exec arguments and variables from the bundled .desktop, as "name=args"
/// and "name=VARIABLE=value". Later rewrites start from these: re-parsing a rewritten Exec
/// would compound corruption.
pub(super) fn capture_actions(entry: &DesktopEntry) -> (Vec<String>, Vec<String>) {
    let (mut args, mut variables) = (Vec::new(), Vec::new());
    for name in action_names(entry) {
        let group = format!("Desktop Action {name}");
        if !keyfile::has_key(entry.key_file(), &group, "Exec") {
            continue;
        }
        let parsed = entry
            .key_file()
            .string(&group, "Exec")
            .map_err(Into::into)
            .and_then(|exec| desktop_entry::parse_exec(&exec));
        match parsed {
            Ok(parsed) => {
                args.push(format!("{name}={}", parsed.arguments.unwrap_or_default()));
                variables.extend(parsed.env_vars.iter().map(|v| format!("{name}={v}")));
            }
            Err(e) => debug!("capture_actions {group}: {e}"),
        }
    }
    (args, variables)
}

/// Without AppManager's own Uninstall.
fn action_names(entry: &DesktopEntry) -> Vec<String> {
    entry
        .actions
        .as_deref()
        .unwrap_or("")
        .split(';')
        .map(util::strip)
        .filter(|name| !name.is_empty() && *name != "Uninstall")
        .map(str::to_owned)
        .collect()
}

/// The program an installed record starts, as its desktop entry does.
pub fn resolve_exec_path(record: &InstallationRecord) -> String {
    let installed_path = &record.installed_path;
    // Extracted AppImages always start their AppRun.
    if util::is_dir(installed_path) {
        return build_filename(&[installed_path, "AppRun"]);
    }
    if let Some(exec) = util::non_blank(record.entry_exec.as_deref())
        && util::is_absolute(util::strip(exec))
    {
        return util::strip(exec).to_owned();
    }
    if !installed_path.is_empty() {
        return installed_path.clone();
    }
    let mut exec = None;
    if !util::strip(&record.desktop_file).is_empty() {
        exec = DesktopEntry::open(&record.desktop_file).exec;
    }
    desktop_entry::resolve_exec_path(exec.as_deref().unwrap_or(""), Some(installed_path))
}

/// Writes one key of the [Desktop Entry] group. A blank value removes the key, except Exec.
pub fn set_desktop_entry_property(path: &str, key: &str, value: &str) {
    if util::strip(path).is_empty() {
        return;
    }
    let flags = glib::KeyFileFlags::KEEP_COMMENTS | glib::KeyFileFlags::KEEP_TRANSLATIONS;
    let written = keyfile::load(path, flags).and_then(|file| {
        if util::strip(value).is_empty() && key != "Exec" {
            keyfile::remove_key(&file, DESKTOP_GROUP, key);
        } else {
            file.set_string(DESKTOP_GROUP, key, value);
        }
        util::set_contents(path, &file.to_data())
    });
    if let Err(e) = written {
        warning!("Failed to update desktop file {path}: {}", e.message());
    }
}

/// Files made for one extra desktop entry.
struct SubEntry {
    desktop: String,
    icon: Option<String>,
    target: String,
    args: String,
    env_vars: Vec<String>,
}

/// What install_extra_desktop_entries works from.
pub(super) struct Payload<'a> {
    pub exec_path: &'a str,
    pub assets_path: &'a str,
    pub temp_root: &'a str,
    /// The primary command, without the suffix of a side-by-side copy.
    pub primary_bin: &'a str,
    pub desktop_path: &'a str,
}

impl Installer {
    /// The Exec= tokens that launch `exec_target`. For a sandboxed record this is AppManager
    /// re-entered as the sandbox launcher, ending in the "--" separator so whatever the caller
    /// appends belongs to the app rather than to us.
    ///
    /// Every Exec line in the entry (primary, each desktop action, each sub-entry) goes through
    /// here, which is what makes a permission change rewrite one manifest instead of every line.
    fn launch_tokens(
        &self,
        record: &InstallationRecord,
        exec_target: &str,
        env_vars: &[String],
    ) -> String {
        if !record.sandbox_enabled() {
            return format!("\"{exec_target}\"");
        }
        // Same prefix as the Uninstall action: how to invoke AppManager itself.
        let mut tokens: Vec<String> = self
            .uninstall_prefix
            .iter()
            .map(|token| file_utils::quote_exec_token(token))
            .collect();
        // Record ids are checksums (optionally "-N"), so they need no quoting.
        tokens.push(format!("{SANDBOX_RUN_VERB} --id={}", record.id));
        tokens.push(format!(
            "\"--target={}\"",
            file_utils::escape_exec_arg(exec_target)
        ));
        for variable in env_vars {
            tokens.push(format!(
                "\"{}\"",
                escape_env_token(&format!("--env={variable}"))
            ));
        }
        tokens.push("--".to_owned());
        tokens.join(" ")
    }

    /// One Exec line. The primary one is reused by a mirrored login entry (app_autostart), so a
    /// login start matches a menu start.
    fn exec_line(
        &self,
        record: &InstallationRecord,
        exec_target: &str,
        env_vars: &[String],
        args: &str,
    ) -> String {
        let prefix = if record.sandbox_enabled() {
            String::new()
        } else {
            env_prefix(env_vars)
        };
        let launcher = self.launch_tokens(record, exec_target, env_vars);
        if util::strip(args).is_empty() {
            format!("{prefix}{launcher}")
        } else {
            format!("{prefix}{launcher} {args}")
        }
    }

    /// Points everything in a sandboxed app's desktop entry that can start a program at
    /// sandbox-run. The callers set the main Exec, and the primary one the actions captured at
    /// install; any other Exec would run on the host as the AppImage shipped it.
    ///
    /// An Exec that cannot be parsed starts the app without arguments. KDE prefers a localized
    /// Exec, puts TerminalOptions on the terminal's command line and decodes backslash escapes
    /// in key and group names, so those are dropped: key names in the desktop entry
    /// specification are letters, digits and hyphens. It also runs a line with shell syntax
    /// through /bin/sh, so every Exec that has any is quoted again.
    fn confine_desktop_entry(
        &self,
        entry: &mut DesktopEntry,
        exec_target: &str,
        record: &InstallationRecord,
    ) -> Result<()> {
        if !record.sandbox_enabled() {
            return Ok(());
        }
        // The id is the AppImage's checksum, so a bundled entry cannot carry it.
        let confined = format!(" {SANDBOX_RUN_VERB} --id={} ", record.id);
        for group in keyfile::groups(entry.key_file()) {
            if group.contains('\\') {
                entry.key_file().remove_group(&group)?;
                continue;
            }
            for key in keyfile::keys(entry.key_file(), &group) {
                let name = key.split('[').next().unwrap_or("");
                let in_spec = !name.is_empty()
                    && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-');
                if !in_spec || name == "TerminalOptions" || (name == "Exec" && key != "Exec") {
                    entry.key_file().remove_key(&group, &key)?;
                }
            }
            let is_main = group == DESKTOP_GROUP;
            // save () writes the entry's own exec over the key file's. A value that cannot be
            // read refuses the file: it must not stay as shipped.
            let exec = if is_main {
                entry.exec.clone()
            } else if keyfile::has_key(entry.key_file(), &group, "Exec") {
                Some(entry.key_file().string(&group, "Exec")?.to_string())
            } else {
                None
            };
            let Some(exec) = exec else {
                continue;
            };
            // The main Exec is the caller's, the Uninstall action is AppManager's own.
            let uninstall = group == UNINSTALL_GROUP;
            let ours = is_main || uninstall || exec.contains(&confined);
            let exec = match self.confined_exec(exec, ours, exec_target, record) {
                Ok(exec) => exec,
                Err(e) => {
                    debug!("confine_desktop_entry {group}: {e}");
                    if uninstall {
                        continue;
                    }
                    self.launch_tokens(record, exec_target, &record.get_effective_env_vars(&[]))
                }
            };
            entry.key_file().set_string(&group, "Exec", &exec);
            if is_main {
                entry.exec = Some(exec);
            }
        }
        Ok(())
    }

    fn confined_exec(
        &self,
        mut exec: String,
        ours: bool,
        exec_target: &str,
        record: &InstallationRecord,
    ) -> Result<String> {
        if !ours {
            let parsed = desktop_entry::parse_exec(&exec)?;
            let env_vars = record.get_effective_env_vars(&parsed.env_vars);
            let tokens = self.launch_tokens(record, exec_target, &env_vars);
            exec = format!("{tokens} {}", parsed.arguments.unwrap_or_default());
            exec = util::strip(&exec).to_owned();
        }
        if exec_line_is_plain(&exec) {
            Ok(exec)
        } else {
            quote_exec_line(&exec)
        }
    }

    /// Confines the desktop files of sandboxed apps that an AppManager before 4.0.3 wrote. A
    /// file that needs no change is not written.
    pub fn confine_installed_entries(&self) {
        for record in self.registry.snapshot() {
            if !record.sandbox_enabled() {
                continue;
            }
            self.confine_installed_entry(
                &record.desktop_file,
                &resolve_exec_path(&record),
                &record,
            );
            if record.extra_desktop_files.len() != record.extra_bin_symlinks.len() {
                continue;
            }
            for (desktop, target) in record
                .extra_desktop_files
                .iter()
                .zip(&record.extra_bin_symlinks)
            {
                if *desktop != record.desktop_file {
                    self.confine_installed_entry(desktop, target, &record);
                }
            }
        }
    }

    fn confine_installed_entry(&self, path: &str, exec_target: &str, record: &InstallationRecord) {
        if path.is_empty() || !file_utils::exists(path) {
            return;
        }
        let confined = (|| -> Result<()> {
            let before = util::get_data(path)?;
            let mut entry = DesktopEntry::open(path);
            self.confine_desktop_entry(&mut entry, exec_target, record)?;
            // Not entry.to_data (): it would also write the localized Comment back.
            let after = entry.key_file().to_data();
            if after.as_bytes() != before {
                util::set_contents(path, &after)?;
            }
            Ok(())
        })();
        if let Err(e) = confined {
            warning!("Failed to confine desktop file {path}: {e}");
        }
    }

    /// The primary desktop file with the record's effective values. `fallback_icon` is used
    /// when the record names none.
    pub(super) fn rewrite_desktop(
        &self,
        desktop_path: &str,
        exec_target: &str,
        record: &InstallationRecord,
        fallback_icon: Option<&str>,
    ) -> Result<String> {
        let mut entry = DesktopEntry::open(desktop_path);

        // The secondary-copy suffix or the user's name for the app.
        let name = record.get_effective_name();
        if !util::strip(&name).is_empty() {
            entry.name = Some(util::strip(&name).to_owned());
        }

        let args = record.get_effective_commandline_args().unwrap_or_default();
        entry.exec = Some(self.exec_line(
            record,
            exec_target,
            &record.get_effective_env_vars(&[]),
            &args,
        ));

        // Action Exec lines: same shape as the main Exec, but each action keeps its own
        // intrinsic args (--new-window, --screenshot, ...). Only the args the user added are
        // appended, so an action's own field codes aren't duplicated by the root's default.
        let user_args = user_added_args(record);
        for pair in &record.original_action_args {
            let Some((action, args)) = pair.split_once('=') else {
                continue;
            };
            let group = format!("Desktop Action {action}");
            if !entry.key_file().has_group(&group) {
                continue;
            }
            let bundled = entry_env_vars(&record.original_action_env_vars, action);
            let line = self.exec_line(
                record,
                exec_target,
                &record.get_effective_env_vars(&bundled),
                util::strip(&format!("{args} {user_args}")),
            );
            entry.key_file().set_string(&group, "Exec", &line);
        }

        self.confine_desktop_entry(&mut entry, exec_target, record)?;

        entry.icon = record
            .get_effective_icon_name()
            .or(fallback_icon.map(str::to_owned));
        entry.startup_wm_class = record.get_effective_startup_wm_class();
        entry.keywords = record.get_effective_keywords();
        // Unknown original (installed before Categories were tracked): keep the file's value.
        if record.custom_categories.is_some() || record.original_categories.is_some() {
            entry.categories = record.get_effective_categories();
        }
        // Terminal apps are always hidden; otherwise the user's choice, else what the bundled
        // .desktop ships with.
        if entry.terminal {
            entry.no_display = true;
        } else if let Some(no_display) = &record.custom_no_display {
            entry.no_display = no_display == "true";
        }
        entry.appimage_homepage = record.get_effective_web_page();
        entry.appimage_update_url = record.get_effective_update_link();

        self.finish_entry(&mut entry, record);
        Ok(entry.to_data())
    }

    /// Rewrites a sub-desktop file (extracted from usr/share/applications/) to:
    ///  - replace Exec with the per-component bin symlink + preserved original args
    ///  - replace Icon with the resolved icon name (already extracted by caller)
    ///  - inject the same Uninstall action as the primary entry (tears down whole app)
    ///  - strip TryExec / DBusActivatable
    ///
    /// Other fields (StartupWMClass, Categories, MimeType, NoDisplay, localized Name[xx]) are
    /// intentionally left untouched: these are what distinguish each component.
    fn rewrite_sub_desktop(
        &self,
        path: &str,
        target: &str,
        icon: Option<&str>,
        args: &str,
        env_vars: &[String],
        record: &InstallationRecord,
    ) -> Result<String> {
        let mut entry = DesktopEntry::open(path);
        // The same custom env vars and command-line args as the primary entry. Only the args
        // the user ADDED beyond the root default are appended: appending the whole custom
        // string would drag the root's default field codes (e.g. %F) into the component's own
        // args.
        //
        // The target stays the component's ~/.local/bin symlink even when sandboxed: the
        // launcher mounts the AppImage the link resolves to, but passes the unresolved spelling
        // on as ARGV0, which is how the AppImage runtime picks the component to start.
        let args = format!("{args} {}", user_added_args(record));
        entry.exec = Some(self.exec_line(
            record,
            target,
            &record.get_effective_env_vars(env_vars),
            util::strip(&args),
        ));
        self.confine_desktop_entry(&mut entry, target, record)?;
        if let Some(icon) = util::non_blank(icon) {
            entry.icon = Some(icon.to_owned());
        }
        self.finish_entry(&mut entry, record);
        Ok(entry.to_data())
    }

    /// The Uninstall action, and the keys an AppImage's entry must not keep.
    fn finish_entry(&self, entry: &mut DesktopEntry, record: &InstallationRecord) {
        entry.remove_key("TryExec");
        // AppImages have no D-Bus service files, so the launcher must use Exec=.
        entry.remove_key("DBusActivatable");

        let mut actions = action_names(entry);
        actions.push("Uninstall".to_owned());
        entry.actions = Some(actions.join(";") + ";");

        // AppManager installing itself: the action uses the destination location.
        let target = &record.installed_path;
        let mut exec: Vec<String> = if entry.startup_wm_class.as_deref() == Some(APPLICATION_ID) {
            vec![file_utils::quote_exec_token(target)]
        } else {
            self.uninstall_prefix
                .iter()
                .map(|token| file_utils::quote_exec_token(token))
                .collect()
        };
        exec.push("uninstall".to_owned());
        exec.push(format!("\"{}\"", file_utils::escape_exec_arg(target)));

        let trashable = target.starts_with(&format!("{}/", util::home_dir()));
        let (label, localized, icon) = if trashable {
            ("Move to Trash", gettext("Move to Trash"), "user-trash")
        } else {
            (
                "Delete Permanently",
                gettext("Delete Permanently"),
                "edit-delete",
            )
        };
        let locale = locale_code();
        entry.set_action_group(
            "Uninstall",
            label,
            &exec.join(" "),
            icon,
            locale.as_deref().map(|locale| (locale, localized.as_str())),
        );
    }

    /// Rewrites an installed record's desktop files, login entry, manifest and command to
    /// reflect its effective values.
    pub fn apply_customizations(&self, record: &Record) {
        let mut current = record.get();
        let path = current.desktop_file.clone();
        if util::strip(&path).is_empty() || !file_utils::exists(&path) {
            return;
        }
        let exec_target = resolve_exec_path(&current);

        // The manifest first, so a launch racing this rewrite never finds a sandbox-run line
        // with no manifest behind it.
        sandbox_config::sync_manifest(&mut current, &self.registry.snapshot());
        record.edit(|record| record.sandbox.app_id = current.sandbox.app_id.clone());

        let written = self
            .rewrite_desktop(&path, &exec_target, &current, None)
            .and_then(|contents| Ok(util::set_contents(&path, &contents)?));
        if let Err(e) = written {
            warning!("Failed to rewrite desktop file {path}: {e}");
        }

        app_autostart::sync_record(&current);
        self.apply_to_sub_desktops(record);
        self.refresh_bin_launcher(record, &exec_target);
    }

    /// Re-applies custom env vars and command-line args to all installed sub-entries
    /// (multi-component AppImages). Each keeps its pristine args from the install.
    fn apply_to_sub_desktops(&self, record: &Record) {
        let current = record.get();
        if current.extra_desktop_files.len() != current.extra_bin_symlinks.len() {
            return;
        }
        let mut sub_args = current.original_sub_args.clone();
        for (path, target) in current
            .extra_desktop_files
            .iter()
            .zip(&current.extra_bin_symlinks)
        {
            // Records written by older versions can list the primary desktop file among the
            // extras; rewriting it here would clobber the primary Exec just written.
            if *path == current.desktop_file || !file_utils::exists(path) {
                continue;
            }
            let name = util::basename(path);
            let args = match values_for(&sub_args, &name).last() {
                Some(args) => args.to_owned(),
                // Records from versions that didn't capture original_sub_args: derived from the
                // file and kept, so later rewrites don't compound.
                None => {
                    let args = derive_sub_args(path, &current);
                    sub_args.push(format!("{name}={args}"));
                    args
                }
            };
            let env_vars = entry_env_vars(&current.original_sub_env_vars, &name);
            // No icon name: the one written at install stays.
            let written = self
                .rewrite_sub_desktop(path, target, None, &args, &env_vars, &current)
                .and_then(|contents| Ok(util::set_contents(path, &contents)?));
            if let Err(e) = written {
                warning!("Failed to rewrite sub-desktop {path}: {e}");
            }
        }
        if sub_args.len() != current.original_sub_args.len() {
            record.edit(|record| record.original_sub_args = sub_args);
            self.registry.persist(false);
        }
    }

    /// Installs the .desktop entries from usr/share/applications/ inside the AppImage that the
    /// AppImage actually ships a command for (issue #106: multi-component AppImages such as
    /// office suites, which present several separate menu entries).
    ///
    /// Bundling a whole toolkit or runtime commonly drags its background-service entries along
    /// too (helper daemons, settings modules, protocol helpers). Those point at binaries the
    /// AppImage keeps under libexec, or does not contain at all, so requiring the Exec binary
    /// to be a real command keeps them out of $PATH and the menu, as does requiring a hidden
    /// entry to carry MimeType associations that justify installing it at all. Each accepted
    /// entry gets a ~/.local/bin/<name> symlink to the AppImage (multi-call dispatch via
    /// argv[0]); entries that share a binary share the one command.
    ///
    /// The root .desktop the primary pass installed is normally a copy of one of these payload
    /// entries, so it turns up here too and must not be installed twice. Its filename is no
    /// help: the AppDir spec lets it be anything (MKVToolNix ships mkvtoolnix-gui.desktop in
    /// the root and org.bunkus.mkvtoolnix-gui.desktop in the payload), so it is matched by
    /// content.
    ///
    /// Never aborts the install; all created paths are tracked on the record.
    pub(super) fn install_extra_desktop_entries(
        &self,
        record: &mut InstallationRecord,
        payload: &Payload,
    ) {
        let extras =
            app_image_assets::extract_extra_desktop_entries(payload.assets_path, payload.temp_root);
        if extras.is_empty() {
            return;
        }
        // The bundled root entry, before rewrite_desktop () touched it.
        let primary_signature = desktop_entry::entry_signature(payload.desktop_path);

        // Command -> the Exec target its entries point at, None when the AppImage ships no such
        // command. A command shared by several entries is probed and symlinked once. The
        // primary one always exists. Its wrapper is bypassed: sandbox-run would recurse, and an
        // env wrapper would overwrite a sub-entry's own variables with the root entry's.
        let wrapped = record.sandbox_enabled() || !record.get_effective_env_vars(&[]).is_empty();
        let primary_target = match &record.bin_symlink {
            Some(link) if !wrapped => link,
            _ => payload.exec_path,
        };
        let mut targets = HashMap::from([(
            payload.primary_bin.to_owned(),
            Some(primary_target.to_owned()),
        )]);

        let mut installed: Vec<SubEntry> = Vec::new();
        for path in &extras {
            match self.install_sub_entry(
                record,
                payload,
                path,
                primary_signature.as_deref(),
                &mut targets,
            ) {
                Ok(Some(entry)) => installed.push(entry),
                Ok(None) => {}
                Err(e) => {
                    warning!("Failed to process sub-desktop {path}: {e}");
                    remove_unused_targets(payload.primary_bin, &mut targets, &installed);
                }
            }
        }

        record.extra_desktop_files = installed.iter().map(|e| e.desktop.clone()).collect();
        record.extra_icon_paths = installed.iter().filter_map(|e| e.icon.clone()).collect();
        record.extra_bin_symlinks = installed.iter().map(|e| e.target.clone()).collect();
        record.original_sub_args = installed
            .iter()
            .map(|e| format!("{}={}", util::basename(&e.desktop), e.args))
            .collect();
        record.original_sub_env_vars = installed
            .iter()
            .flat_map(|e| {
                let name = util::basename(&e.desktop);
                e.env_vars.iter().map(move |v| format!("{name}={v}"))
            })
            .collect();
    }

    fn install_sub_entry(
        &self,
        record: &InstallationRecord,
        payload: &Payload,
        path: &str,
        primary_signature: Option<&str>,
        targets: &mut HashMap<String, Option<String>>,
    ) -> Result<Option<SubEntry>> {
        let entry = DesktopEntry::open(path);
        // NoDisplay hides the entry from the menu, leaving association as its only purpose;
        // with no MimeType it can be neither launched nor matched, and would just add a stray
        // command to $PATH. This is how a bundled dependency's own entry leaks in (Inkscape
        // ships python3.8, ONLYOFFICE ships keditbookmarks).
        if entry.no_display && util::non_blank(entry.mime_type.as_deref()).is_none() {
            debug!("Skipping sub-desktop {path}: hidden and provides no associations");
            return Ok(None);
        }
        let parsed = desktop_entry::parse_exec(entry.exec.as_deref().unwrap_or(""))?;
        let Some(command) = util::non_blank(parsed.command.as_deref()) else {
            debug!("Skipping sub-desktop {path}: empty Exec");
            return Ok(None);
        };
        let bin = util::basename(&desktop_entry::strip_appdir_prefix(command));
        if bin.is_empty() || desktop_entry::is_apprun_token(&bin) {
            debug!("Skipping sub-desktop {path}: unusable binary token {command}");
            return Ok(None);
        }
        let dest = build_filename(&[&app_paths::desktop_dir(), &util::basename(path)]);
        if dest == record.desktop_file {
            // The AppImage's root .desktop is a symlink into usr/share/applications/, so it
            // shows up here too; the primary pass already installed it.
            return Ok(None);
        }
        if primary_signature.is_some()
            && desktop_entry::entry_signature(path).as_deref() == primary_signature
        {
            // Same launcher as the root entry, only under a different filename.
            debug!("Skipping sub-desktop {path}: duplicate of the root entry");
            return Ok(None);
        }

        let target = targets.entry(bin.clone()).or_insert_with(|| {
            let ships =
                app_image_assets::has_bundled_binary(payload.assets_path, payload.temp_root, &bin);
            if !ships {
                return None;
            }
            launchers::create_symlink(payload.exec_path, &bin, &record.installed_path).path()
        });
        let Some(target) = target.clone() else {
            debug!("Skipping sub-desktop {path}: {bin} is not a command in the AppImage");
            return Ok(None);
        };

        let icon = install_sub_icon(payload, entry.icon.as_deref());
        let args = parsed.arguments.unwrap_or_default();
        let written = self
            .rewrite_sub_desktop(
                path,
                &target,
                entry.icon.as_deref(),
                &args,
                &parsed.env_vars,
                record,
            )
            .and_then(|contents| {
                file_utils::ensure_parent(&dest);
                Ok(util::set_contents(&dest, &contents)?)
            });
        if let Err(e) = written {
            if let Some(icon) = icon {
                let _ = file_utils::delete_file_if_exists(&icon);
            }
            return Err(e);
        }
        Ok(Some(SubEntry {
            desktop: dest,
            icon,
            target,
            args,
            env_vars: parsed.env_vars,
        }))
    }
}

/// Drops the commands no installed entry uses. A sibling that needs one makes it again.
fn remove_unused_targets(
    primary_bin: &str,
    targets: &mut HashMap<String, Option<String>>,
    installed: &[SubEntry],
) {
    targets.retain(|bin, target| {
        let Some(target) = target else {
            return true;
        };
        if bin == primary_bin || installed.iter().any(|entry| entry.target == *target) {
            return true;
        }
        let _ = file_utils::delete_file_if_exists(target);
        false
    });
}

fn install_sub_icon(payload: &Payload, name: Option<&str>) -> Option<String> {
    let name = util::non_blank(name)?;
    let icon = app_image_assets::extract_named_icon(payload.assets_path, payload.temp_root, name)?;
    let extension = super::icons::detect_icon_extension(&icon);
    let stored = build_filename(&[&app_paths::icons_dir(), &format!("{name}{extension}")]);
    match file_utils::file_copy(&icon, &stored) {
        Ok(()) => Some(stored),
        Err(e) => {
            debug!("Failed to copy sub-icon {icon}: {e}");
            None
        }
    }
}

/// Pristine args for a sub-desktop whose record predates original_sub_args: the args on disk
/// minus tokens the user added.
fn derive_sub_args(path: &str, record: &InstallationRecord) -> String {
    let exec = DesktopEntry::open(path).exec.unwrap_or_default();
    let args = desktop_entry::extract_exec_arguments(&exec).unwrap_or_default();
    without_tokens(&args, &user_added_args(record))
}
