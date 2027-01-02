//! Version comparison and sanitizing.

use std::cmp::Ordering;

use crate::util;

/// The numeric part: "v1.2.3", "desktop-v1.2.3" and "1.2.3-beta" give "1.2.3".
pub fn sanitize(value: Option<&str>) -> Option<String> {
    let text = util::strip(value?);
    // A channel prefix ("desktop-v1.0") is skipped.
    let start = text.find(|c: char| c.is_ascii_digit()).unwrap_or(0);
    let mut text = &text[start..];
    if start == 0 {
        text = text.strip_prefix(['v', 'V']).unwrap_or(text);
    }
    let end = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    (end > 0).then(|| text[..end].to_owned())
}

pub fn compare(left: Option<&str>, right: Option<&str>) -> Ordering {
    let (a, b) = match (sanitize(left), sanitize(right)) {
        (None, None) => return Ordering::Equal,
        (None, _) => return Ordering::Less,
        (_, None) => return Ordering::Greater,
        (Some(a), Some(b)) => (a, b),
    };
    let left_parts: Vec<&str> = a.split('.').collect();
    let right_parts: Vec<&str> = b.split('.').collect();
    for i in 0..left_parts.len().max(right_parts.len()) {
        // CI run ids and timestamps exceed 32 bits. Base 10, or "08" is read as octal.
        let part = |parts: &[&str]| parts.get(i).map_or(0, |part| util::parse_int64(part));
        let order = part(&left_parts).cmp(&part(&right_parts));
        if order != Ordering::Equal {
            return order;
        }
    }
    // Same numbers: a pre-release ("2.0.0-beta1") is older than the release
    // ("2.0.0"), and beta1 is older than beta2. Any other suffix is ignored.
    prerelease(left).cmp(&prerelease(right))
}

const PRERELEASE_MARKERS: [(&str, i32); 9] = [
    ("dev", 1),
    ("nightly", 1),
    ("snapshot", 1),
    ("alpha", 2),
    ("a", 2),
    ("beta", 3),
    ("b", 3),
    ("pre", 4),
    ("rc", 4),
];
const RELEASE_STAGE: i32 = 5;

/// What follows the numeric part: the stage (dev < alpha < beta < rc < release) and its
/// number. A marker only counts when a digit, a separator or the end follows, so
/// "amd64" or "appimage" is no alpha.
fn prerelease(value: Option<&str>) -> (i32, i64) {
    let Some(value) = value else {
        return (RELEASE_STAGE, 0);
    };
    let text = util::down(util::strip(value));
    let rest = text
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
        .trim_start_matches(['-', '_', '+', '~', '.']);
    for (marker, stage) in PRERELEASE_MARKERS {
        let Some(after) = rest.strip_prefix(marker) else {
            continue;
        };
        let after = after.trim_start_matches(['-', '_', '.']);
        if after.is_empty() || after.starts_with(|c: char| c.is_ascii_digit()) {
            return (stage, util::parse_int64(after));
        }
    }
    (RELEASE_STAGE, 0)
}
