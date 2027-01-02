//! Desktop files, and what an Exec line means.

use std::collections::HashSet;

use gio::prelude::*;

use crate::debug;
use crate::error::{Error, Result};
use crate::keyfile::{self, DESKTOP_GROUP};
use crate::util;
use crate::warning;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopExec {
    pub command: Option<String>,
    pub arguments: Option<String>,
    pub env_vars: Vec<String>,
}

pub struct DesktopEntry {
    key_file: glib::KeyFile,
    file_path: Option<String>,

    pub name: Option<String>,
    pub exec: Option<String>,
    pub icon: Option<String>,
    pub keywords: Option<String>,
    pub categories: Option<String>,
    pub startup_wm_class: Option<String>,
    pub terminal: bool,
    pub no_display: bool,
    pub mime_type: Option<String>,
    pub appimage_homepage: Option<String>,
    pub appimage_update_url: Option<String>,
    pub comment: Option<String>,
    pub appimage_version: Option<String>,
    pub actions: Option<String>,
}

// Freedesktop main categories; Audio and Video count as AudioVideo.
pub const MAIN_CATEGORIES: [&str; 11] = [
    "AudioVideo",
    "Development",
    "Education",
    "Game",
    "Graphics",
    "Network",
    "Office",
    "Science",
    "Settings",
    "System",
    "Utility",
];

pub fn main_categories(categories: Option<&str>) -> Vec<&'static str> {
    let mut result = Vec::new();
    for part in categories.unwrap_or("").split(';') {
        let name = match util::strip(part) {
            "Audio" | "Video" => "AudioVideo",
            name => name,
        };
        if let Some(name) = MAIN_CATEGORIES.iter().find(|main| **main == name)
            && !result.contains(name)
        {
            result.push(*name);
        }
    }
    result
}

impl Default for DesktopEntry {
    fn default() -> Self {
        DesktopEntry {
            key_file: glib::KeyFile::new(),
            file_path: None,
            name: None,
            exec: None,
            icon: None,
            keywords: None,
            categories: None,
            startup_wm_class: None,
            terminal: false,
            no_display: false,
            mime_type: None,
            appimage_homepage: None,
            appimage_update_url: None,
            comment: None,
            appimage_version: None,
            actions: None,
        }
    }
}

impl DesktopEntry {
    /// An empty entry when the file cannot be read.
    pub fn open(path: &str) -> Self {
        Self::load(path).unwrap_or_else(|e| {
            warning!("Failed to load desktop file {path}: {e}");
            DesktopEntry {
                file_path: Some(path.to_owned()),
                ..Default::default()
            }
        })
    }

    pub fn load(path: &str) -> Result<Self> {
        let flags = glib::KeyFileFlags::KEEP_COMMENTS | glib::KeyFileFlags::KEEP_TRANSLATIONS;
        let mut entry = DesktopEntry {
            key_file: without_duplicate_keys(keyfile::load(path, flags)?),
            file_path: Some(path.to_owned()),
            ..Default::default()
        };
        entry.name = entry.get_string("Name");
        entry.comment = entry.get_localized_string("Comment");
        entry.exec = entry.get_string("Exec");
        entry.icon = entry.get_string("Icon");
        entry.keywords = entry.get_localized_string("Keywords");
        entry.categories = entry.get_string("Categories");
        entry.startup_wm_class = entry.get_string("StartupWMClass");
        entry.mime_type = entry.get_string("MimeType");
        entry.terminal = entry.get_boolean("Terminal");
        entry.no_display = entry.get_boolean("NoDisplay");
        entry.actions = entry.get_string("Actions");
        entry.appimage_homepage = entry.get_string("X-AppImage-Homepage");
        entry.appimage_update_url = entry.get_string("X-AppImage-UpdateURL");
        entry.appimage_version = entry
            .get_string("X-AppImage-Version")
            .or_else(|| entry.find_key_in_any_group("X-AppImage-Version"));
        Ok(entry)
    }

    pub fn save(&self, path: Option<&str>) -> Result<()> {
        let Some(path) = path.or(self.file_path.as_deref()) else {
            return Err(Error::failed("No path specified for saving desktop file"));
        };
        util::set_contents(path, &self.to_data())?;
        Ok(())
    }

    pub fn to_data(&self) -> String {
        let strings = [
            ("Name", &self.name),
            ("Comment", &self.comment),
            ("Exec", &self.exec),
            ("Icon", &self.icon),
            ("Keywords", &self.keywords),
            ("Categories", &self.categories),
            ("StartupWMClass", &self.startup_wm_class),
            ("MimeType", &self.mime_type),
        ];
        for (key, value) in strings {
            self.set_string(key, value.as_deref());
        }
        self.set_boolean("Terminal", self.terminal);
        self.set_boolean("NoDisplay", self.no_display);
        self.set_string("Actions", self.actions.as_deref());
        self.set_string("X-AppImage-Homepage", self.appimage_homepage.as_deref());
        self.set_string("X-AppImage-UpdateURL", self.appimage_update_url.as_deref());
        self.set_string("X-AppImage-Version", self.appimage_version.as_deref());
        self.key_file.to_data().to_string()
    }

    /// `localized` is the current language and the name in it.
    pub fn set_action_group(
        &self,
        action: &str,
        name: &str,
        exec: &str,
        icon: &str,
        localized: Option<(&str, &str)>,
    ) {
        let group = format!("Desktop Action {action}");
        self.key_file.set_string(&group, "Name", name);
        self.key_file.set_string(&group, "Exec", exec);
        self.key_file.set_string(&group, "Icon", icon);
        if let Some((locale, localized)) = localized
            && localized != name
        {
            self.key_file
                .set_locale_string(&group, "Name", locale, localized);
        }
    }

    pub fn remove_key(&self, key: &str) {
        keyfile::remove_key(&self.key_file, DESKTOP_GROUP, key);
    }

    /// Stripped, None when missing or blank.
    pub fn get_string(&self, key: &str) -> Option<String> {
        self.get_string_in(DESKTOP_GROUP, key)
    }

    pub fn get_string_in(&self, group: &str, key: &str) -> Option<String> {
        let value = keyfile::string(&self.key_file, group, key);
        util::non_blank(value.as_deref()).map(str::to_owned)
    }

    pub fn get_localized_string(&self, key: &str) -> Option<String> {
        let value = self.key_file.locale_string(DESKTOP_GROUP, key, None).ok();
        util::non_blank(value.as_deref())
            .map(str::to_owned)
            .or_else(|| self.get_string(key))
    }

    pub fn get_boolean(&self, key: &str) -> bool {
        self.key_file.boolean(DESKTOP_GROUP, key).unwrap_or(false)
    }

    pub fn set_string(&self, key: &str, value: Option<&str>) {
        match util::non_blank(value) {
            Some(value) => self.key_file.set_string(DESKTOP_GROUP, key, value),
            None => self.remove_key(key),
        }
    }

    /// False is the default of every key used here, so it is written by leaving it out.
    pub fn set_boolean(&self, key: &str, value: bool) {
        if value {
            self.key_file.set_boolean(DESKTOP_GROUP, key, true);
        } else {
            self.remove_key(key);
        }
    }

    fn find_key_in_any_group(&self, key: &str) -> Option<String> {
        keyfile::groups(&self.key_file)
            .iter()
            .find_map(|group| self.get_string_in(group, key))
    }

    pub fn key_file(&self) -> &glib::KeyFile {
        &self.key_file
    }
}

// GKeyFile keeps both of two same-named keys in a group, reads and writes only the last
// and cannot remove the first, which would be saved as shipped. Such a file is rebuilt
// with one of each; its comments are lost.
fn without_duplicate_keys(file: glib::KeyFile) -> glib::KeyFile {
    let groups = keyfile::groups(&file);
    let duplicate = groups.iter().any(|group| {
        let mut seen = HashSet::new();
        keyfile::keys(&file, group)
            .into_iter()
            .any(|key| !seen.insert(key))
    });
    if !duplicate {
        return file;
    }
    let clean = glib::KeyFile::new();
    for group in &groups {
        for key in keyfile::keys(&file, group) {
            if let Some(value) = keyfile::value(&file, group, &key) {
                clean.set_value(group, &key, &value);
            }
        }
    }
    clean
}

/// Comparable form of the [Desktop Entry] group, with X-AppImage-* keys dropped. The
/// AppDir spec allows the root .desktop to carry any filename, so a filename cannot tell
/// the root entry apart from the payload entry it was copied from. Equal signatures mean
/// the same launcher. None if unreadable.
pub fn entry_signature(desktop_path: &str) -> Option<String> {
    let file = keyfile::load(desktop_path, glib::KeyFileFlags::NONE)
        .inspect_err(|e| {
            debug!(
                "Failed to build desktop signature for {desktop_path}: {}",
                e.message()
            );
        })
        .ok()?;
    if !file.has_group(DESKTOP_GROUP) {
        return None;
    }
    let mut pairs: Vec<String> = keyfile::keys(&file, DESKTOP_GROUP)
        .into_iter()
        .filter(|key| !key.starts_with("X-AppImage-"))
        .filter_map(|key| {
            let value = keyfile::value(&file, DESKTOP_GROUP, &key)?;
            Some(format!("{key}={}\n", util::strip(&value)))
        })
        .collect();
    pairs.sort();
    Some(pairs.concat())
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote)
            && value.ends_with(quote)
        {
            return rest.strip_suffix(quote).unwrap_or(rest);
        }
    }
    value
}

fn without_appdir(value: &str) -> String {
    value
        .replace("$APPDIR/", "")
        .replace("${APPDIR}/", "")
        .replace("$APPDIR", "")
        .replace("${APPDIR}", "")
}

/// The program of AppRun's BIN= line: BIN="$APPDIR/curseforge" gives curseforge.
pub fn parse_bin_from_apprun(apprun_path: &str) -> Option<String> {
    let contents = match util::get_contents(apprun_path) {
        Ok(contents) => contents,
        Err(e) => {
            warning!("Failed to parse AppRun file: {}", e.message());
            return None;
        }
    };
    let line = contents
        .split('\n')
        .find_map(|line| util::strip(line).strip_prefix("BIN="))?;
    let value = unquote(util::strip(line));
    if !value.contains("$APPDIR") && !value.contains("${APPDIR}") {
        return Some(util::strip(value).to_owned());
    }
    let value = without_appdir(value);
    Some(util::strip(value.strip_prefix('/').unwrap_or(&value)).to_owned())
}

/// The program a .desktop Exec value really starts.
pub fn resolve_exec_from_desktop(exec: &str, app_run_path: Option<&str>) -> Option<String> {
    if let Some(command) = extract_base_exec_token(exec) {
        let command = strip_appdir_prefix(&command);
        let command = util::strip(&command);
        if !command.is_empty() && !is_apprun_token(command) {
            return Some(command.to_owned());
        }
    }
    let bin = parse_bin_from_apprun(util::non_blank(app_run_path).and(app_run_path)?)?;
    util::non_blank(Some(&bin)).map(str::to_owned)
}

/// Splits an Exec into its application command, arguments and env assignments. The
/// argument substring stays verbatim: re-quoting it can break desktop field codes.
pub fn parse_exec(exec: &str) -> Result<DesktopExec> {
    let trimmed = util::strip(exec);
    if trimmed.is_empty() {
        return Ok(DesktopExec::default());
    }
    let bytes = trimmed.as_bytes();
    let mut tokens: Vec<String> = Vec::new();
    let mut ends: Vec<usize> = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos == bytes.len() {
            break;
        }
        let start = pos;
        let mut quote = None;
        while pos < bytes.len() {
            let ch = bytes[pos];
            if ch == b'\\' && quote != Some(b'\'') {
                pos += 2;
                continue;
            }
            match quote {
                Some(open) if ch == open => quote = None,
                Some(_) => {}
                None if ch == b'"' || ch == b'\'' => quote = Some(ch),
                None if ch.is_ascii_whitespace() => break,
                None => {}
            }
            pos += 1;
        }
        let token = &trimmed[start..pos.min(bytes.len())];
        let decoded = glib::shell_parse_argv(token)?;
        tokens.push(
            decoded
                .first()
                .map(|t| t.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
        ends.push(pos.min(bytes.len()));
    }

    let mut command = 0;
    let mut env_vars = Vec::new();
    if matches!(tokens[0].as_str(), "env" | "/usr/bin/env" | "/bin/env") {
        let is_separator = |index: usize| tokens.get(index).is_some_and(|token| token == "--");
        command = 1;
        if is_separator(command) {
            command += 1;
        }
        while let Some(token) = tokens
            .get(command)
            .filter(|t| t.find('=').is_some_and(|at| at > 0))
        {
            env_vars.push(token.replace("%%", "%"));
            command += 1;
        }
        if is_separator(command) {
            command += 1;
        }
        if tokens
            .get(command)
            .is_none_or(|token| token.starts_with('-'))
        {
            return Err(Error::failed(format!(
                "Unsupported env Exec prefix: {exec}"
            )));
        }
    }
    let arguments = util::strip(&trimmed[ends[command]..]);
    Ok(DesktopExec {
        command: Some(tokens.swap_remove(command)),
        arguments: util::non_empty(Some(arguments)).map(str::to_owned),
        env_vars,
    })
}

fn parsed(exec: &str) -> Option<DesktopExec> {
    parse_exec(exec)
        .inspect_err(|e| debug!("Failed to parse desktop Exec: {e}"))
        .ok()
}

pub fn extract_exec_arguments(exec: &str) -> Option<String> {
    parsed(exec)?.arguments
}

pub fn extract_base_exec_token(exec: &str) -> Option<String> {
    parsed(exec)?.command
}

pub fn strip_appdir_prefix(token: &str) -> String {
    without_appdir(util::strip(token))
        .trim_start_matches('/')
        .to_owned()
}

pub fn is_apprun_token(token: &str) -> bool {
    matches!(
        util::down(&util::basename(util::strip(token))).as_str(),
        "apprun" | "apprun.sh"
    )
}

pub fn relativize_exec_to_installed(exec_token: &str, installed_path: &str) -> String {
    let prefix = format!(
        "{}/",
        installed_path.strip_suffix('/').unwrap_or(installed_path)
    );
    if util::strip(installed_path).is_empty() || !util::is_absolute(exec_token) {
        return exec_token.to_owned();
    }
    exec_token
        .strip_prefix(&prefix)
        .unwrap_or(exec_token)
        .to_owned()
}

pub fn resolve_exec_path(exec: &str, installed_path: Option<&str>) -> String {
    let Some(command) = extract_base_exec_token(exec).filter(|command| !command.is_empty()) else {
        return installed_path.unwrap_or("").to_owned();
    };
    if util::is_absolute(&command) {
        return command;
    }
    match installed_path {
        Some(path)
            if gio::File::for_path(path)
                .query_file_type(gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
                == gio::FileType::Directory =>
        {
            util::build_filename(&[path, &command])
        }
        Some(path) => path.to_owned(),
        None => command,
    }
}
