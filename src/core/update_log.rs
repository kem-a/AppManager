use std::io::Write;

use crate::app_paths;
use crate::util;

const MAX_SIZE: u64 = 1024 * 1024;
const KEEP: u32 = 3;

pub fn append(message: &str) {
    let path = app_paths::updates_log_file();
    rotate_if_needed(&path);
    let time = glib::DateTime::now_local().and_then(|now| now.format("%FT%T%z"));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path);
    if let (Ok(time), Ok(mut file)) = (time, file) {
        let _ = file.write_all(format!("{time} {message}\n").as_bytes());
    }
}

fn rotate_if_needed(path: &str) {
    if std::fs::metadata(path).map_or(0, |info| info.len()) < MAX_SIZE {
        return;
    }
    util::remove(&format!("{path}.{KEEP}"));
    for i in (1..KEEP).rev() {
        let _ = std::fs::rename(format!("{path}.{i}"), format!("{path}.{}", i + 1));
    }
    let _ = std::fs::rename(path, format!("{path}.1"));
}
