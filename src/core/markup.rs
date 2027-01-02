//! GMarkup as a list of events. The parser stays GLib's: which XML is well-formed
//! decides what a file may claim.

use std::ffi::{CStr, c_char, c_void};

use glib::ffi as gffi;
use glib::translate::FromGlibPtrFull;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Start {
        name: String,
        attributes: Vec<(String, String)>,
    },
    Text(String),
    End(String),
}

unsafe fn text(ptr: *const c_char) -> String {
    unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() }
}

// SAFETY (callbacks): GMarkup passes valid strings, NULL-terminated arrays of equal
// length, and the Vec given to g_markup_parse_context_new.
unsafe extern "C" fn start(
    _context: *mut gffi::GMarkupParseContext,
    name: *const c_char,
    mut names: *mut *const c_char,
    mut values: *mut *const c_char,
    data: gffi::gpointer,
    _error: *mut *mut gffi::GError,
) {
    unsafe {
        let mut attributes = Vec::new();
        while !(*names).is_null() {
            attributes.push((text(*names), text(*values)));
            names = names.add(1);
            values = values.add(1);
        }
        (*data.cast::<Vec<Event>>()).push(Event::Start {
            name: text(name),
            attributes,
        });
    }
}

unsafe extern "C" fn end(
    _context: *mut gffi::GMarkupParseContext,
    name: *const c_char,
    data: gffi::gpointer,
    _error: *mut *mut gffi::GError,
) {
    unsafe { (*data.cast::<Vec<Event>>()).push(Event::End(text(name))) }
}

unsafe extern "C" fn characters(
    _context: *mut gffi::GMarkupParseContext,
    content: *const c_char,
    length: usize,
    data: gffi::gpointer,
    _error: *mut *mut gffi::GError,
) {
    unsafe {
        let bytes = std::slice::from_raw_parts(content.cast::<u8>(), length);
        (*data.cast::<Vec<Event>>()).push(Event::Text(String::from_utf8_lossy(bytes).into_owned()));
    }
}

/// All events, or the error of malformed XML.
pub fn parse(xml: &str) -> Result<Vec<Event>, glib::Error> {
    let mut events: Vec<Event> = Vec::new();
    let mut parser: gffi::GMarkupParser = unsafe { std::mem::zeroed() };
    parser.start_element = Some(start);
    parser.end_element = Some(end);
    parser.text = Some(characters);
    unsafe {
        let data = (&raw mut events).cast::<c_void>();
        let context = gffi::g_markup_parse_context_new(
            &parser,
            gffi::G_MARKUP_TREAT_CDATA_AS_TEXT,
            data,
            None,
        );
        let mut error = std::ptr::null_mut();
        let ok = gffi::g_markup_parse_context_parse(
            context,
            xml.as_ptr().cast(),
            xml.len() as isize,
            &mut error,
        ) != 0
            && gffi::g_markup_parse_context_end_parse(context, &mut error) != 0;
        gffi::g_markup_parse_context_free(context);
        if !ok {
            return Err(glib::Error::from_glib_full(error));
        }
    }
    Ok(events)
}
