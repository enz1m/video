//! What was watched recently, and where to pick each one up again.

use super::Entry;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub(crate) const RECENT_LIMIT: usize = 30;

const RESUME_AFTER: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Recent {
    pub(crate) entry: Entry,
    pub(crate) title: String,
    // Zero means no resume point, including completed videos.
    pub(crate) position_ms: u64,
    pub(crate) duration_ms: Option<u64>,
    // When it was last played, in Unix milliseconds.
    pub(crate) played_at: i64,
    // Distinguishes completion from near-start entries, which also have zero position.
    #[serde(default)]
    pub(crate) finished: bool,
}

impl Recent {
    pub(crate) fn progress(&self) -> Option<f32> {
        let duration = self.duration_ms.filter(|ms| *ms > 0)?;
        Some((self.position_ms as f32 / duration as f32).clamp(0.0, 1.0))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct History {
    items: Vec<Recent>,
}

impl History {
    pub(crate) fn items(&self) -> &[Recent] {
        &self.items
    }

    pub(crate) fn local_items(&self) -> impl Iterator<Item = (usize, &Recent)> + Clone {
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| matches!(item.entry, Entry::File(_)))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    // Positions under ten seconds or within the credits threshold are stored as zero.
    pub(crate) fn record(
        &mut self,
        entry: &Entry,
        title: &str,
        position: Duration,
        duration: Option<Duration>,
        now: i64,
    ) {
        let finished = is_finished(position, duration);
        let position = if finished || position < RESUME_AFTER {
            Duration::ZERO
        } else {
            position
        };
        let duration_ms = duration.map(millis);
        self.items.retain(|item| {
            !entries_match_for_dedup(&item.entry, item.duration_ms, entry, duration_ms)
        });
        self.items.insert(
            0,
            Recent {
                entry: entry.clone(),
                title: title.to_owned(),
                position_ms: millis(position),
                duration_ms: duration.map(millis),
                played_at: now,
                finished,
            },
        );
        self.items.truncate(RECENT_LIMIT);
    }

    pub(crate) fn resume_point(&self, entry: &Entry) -> Option<Duration> {
        self.items
            .iter()
            .find(|item| &item.entry == entry)
            .map(|item| Duration::from_millis(item.position_ms))
            .filter(|position| !position.is_zero())
    }

    pub(crate) fn remove(&mut self, entry: &Entry) -> bool {
        let before = self.items.len();
        self.items.retain(|item| &item.entry != entry);
        self.items.len() != before
    }

    pub(crate) fn thumbnail_keys(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|item| thumbnail_key(&item.entry))
            .collect()
    }

    pub(crate) fn clear_local(&mut self) {
        self.items
            .retain(|item| !matches!(item.entry, Entry::File(_)));
    }

    pub(crate) fn sanitize(&mut self) {
        self.items.truncate(RECENT_LIMIT);
    }
}

// The file name an entry's thumbnail is stored under: an FNV-1a hash of
// its path or address, stable across runs and Rust versions.
pub(crate) fn thumbnail_key(entry: &Entry) -> String {
    let bytes: Vec<u8> = match entry {
        Entry::File(path) => [b"f:".as_slice(), path.as_os_str().as_encoded_bytes()].concat(),
        Entry::Url(url) => [b"u:".as_slice(), url.as_bytes()].concat(),
    };
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

// Within the last 5 % or the last 15 s, whichever is shorter: the credits.
fn is_finished(position: Duration, duration: Option<Duration>) -> bool {
    duration.is_some_and(|duration| {
        let tail = (duration / 20).min(Duration::from_secs(15));
        position.saturating_add(tail) >= duration
    })
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Whether `path` lies inside a Flatpak document-portal mount
/// (`/run/flatpak/doc/<id>/...` or `/run/user/<uid>/doc/<id>/...`).
pub(crate) fn is_document_portal_path(path: &std::path::Path) -> bool {
    use std::path::Component;
    let mut parts = path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.as_encoded_bytes()),
        _ => None,
    });
    if !path.is_absolute() || parts.next() != Some(b"run") {
        return false;
    }
    match parts.next() {
        Some(b"flatpak") => parts.next() == Some(b"doc") && parts.next().is_some(),
        Some(b"user") => {
            parts
                .next()
                .is_some_and(|uid| !uid.is_empty() && uid.iter().all(u8::is_ascii_digit))
                && parts.next() == Some(b"doc")
                && parts.next().is_some()
        }
        _ => false,
    }
}

fn portal_relative_parent(path: &std::path::Path) -> Option<String> {
    use std::path::Component;
    let parts: Vec<&std::ffi::OsStr> = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    let skip = if parts
        .first()
        .is_some_and(|p| p.as_encoded_bytes() == b"run")
    {
        match parts.get(1).map(|p| p.as_encoded_bytes()) {
            Some(b"flatpak") if parts.get(2).is_some_and(|p| p.as_encoded_bytes() == b"doc") => 4,
            Some(b"user") if parts.get(3).is_some_and(|p| p.as_encoded_bytes() == b"doc") => 5,
            _ => return None,
        }
    } else {
        return None;
    };
    if parts.len() <= skip + 1 {
        return None;
    }
    let parent_parts = &parts[skip..parts.len() - 1];
    let mut buf = std::path::PathBuf::new();
    for part in parent_parts {
        buf.push(part);
    }
    Some(buf.display().to_string())
}

/// Human-readable location subtitle for a recent item, hiding raw Flatpak
/// document-portal mount prefixes (`/run/flatpak/doc/<id>`).
pub(crate) fn display_location(entry: &Entry) -> String {
    match entry {
        Entry::File(path) => {
            if is_document_portal_path(path) {
                return portal_relative_parent(path).unwrap_or_default();
            }
            let Some(parent) = path.parent() else {
                return String::new();
            };
            if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from)
                && let Ok(rel) = parent.strip_prefix(&home)
            {
                return if rel.as_os_str().is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{}", rel.display())
                };
            }
            parent.display().to_string()
        }
        Entry::Url(url) => url.clone(),
    }
}

fn entries_match_for_dedup(
    existing: &Entry,
    existing_duration: Option<u64>,
    incoming: &Entry,
    incoming_duration: Option<u64>,
) -> bool {
    if existing == incoming {
        return true;
    }
    let (Entry::File(old), Entry::File(new)) = (existing, incoming) else {
        return false;
    };
    if !(is_document_portal_path(old) || is_document_portal_path(new)) {
        return false;
    }
    let same_name = old.file_name().is_some() && old.file_name() == new.file_name();
    let compatible_duration = match (existing_duration, incoming_duration) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    };
    same_name && compatible_duration
}

#[cfg(test)]
mod portal_history_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn document_portal_paths_hide_raw_mount_and_deduplicate_recent_entries() {
        let portal = Entry::File(PathBuf::from(
            "/run/flatpak/doc/IQiUbSaa9A7nbQok8k2pmQ/demo_with_subs.mkv",
        ));
        let host = Entry::File(PathBuf::from(
            "/home/user/Videos/Samples/demo_with_subs.mkv",
        ));
        assert_eq!(display_location(&portal), "");
        assert_eq!(
            display_location(&Entry::File(PathBuf::from(
                "/run/flatpak/doc/IQiUbSaa9A7nbQok8k2pmQ/Samples/demo_with_subs.mkv",
            ))),
            "Samples"
        );

        let mut history = History::default();
        history.record(
            &host,
            "demo_with_subs.mkv",
            Duration::from_secs(15),
            Some(Duration::from_secs(60)),
            100,
        );
        history.record(
            &portal,
            "demo_with_subs.mkv",
            Duration::from_secs(20),
            Some(Duration::from_secs(60)),
            200,
        );
        assert_eq!(
            history.items().len(),
            1,
            "portal and host opens of the same file must deduplicate"
        );
    }
}
