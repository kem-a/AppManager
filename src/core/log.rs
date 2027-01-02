//! warning () and debug () as Vala has them: GLib's log, no domain, with file and line.
//! G_MESSAGES_DEBUG=all shows debug messages.

#[macro_export]
macro_rules! warning {
    ($($arg:tt)*) => {
        $crate::glib::g_log!($crate::glib::LogLevel::Warning, "{}:{}: {}", file!(), line!(), format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => {
        $crate::glib::g_log!($crate::glib::LogLevel::Debug, "{}:{}: {}", file!(), line!(), format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! message {
    ($($arg:tt)*) => {
        $crate::glib::g_log!($crate::glib::LogLevel::Message, "{}:{}: {}", file!(), line!(), format_args!($($arg)*))
    };
}

/// stderr.printf (). Unlike eprintln! it does not panic when stderr is gone.
#[macro_export]
macro_rules! printerr {
    ($($arg:tt)*) => {{
        use ::std::io::Write;
        let _ = ::std::writeln!(::std::io::stderr(), $($arg)*);
    }};
}

/// stdout.printf (), with the same exception for a closed pipe.
#[macro_export]
macro_rules! printout {
    ($($arg:tt)*) => {{
        use ::std::io::Write;
        let _ = ::std::writeln!(::std::io::stdout(), $($arg)*);
    }};
}
