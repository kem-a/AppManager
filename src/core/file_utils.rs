//! File helpers without GTK.

use std::io::Read;

use gio::prelude::*;

use crate::error::{Error, Kind, Result};
use crate::util;
use crate::{debug, warning};

const NONE: Option<&gio::Cancellable> = gio::Cancellable::NONE;
const NOFOLLOW: gio::FileQueryInfoFlags = gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS;

fn file_error(code: glib::FileError, message: String) -> Error {
    Error::new(Kind::File(code), message)
}

fn hash_file(path: &str, kind: glib::ChecksumType) -> Result<String> {
    let mut checksum = glib::Checksum::new(kind).expect("a checksum type GLib knows");
    let stream = gio::File::for_path(path).read(NONE)?;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = stream.read(&mut buffer[..], NONE)?;
        if read == 0 {
            break;
        }
        checksum.update(&buffer[..read]);
    }
    stream.close(NONE)?;
    Ok(checksum.string().unwrap_or_default().to_string())
}

pub fn compute_checksum(path: &str) -> Result<String> {
    hash_file(path, glib::ChecksumType::Sha256)
}

pub fn compute_sha1(path: &str) -> Result<String> {
    hash_file(path, glib::ChecksumType::Sha1)
}

pub fn exists(path: &str) -> bool {
    // GIO takes an empty path for the current folder
    !path.is_empty() && gio::File::for_path(path).query_exists(NONE)
}

pub fn ensure_parent(path: &str) {
    let parent = util::dirname(path);
    if parent != "." {
        util::mkdir_with_parents(&parent, 0o755);
    }
}

pub fn unique_path(desired_path: &str) -> String {
    if !exists(desired_path) {
        return desired_path.to_owned();
    }
    let dir = util::dirname(desired_path);
    let filename = util::basename(desired_path);
    let (stem, ext) = match filename.rfind('.') {
        Some(dot) if dot > 0 => filename.split_at(dot),
        _ => (filename.as_str(), ""),
    };
    for i in 1..1000 {
        let candidate = util::build_filename(&[&dir, &format!("{stem}-{i}{ext}")]);
        if !exists(&candidate) {
            return candidate;
        }
    }
    desired_path.to_owned()
}

pub fn create_temp_dir(prefix: &str) -> Result<String> {
    make_temp_dir("/tmp", prefix)
}

pub fn make_temp_dir(parent: &str, prefix: &str) -> Result<String> {
    let template = util::cstr(&util::build_filename(&[parent, &format!("{prefix}XXXXXX")]));
    let raw = template.into_raw();
    // SAFETY: mkdtemp changes the six X in place, the length stays.
    unsafe {
        let made = !libc::mkdtemp(raw).is_null();
        let reason = util::errno_text();
        let path = std::ffi::CString::from_raw(raw)
            .to_string_lossy()
            .into_owned();
        if made {
            Ok(path)
        } else {
            Err(Error::failed(format!("Failed to create {path}: {reason}")))
        }
    }
}

pub fn file_copy(source_path: &str, dest_path: &str) -> Result<()> {
    ensure_parent(dest_path);
    gio::File::for_path(source_path).copy(
        &gio::File::for_path(dest_path),
        gio::FileCopyFlags::OVERWRITE,
        NONE,
        None,
    )?;
    Ok(())
}

/// Whether two paths name the same file once links are resolved.
pub fn same_file(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => util::resolve(a) == util::resolve(b),
        _ => false,
    }
}

pub fn remove_dir_recursive(path: &str) {
    if let Err(e) = remove_tree(path) {
        warning!("Failed to delete {path}: {e}");
    }
}

fn remove_tree(path: &str) -> Result<()> {
    let file = gio::File::for_path(path);
    let kind = file.query_file_type(NOFOLLOW, NONE);
    if kind == gio::FileType::Unknown && !file.query_exists(NONE) {
        return Ok(());
    }
    if kind != gio::FileType::Directory {
        file.delete(NONE)?;
        return Ok(());
    }
    // A read-only directory cannot be emptied.
    util::chmod(path, 0o700);
    let children = file.enumerate_children("standard::name,standard::type", NOFOLLOW, NONE)?;
    while let Some(info) = children.next_file(NONE)? {
        let child = children.child(&info);
        if info.file_type() == gio::FileType::Directory {
            remove_dir_recursive(&path_of(&child));
        } else {
            child.delete(NONE)?;
        }
    }
    file.delete(NONE)?;
    Ok(())
}

pub fn path_of(file: &gio::File) -> String {
    file.path()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// True when the tree holds only (nested) empty directories, so a leftover portable
/// folder can be removed silently. False on any error.
pub fn dir_is_effectively_empty(path: &str) -> bool {
    match only_empty_dirs(path) {
        Ok(empty) => empty,
        Err(e) => {
            warning!("Failed to inspect {path}: {e}");
            false
        }
    }
}

fn only_empty_dirs(path: &str) -> Result<bool> {
    let children = gio::File::for_path(path).enumerate_children(
        "standard::name,standard::type",
        NOFOLLOW,
        NONE,
    )?;
    while let Some(info) = children.next_file(NONE)? {
        // A regular file or symlink means the tree holds real content.
        if info.file_type() != gio::FileType::Directory
            || !dir_is_effectively_empty(&path_of(&children.child(&info)))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Size without following links: their targets may be counted elsewhere already, or
/// lie outside the directory.
pub fn get_path_size(path: &str) -> Result<i64> {
    let file = gio::File::for_path(path);
    if !file.query_exists(NONE) {
        return Ok(0);
    }
    let info = file.query_info("standard::type,standard::size", NOFOLLOW, NONE)?;
    match info.file_type() {
        gio::FileType::SymbolicLink => Ok(0),
        gio::FileType::Directory => {
            let mut size = 0;
            let children = file.enumerate_children(
                "standard::name,standard::type,standard::size",
                NOFOLLOW,
                NONE,
            )?;
            while let Some(info) = children.next_file(NONE)? {
                size += match info.file_type() {
                    gio::FileType::SymbolicLink => 0,
                    gio::FileType::Directory => get_path_size(&path_of(&children.child(&info)))?,
                    _ => info.size(),
                };
            }
            Ok(size)
        }
        _ => Ok(info.size()),
    }
}

pub fn ensure_directory(path: &str, mode: i32) -> Result<()> {
    if util::is_dir(path) || util::mkdir_with_parents(path, mode) == 0 {
        return Ok(());
    }
    Err(file_error(
        glib::FileError::Failed,
        format!("Failed to create directory at {path}"),
    ))
}

pub fn write_text_file(path: &str, content: &str) -> Result<()> {
    Ok(util::set_contents(path, content)?)
}

/// A Rust string is always valid UTF-8, so nothing here can write the invalid byte
/// that made json-glib reject the whole file.
pub fn write_json_file(path: &str, value: &serde_json::Value) -> Result<()> {
    write_text_file(path, &crate::json::pretty(value))
}

pub fn read_text_file_or_empty(path: &str) -> String {
    util::get_contents(path).unwrap_or_default()
}

pub fn ensure_line_in_file(path: &str, line: &str) -> Result<()> {
    let mut text = read_text_file_or_empty(path);
    if text.split('\n').any(|l| util::strip(l) == line) {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(line);
    text.push('\n');
    write_text_file(path, &text)
}

pub fn remove_line_in_file(path: &str, line: &str) -> Result<()> {
    let Ok(existing) = util::get_contents(path) else {
        return Ok(());
    };
    let lines: Vec<&str> = existing.split('\n').collect();
    let mut text = String::new();
    let mut removed = false;
    for (i, current) in lines.iter().enumerate() {
        if util::strip(current) == line {
            removed = true;
            continue;
        }
        text.push_str(current);
        if i < lines.len() - 1 {
            text.push('\n');
        }
    }
    if !removed {
        return Ok(());
    }
    while text.ends_with("\n\n") {
        text.pop();
    }
    write_text_file(path, &text)
}

pub fn delete_file_if_exists(path: &str) -> Result<()> {
    if exists(path) {
        gio::File::for_path(path).delete(NONE)?;
    }
    Ok(())
}

/// ".png" or ".svg" from the content, "" when it is neither.
pub fn detect_image_extension(path: &str) -> &'static str {
    let mut head = Vec::new();
    match std::fs::File::open(path).and_then(|file| file.take(16).read_to_end(&mut head)) {
        Ok(_) => {}
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                debug!("Failed to detect image type for {path}: {e}");
            }
            return "";
        }
    }
    if head.len() < 4 {
        return "";
    }
    if head.starts_with(b"\x89PNG") {
        return ".png";
    }
    let content = read_text_file_or_empty(path);
    let text = util::strip(&content);
    if ["<?xml", "<svg", "<!DOCTYPE svg"]
        .iter()
        .any(|start| text.starts_with(start))
    {
        return ".svg";
    }
    ""
}

pub fn ensure_executable(path: &str) {
    set_file_mode(path, 0o755);
}

pub fn get_file_mode(path: &str) -> u32 {
    let info =
        gio::File::for_path(path).query_info("unix::mode", gio::FileQueryInfoFlags::NONE, NONE);
    match info {
        Ok(info) => info.attribute_uint32("unix::mode"),
        Err(e) => {
            warning!("Failed to query mode for {path}: {}", e.message());
            0
        }
    }
}

pub fn set_file_mode(path: &str, mode: u32) {
    if !util::chmod(path, mode) {
        warning!("Failed to chmod {path}");
    }
}

/// The path in Trash/files of the last file trashed from `original_path`.
pub fn find_in_trash(original_path: &str) -> Option<String> {
    let trash_dir = util::build_filename(&[&util::user_data_dir(), "Trash"]);
    let info_dir = util::build_filename(&[&trash_dir, "info"]);
    let files_dir = util::build_filename(&[&trash_dir, "files"]);
    if !util::is_dir(&info_dir) {
        return None;
    }
    let mut best: Option<(String, Option<String>)> = None;
    for name in util::read_dir_names(&info_dir).unwrap_or_default() {
        let Some(trash_filename) = name.strip_suffix(".trashinfo") else {
            continue;
        };
        let contents = match util::get_contents(&util::build_filename(&[&info_dir, &name])) {
            Ok(contents) => contents,
            Err(e) => {
                warning!("Error scanning trash info: {}", e.message());
                break;
            }
        };
        let mut path = None;
        let mut date = None;
        for line in contents.split('\n') {
            if let Some(value) = line.strip_prefix("Path=") {
                path = glib::Uri::unescape_string(util::strip(value), None::<&str>);
            } else if let Some(value) = line.strip_prefix("DeletionDate=") {
                date = Some(util::strip(value).to_owned());
            }
        }
        if path.as_deref() != Some(original_path) {
            continue;
        }
        let newer = match &best {
            None | Some((_, None)) => true,
            Some((_, Some(best_date))) => date.as_ref().is_some_and(|date| date > best_date),
        };
        if newer {
            best = Some((util::build_filename(&[&files_dir, trash_filename]), date));
        }
    }
    best.map(|(path, _)| path)
}

/// For text inside the double quotes of an Exec line. KDE runs a line through
/// /bin/sh when it sees a bare $ or ` there.
pub fn escape_exec_arg(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "\\$")
        .replace('`', "\\`")
}

pub fn quote_exec_token(token: &str) -> String {
    if token.contains([' ', '\t']) {
        format!("\"{}\"", escape_exec_arg(token))
    } else {
        token.to_owned()
    }
}

/// A portable file name with runs of white space replaced by one underscore and the
/// .AppImage suffix: "ONLYOFFICE Desktop Editors" -> "ONLYOFFICE_Desktop_Editors.AppImage".
pub fn sanitize_appimage_filename(name: &str) -> String {
    let mut result = String::new();
    let mut last_was_separator = false;
    for ch in name.chars().take_while(|ch| *ch != '\0') {
        if matches!(ch, ' ' | '\t' | '\n' | '\r') {
            if !last_was_separator && !result.is_empty() {
                result.push('_');
            }
            last_was_separator = true;
        } else {
            result.push(ch);
            last_was_separator = false;
        }
    }
    let result = result.trim_end_matches('_');
    if result.is_empty() || result.ends_with(".AppImage") {
        result.to_owned()
    } else {
        format!("{result}.AppImage")
    }
}
