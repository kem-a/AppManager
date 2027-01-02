//! What an AppImage file says about itself: checksum, update info, architecture.

use std::fs::File;
use std::os::unix::fs::{FileExt, PermissionsExt};

use crate::error::{Error, Kind, Result};
use crate::file_utils;
use crate::util;
use crate::{debug, warning};

#[derive(Debug, Clone)]
pub struct AppImageMetadata {
    pub path: String,
    pub basename: String,
    pub display_name: String,
    pub is_executable: bool,
    pub checksum: String,
    pub update_info: Option<String>,
    pub architecture: Option<&'static str>,
}

fn read_at(file: &File, offset: u64, length: usize) -> std::io::Result<Vec<u8>> {
    let mut data = vec![0; length];
    file.read_exact_at(&mut data, offset)?;
    Ok(data)
}

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from(u32_at(data, at)) | u64::from(u32_at(data, at + 4)) << 32
}

/// The `.upd_info` ELF section, "zsync|https://example.com/App.AppImage.zsync" or
/// "gh-releases-zsync|owner|repo|latest|App-*x86_64.AppImage.zsync". 64-bit files only.
fn read_update_info(path: &str) -> std::io::Result<Option<String>> {
    const SECTION_HEADER: usize = 40; // up to and including sh_size
    let file = File::open(path)?;
    let header = read_at(&file, 0, 64)?;
    if !header.starts_with(b"\x7fELF\x02") {
        return Ok(None);
    }
    let table = u64_at(&header, 40);
    let entry_size = u64::from(u16_at(&header, 58));
    let entries = u16_at(&header, 60);
    let names_index = u16_at(&header, 62);
    if table == 0 || entries == 0 || names_index >= entries {
        return Ok(None);
    }
    let section = |index: u16| -> std::io::Result<(usize, u64, u64)> {
        let offset = table.saturating_add(u64::from(index) * entry_size);
        let data = read_at(&file, offset, SECTION_HEADER)?;
        Ok((
            u32_at(&data, 0) as usize,
            u64_at(&data, 24),
            u64_at(&data, 32),
        ))
    };
    let (_, names_offset, names_size) = section(names_index)?;
    // Section names take a few hundred bytes; the size comes from the file.
    let names = read_at(&file, names_offset, names_size.min(1 << 20) as usize)?;
    for index in 0..entries {
        let (name, offset, size) = section(index)?;
        let name = names.get(name..).unwrap_or(&[]);
        if name.split(|b| *b == 0).next() != Some(b".upd_info") {
            continue;
        }
        if size == 0 || size > 4096 {
            return Ok(None);
        }
        let text = util::text(&read_at(&file, offset, size as usize)?);
        return Ok(util::non_blank(Some(&text)).map(str::to_owned));
    }
    Ok(None)
}

pub fn extract_update_info(path: &str) -> Option<String> {
    read_update_info(path).unwrap_or_else(|e| {
        debug!("Failed to extract .upd_info: {e}");
        None
    })
}

/// From the ELF e_machine field, None for anything but the two supported ones.
pub fn detect_architecture(path: &str) -> Option<&'static str> {
    let header = File::open(path).and_then(|file| read_at(&file, 0, 20));
    match header {
        Ok(header) if header.starts_with(b"\x7fELF") => match u16_at(&header, 18) {
            0x3E => Some("x86_64"),
            0xB7 => Some("aarch64"),
            _ => None,
        },
        Ok(_) => None,
        Err(e) => {
            debug!("Failed to detect architecture: {e}");
            None
        }
    }
}

impl AppImageMetadata {
    pub fn new(path: &str) -> Result<Self> {
        if !file_utils::exists(path) {
            return Err(Error::new(
                Kind::File(glib::FileError::Noent),
                format!("AppImage not found: {path}"),
            ));
        }
        let basename = util::basename(path);
        let is_executable = match std::fs::metadata(path) {
            Ok(info) => info.permissions().mode() & 0o100 != 0,
            Err(e) => {
                warning!("Failed to query file mode: {e}");
                false
            }
        };
        Ok(AppImageMetadata {
            path: path.to_owned(),
            display_name: derive_name(&basename),
            checksum: file_utils::compute_checksum(path)?,
            is_executable,
            update_info: extract_update_info(path),
            architecture: detect_architecture(path),
            basename,
        })
    }

    pub fn is_architecture_compatible(&self) -> bool {
        self.architecture
            .is_none_or(|architecture| architecture == util::machine())
    }

    pub fn sanitized_basename(&self) -> String {
        let stem = self
            .basename
            .strip_suffix(".AppImage")
            .unwrap_or(&self.basename);
        // One dash per byte, so names from older versions stay the same.
        stem.bytes()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_') {
                    c as char
                } else {
                    '-'
                }
            })
            .collect()
    }
}

fn derive_name(filename: &str) -> String {
    let name = filename.strip_suffix(".AppImage").unwrap_or(filename);
    let name = name.replace(['-', '_'], " ");
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "AppImage".into(),
    }
}
