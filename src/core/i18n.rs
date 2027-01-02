//! Translations. gettext () stands for _() and i18n_f () for _("...").printf (...).

use std::ffi::{CString, c_char};
use std::sync::Once;

use crate::util;

pub const GETTEXT_PACKAGE: &str = "app-manager";

unsafe extern "C" {
    fn bindtextdomain(domain: *const c_char, dir: *const c_char) -> *mut c_char;
    fn bind_textdomain_codeset(domain: *const c_char, codeset: *const c_char) -> *mut c_char;
    fn textdomain(domain: *const c_char) -> *mut c_char;
}

fn setlocale(locale: &str) -> bool {
    let locale = CString::new(locale).unwrap_or_default();
    unsafe { !libc::setlocale(libc::LC_ALL, locale.as_ptr()).is_null() }
}

/// Call first in main, before any other thread exists.
pub fn i18n_init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // An unsupported locale falls back to UTF-8 C. The variables follow, so that
        // GTK's own setlocale (LC_ALL, "") does not warn about it.
        if !setlocale("") {
            let fallback = if setlocale("C.UTF-8") {
                "C.UTF-8"
            } else {
                setlocale("C");
                "C"
            };
            // SAFETY: no other thread yet
            unsafe {
                std::env::set_var("LC_ALL", fallback);
                std::env::set_var("LANG", fallback);
            }
        }
        let domain = util::cstr(GETTEXT_PACKAGE);
        let codeset = util::cstr("UTF-8");
        let dir = util::cstr(&locale_dir());
        unsafe {
            bindtextdomain(domain.as_ptr(), dir.as_ptr());
            bind_textdomain_codeset(domain.as_ptr(), codeset.as_ptr());
            textdomain(domain.as_ptr());
        }
    });
}

/// The current language code ("lv", "pt_BR"), None for C and POSIX.
pub fn locale_code() -> Option<String> {
    let mut best: Option<String> = None;
    for lang in glib::language_names() {
        // Without variants with an encoding ("lv_LV.UTF-8")
        if matches!(lang.as_str(), "C" | "POSIX" | "") || lang.contains('.') {
            continue;
        }
        // The shortest, "lv" over "lv_LV"
        if best.as_ref().is_none_or(|best| lang.len() < best.len()) {
            best = Some(lang.to_string());
        }
    }
    best
}

fn locale_dir() -> String {
    if let Some(appdir) = util::getenv("APPDIR").filter(|dir| !dir.is_empty()) {
        return util::build_filename(&[&appdir, "usr", "share", "locale"]);
    }
    // A local install or the build tree
    if let Ok(exe) = util::read_link("/proc/self/exe") {
        let local = util::build_filename(&[&util::dirname(&exe), "..", "share", "locale"]);
        if util::is_dir(&local) {
            return local;
        }
    }
    "/usr/share/locale".into()
}

pub fn gettext(msgid: &str) -> String {
    glib::dgettext(Some(GETTEXT_PACKAGE), msgid).to_string()
}

/// The translation with its printf placeholders replaced by `args`, which are already
/// text. A translator may reorder them (%2$s).
pub fn i18n_f(msgid: &str, args: &[&str]) -> String {
    let format = gettext(msgid);
    let mut result = String::with_capacity(format.len() + 32);
    let mut next = 0;
    let mut rest = format.as_str();
    while let Some(at) = rest.find('%') {
        result.push_str(&rest[..at]);
        let spec = &rest[at + 1..];
        if let Some(after) = spec.strip_prefix('%') {
            result.push('%');
            rest = after;
            continue;
        }
        let Some(end) = spec.find(|c: char| c.is_ascii_alphabetic()) else {
            result.push('%');
            rest = spec;
            continue;
        };
        let index = match spec[..end].split_once('$') {
            Some((number, _)) => number.parse::<usize>().unwrap_or(1).saturating_sub(1),
            None => {
                next += 1;
                next - 1
            }
        };
        result.push_str(args.get(index).copied().unwrap_or(""));
        // A length modifier (%ld) comes before the conversion.
        rest = spec[end..].trim_start_matches(['l', 'h']);
        rest = rest.get(1..).unwrap_or("");
    }
    result.push_str(rest);
    result
}
