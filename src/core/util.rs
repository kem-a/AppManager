//! Thin wrappers over the GLib calls the Vala version used, so paths, file
//! tests, string splitting and number parsing behave exactly the same.

use glib::ffi as gffi;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int};

// C strings end at the first NUL, like the Vala strings did
pub fn cstr(s: &str) -> CString {
    CString::new(s.split('\0').next().unwrap_or("")).unwrap_or_default()
}

// Takes ownership of a GLib-allocated string
unsafe fn take_gstring(ptr: *mut c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe {
        let s = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        gffi::g_free(ptr.cast());
        s
    }
}

// Path.build_filename
pub fn build_filename(parts: &[&str]) -> String {
    let owned: Vec<CString> = parts.iter().map(|p| cstr(p)).collect();
    let mut ptrs: Vec<*mut c_char> = owned.iter().map(|s| s.as_ptr() as *mut c_char).collect();
    ptrs.push(std::ptr::null_mut());
    unsafe { take_gstring(gffi::g_build_filenamev(ptrs.as_mut_ptr())) }
}

// Path.get_basename
pub fn basename(path: &str) -> String {
    let c = cstr(path);
    unsafe { take_gstring(gffi::g_path_get_basename(c.as_ptr())) }
}

// Path.get_dirname
pub fn dirname(path: &str) -> String {
    let c = cstr(path);
    unsafe { take_gstring(gffi::g_path_get_dirname(c.as_ptr())) }
}

pub const FILE_TEST_IS_EXECUTABLE: gffi::GFileTest = gffi::G_FILE_TEST_IS_EXECUTABLE;

// FileUtils.test
pub fn file_test(path: &str, test: gffi::GFileTest) -> bool {
    let c = cstr(path);
    unsafe { gffi::g_file_test(c.as_ptr(), test) != 0 }
}

pub fn exists(path: &str) -> bool {
    file_test(path, gffi::G_FILE_TEST_EXISTS)
}

pub fn is_dir(path: &str) -> bool {
    file_test(path, gffi::G_FILE_TEST_IS_DIR)
}

// FileUtils.remove, 0 on success
pub fn remove(path: &str) -> i32 {
    let c = cstr(path);
    unsafe { libc::remove(c.as_ptr()) }
}

// DirUtils.remove
pub fn rmdir(path: &str) -> i32 {
    let c = cstr(path);
    unsafe { libc::rmdir(c.as_ptr()) }
}

// DirUtils.create_with_parents
pub fn mkdir_with_parents(path: &str, mode: i32) -> i32 {
    glib::mkdir_with_parents(path, mode)
}

// FileUtils.get_data
pub fn get_data(path: &str) -> Result<Vec<u8>, glib::Error> {
    glib::file_get_contents(path).map(|bytes| bytes.to_vec())
}

// FileUtils.get_contents. The text ends at the first NUL, as a C string does.
pub fn get_contents(path: &str) -> Result<String, glib::Error> {
    glib::file_get_contents(path).map(|bytes| text(&bytes))
}

// Bytes read as a C string
pub fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

// FileUtils.set_contents
pub fn set_contents(path: &str, contents: &str) -> Result<(), glib::Error> {
    glib::file_set_contents(path, contents.as_bytes())
}

// FileUtils.set_data
pub fn set_data(path: &str, data: &[u8]) -> Result<(), glib::Error> {
    glib::file_set_contents(path, data)
}

// FileUtils.read_link
pub fn read_link(path: &str) -> Result<String, glib::Error> {
    let c = cstr(path);
    let mut error = std::ptr::null_mut();
    unsafe {
        let target = gffi::g_file_read_link(c.as_ptr(), &mut error);
        if target.is_null() {
            return Err(glib::translate::FromGlibPtrFull::from_glib_full(error));
        }
        Ok(take_gstring(target))
    }
}

// Environment.get_variable
pub fn getenv(name: &str) -> Option<String> {
    glib::getenv(name).map(|v| v.to_string_lossy().into_owned())
}

// Environment.find_program_in_path
pub fn find_program(name: &str) -> Option<String> {
    glib::find_program_in_path(name).map(|p| p.to_string_lossy().into_owned())
}

pub fn user_data_dir() -> String {
    glib::user_data_dir().to_string_lossy().into_owned()
}

pub fn user_config_dir() -> String {
    glib::user_config_dir().to_string_lossy().into_owned()
}

pub fn home_dir() -> String {
    glib::home_dir().to_string_lossy().into_owned()
}

pub fn system_data_dirs() -> Vec<String> {
    glib::system_data_dirs()
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

pub fn system_config_dirs() -> Vec<String> {
    glib::system_config_dirs()
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

pub fn user_name() -> String {
    glib::user_name().to_string_lossy().into_owned()
}

// string.strip (): g_strstrip removes ASCII white space only
pub fn strip(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c'))
}

// string.down ()
pub fn down(s: &str) -> String {
    let c = cstr(s);
    unsafe { take_gstring(gffi::g_utf8_strdown(c.as_ptr(), -1)) }
}

// string.make_valid () of file contents read as a C string
pub fn make_valid(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    unsafe { take_gstring(gffi::g_utf8_make_valid(bytes.as_ptr().cast(), end as isize)) }
}

// string.split (): g_strsplit gives no pieces for an empty string
pub fn split<'a>(s: &'a str, separator: &str) -> Vec<&'a str> {
    if s.is_empty() {
        Vec::new()
    } else {
        s.split(separator).collect()
    }
}

// Shell.quote
pub fn shell_quote(s: &str) -> String {
    glib::shell_quote(s).to_string_lossy().into_owned()
}

// File.new_for_path (path).get_uri ()
pub fn path_to_uri(path: &str) -> String {
    gio::prelude::FileExt::uri(&gio::File::for_path(path)).to_string()
}

// Regex.match_simple
pub fn regex_match_simple(pattern: &str, s: &str) -> bool {
    glib::Regex::match_simple(
        pattern,
        s,
        glib::RegexCompileFlags::empty(),
        glib::RegexMatchFlags::empty(),
    )
}

// unichar.isalpha () and isalnum ()
pub fn unichar_isalpha(c: char) -> bool {
    unsafe { gffi::g_unichar_isalpha(c as u32) != 0 }
}

pub fn unichar_isalnum(c: char) -> bool {
    unsafe { gffi::g_unichar_isalnum(c as u32) != 0 }
}

// Names in a folder, skipping ones that are not valid UTF-8
pub fn read_dir_names(path: &str) -> Option<Vec<String>> {
    let dir = std::fs::read_dir(path).ok()?;
    Some(
        dir.filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect(),
    )
}

// Whether the variable is set to more than white space; returns it stripped
pub fn getenv_stripped(name: &str) -> Option<String> {
    getenv(name)
        .map(|value| strip(&value).to_owned())
        .filter(|value| !value.is_empty())
}

pub fn user_cache_dir() -> String {
    glib::user_cache_dir().to_string_lossy().into_owned()
}

pub fn tmp_dir() -> String {
    glib::tmp_dir().to_string_lossy().into_owned()
}

pub fn is_executable(path: &str) -> bool {
    file_test(path, gffi::G_FILE_TEST_IS_EXECUTABLE)
}

pub fn is_regular(path: &str) -> bool {
    file_test(path, gffi::G_FILE_TEST_IS_REGULAR)
}

pub fn is_symlink(path: &str) -> bool {
    file_test(path, gffi::G_FILE_TEST_IS_SYMLINK)
}

pub fn is_absolute(path: &str) -> bool {
    path.starts_with('/')
}

// Posix.realpath, None when a part of the path is missing
pub fn realpath(path: &str) -> Option<String> {
    std::fs::canonicalize(path)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

// realpath (path) ?? path
pub fn resolve(path: &str) -> String {
    realpath(path).unwrap_or_else(|| path.to_owned())
}

// Posix.chmod
pub fn chmod(path: &str, mode: u32) -> bool {
    let c = cstr(path);
    unsafe { libc::chmod(c.as_ptr(), mode as libc::mode_t) == 0 }
}

// The number at the start of the text, as int64.parse (text, 10): 0 without
// digits, the nearest limit when it does not fit.
pub fn parse_int64(s: &str) -> i64 {
    let c = cstr(s);
    unsafe { gffi::g_ascii_strtoll(c.as_ptr(), std::ptr::null_mut(), 10) }
}

// int.parse (): atoi, 32 bits
pub fn parse_int(s: &str) -> i32 {
    parse_int64(s) as i32
}

// fnmatch ()
pub fn fnmatch(pattern: &str, text: &str, flags: c_int) -> bool {
    let (pattern, text) = (cstr(pattern), cstr(text));
    unsafe { libc::fnmatch(pattern.as_ptr(), text.as_ptr(), flags) == 0 }
}

// Microseconds since 1970, and seconds
pub fn real_time() -> i64 {
    glib::real_time()
}

pub fn now() -> i64 {
    glib::real_time() / 1_000_000
}

pub fn sha256(data: &[u8]) -> String {
    checksum(glib::ChecksumType::Sha256, data)
}

pub fn checksum(kind: glib::ChecksumType, data: &[u8]) -> String {
    let mut checksum = glib::Checksum::new(kind).expect("a checksum type GLib knows");
    checksum.update(data);
    checksum.string().unwrap_or_default().to_string()
}

// null and "" mean the same for most optional values
pub fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

// value != null && value.strip () != "", stripped
pub fn non_blank(value: Option<&str>) -> Option<&str> {
    value.map(strip).filter(|value| !value.is_empty())
}

// Posix.strerror (Posix.errno). Call right after the failed call.
pub fn errno_text() -> String {
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    strerror(errno)
}

pub fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

pub fn strerror(errno: i32) -> String {
    unsafe {
        CStr::from_ptr(gffi::g_strerror(errno))
            .to_string_lossy()
            .into_owned()
    }
}

// `uname -m`
pub fn machine() -> String {
    unsafe {
        let mut name: libc::utsname = std::mem::zeroed();
        libc::uname(&mut name);
        CStr::from_ptr(name.machine.as_ptr())
            .to_string_lossy()
            .into_owned()
    }
}

// Close a descriptor and mark it closed
pub fn close_fd(fd: &mut c_int) {
    if *fd >= 0 {
        unsafe { libc::close(*fd) };
        *fd = -1;
    }
}

/// The value of a string key in a dictionary (a{s*}), out of its variant box.
pub fn variant_lookup(dict: &glib::Variant, key: &str) -> Option<glib::Variant> {
    if !dict.type_().is_array() || !dict.type_().element().is_dict_entry() {
        return None;
    }
    let entry = dict
        .iter()
        .find(|entry| entry.child_value(0).str() == Some(key))?;
    let value = entry.child_value(1);
    // as_variant () logs a critical for a value that is not boxed.
    if value.is_type(glib::VariantTy::VARIANT) {
        value.as_variant()
    } else {
        Some(value)
    }
}

/// Filename.canonicalize (): "." and ".." taken out, links left alone.
pub fn canonicalize_filename(path: &str) -> String {
    let path = cstr(path);
    unsafe {
        take_gstring(gffi::g_canonicalize_filename(
            path.as_ptr(),
            std::ptr::null(),
        ))
    }
}

pub fn shell_parse(line: &str) -> Result<Vec<String>, glib::Error> {
    let argv = glib::shell_parse_argv(line)?;
    Ok(argv
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect())
}

/// The files a shell pattern names.
pub fn glob(pattern: &str) -> Vec<String> {
    let pattern = cstr(pattern);
    // SAFETY: glob fills the struct, whose paths are copied before it is freed.
    unsafe {
        let mut found: libc::glob_t = std::mem::zeroed();
        let mut paths = Vec::new();
        if libc::glob(pattern.as_ptr(), 0, None, &mut found) == 0 {
            for i in 0..found.gl_pathc {
                let path = CStr::from_ptr(*found.gl_pathv.add(i));
                paths.push(path.to_string_lossy().into_owned());
            }
        }
        libc::globfree(&mut found);
        paths
    }
}

/// The session bus. GLib would end this process, and a sandboxed app with it, when a bus
/// closes.
pub fn session_bus() -> Result<gio::DBusConnection, glib::Error> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    bus.set_exit_on_close(false);
    Ok(bus)
}

/// The decoded parameters of an encoded query, None when it is malformed. A repeated one keeps its
/// last value.
pub fn uri_params(query: &str) -> Option<HashMap<String, String>> {
    use glib::translate::*;
    // SAFETY: the query is passed with its length, and the table is ours.
    unsafe {
        let table = glib::ffi::g_uri_parse_params(
            query.as_ptr().cast(),
            query.len() as isize,
            c"&".as_ptr(),
            glib::ffi::G_URI_PARAMS_NONE,
            std::ptr::null_mut(),
        );
        (!table.is_null()).then(|| HashMap::from_glib_full(table))
    }
}
