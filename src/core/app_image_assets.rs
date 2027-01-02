//! What is inside an AppImage: payload format and offset, and extraction through
//! unsquashfs or dwarfsextract.

use std::collections::HashSet;
use std::fs::File;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::Path;
use std::sync::OnceLock;

use crate::app_paths;
use crate::appstream_identity::AppStreamIdentity;
use crate::debug;
use crate::desktop_entry::DesktopEntry;
use crate::error::{Error, Kind, Result};
use crate::file_utils;
use crate::spawn::{self, Output};
use crate::util::{self, build_filename};
use crate::warning;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetsError {
    DesktopFileMissing,
    IconFileMissing,
    ApprunFileMissing,
    SymlinkLoop,
    SymlinkLimitExceeded,
    ExtractionFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppImageFormat {
    Squashfs,
    Dwarfs,
}

const DIRICON_NAME: &str = ".DirIcon";
const MAX_SYMLINK_ITERATIONS: usize = 5;
// The metadata sidecar is a fixed 128 KiB slot after the runtime. The payload offset must
// not move when the sidecar changes, otherwise zsync delta updates would treat the whole
// payload as changed.
const METADATA_SLOT_SIZE: i64 = 128 * 1024;
const SQUASHFS_SUPERBLOCK_SIZE: usize = 96;
const SQFS_MAGIC: &[u8] = b"hsqs";
const DWARFS_MAGIC: &[u8] = b"DWARFS";

fn assets_error(kind: AssetsError, message: impl Into<String>) -> Error {
    Error::new(Kind::Assets(kind), message)
}

fn read_at(file: &File, offset: i64, length: usize) -> Option<Vec<u8>> {
    let mut data = vec![0; length];
    file.read_exact_at(&mut data, u64::try_from(offset).ok()?)
        .ok()?;
    Some(data)
}

/// The payload format, None when the file is not an AppImage.
pub fn detect_format(path: &str) -> Option<AppImageFormat> {
    let offset = get_payload_offset(path)?;
    let file = File::open(path).ok()?;
    let magic = read_at(&file, offset, 4)?;
    if magic == SQFS_MAGIC {
        return Some(AppImageFormat::Squashfs);
    }
    (read_at(&file, offset, 6)? == DWARFS_MAGIC).then_some(AppImageFormat::Dwarfs)
}

/// Where the SquashFS or DwarFS data starts, from the ELF header. None on failure.
pub fn get_payload_offset(path: &str) -> Option<i64> {
    let file = File::open(path)
        .inspect_err(|e| debug!("Failed to get AppImage payload offset: {e}"))
        .ok()?;
    // The legacy AppImage magic ("AI" at e_ident[8..9]) is not required. Newer static-pie
    // runtimes leave the ELF e_ident padding zeroed (spec-compliant), so the payload magic
    // at the computed offset (see detect_format) validates the file.
    let header = read_at(&file, 0, 64)?;
    if !header.starts_with(b"\x7fELF") {
        return None;
    }
    let big_endian = header[5] == 2;
    let number = |at: usize, length: usize| {
        let bytes = &header[at..at + length];
        let join = |value: u64, byte: &u8| value << 8 | u64::from(*byte);
        if big_endian {
            bytes.iter().fold(0, join)
        } else {
            bytes.iter().rev().fold(0, join)
        }
    };
    // e_shoff, e_shentsize and e_shnum of a 64-bit or a 32-bit header
    let (table, entry_size, entries) = match header[4] {
        2 => (number(40, 8), number(58, 2), number(60, 2)),
        1 => (number(32, 4), number(46, 2), number(48, 2)),
        _ => return None,
    };
    let offset = i64::try_from(table)
        .ok()?
        .checked_add((entry_size * entries) as i64)?;
    Some(skip_metadata_sidecar(&file, offset)).filter(|offset| *offset > 0)
}

fn le(bytes: &[u8], at: usize, length: usize) -> u64 {
    bytes[at..at + length]
        .iter()
        .rev()
        .fold(0, |value, byte| value << 8 | u64::from(*byte))
}

/// The bytes_used value of a valid SquashFS 4.0 superblock.
fn squashfs_bytes_used(superblock: &[u8], file_size: i64, offset: i64) -> Option<i64> {
    let inodes = le(superblock, 4, 4);
    let block_size = le(superblock, 12, 4);
    let compression = le(superblock, 20, 2);
    let version = (le(superblock, 28, 2), le(superblock, 30, 2));
    let bytes_used = i64::try_from(le(superblock, 40, 8)).ok()?;
    let valid = superblock.starts_with(SQFS_MAGIC)
        && version == (4, 0)
        && inodes != 0
        && (4096..=1024 * 1024).contains(&block_size)
        && block_size.is_power_of_two()
        && (1..=6).contains(&compression)
        && bytes_used >= SQUASHFS_SUPERBLOCK_SIZE as i64
        && offset <= file_size
        && bytes_used <= file_size - offset;
    valid.then_some(bytes_used)
}

fn is_valid_dwarfs_header(header: &[u8]) -> bool {
    header.starts_with(DWARFS_MAGIC) && header[6] == 2 && header[7] <= 6
}

/// The payload offset for the fixed metadata-slot layout:
///
///   offset                                  metadata SquashFS
///   offset + bytes_used .. offset + 128 KiB zero padding
///   offset + 128 KiB                        DwarFS payload
///
/// The metadata image must be a SquashFS 4.0 filesystem whose bytes_used value fits in the
/// slot, and the padding must be zero. The DwarFS payload header is also validated, so
/// arbitrary trailer text that happens to contain a magic sequence is never selected.
fn skip_metadata_sidecar(file: &File, offset: i64) -> i64 {
    let payload = || {
        let superblock = read_at(file, offset, SQUASHFS_SUPERBLOCK_SIZE)?;
        let file_size = i64::try_from(file.metadata().ok()?.len()).ok()?;
        let bytes_used = squashfs_bytes_used(&superblock, file_size, offset)?;
        let payload = offset + METADATA_SLOT_SIZE;
        if bytes_used > METADATA_SLOT_SIZE || payload > file_size {
            return None;
        }
        let padding = read_at(
            file,
            offset + bytes_used,
            (METADATA_SLOT_SIZE - bytes_used) as usize,
        )?;
        let valid = padding.iter().all(|byte| *byte == 0)
            && is_valid_dwarfs_header(&read_at(file, payload, 8)?);
        valid.then_some(payload)
    };
    match payload() {
        Some(payload) => {
            debug!("Skipping SquashFS metadata sidecar at {offset}; DwarFS payload at {payload}");
            payload
        }
        None => offset,
    }
}

fn subdir(root: &str, name: &str) -> String {
    let dir = build_filename(&[root, name]);
    util::mkdir_with_parents(&dir, 0o755);
    dir
}

pub fn extract_desktop_entry(appimage_path: &str, temp_root: &str) -> Result<String> {
    let root = subdir(temp_root, "desktop");
    let extracted = extract_entry(appimage_path, &root, "*.desktop");
    match find_file_in_root(&root, ".desktop") {
        Some(path) if extracted => resolve_symlink(&path, appimage_path, &root),
        _ => Err(assets_error(
            AssetsError::DesktopFileMissing,
            "No .desktop file found in AppImage root",
        )),
    }
}

/// All .desktop files from the AppImage's applications directory. Standard AppImages keep
/// these under usr/share/applications/; sharun-packed AppImages (e.g. anylinux Visual Studio
/// Code) drop the usr prefix and use share/applications/. Both layouts are searched,
/// deduplicated by filename. For the multi-desktop-entry support of issue #106 (e.g. WPS
/// Office components).
pub fn extract_extra_desktop_entries(appimage_path: &str, temp_root: &str) -> Vec<String> {
    let root = subdir(temp_root, "extra_desktop");
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for rel_dir in ["usr/share/applications", "share/applications"] {
        if !extract_entry(appimage_path, &root, &format!("{rel_dir}/*.desktop")) {
            continue;
        }
        let apps_dir = build_filename(&[&root, rel_dir]);
        for name in util::read_dir_names(&apps_dir).unwrap_or_default() {
            let path = build_filename(&[&apps_dir, &name]);
            if !name.ends_with(".desktop") || seen.contains(&name) || util::is_dir(&path) {
                continue;
            }
            if !util::is_symlink(&path) {
                results.push(path);
                seen.insert(name);
                continue;
            }
            match resolve_symlink(&path, appimage_path, &root) {
                Ok(resolved) => {
                    results.push(resolved);
                    seen.insert(name);
                }
                Err(e) => debug!("Skipping unresolvable extra desktop symlink {path}: {e}"),
            }
        }
    }
    results
}

/// Whether the AppImage ships `bin_name` as a command in its executable directory. Standard
/// AppImages use usr/bin/; sharun-packed AppImages drop the usr prefix and use bin/.
///
/// This is what tells an app's own components apart from the background helpers that its
/// bundled runtime merely references: a multi-component AppImage ships a real command for
/// each component, whereas the service .desktop files a runtime drags along point at
/// binaries that live under libexec, or are not in the AppImage at all.
pub fn has_bundled_binary(appimage_path: &str, temp_root: &str, bin_name: &str) -> bool {
    let name = util::strip(bin_name);
    if name.is_empty() || name.contains('/') {
        return false;
    }
    let root = subdir(temp_root, "bin_probe");
    ["usr/bin", "bin"].iter().any(|dir| {
        let rel_path = build_filename(&[dir, name]);
        extract_entry(appimage_path, &root, &rel_path);
        util::exists(&build_filename(&[&root, &rel_path]))
    })
}

/// A named icon from the AppImage's icon themes: <share>/icons/hicolor/<size>/apps/ with the
/// largest size first, then <share>/pixmaps/, where <share> is usr/share (standard layout)
/// or share (sharun-packed layout).
pub fn extract_named_icon(appimage_path: &str, temp_root: &str, icon_name: &str) -> Option<String> {
    util::non_blank(Some(icon_name))?;
    let root = build_filename(&[temp_root, "named_icons", icon_name]);
    util::mkdir_with_parents(&root, 0o755);
    const SIZES: [&str; 10] = [
        "512x512", "256x256", "192x192", "128x128", "96x96", "64x64", "48x48", "32x32", "24x24",
        "16x16",
    ];
    for share in ["usr/share", "share"] {
        let hicolor = SIZES
            .iter()
            .map(|size| format!("icons/hicolor/{size}/apps/{icon_name}.png"));
        let others = [
            format!("icons/hicolor/scalable/apps/{icon_name}.svg"),
            format!("pixmaps/{icon_name}.png"),
            format!("pixmaps/{icon_name}.svg"),
        ];
        for rel in hicolor.chain(others) {
            let rel = format!("{share}/{rel}");
            let path = build_filename(&[&root, &rel]);
            if extract_entry(appimage_path, &root, &rel) && util::is_regular(&path) {
                return Some(path);
            }
        }
    }
    None
}

/// Every file in the AppImage's icon themes whose name starts with one of `id_prefixes`,
/// from both AppDir layouts.
///
/// These are the icons a packaged app resolves by name at runtime: tray icons
/// ("<app-id>-tray-symbolic"), notification and window icons. Flatpak makes them work by
/// exporting $FLATPAK_ID* files into the host's icon theme; an AppImage has no such export,
/// so without this the shell cannot resolve the names (e.g. a StatusNotifierItem tray icon
/// shows up blank). The installer mirrors the Flatpak rule and copies the matches into
/// ~/.local/share/icons.
///
/// The paths are relative to the icons root (e.g.
/// "hicolor/symbolic/apps/io.foo-tray-symbolic.svg"), so the caller can join them onto the
/// destination theme directory. Symlinked matches are replaced in place by a copy of their
/// target's content, keeping the advertised name.
pub fn extract_theme_icons(
    appimage_path: &str,
    temp_root: &str,
    id_prefixes: &[String],
) -> Vec<String> {
    let mut results = Vec::new();
    if id_prefixes.is_empty() {
        return results;
    }
    let root = subdir(temp_root, "theme_icons");
    for share in ["usr/share", "share"] {
        // '**' walks the whole tree; sharun/dwarfs images need it because a single '*' does
        // not descend in their glob dialect. '*' stays as the fallback for images whose
        // extractor rejects '**'.
        if !extract_entry(appimage_path, &root, &format!("{share}/icons/**")) {
            extract_entry(appimage_path, &root, &format!("{share}/icons/*"));
        }
        let icons_dir = build_filename(&[&root, share, "icons"]);
        if util::is_dir(&icons_dir) {
            collect_theme_icons(&icons_dir, "", id_prefixes, &mut results);
        }
    }
    results
}

fn collect_theme_icons(
    icons_root: &str,
    rel_dir: &str,
    id_prefixes: &[String],
    results: &mut Vec<String>,
) {
    for name in util::read_dir_names(&build_filename(&[icons_root, rel_dir])).unwrap_or_default() {
        let rel = if rel_dir.is_empty() {
            name.clone()
        } else {
            format!("{rel_dir}/{name}")
        };
        let path = build_filename(&[icons_root, &rel]);
        if util::is_dir(&path) {
            // Never descend through a link: theme trees do not use them, and one pointing
            // back up would recurse forever.
            if !util::is_symlink(&path) {
                collect_theme_icons(icons_root, &rel, id_prefixes, results);
            }
            continue;
        }
        if !id_prefixes
            .iter()
            .any(|prefix| name.starts_with(prefix.as_str()))
            || results.contains(&rel)
        {
            continue;
        }
        if util::is_symlink(&path) && !materialize_theme_symlink(&path) {
            debug!("Skipping unresolvable theme icon symlink {path}");
            continue;
        }
        if util::is_regular(&path) {
            results.push(rel);
        }
    }
}

/// Replaces a symlinked theme icon with a copy of its target's content so the exported file
/// is self-contained (its target may not be exported under that name). Only plain relative
/// targets are followed; anything else is left out.
fn materialize_theme_symlink(path: &str) -> bool {
    let Ok(target) = util::read_link(path) else {
        return false;
    };
    if target.is_empty()
        || target.starts_with('/')
        || target.contains("..")
        || !util::is_regular(path)
    {
        return false;
    }
    // A directory link on the way could still lead out of the extracted tree.
    let (Some(resolved), Some(parent)) =
        (util::realpath(path), util::realpath(&util::dirname(path)))
    else {
        return false;
    };
    if !resolved.starts_with(&format!("{parent}/")) {
        return false;
    }
    let copied = std::fs::read(path)
        .and_then(|data| std::fs::remove_file(path).and_then(|()| std::fs::write(path, data)));
    if let Err(e) = &copied {
        debug!("Failed to materialize theme icon symlink {path}: {e}");
    }
    copied.is_ok()
}

pub fn extract_icon(appimage_path: &str, temp_root: &str) -> Result<String> {
    let root = subdir(temp_root, "icon");
    // .DirIcon first (AppImage spec standard)
    if extract_entry(appimage_path, &root, DIRICON_NAME) {
        let path = build_filename(&[&root, DIRICON_NAME]);
        if file_utils::exists(&path) {
            return resolve_symlink(&path, appimage_path, &root);
        }
    }
    for suffix in [".png", ".svg"] {
        if extract_entry(appimage_path, &root, &format!("*{suffix}"))
            && let Some(path) = find_file_in_root(&root, suffix)
        {
            return resolve_symlink(&path, appimage_path, &root);
        }
    }
    Err(assets_error(
        AssetsError::IconFileMissing,
        "No icon file (.DirIcon, .png, or .svg) found in AppImage root",
    ))
}

pub fn extract_apprun(appimage_path: &str, temp_root: &str) -> Option<String> {
    let root = subdir(temp_root, "apprun");
    let path = build_filename(&[&root, "AppRun"]);
    if !extract_entry(appimage_path, &root, "AppRun") || !file_utils::exists(&path) {
        return None;
    }
    resolve_symlink(&path, appimage_path, &root)
        .inspect_err(|e| warning!("Failed to extract AppRun: {e}"))
        .ok()
}

pub fn extract_version_from_metainfo(
    appimage_path: &str,
    temp_root: &str,
    desktop_id_hint: Option<&str>,
    app_name_hint: Option<&str>,
) -> Option<String> {
    let file = best_metainfo_file(appimage_path, temp_root, desktop_id_hint, app_name_hint)?;
    parse_metainfo_version(&file)
}

pub fn extract_summary_from_metainfo(
    appimage_path: &str,
    temp_root: &str,
    desktop_id_hint: Option<&str>,
    app_name_hint: Option<&str>,
) -> Option<String> {
    let file = best_metainfo_file(appimage_path, temp_root, desktop_id_hint, app_name_hint)?;
    parse_metainfo_summary(&file)
}

pub fn extract_appstream_id(
    appimage_path: &str,
    temp_root: &str,
    desktop_id: &str,
    app_name: Option<&str>,
) -> Option<String> {
    let mut selector = AppStreamIdentity::new(desktop_id, app_name);
    selector.add_directory(&ensure_metainfo_extracted(appimage_path, temp_root));
    selector.matched_id()
}

/// Get Info's App ID: the matched AppStream ID, else the bundled desktop file name.
pub fn extract_app_id(appimage_path: &str) -> Option<String> {
    let lookup = |temp_dir: &str| -> Result<Option<String>> {
        let desktop = extract_desktop_entry(appimage_path, temp_dir)?;
        let desktop_id = util::basename(&desktop);
        let name = DesktopEntry::open(&desktop).name;
        Ok(
            extract_appstream_id(appimage_path, temp_dir, &desktop_id, name.as_deref())
                .or_else(|| desktop_id.strip_suffix(".desktop").map(str::to_owned)),
        )
    };
    with_temp_dir("appmgr-appid-", lookup).unwrap_or_else(|e| {
        debug!("App ID lookup failed for {appimage_path}: {e}");
        None
    })
}

/// Runs `work` with a scratch folder that is removed afterwards.
pub fn with_temp_dir<T>(prefix: &str, work: impl FnOnce(&str) -> Result<T>) -> Result<T> {
    let dir = file_utils::create_temp_dir(prefix)?;
    let result = work(&dir);
    file_utils::remove_dir_recursive(&dir);
    result
}

fn ensure_metainfo_extracted(appimage_path: &str, temp_root: &str) -> String {
    let root = build_filename(&[temp_root, "metainfo"]);
    let marker = build_filename(&[&root, ".extracted"]);
    if util::exists(&marker) {
        return root;
    }
    util::mkdir_with_parents(&root, 0o755);
    for pattern in [
        "usr/share/metainfo/*.metainfo.xml",
        "usr/share/metainfo/*.appdata.xml",
        "usr/share/appdata/*.appdata.xml",
        "share/metainfo/*.metainfo.xml",
        "share/metainfo/*.appdata.xml",
    ] {
        extract_entry(appimage_path, &root, pattern);
    }
    if let Err(e) = util::set_contents(&marker, "") {
        debug!("Could not mark metainfo extraction: {}", e.message());
    }
    root
}

pub fn ensure_apprun_present(extracted_root: &str) -> Result<String> {
    let path = build_filename(&[extracted_root, "AppRun"]);
    let message = if !file_utils::exists(&path) {
        "No AppRun entry point found in extracted AppImage"
    } else if util::is_dir(&path) {
        "AppRun entry point is a directory, expected executable"
    } else {
        return Ok(path);
    };
    Err(assets_error(AssetsError::ApprunFileMissing, message))
}

/// Whether the AppImage has the required root files: .desktop, icon and AppRun.
pub fn check_compatibility(appimage_path: &str) -> bool {
    if detect_format(appimage_path).is_none() {
        return false;
    }
    let check = |dir: &str| -> Result<bool> {
        let has = |name: &str| {
            extract_entry(appimage_path, dir, name)
                && file_utils::exists(&build_filename(&[dir, name]))
        };
        let has_suffix = |suffix: &str| {
            extract_entry(appimage_path, dir, &format!("*{suffix}"))
                && find_file_in_root(dir, suffix).is_some()
        };
        Ok(has_suffix(".desktop")
            && (has(DIRICON_NAME) || has_suffix(".png") || has_suffix(".svg"))
            && has("AppRun"))
    };
    with_temp_dir("appmgr-compat-", check).unwrap_or_else(|e| {
        debug!("Failed to create temp dir for compatibility check: {e}");
        false
    })
}

/// Everything, for the extracted install mode.
pub fn extract_all(appimage_path: &str, output_dir: &str) -> bool {
    match (
        detect_format(appimage_path),
        get_payload_offset(appimage_path),
    ) {
        (Some(AppImageFormat::Squashfs), Some(offset)) => {
            run_unsquashfs_extract(appimage_path, output_dir, None, offset)
        }
        // '**' walks the whole tree; a single '*' stops at the top level in the dwarfs glob
        // dialect and would leave an AppDir without usr/.
        (Some(AppImageFormat::Dwarfs), _) => {
            run_dwarfs_extract(appimage_path, output_dir, "**")
                || run_dwarfs_extract(appimage_path, output_dir, "*")
        }
        _ => false,
    }
}

/// SquashFS superblock statistics (compression, block size, inode count, ...) as the text of
/// `unsquashfs -stat`.
pub fn read_squashfs_stat(appimage_path: &str) -> Option<String> {
    if detect_format(appimage_path) != Some(AppImageFormat::Squashfs) {
        return None;
    }
    let offset = get_payload_offset(appimage_path)?.to_string();
    let output = run(&[unsquashfs_path()?, "-o", &offset, "-stat", appimage_path])?;
    // Some unsquashfs builds print -stat output on stderr.
    [output.stdout, output.stderr]
        .into_iter()
        .find(|text| !util::strip(text).is_empty())
}

fn extract_entry(appimage_path: &str, output_dir: &str, pattern: &str) -> bool {
    match (
        detect_format(appimage_path),
        get_payload_offset(appimage_path),
    ) {
        (Some(AppImageFormat::Dwarfs), _) | (None, None) => {
            run_dwarfs_extract(appimage_path, output_dir, pattern)
        }
        (Some(AppImageFormat::Squashfs), Some(offset)) => {
            run_unsquashfs_extract(appimage_path, output_dir, Some(pattern), offset)
        }
        // Try both when the format is unknown
        (_, offset) => {
            offset.is_some_and(|offset| {
                run_unsquashfs_extract(appimage_path, output_dir, Some(pattern), offset)
            }) || run_dwarfs_extract(appimage_path, output_dir, pattern)
        }
    }
}

fn unsquashfs_path() -> Option<&'static str> {
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    PATH.get_or_init(|| {
        app_paths::system_tool_dirs()
            .iter()
            .map(|dir| build_filename(&[dir, "unsquashfs"]))
            .find(|path| util::is_executable(path))
            .or_else(|| util::find_program("unsquashfs"))
    })
    .as_deref()
}

fn dwarfsextract_path() -> Option<&'static str> {
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    PATH.get_or_init(|| {
        app_paths::resolve_bundled_tool("", Some("APP_MANAGER_DWARFS_DIR"), "dwarfsextract")
    })
    .as_deref()
}

fn run(argv: &[&str]) -> Option<Output> {
    spawn::spawn_sync(None, argv, None, glib::SpawnFlags::SEARCH_PATH)
        .inspect_err(|e| debug!("Failed to run {}: {}", argv[0], e.message()))
        .ok()
}

fn run_unsquashfs_extract(
    appimage_path: &str,
    output_dir: &str,
    pattern: Option<&str>,
    offset: i64,
) -> bool {
    let Some(tool) = unsquashfs_path() else {
        return false;
    };
    // unsquashfs wants to create a new directory, so use a subdir
    let extract_dir = build_filename(&[output_dir, "squashfs-root"]);
    let offset = offset.to_string();
    let mut argv = vec![
        tool,
        "-o",
        &offset,
        "-no-progress",
        "-no-xattrs",
        "-d",
        &extract_dir,
        appimage_path,
    ];
    argv.extend(pattern.map(|pattern| pattern.trim_start_matches('/')));
    let Some(output) = run(&argv) else {
        return false;
    };
    if output.status != 0 {
        debug!("unsquashfs failed ({}): {}", output.status, output.stderr);
        return false;
    }
    make_dirs_writable(Path::new(&extract_dir));
    if let Err(e) = move_extracted_files(Path::new(&extract_dir), Path::new(output_dir)) {
        debug!("Failed to move extracted files: {e}");
    }
    true
}

fn run_dwarfs_extract(appimage_path: &str, output_dir: &str, pattern: &str) -> bool {
    let Some(tool) = dwarfsextract_path() else {
        return false;
    };
    let pattern = pattern.trim_start_matches('/');
    let Some(output) = run(&[
        tool,
        "-i",
        appimage_path,
        "-O",
        "auto",
        "--pattern",
        pattern,
        "-o",
        output_dir,
        "--log-level=error",
    ]) else {
        return false;
    };
    if output.status != 0 {
        if !output.stderr.contains("no filesystem found") {
            debug!(
                "dwarfsextract failed ({}): {}",
                output.status, output.stderr
            );
        }
        return false;
    }
    make_dirs_writable(Path::new(output_dir));
    true
}

fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|info| info.is_dir())
}

/// The extractors keep the packed directory modes, and nothing can be moved out of or added
/// to a read-only directory. Nix builds pack all of them as 0555 (issue #277).
pub fn make_dirs_writable(path: &Path) {
    let Ok(info) = path.symlink_metadata() else {
        return;
    };
    if !info.is_dir() {
        return;
    }
    let mode = (info.permissions().mode() & 0o777) | 0o700;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    match std::fs::read_dir(path) {
        Ok(entries) => entries
            .flatten()
            .for_each(|entry| make_dirs_writable(&entry.path())),
        Err(e) => debug!("Failed to open {}: {e}", path.display()),
    }
}

// Real paths, not strings: a payload may hold names that are not UTF-8.
fn move_extracted_files(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        if is_real_dir(&source) {
            if is_real_dir(&target) {
                move_extracted_files(&source, &target)?;
                continue;
            }
            // rename () does not put a directory over a file.
            let _ = std::fs::remove_file(&target);
        }
        std::fs::rename(&source, &target)?;
    }
    std::fs::remove_dir(from)
}

fn find_file_in_root(directory: &str, suffix: &str) -> Option<String> {
    util::read_dir_names(directory)?
        .into_iter()
        .filter(|name| name.ends_with(suffix))
        .map(|name| build_filename(&[directory, &name]))
        .find(|path| !util::is_dir(path))
}

fn resolve_symlink(path: &str, appimage_path: &str, extract_root: &str) -> Result<String> {
    let failed = |message: String| assets_error(AssetsError::ExtractionFailed, message);
    if !file_utils::exists(path) {
        return Err(failed(format!("File does not exist: {path}")));
    }
    // Not followed: a link whose target happens to exist on the host must not pass as a
    // regular file, or the caller would copy that host file.
    if !util::is_symlink(path) {
        return Ok(path.to_owned());
    }
    let mut visited = HashSet::from([util::basename(path)]);
    let mut current = path.to_owned();
    for _ in 0..MAX_SYMLINK_ITERATIONS {
        let target = util::read_link(&current)
            .map_err(|e| failed(format!("Unable to read symlink: {}", e.message())))?;
        let normalized = normalize_path(&target)
            .ok_or_else(|| failed(format!("Invalid symlink target: {target}")))?;
        if !visited.insert(normalized.clone()) {
            return Err(assets_error(
                AssetsError::SymlinkLoop,
                format!("Symlink loop detected at: {normalized}"),
            ));
        }
        if !extract_entry(appimage_path, extract_root, &normalized) {
            return Err(failed(format!(
                "Failed to extract symlink target: {normalized}"
            )));
        }
        current = build_filename(&[extract_root, &normalized]);
        if !file_utils::exists(&current) {
            return Err(failed(format!("Symlink target not found: {normalized}")));
        }
        if !util::is_symlink(&current) {
            return Ok(current);
        }
    }
    Err(assets_error(
        AssetsError::SymlinkLimitExceeded,
        format!("Symlink chain exceeded {MAX_SYMLINK_ITERATIONS} iterations"),
    ))
}

/// The best match for the hints. Without one the first file found wins.
fn best_metainfo_file(
    appimage_path: &str,
    temp_root: &str,
    desktop_id_hint: Option<&str>,
    app_name_hint: Option<&str>,
) -> Option<String> {
    let mut files = Vec::new();
    collect_metainfo_files(
        &ensure_metainfo_extracted(appimage_path, temp_root),
        &mut files,
    );
    let mut best: Option<(i32, String)> = None;
    for path in files {
        let score = score_metainfo_file(&path, desktop_id_hint, app_name_hint);
        if best.as_ref().is_none_or(|(best, _)| score > *best) {
            best = Some((score, path));
        }
    }
    best.map(|(_, path)| path)
}

fn collect_metainfo_files(dir: &str, files: &mut Vec<String>) {
    for name in util::read_dir_names(dir).unwrap_or_default() {
        let path = build_filename(&[dir, &name]);
        if util::is_dir(&path) {
            collect_metainfo_files(&path, files);
        } else if name.ends_with(".metainfo.xml") || name.ends_with(".appdata.xml") {
            files.push(path);
        }
    }
}

fn score_metainfo_file(path: &str, desktop_id: Option<&str>, app_name: Option<&str>) -> i32 {
    let contents = match util::get_contents(path) {
        Ok(contents) => contents,
        Err(e) => {
            debug!("Failed to score metainfo file {path}: {}", e.message());
            return 1;
        }
    };
    if let Some(id) = util::non_blank(desktop_id) {
        let id = id.strip_suffix(".desktop").unwrap_or(id);
        let basename = util::basename(path);
        if !id.is_empty() {
            if basename == format!("{id}.metainfo.xml") || basename == format!("{id}.appdata.xml") {
                return 6;
            }
            let launchable = format!("<launchable type=\"desktop-id\">{id}.desktop</launchable>");
            if contents.contains(&launchable) {
                return 5;
            }
            if contents.contains(&format!("<id>{id}</id>")) {
                return 4;
            }
        }
    }
    match util::non_blank(app_name) {
        Some(name) if contents.contains(&format!("<name>{name}</name>")) => 3,
        _ => 1,
    }
}

fn parse_metainfo_summary(path: &str) -> Option<String> {
    let contents = util::get_contents(path).ok()?;
    let (_, rest) = contents.split_once("<summary>")?;
    let (summary, _) = rest.split_once("</summary>")?;
    util::non_blank(Some(summary)).map(str::to_owned)
}

fn parse_metainfo_version(path: &str) -> Option<String> {
    let contents = util::get_contents(path).ok()?;
    let start = contents
        .find("<release version")
        .or_else(|| contents.find("<release "))?;
    let (tag, _) = contents[start..].split_once('>')?;
    let (rest, quote) = match tag.split_once("version=\"") {
        Some((_, rest)) => (rest, '"'),
        None => (tag.split_once("version='")?.1, '\''),
    };
    let (version, _) = rest.split_once(quote)?;
    util::non_blank(Some(version)).map(str::to_owned)
}

/// A link target as a path inside the AppImage, never leaving its root.
fn normalize_path(raw_path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in util::strip(raw_path).split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}
