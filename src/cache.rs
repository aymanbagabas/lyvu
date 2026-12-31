//! A disk cache for lyrics, song, and artist details, and images.
//!
//! Each entry is a JSON file in the user cache directory. An image entry
//! is the image file as it was downloaded. Only results that were found go
//! in the cache. A load shows the entry first, then asks the web again and
//! replaces it. `R` skips the entry.
//! An entry that is not read for [`UNUSED`] is removed when Lyvu starts, so
//! the cache does not grow without limit.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::net::Track;

/// Change this when the format of a cached type changes. Entries of other
/// versions are not read, and are removed when they are unused for long.
const VERSION: &str = "v1";

/// The time after which an unused entry is removed.
const UNUSED: Duration = Duration::from_secs(90 * 24 * 60 * 60);

#[derive(Serialize, Deserialize)]
struct Entry<T> {
    /// The full key, to detect two keys with the same hash.
    key: String,
    value: T,
}

/// Writes the entries of one load. A load that the user replaced, with `R`
/// or a new track, writes nothing, so that it cannot overwrite newer data.
pub struct Writer {
    kind: &'static str,
    key: String,
    generation: u64,
    current: Arc<AtomicU64>,
}

impl Writer {
    /// `current` holds the generation of the newest load.
    pub fn new(kind: &'static str, key: String, generation: u64, current: Arc<AtomicU64>) -> Self {
        Writer {
            kind,
            key,
            generation,
            current,
        }
    }

    pub fn load<T: DeserializeOwned>(&self) -> Option<T> {
        load(self.kind, &self.key)
    }

    pub fn store<T: Serialize>(&self, value: &T) {
        if self.current.load(Ordering::Relaxed) == self.generation {
            store(self.kind, &self.key, value);
        }
    }

    /// Reads a file entry, such as an image.
    pub fn load_bytes(&self) -> Option<Vec<u8>> {
        let path = path(self.kind, &self.key, "bin")?;
        let data = fs::read(&path).ok()?;
        touch(&path);
        Some(data)
    }

    pub fn store_bytes(&self, data: &[u8]) {
        if self.current.load(Ordering::Relaxed) == self.generation
            && let Some(path) = path(self.kind, &self.key, "bin")
        {
            write(&path, data);
        }
    }
}

/// The key of a track: the artist and the title that the player gives.
pub fn track_key(track: &Track) -> String {
    format!("{}\n{}", track.artist.trim(), track.title.trim()).to_lowercase()
}

/// The key of the artwork: the artist and the album, so that the tracks of
/// an album share one image. Without an album, it is the key of the track.
/// The empty line keeps an album key apart from the key of a track.
pub fn art_key(track: &Track) -> String {
    match track.album.as_deref().map(str::trim) {
        Some(album) if !album.is_empty() => {
            format!("{}\n\n{album}", track.artist.trim()).to_lowercase()
        }
        _ => track_key(track),
    }
}

fn load<T: DeserializeOwned>(kind: &str, key: &str) -> Option<T> {
    let path = path(kind, key, "json")?;
    let entry: Entry<T> = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
    if entry.key != key {
        return None;
    }
    touch(&path);
    Some(entry.value)
}

/// Writes an entry. A cache that cannot be written is not an error.
fn store<T: Serialize>(kind: &str, key: &str, value: &T) {
    let Some(path) = path(kind, key, "json") else {
        return;
    };
    let entry = Entry {
        key: key.to_owned(),
        value,
    };
    if let Ok(json) = serde_json::to_vec(&entry) {
        write(&path, &json);
    }
}

/// The time of the file tells when the entry was used last.
fn touch(path: &Path) {
    if let Ok(file) = fs::File::options().append(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn write(path: &Path, data: &[u8]) {
    // Write a new file, then move it, so that a reader never sees a part.
    // Each write has its own file, because two threads can write one key.
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}-{n}.tmp", std::process::id()));
    let _ = path
        .parent()
        .map(fs::create_dir_all)
        .transpose()
        .and_then(|_| fs::write(&tmp, data))
        .and_then(|_| fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        });
}

/// Removes the entries that were not used for [`UNUSED`].
pub fn prune() {
    if let Some(dir) = root() {
        prune_dir(&dir, SystemTime::now() - UNUSED);
    }
}

fn prune_dir(dir: &Path, before: SystemTime) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            prune_dir(&path, before);
            // Fails when the directory is not empty.
            let _ = fs::remove_dir(&path);
        } else if meta.modified().is_ok_and(|t| t < before) {
            let _ = fs::remove_file(&path);
        }
    }
}

fn path(kind: &str, key: &str, ext: &str) -> Option<PathBuf> {
    Some(
        root()?
            .join(VERSION)
            .join(kind)
            .join(format!("{:016x}.{ext}", fnv1a(key))),
    )
}

/// The cache directory of Lyvu.
fn root() -> Option<PathBuf> {
    let env = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    let base = if cfg!(target_os = "macos") {
        PathBuf::from(env("HOME")?).join("Library/Caches")
    } else if cfg!(windows) {
        PathBuf::from(env("LOCALAPPDATA")?)
    } else {
        env("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(env("HOME")?).join(".cache")))?
    };
    Some(base.join("lyvu"))
}

/// A hash that stays the same across Rust versions, unlike `DefaultHasher`.
fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tracks_of_an_album_share_the_art_key() {
        let track = |title: &str, album: Option<&str>| Track {
            title: title.into(),
            artist: "Supertramp".into(),
            album: album.map(Into::into),
            duration: None,
        };
        let album = Some("Crime of the Century");
        assert_eq!(
            art_key(&track("School", album)),
            art_key(&track("Bloody Well Right", album))
        );
        assert_eq!(
            art_key(&track("School", Some(" "))),
            track_key(&track("School", None))
        );
        assert_ne!(
            art_key(&track("School", Some("Dreamer"))),
            art_key(&track("Dreamer", None))
        );
    }

    #[test]
    fn prunes_only_unused_entries() {
        let dir = std::env::temp_dir().join(format!("lyvu-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (old, new) = (dir.join("v0/song/old.json"), dir.join("v1/song/new.json"));
        for file in [&old, &new] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "{}").unwrap();
        }
        let now = SystemTime::now();
        let file = fs::File::options().append(true).open(&old).unwrap();
        file.set_modified(now - UNUSED - Duration::from_secs(60))
            .unwrap();

        prune_dir(&dir, now - UNUSED);
        assert!(!dir.join("v0").exists());
        assert!(new.exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
