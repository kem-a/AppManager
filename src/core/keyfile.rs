//! GKeyFile from text that is valid UTF-8, since the bindings abort on a value that is
//! not. Desktop files and app settings may hold any bytes.

use glib::translate::ToGlibPtr;

use crate::util;

pub const DESKTOP_GROUP: &str = "Desktop Entry";

pub fn parse(data: &str, flags: glib::KeyFileFlags) -> Result<glib::KeyFile, glib::Error> {
    let file = glib::KeyFile::new();
    file.load_from_data(data, flags)?;
    Ok(file)
}

pub fn load(path: &str, flags: glib::KeyFileFlags) -> Result<glib::KeyFile, glib::Error> {
    parse(&util::get_contents(path)?, flags)
}

pub fn groups(file: &glib::KeyFile) -> Vec<String> {
    file.groups()
        .iter()
        .map(|group| group.to_string())
        .collect()
}

pub fn keys(file: &glib::KeyFile, group: &str) -> Vec<String> {
    match file.keys(group) {
        Ok(keys) => keys.iter().map(|key| key.to_string()).collect(),
        Err(_) => Vec::new(),
    }
}

pub fn has_key(file: &glib::KeyFile, group: &str, key: &str) -> bool {
    file.has_key(group, key).unwrap_or(false)
}

/// The raw value, still escaped.
pub fn value(file: &glib::KeyFile, group: &str, key: &str) -> Option<String> {
    file.value(group, key).ok().map(|value| value.to_string())
}

pub fn string(file: &glib::KeyFile, group: &str, key: &str) -> Option<String> {
    file.string(group, key).ok().map(|value| value.to_string())
}

pub fn remove_key(file: &glib::KeyFile, group: &str, key: &str) {
    if has_key(file, group, key) {
        let _ = file.remove_key(group, key);
    }
}

/// The list, empty when the key is missing or unreadable.
pub fn list(file: &glib::KeyFile, group: &str, key: &str) -> Vec<String> {
    match file.string_list(group, key) {
        Ok(values) => values.iter().map(|value| value.to_string()).collect(),
        Err(_) => Vec::new(),
    }
}

pub fn set_list(file: &glib::KeyFile, group: &str, key: &str, values: &[String]) {
    let (group, key) = (util::cstr(group), util::cstr(key));
    let values: Vec<_> = values.iter().map(|value| util::cstr(value)).collect();
    let pointers: Vec<_> = values.iter().map(|value| value.as_ptr()).collect();
    // SAFETY: GLib copies the strings, which outlive the call.
    unsafe {
        glib::ffi::g_key_file_set_string_list(
            file.to_glib_none().0,
            group.as_ptr(),
            key.as_ptr(),
            pointers.as_ptr(),
            pointers.len(),
        );
    }
}
