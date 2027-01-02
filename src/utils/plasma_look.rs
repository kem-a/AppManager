//! Plasma only: Breeze shapes and Plasma's color scheme, just above style.css (loaded by
//! adw::Application) and below the user's gtk.css (docs/kde-look.md).

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

use app_manager_core::{util, warning};

// libadwaita background, Plasma name, libadwaita foreground, Plasma name
const COLOR_PAIRS: [[&str; 4]; 7] = [
    [
        "window_bg_color",
        "theme_bg_color_breeze",
        "window_fg_color",
        "theme_fg_color_breeze",
    ],
    [
        "view_bg_color",
        "theme_base_color_breeze",
        "view_fg_color",
        "theme_text_color_breeze",
    ],
    [
        "popover_bg_color",
        "theme_bg_color_breeze",
        "popover_fg_color",
        "theme_fg_color_breeze",
    ],
    [
        "dialog_bg_color",
        "theme_bg_color_breeze",
        "dialog_fg_color",
        "theme_fg_color_breeze",
    ],
    [
        "sidebar_bg_color",
        "theme_bg_color_breeze",
        "sidebar_fg_color",
        "theme_fg_color_breeze",
    ],
    [
        "sidebar_backdrop_color",
        "theme_unfocused_bg_color_breeze",
        "sidebar_fg_color",
        "theme_fg_color_breeze",
    ],
    [
        "accent_bg_color",
        "theme_selected_bg_color_breeze",
        "accent_fg_color",
        "theme_selected_fg_color_breeze",
    ],
];

// kde.css variable, Plasma name (Breeze buttons and switches)
const BUTTON_VARS: [[&str; 2]; 5] = [
    ["kde-button-bg", "theme_button_background_normal_breeze"],
    ["kde-button-border", "borders_breeze"],
    ["kde-button-hover", "theme_button_decoration_hover_breeze"],
    ["kde-button-focus", "theme_button_decoration_focus_breeze"],
    ["kde-negative", "error_color_breeze"],
];

// Under KWin's bar the main window's header bars (the only ones in a split view) take
// Plasma's header color, as Dolphin's toolbar does. On small windows it read as a fat title
// bar. State, background, foreground.
const HEADERS: [[&str; 3]; 2] = [
    [
        "",
        "theme_header_background_breeze",
        "theme_header_foreground_breeze",
    ],
    [
        ":backdrop",
        "theme_header_background_backdrop_breeze",
        "theme_header_foreground_backdrop_breeze",
    ],
];

thread_local! {
    static COLORS_MONITOR: RefCell<Option<gio::FileMonitor>> = const { RefCell::new(None) };
}

pub fn on_plasma() -> bool {
    util::getenv("XDG_CURRENT_DESKTOP").is_some_and(|desktop| desktop.contains("KDE"))
}

/// Call once, at startup.
pub fn enable() {
    let Some(display) = gdk::Display::default().filter(|_| on_plasma()) else {
        return;
    };
    let add = |provider: &gtk::CssProvider, offset| {
        gtk::style_context_add_provider_for_display(
            &display,
            provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + offset,
        );
    };
    for (name, offset) in [("kde.css", 1), ("kde-flat.css", 2)] {
        let provider = gtk::CssProvider::new();
        provider.load_from_resource(&format!("/com/github/AppManager/{name}"));
        add(&provider, offset);
    }

    // Plasma writes its scheme to colors.css as *_breeze names that
    // libadwaita never reads (KDE bug 507722), and a running app keeps their
    // old values after a scheme switch. So copy the values and follow the file.
    let path = glib::user_config_dir().join("gtk-4.0").join("colors.css");
    let colors = gtk::CssProvider::new();
    load_colors(&colors, &path);
    add(&colors, 1);
    let monitor = gio::File::for_path(&path)
        .monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        .inspect_err(|e| warning!("Unable to watch {}: {e}", path.display()));
    let Ok(monitor) = monitor else {
        return;
    };
    monitor.connect_changed(move |_, _, _, event| {
        use gio::FileMonitorEvent as Event;
        // Plasma rewrites the file in place: reload once the write is done
        if matches!(
            event,
            Event::ChangesDoneHint | Event::Created | Event::Deleted
        ) {
            load_colors(&colors, &path);
        }
    });
    COLORS_MONITOR.set(Some(monitor));
}

// No colors.css: libadwaita keeps its own colors
fn load_colors(provider: &gtk::CssProvider, path: &Path) {
    let contents = std::fs::read_to_string(path).unwrap_or_default();
    provider.load_from_string(&colors_css(&contents));
}

// libadwaita colors and kde.css variables from the text of Plasma's colors.css
pub fn colors_css(contents: &str) -> String {
    let plasma: HashMap<&str, &str> = contents.lines().filter_map(parse_define_color).collect();
    let mut css = String::new();
    // A background is only mapped together with its foreground
    for [bg_name, bg_key, fg_name, fg_key] in COLOR_PAIRS {
        if let (Some(bg), Some(fg)) = (plasma.get(bg_key), plasma.get(fg_key)) {
            css += &format!("@define-color {bg_name} {bg};\n@define-color {fg_name} {fg};\n");
        }
    }
    // Missing ones fall back to libadwaita colors in kde.css
    let vars: String = BUTTON_VARS
        .iter()
        .filter_map(|[name, key]| {
            plasma
                .get(key)
                .map(|value| format!("  --{name}: {value};\n"))
        })
        .collect();
    if !vars.is_empty() {
        css += &format!(":root {{\n{vars}}}\n");
    }
    let shadow = match plasma.get("borders_breeze") {
        Some(border) => format!("inset 0 -1px {border}"),
        None => "none".into(),
    };
    for [state, bg_key, fg_key] in HEADERS {
        if let (Some(bg), Some(fg)) = (plasma.get(bg_key), plasma.get(fg_key)) {
            css += &format!(
                "window.kwin-frame overlay-split-view headerbar{state} {{ background-color: {bg}; color: {fg}; box-shadow: {shadow}; }}\n"
            );
        }
    }
    css
}

// "@define-color <name> #<hex>;" as (name, color)
fn parse_define_color(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix("@define-color")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let mut words = rest.split_whitespace();
    let name = words.next()?;
    let (color, _) = words.next()?.split_once(';')?;
    let hex = color.strip_prefix('#')?;
    let valid = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && (3..=8).contains(&hex.len())
        && hex.chars().all(|c| c.is_ascii_hexdigit());
    valid.then_some((name, color))
}

#[cfg(test)]
mod tests {
    use super::colors_css;

    #[test]
    fn maps_plasma_colors() {
        let contents = "\
@define-color theme_bg_color_breeze #202326;
@define-color theme_fg_color_breeze #fcfcfc;
@define-color theme_base_color_breeze #141618;
@define-color theme_selected_bg_color_breeze #3daee9;
@define-color borders_breeze #4d4d4d;
@define-color theme_button_decoration_hover_breeze @accent;
@define-color theme_unfocused_bg_color_breeze  #202326;
 @define-color error_color_breeze #da4453;
@define-color-x theme_text_color_breeze #fcfcfc;
@define-color theme_header_background_breeze #292c30;
@define-color theme_header_foreground_breeze #fcfcfc;
";
        // view and accent lack a foreground, hover is not a hex color, the
        // error color is indented and the text color has another keyword
        assert_eq!(
            colors_css(contents),
            "\
@define-color window_bg_color #202326;
@define-color window_fg_color #fcfcfc;
@define-color popover_bg_color #202326;
@define-color popover_fg_color #fcfcfc;
@define-color dialog_bg_color #202326;
@define-color dialog_fg_color #fcfcfc;
@define-color sidebar_bg_color #202326;
@define-color sidebar_fg_color #fcfcfc;
@define-color sidebar_backdrop_color #202326;
@define-color sidebar_fg_color #fcfcfc;
:root {
  --kde-button-border: #4d4d4d;
}
window.kwin-frame overlay-split-view headerbar { background-color: #292c30; color: #fcfcfc; box-shadow: inset 0 -1px #4d4d4d; }
"
        );
    }

    #[test]
    fn empty_without_colors() {
        assert_eq!(colors_css(""), "");
    }
}
