//! What an AppImage's embedded runtime needs in order to mount itself. uruntime mounts through a
//! user namespace when the setuid helper is missing, so it never counts as depending on FUSE.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{LazyLock, Mutex, PoisonError};

use crate::app_image_assets;
use crate::debug;
use crate::installation_record::{InstallMode, InstallationRecord};
use crate::util;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FuseRequirement {
    None,
    /// Classic AppImageKit runtime: dlopens libfuse.so.2.
    Fuse2,
    /// Static type2-runtime: needs a fusermount helper on $PATH.
    Fusermount,
}

// Markers found in the uncompressed runtime that precedes the payload.
const URUNTIME_MARKER: &[u8] = b"uruntime";
const FUSE2_MARKER: &[u8] = b"libfuse.so.2";
const FUSERMOUNT_MARKER: &[u8] = b"fusermount";

// Largest runtime seen in the wild is ~4 MB (uruntime with dwarfs).
const MAX_RUNTIME_BYTES: i64 = 8 * 1024 * 1024;

/// Classifies the runtime of an AppImage by scanning its ELF prefix. Results are cached per path
/// and modification time.
pub fn detect(appimage_path: &str) -> FuseRequirement {
    static CACHE: LazyLock<Mutex<HashMap<(String, i64), FuseRequirement>>> =
        LazyLock::new(Mutex::default);
    use std::os::unix::fs::MetadataExt;
    let mtime = std::fs::metadata(appimage_path).map_or(0, |info| info.mtime());
    let key = (appimage_path.to_owned(), mtime);
    let cache = || CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(known) = cache().get(&key) {
        return *known;
    }
    let requirement = probe_runtime(appimage_path);
    cache().insert(key, requirement);
    requirement
}

struct System {
    fusermount2: bool,
    fusermount3: bool,
    libfuse2: bool,
}

/// True when this system cannot satisfy the given requirement.
pub fn is_unmet(requirement: FuseRequirement) -> bool {
    static SYSTEM: LazyLock<System> = LazyLock::new(|| System {
        fusermount2: util::find_program("fusermount").is_some(),
        fusermount3: util::find_program("fusermount3").is_some(),
        // SAFETY: a plain library whose constructors have no preconditions.
        libfuse2: unsafe {
            let handle = libc::dlopen(c"libfuse.so.2".as_ptr(), libc::RTLD_LAZY);
            !handle.is_null() && {
                libc::dlclose(handle);
                true
            }
        },
    });
    match requirement {
        FuseRequirement::Fuse2 => !SYSTEM.libfuse2 || !SYSTEM.fusermount2,
        FuseRequirement::Fusermount => !SYSTEM.fusermount2 && !SYSTEM.fusermount3,
        FuseRequirement::None => false,
    }
}

/// True when the installed app depends on FUSE bits this system lacks.
pub fn record_cannot_mount(record: &InstallationRecord) -> bool {
    record.mode != InstallMode::Extracted
        && !util::strip(&record.installed_path).is_empty()
        && is_unmet(detect(&record.installed_path))
}

fn probe_runtime(appimage_path: &str) -> FuseRequirement {
    let offset = app_image_assets::get_payload_offset(appimage_path).unwrap_or(0);
    if offset <= 0 || offset > MAX_RUNTIME_BYTES {
        return FuseRequirement::None;
    }
    let mut runtime = vec![0; offset as usize];
    let read =
        std::fs::File::open(appimage_path).and_then(|mut file| file.read_exact(&mut runtime));
    if let Err(e) = read {
        debug!("Failed to read runtime of {appimage_path}: {e}");
        return FuseRequirement::None;
    }
    let contains = |marker: &[u8]| runtime.windows(marker.len()).any(|window| window == marker);
    if contains(URUNTIME_MARKER) {
        FuseRequirement::None
    } else if contains(FUSE2_MARKER) {
        FuseRequirement::Fuse2
    } else if contains(FUSERMOUNT_MARKER) {
        FuseRequirement::Fusermount
    } else {
        FuseRequirement::None
    }
}
