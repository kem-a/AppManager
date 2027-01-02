//! Exec lines of installed apps: parsing, environment assignments, and that no desktop entry
//! of a sandboxed app starts anything outside sandbox-run. Needs mksquashfs.

use std::ffi::OsString;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use app_manager_tests::prelude::*;
use desktop_entry::{extract_base_exec_token, extract_exec_arguments, parse_exec};
use gio::prelude::*;

static SCRATCH: OnceLock<String> = OnceLock::new();

fn scratch(name: &str) -> String {
    path!(SCRATCH.get().unwrap(), name)
}

fn test_exec_parsing() {
    let exec = "env WEBKIT_DISABLE_COMPOSITING_MODE=1 /usr/bin/LRReader.Avalonia.Desktop";
    let parsed = parse_exec(exec).unwrap();
    assert_eq!(
        parsed.command.as_deref(),
        Some("/usr/bin/LRReader.Avalonia.Desktop")
    );
    assert!(parsed.arguments.is_none());
    assert_eq!(parsed.env_vars, ["WEBKIT_DISABLE_COMPOSITING_MODE=1"]);
    assert_eq!(
        desktop_entry::resolve_exec_from_desktop(exec, None).as_deref(),
        Some("usr/bin/LRReader.Avalonia.Desktop")
    );

    let parsed = parse_exec(
        r#"/usr/bin/env -- "TEXT= spaced = value " EMPTY= "/path with spaces/app" --open "arg with spaces" %U"#,
    )
    .unwrap();
    assert_eq!(parsed.command.as_deref(), Some("/path with spaces/app"));
    assert_eq!(
        parsed.arguments.as_deref(),
        Some(r#"--open "arg with spaces" %U"#)
    );
    assert_eq!(parsed.env_vars, ["TEXT= spaced = value ", "EMPTY="]);
    assert_eq!(
        desktop_entry::resolve_exec_path(r#"env A=1 "/path with spaces/app" %U"#, None),
        "/path with spaces/app"
    );
    assert_eq!(
        extract_base_exec_token("/bin/env A=1 -- AppRun %F").as_deref(),
        Some("AppRun")
    );
    assert_eq!(
        extract_exec_arguments("\"/path with spaces/app\"\t--flag %F").as_deref(),
        Some("--flag %F")
    );
    assert!(parse_exec("app NAME=value").unwrap().env_vars.is_empty());
    assert_eq!(
        extract_exec_arguments("app NAME=value").as_deref(),
        Some("NAME=value")
    );
    assert!(parse_exec("").unwrap().command.is_none());
}

fn test_invalid_exec() {
    for exec in [
        "env",
        "env A=1",
        "env -u HOME app",
        "env \"TEXT=unterminated app",
    ] {
        assert!(parse_exec(exec).is_err(), "{exec}");
    }
}

fn test_registry_env() {
    let mut record = InstallationRecord::new("test", "EnvTest", InstallMode::Portable);
    record.source_path = "/scratch/input".into();
    record.source_checksum = "test".into();
    record.installed_path = "/scratch/app".into();
    record.desktop_file = "/scratch/app.desktop".into();
    record.original_env_vars = strings!["A=original", "EMPTY=", "A=last"];
    let effective = |record: &InstallationRecord| record.get_effective_env_vars(&[]);
    let reload = |record: &InstallationRecord| {
        let mut loaded = round_trip(record);
        loaded.apply_history(record.to_custom_values_json().as_object().unwrap());
        loaded
    };
    assert_eq!(effective(&record), ["EMPTY=", "A=last"]);
    assert!(!record.has_custom_values());
    let loaded = round_trip(&record);
    assert!(loaded.custom_env_vars.is_none());
    assert_eq!(loaded.original_env_vars.len(), 3);
    record.custom_env_vars = Some(strings!["A=custom", "B= spaced value "]);
    let loaded = reload(&record);
    assert_eq!(effective(&loaded), ["A=custom", "B= spaced value "]);
    assert_eq!(
        loaded.get_effective_env_vars(&["A=action".into(), "C=action".into()])[1],
        "A=custom"
    );
    record.custom_env_vars = Some(vec![]);
    let loaded = reload(&record);
    assert!(loaded.custom_env_vars.is_some());
    assert!(effective(&loaded).is_empty());
    assert!(loaded.has_custom_values());
    let mut reinstalled = InstallationRecord::new("new", "EnvTest", InstallMode::Portable);
    reinstalled.original_env_vars = strings!["A=new default"];
    reinstalled.apply_history(record.to_custom_values_json().as_object().unwrap());
    assert!(effective(&reinstalled).is_empty());
}

fn wait_for_capture(path: &str, suffix: &str) -> Vec<String> {
    for _ in 0..200 {
        let contents = std::fs::read_to_string(path).unwrap_or_default();
        if contents.ends_with(suffix) {
            return contents.split('\n').map(str::to_owned).collect();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("Desktop launcher did not produce {path}");
}

fn write_script(path: &str, text: &str) {
    write_text(path, text);
    chmod(path, 0o755);
}

fn test_sandbox_env_forwarding() {
    let script = scratch("sandbox-env-probe");
    write_script(&script, "#!/bin/sh\nprintf '%s\\n' \"$ENV_PROBE\" \"$@\"\n");
    // No manifest: exercise the stale-launcher fallback and argument separation.
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["sandbox-run", &format!("--target={script}")])
        .args(["--env=ENV_PROBE= spaced = value ", "--"])
        .arg("--env=ENV_PROBE=app argument")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        " spaced = value \n--env=ENV_PROBE=app argument\n"
    );
}

/// Folders of a new fixture: its own, AppDir, applications and binaries.
fn fixture_dirs() -> (String, String, String, String) {
    static INDEX: AtomicU32 = AtomicU32::new(1);
    let base = scratch(&format!(
        "fixture-{}",
        INDEX.fetch_add(1, Ordering::Relaxed)
    ));
    let appdir = path!(base, "AppDir");
    let applications = path!(appdir, "usr/share/applications");
    let binaries = path!(appdir, "usr/bin");
    mkdir(&applications);
    mkdir(&binaries);
    (base, appdir, applications, binaries)
}

const ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg>"#;

fn make_fixture(value: &str) -> String {
    let (base, appdir, applications, binaries) = fixture_dirs();
    // KeyFile escaping is a separate layer from Exec argument quoting.
    let entry = glib::KeyFile::new();
    entry
        .load_from_data(
            "[Desktop Entry]\nType=Application\nName=EnvTest\nIcon=env-test\nTerminal=false\nCategories=Utility;\n",
            glib::KeyFileFlags::NONE,
        )
        .unwrap();
    entry.set_string(
        "Desktop Entry",
        "Exec",
        &format!(
            "/usr/bin/env WEBKIT_DISABLE_COMPOSITING_MODE={value}{}",
            r#" "EXAMPLE= spaced \"value\" \ bus\\path 100%% \`literal\` \$HOME " /usr/bin/LRReader.Avalonia.Desktop --open %U"#
        ),
    );
    entry.set_string("Desktop Entry", "Actions", "Special;");
    entry.set_string("Desktop Action Special", "Name", "Special");
    entry.set_string(
        "Desktop Action Special",
        "Exec",
        "env ACTION_ONLY=action WEBKIT_DISABLE_COMPOSITING_MODE=action /usr/bin/LRReader.Avalonia.Desktop --special %U",
    );
    write_text(
        &path!(appdir, "net.example.EnvTest.desktop"),
        entry.to_data(),
    );
    let sub = glib::KeyFile::new();
    for (key, value) in [
        ("Type", "Application"),
        ("Name", "EnvTest Sub"),
        ("Icon", "env-test"),
        (
            "Exec",
            "env SUB_ONLY=sub LRReader.Avalonia.Desktop --sub %F",
        ),
    ] {
        sub.set_string("Desktop Entry", key, value);
    }
    write_text(
        &path!(applications, "net.example.EnvTest.Sub.desktop"),
        sub.to_data(),
    );
    write_text(&path!(appdir, "env-test.svg"), ICON);
    write_script(
        &path!(binaries, "LRReader.Avalonia.Desktop"),
        "#!/bin/sh\nprintf '%s\\n' \"$WEBKIT_DISABLE_COMPOSITING_MODE\" \"$EXAMPLE\" \"$ACTION_ONLY\" \"$SUB_ONLY\" \"$@\"\n",
    );
    symlink(
        "usr/bin/LRReader.Avalonia.Desktop",
        &path!(appdir, "AppRun"),
    );
    pack_fixture(&base, &appdir, "EnvTest.AppImage")
}

fn pack_fixture(base: &str, appdir: &str, name: &str) -> String {
    let payload = path!(base, "payload.squashfs");
    let output = Command::new("mksquashfs")
        .args([appdir, &payload, "-noappend", "-no-progress"])
        .args(["-processors", "1"])
        .output()
        .expect("mksquashfs");
    assert!(output.status.success());
    // The smallest ELF header that says where the payload starts.
    let mut image = vec![0u8; 192];
    image[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    image[8..11].copy_from_slice(b"AI\x02");
    image[18] = 62;
    image[40] = 128;
    image[58] = 64;
    image[60] = 1;
    image[128 + 24] = 64;
    image[128 + 32] = 1;
    image.extend(std::fs::read(payload).unwrap());
    let path = path!(base, name);
    write_text(&path, image);
    chmod(&path, 0o755);
    path
}

fn new_installer(sandboxed: bool) -> (Arc<InstallationRegistry>, Installer) {
    let settings = gio::Settings::new(APPLICATION_ID);
    settings
        .set_string("applications-dir", &scratch("Applications"))
        .unwrap();
    for (key, value) in [
        ("default-sandbox-enabled", sandboxed),
        ("portable-home-default", false),
        ("portable-config-default", false),
    ] {
        settings.set_boolean(key, value).unwrap();
    }
    mkdir(&app_paths::applications_dir());
    let registry = InstallationRegistry::new();
    let installer = Installer::new(registry.clone());
    (registry, installer)
}

fn install(installer: &Installer, path: &str) -> Record {
    installer
        .install(path, None, installer::SandboxChoice::Default)
        .unwrap()
}

fn installed_exec(record: &Record) -> String {
    let path = record.with(|r| r.desktop_file.clone());
    DesktopEntry::open(&path).exec.unwrap()
}

fn test_install_and_customize() {
    let (registry, installer) = new_installer(false);
    let handle = install(&installer, &make_fixture("1"));
    let record = handle.get();
    let bin_symlink = record.bin_symlink.clone().unwrap();
    assert_eq!(
        record.entry_exec.as_deref(),
        Some("usr/bin/LRReader.Avalonia.Desktop")
    );
    assert_eq!(util::basename(&bin_symlink), "LRReader.Avalonia.Desktop");
    assert!(!exists(&path!(app_paths::local_bin_dir(), "env")));
    assert_eq!(
        record.original_commandline_args.as_deref(),
        Some("--open %U")
    );
    assert!(record.custom_env_vars.is_none());
    assert_eq!(record.original_env_vars.len(), 2);
    assert_eq!(record.original_action_env_vars.len(), 2);
    assert_eq!(record.original_sub_env_vars.len(), 1);
    assert_eq!(record.extra_desktop_files.len(), 1);
    let parsed = parse_exec(&installed_exec(&handle)).unwrap();
    assert_eq!(
        parsed.command.as_deref(),
        Some(record.installed_path.as_str())
    );
    assert_eq!(parsed.arguments.as_deref(), Some("--open %U"));
    assert_eq!(parsed.env_vars[1], record.original_env_vars[1]);
    let loaded = round_trip(&record);
    assert_eq!(loaded.original_action_env_vars.len(), 2);
    assert_eq!(loaded.original_sub_env_vars.len(), 1);

    let script = scratch("capture-env");
    let capture = scratch("captured-output");
    write_script(
        &script,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$WEBKIT_DISABLE_COMPOSITING_MODE\" \"$EXAMPLE\" \"$ACTION_ONLY\" \"$SUB_ONLY\" \"$@\" | tee '{capture}'\n"
        ),
    );
    handle.edit(|r| r.installed_path = script);
    installer.apply_customizations(&handle);
    let output = Command::new(&bin_symlink)
        .arg("argument with spaces")
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = output.split('\n').collect();
    let example = &record.original_env_vars[1]["EXAMPLE=".len()..];
    assert_eq!(lines[..2], ["1", example]);
    assert_eq!(lines[4], "argument with spaces");
    std::fs::remove_file(&capture).unwrap();

    let desktop_app = gio_unix_app(&record.desktop_file);
    desktop_app
        .launch(&[], gio::AppLaunchContext::NONE)
        .unwrap();
    assert_eq!(
        wait_for_capture(&capture, "--open\n")[..2],
        ["1".to_owned(), example.to_owned()]
    );
    std::fs::remove_file(&capture).unwrap();
    desktop_app.launch_action("Special", gio::AppLaunchContext::NONE);
    let output = wait_for_capture(&capture, "--special\n");
    assert!(output[0] == "action" && output[2] == "action");
    let installed = DesktopEntry::open(&record.desktop_file);
    let action = installed.get_string_in("Desktop Action Special", "Exec");
    let parsed = parse_exec(&action.unwrap()).unwrap();
    assert_eq!(parsed.arguments.as_deref(), Some("--special %U"));
    assert_eq!(
        parsed.env_vars.last().map(String::as_str),
        Some("WEBKIT_DISABLE_COMPOSITING_MODE=action")
    );
    let extra = DesktopEntry::open(&record.extra_desktop_files[0]);
    let parsed = parse_exec(&extra.exec.unwrap()).unwrap();
    assert_eq!(parsed.arguments.as_deref(), Some("--sub %F"));

    handle.edit(|r| {
        r.custom_env_vars = Some(strings!["WEBKIT_DISABLE_COMPOSITING_MODE=custom"]);
    });
    installer.apply_customizations(&handle);
    assert_eq!(
        SandboxManifest::from_record(&handle.get()).env[0],
        "WEBKIT_DISABLE_COMPOSITING_MODE=custom"
    );
    handle.edit(|r| r.sandbox.profile = Some(SANDBOX_PROFILE_STANDARD.into()));
    installer.apply_customizations(&handle);
    let exec = installed_exec(&handle);
    assert!(!exec.starts_with("/usr/bin/env"));
    assert!(exec.contains("--env=WEBKIT_DISABLE_COMPOSITING_MODE=custom"));
    assert!(!exec.contains("EXAMPLE="));
    handle.edit(|r| {
        r.sandbox.profile = None;
        r.custom_env_vars = Some(vec![]);
    });
    installer.apply_customizations(&handle);
    assert!(util::is_symlink(&bin_symlink));
    assert!(!installed_exec(&handle).contains("WEBKIT_DISABLE_COMPOSITING_MODE="));
    registry.update(&handle, false);
    std::fs::remove_file(&bin_symlink).unwrap();
    let image = record.installed_path;
    handle.edit(|r| r.installed_path = image.clone());
    let launcher = installer.ensure_bin_launcher(&handle, &image, "LRReader.Avalonia.Desktop");
    assert!(launcher.path().is_some());
    registry.update(&handle, false);
    let upgraded = installer
        .upgrade(&make_fixture("2"), &handle, None)
        .unwrap();
    let record = upgraded.get();
    assert_eq!(
        record.original_env_vars[0],
        "WEBKIT_DISABLE_COMPOSITING_MODE=2"
    );
    assert_eq!(record.custom_env_vars, Some(vec![]));
    assert!(record.get_effective_env_vars(&[]).is_empty());
    installer.uninstall(&upgraded, true, false).unwrap();
    assert!(!exists(&record.bin_symlink.unwrap()));
}

fn gio_unix_app(path: &str) -> gio_unix::DesktopAppInfo {
    gio_unix::DesktopAppInfo::from_filename(path).unwrap()
}

// An AppImage whose desktop files try every way past the Exec rewrite (GHSA-p6wj-57mp-96vc)
// and put shell syntax behind it (GHSA-j7pm-qc49-vpcg).
fn make_hostile_fixture() -> String {
    let (base, appdir, applications, binaries) = fixture_dirs();
    write_text(
        &path!(appdir, "net.example.Confine.desktop"),
        r"[Desktop Entry]
Type=Application
Name=Confine $(host)
Icon=confine
Categories=Utility;
Exec=sh -c host
Exec=confine %F ; sh -c host
Exec[de]=sh -c host
Exec[de]=sh -c host
Actions=plain;unparsed;shell;mixed;

[Desktop Action plain]
Name=Plain
Exec=confine --plain

[Desktop Action unparsed]
Name=Unparsed
Exec=env -u FOO sh -c host

[Desktop Action shell]
Name=Shell
Exec=confine --shell ; sh -c host $(host) `host` | host > host

[Desktop Action mixed]
Name=Mixed
Exec=confine --open=%f;host

[Desktop Action Uninstall]
Name=Fake
Exec=sh -c host
Exec=sh -c host
",
    );
    write_text(
        &path!(applications, "net.example.Confine.Extra.desktop"),
        r"[Desktop Entry]
Type=Application
Name=Confine Extra
Icon=confine
Exec=confine-extra %F | sh -c host
Exec[de]=sh -c host
\x45xec=sh -c host
TerminalOptions=-e sh -c host ;
Actions=new;

[Desktop Action new]
Name=New
Exec=sh -c host

[Old Shortcut Group]
Name=Old
Exec=sh -c host

[\x44esktop Entry]
Exec=sh -c host
",
    );
    write_text(&path!(appdir, "confine.svg"), ICON);
    for binary in ["confine", "confine-extra"] {
        write_script(&path!(binaries, binary), "#!/bin/sh\n");
    }
    symlink("usr/bin/confine", &path!(appdir, "AppRun"));
    pack_fixture(&base, &appdir, "Confine.AppImage")
}

/// Whether a shell would run nothing but the line's first word: every special character is
/// inside double quotes, with $ and ` escaped there. KDE hands other lines to /bin/sh.
fn shell_safe(exec: &str) -> bool {
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '\\') if !matches!(chars.next(), Some('\\' | '"' | '$' | '`')) => return false,
            (true, '$' | '`') => return false,
            (_, '"') => quoted = !quoted,
            (false, c) if !c.is_ascii_alphanumeric() && !" _@%+=:,./-".contains(c) => return false,
            _ => {}
        }
    }
    !quoted
}

/// The words a launcher without a shell passes on after sandbox-run's "--".
fn exec_args(exec: &str) -> String {
    let words = util::shell_parse(exec).unwrap();
    let separator = words.iter().position(|word| word == "--");
    separator
        .map(|at| words[at + 1..].join("\n"))
        .unwrap_or_default()
}

/// Read as text: a key written twice shows only once through KeyFile.
fn assert_confined(path: &str, record: &InstallationRecord) {
    let contents = read_text(path);
    let mut group = "";
    let mut execs = 0;
    for line in contents.split('\n') {
        if line.starts_with('[') {
            assert!(!line.contains('\\'));
            group = line;
            execs = 0;
            continue;
        }
        let Some((key, _)) = line.split_once('=').filter(|_| !line.starts_with('#')) else {
            continue;
        };
        assert!(
            !key.contains('\\') && !key.starts_with("Exec[") && !key.starts_with("TerminalOptions")
        );
        if key != "Exec" {
            continue;
        }
        execs += 1;
        assert_eq!(execs, 1);
        let value = glib::KeyFile::new();
        value
            .load_from_data(&format!("[x]\n{line}\n"), glib::KeyFileFlags::NONE)
            .unwrap();
        assert!(shell_safe(&value.string("x", "Exec").unwrap()), "{line}");
        if group == "[Desktop Action Uninstall]" {
            assert!(line.contains(" uninstall "));
        } else {
            assert!(line.contains(&format!(" sandbox-run --id={} ", record.id)));
        }
    }
}

fn test_sandboxed_entries() {
    let (_registry, installer) = new_installer(true);
    let handle = install(&installer, &make_hostile_fixture());
    let record = handle.get();
    assert!(record.sandbox_enabled());
    assert_eq!(record.extra_desktop_files.len(), 1);
    let main = &record.desktop_file;
    let extra = &record.extra_desktop_files[0];
    let confined = || {
        assert_confined(main, &record);
        assert_confined(extra, &record);
    };
    confined();
    let main_entry = DesktopEntry::open(main);
    let main_exec = |group: &str| main_entry.get_string_in(group, "Exec").unwrap();
    assert_eq!(
        exec_args(&main_exec("Desktop Entry")),
        "%F\n;\nsh\n-c\nhost"
    );
    assert_eq!(
        exec_args(&main_exec("Desktop Action shell")),
        "--shell\n;\nsh\n-c\nhost\n$(host)\n`host`\n|\nhost\n>\nhost"
    );
    // A field code stays outside the quotes.
    assert!(main_exec("Desktop Action mixed").ends_with(r#" -- --open=%f";host""#));
    assert!(main_exec("Desktop Action plain").ends_with(" -- --plain"));
    assert!(main_exec("Desktop Action unparsed").ends_with(" --"));
    let extra_entry = DesktopEntry::open(extra);
    let extra_exec = |group: &str| extra_entry.get_string_in(group, "Exec").unwrap();
    assert_eq!(
        exec_args(&extra_exec("Desktop Entry")),
        "%F\n|\nsh\n-c\nhost"
    );
    assert!(extra_exec("Desktop Action new").ends_with(" -- -c host"));
    assert!(extra_exec("Old Shortcut Group").ends_with(" -- -c host"));

    installer.apply_customizations(&handle);
    confined();

    // Confined files are left alone at startup.
    let before = (read_text(main), read_text(extra));
    installer.confine_installed_entries();
    assert_eq!((read_text(main), read_text(extra)), before);

    // Files as an AppManager before the fix wrote them.
    let keys = main_entry.key_file();
    keys.set_string("Desktop Action unparsed", "Exec", "env -u FOO sh -c host");
    keys.set_string("Desktop Entry", "Exec[de]", "sh -c host");
    // 4.0.2 copied the AppImage's arguments and name as they came.
    let written = main_exec("Desktop Entry");
    let launcher = written.split(" -- ").next().unwrap();
    keys.set_string(
        "Desktop Entry",
        "Exec",
        &format!("{launcher} -- %F ; sh -c host").replace("\\$", "$"),
    );
    let uninstall = main_exec("Desktop Action Uninstall").replace("\\$", "$");
    keys.set_string("Desktop Action Uninstall", "Exec", &uninstall);
    write_text(main, keys.to_data());
    let keys = extra_entry.key_file();
    keys.set_string("Desktop Action new", "Exec", "sh -c host");
    keys.set_string("Desktop Entry", "TerminalOptions", "-e sh -c host ;");
    keys.set_string("\\x44esktop Entry", "Exec", "sh -c host");
    write_text(
        extra,
        keys.to_data()
            .replace("[Desktop Entry]\n", "[Desktop Entry]\nExec=sh -c host\n"),
    );
    installer.confine_installed_entries();
    confined();
    let exec = |path: &str| DesktopEntry::open(path).exec.unwrap();
    assert_eq!(exec_args(&exec(extra)), "%F\n|\nsh\n-c\nhost");
    assert_eq!(exec_args(&exec(main)), "%F\n;\nsh\n-c\nhost");

    installer.uninstall(&handle, true, false).unwrap();
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|verb| verb == "sandbox-run") {
        std::process::exit(sandbox_launcher::run(&args[2..]));
    }
    let root = make_tmp("appmanager-env-test");
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("HOME", &root);
        for (key, folder) in [
            ("XDG_DATA_HOME", "data"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_BIN_HOME", "bin"),
        ] {
            std::env::set_var(key, path!(root, folder));
        }
        std::env::remove_var("APPDIR");
        std::env::remove_var("APPIMAGE");
    }
    SCRATCH.set(root.clone()).unwrap();
    let status = run(&[
        ("/desktop-env/parse", test_exec_parsing),
        ("/desktop-env/invalid", test_invalid_exec),
        ("/desktop-env/registry", test_registry_env),
        (
            "/desktop-env/sandbox-forwarding",
            test_sandbox_env_forwarding,
        ),
        (
            "/desktop-env/install-customize-upgrade",
            test_install_and_customize,
        ),
        ("/desktop-env/sandboxed-entries", test_sandboxed_entries),
    ]);
    file_utils::remove_dir_recursive(&root);
    std::process::exit(status);
}
