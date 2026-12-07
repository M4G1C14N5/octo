//! The archive of ids the registry's LRU let go, `external-ids-evicted.jsonl` beside
//! `external-ids.json`.
//!
//! The registry is the only thing that knows an id is ours, and its LRU holds 10,000 ids. An id
//! it trims is still in the app that was handed it: an album's tracks, a search's songs, a
//! chart, a heart. Before this archive, the next stream or cover of such an id was relayed to
//! Navidrome as a library id and answered with error 70 "data not found", so a cached album or
//! queue skipped track after track. The archive keeps every trimmed routing on disk, one JSON
//! line each, with only an id → offset index in memory, and the registry asks it on a lookup
//! miss ([`super::ExternalIdRegistry::lookup`]).
//!
//! Bounds: at most [`IdArchive::MAX_IDS`] ids, the oldest archived going first. The file is
//! append-only and is rewritten with the indexed lines alone once it holds more than twice as
//! many lines as the index (and at least [`IdArchive::COMPACT_MIN_LINES`]).

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use octo_core::soulseek::SoulseekRouting;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

/// One line of the archive.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct ArchivedLine {
    id: String,
    routing: Option<SoulseekRouting>,
}

/// Only the id of a line, for reading the index at start without keeping the routings.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct ArchivedId {
    id: String,
}

pub struct IdArchive {
    path: PathBuf,
    inner: Mutex<Inner>,
    max_ids: usize,
}

#[derive(Default)]
struct Inner {
    /// Id → byte offset of its newest line, oldest archived first.
    index: IndexMap<String, u64>,
    /// Lines in the file, the stale ones included.
    lines: usize,
    /// The file's length: where the next line starts.
    len: u64,
}

impl IdArchive {
    /// How many ids the archive holds at most.
    pub const MAX_IDS: usize = 100_000;

    /// The file is never compacted while it holds fewer lines than this.
    pub const COMPACT_MIN_LINES: usize = 1_000;

    /// The archive beside the registry's file at `registry_path`, read now.
    pub fn beside(registry_path: &Path) -> Self {
        Self::open(
            registry_path.with_file_name("external-ids-evicted.jsonl"),
            Self::MAX_IDS,
        )
    }

    /// The archive in the file at `path`, holding at most `max_ids` ids, read now. A line cut
    /// short by a crash is cut off the file, so the next line starts on a line of its own.
    pub fn open(path: PathBuf, max_ids: usize) -> Self {
        let archive = IdArchive {
            path,
            inner: Mutex::new(Inner::default()),
            max_ids: max_ids.max(1),
        };
        if let Err(e) = archive.load() {
            // An archive that will not read is an empty one, not a failure to boot.
            warn!("evicted id archive could not be read: {e}");
            *archive.inner.lock() = Inner::default();
        }
        archive
    }

    fn load(&self) -> io::Result<()> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut reader = BufReader::new(file);
        let mut inner = Inner::default();
        let mut offset = 0u64;
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            if read == 0 {
                break;
            }
            if line.last() != Some(&b'\n') {
                // The last line, cut short: dropped, and cut off the file below.
                break;
            }
            let at = offset;
            offset += read as u64;
            inner.lines += 1;
            if let Ok(parsed) = serde_json::from_slice::<ArchivedId>(&line)
                && !parsed.id.is_empty()
            {
                inner.index.shift_remove(&parsed.id);
                inner.index.insert(parsed.id, at);
            }
        }
        let on_disk = reader.get_ref().metadata()?.len();
        drop(reader);
        if on_disk > offset {
            OpenOptions::new().write(true).open(&self.path)?.set_len(offset)?;
        }
        inner.len = offset;
        while inner.index.len() > self.max_ids {
            inner.index.shift_remove_index(0);
        }
        let ids = inner.index.len();
        *self.inner.lock() = inner;
        if ids > 0 {
            info!("evicted id archive holds {ids} ids");
        }
        Ok(())
    }

    /// How many ids the archive holds.
    pub fn count(&self) -> usize {
        self.inner.lock().index.len()
    }

    /// Whether the archive holds `id`.
    pub fn contains(&self, id: &str) -> bool {
        self.inner.lock().index.contains_key(id)
    }

    /// Archives each routing under its id, as the newest; an id archived before is moved to the
    /// newest end with the new routing. The oldest go past [`Self::MAX_IDS`].
    pub fn put(&self, entries: &[(String, SoulseekRouting)]) -> io::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut inner = self.inner.lock();
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&self.path)?;
        let mut writer = BufWriter::new(file);
        let mut placed = Vec::with_capacity(entries.len());
        let mut at = inner.len;
        for (id, routing) in entries {
            if id.is_empty() {
                continue;
            }
            let line = serde_json::to_string(&ArchivedLine {
                id: id.clone(),
                routing: Some(routing.clone()),
            })
            .map_err(io::Error::other)?;
            writer.write_all(line.as_bytes())?;
            writer.write_all(b"\n")?;
            placed.push((id.clone(), at));
            at += line.len() as u64 + 1;
        }
        writer.flush()?;
        drop(writer);
        // Indexed only once written, so a failed write never points at a line that isn't there.
        inner.len = at;
        inner.lines += placed.len();
        for (id, offset) in placed {
            inner.index.shift_remove(&id);
            inner.index.insert(id, offset);
        }
        while inner.index.len() > self.max_ids {
            inner.index.shift_remove_index(0);
        }
        if inner.lines >= Self::COMPACT_MIN_LINES && inner.lines > inner.index.len() * 2 {
            if let Err(e) = self.compact(&mut inner) {
                warn!("evicted id archive could not be compacted: {e}");
            }
        }
        Ok(())
    }

    /// The routing archived under `id`, read from the file.
    pub fn get(&self, id: &str) -> Option<SoulseekRouting> {
        let inner = self.inner.lock();
        let offset = *inner.index.get(id)?;
        match self.read_at(offset) {
            Ok(Some(line)) if line.id == id => line.routing,
            Ok(_) => None,
            Err(e) => {
                warn!("evicted id archive could not read {id}: {e}");
                None
            }
        }
    }

    fn read_at(&self, offset: u64) -> io::Result<Option<ArchivedLine>> {
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut line = Vec::new();
        BufReader::new(file.by_ref()).read_until(b'\n', &mut line)?;
        Ok(serde_json::from_slice(&line).ok())
    }

    /// Rewrites the file with the indexed lines alone, oldest first, through a temporary file.
    fn compact(&self, inner: &mut Inner) -> io::Result<()> {
        let temp = self.path.with_extension("jsonl.tmp");
        let mut source = BufReader::new(File::open(&self.path)?);
        let mut writer = BufWriter::new(File::create(&temp)?);
        let mut index = IndexMap::with_capacity(inner.index.len());
        let mut at = 0u64;
        let mut line = Vec::new();
        for (id, offset) in &inner.index {
            source.seek(SeekFrom::Start(*offset))?;
            line.clear();
            source.read_until(b'\n', &mut line)?;
            if line.last() != Some(&b'\n') {
                continue;
            }
            writer.write_all(&line)?;
            index.insert(id.clone(), at);
            at += line.len() as u64;
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
        drop(writer);
        std::fs::rename(&temp, &self.path)?;
        inner.lines = index.len();
        inner.index = index;
        inner.len = at;
        Ok(())
    }
}

#[cfg(test)]
#[path = "external_id_archive_tests.rs"]
mod tests;
