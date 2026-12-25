//! The last minutes of a session, kept compressed so that they can be saved at any time.
//!
//! The buffer is a chain of segments, each beginning with a keyframe. Short buffers stay in memory,
//! long ones go to disk one segment at a time. Saving takes references to the segments, so the
//! buffer moves on meanwhile and a segment is gone when nobody needs it any more.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

use crate::encode::Packet;
use crate::mux::Stream;
use crate::{Error, Result};

/// Replays up to this long are kept in memory. At 50 Mbit/s that is 750 MB; twenty minutes would
/// be 7.5 GB.
pub const IN_MEMORY: Duration = Duration::from_secs(120);
/// When the disk fails segments stay in memory, and the buffer gets shorter instead of growing
/// past this.
const MEMORY_LIMIT: usize = 1 << 30;
/// Kept beyond the length of the replay, because saving waits for the sound to catch up.
const MARGIN: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct ReplayConfig {
    pub length: Duration,
    /// Where replays longer than [`IN_MEMORY`] are kept until they are saved or outdated.
    pub directory: PathBuf,
}

/// Where a packet lies within its segment, and its timestamps.
#[derive(Debug, Clone)]
struct Entry {
    stream: usize,
    key: bool,
    pts: i64,
    dts: i64,
    duration: i64,
    offset: usize,
    size: usize,
}

#[derive(Debug, Clone, Default)]
struct Open {
    /// Timestamp of the keyframe; `None` for sound from before the first picture.
    start: Option<i64>,
    entries: Vec<Entry>,
    data: Vec<u8>,
}

pub(crate) struct Segment {
    start: Option<i64>,
    entries: Vec<Entry>,
    data: Data,
}

enum Data {
    Memory(Vec<u8>),
    Disk { file: File, size: usize },
}

impl Segment {
    /// Reads the packets back in the order they arrived.
    pub fn read(&self, mut sink: impl FnMut(usize, Packet) -> Result<()>) -> Result<()> {
        let data = match &self.data {
            Data::Memory(data) => Cow::Borrowed(data.as_slice()),
            Data::Disk { file, size } => {
                let mut data = vec![0; *size];
                let mut done = 0;
                while done < data.len() {
                    match file.seek_read(&mut data[done..], done as u64)? {
                        0 => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
                        count => done += count,
                    }
                }
                Cow::Owned(data)
            }
        };
        for entry in &self.entries {
            let bytes = &data[entry.offset..entry.offset + entry.size];
            let packet =
                Packet::from_parts(bytes, entry.pts, entry.dts, entry.duration, entry.key)?;
            sink(entry.stream, packet)?;
        }
        Ok(())
    }

    fn in_memory(&self) -> usize {
        match &self.data {
            Data::Memory(data) => data.len(),
            Data::Disk { .. } => 0,
        }
    }
}

/// A stretch of the buffer that begins with a keyframe.
pub(crate) struct Clip {
    /// Timestamp of the first picture.
    pub start: i64,
    /// The first of them may lie before `start`, for sound that arrived ahead of its picture.
    pub segments: Vec<Arc<Segment>>,
}

pub(crate) struct ReplayBuffer {
    streams: Arc<[Stream]>,
    /// How much to keep, in the time base of the video.
    length: i64,
    /// Where to write segments; `None` keeps them in memory.
    directory: Option<PathBuf>,
    segments: VecDeque<Arc<Segment>>,
    open: Open,
    /// The first error of the disk.
    pub error: Option<Error>,
}

impl ReplayBuffer {
    /// Without `config` it keeps only what a recording needs to begin at a keyframe.
    /// Stream 0 is the video.
    pub fn new(streams: Arc<[Stream]>, config: Option<&ReplayConfig>) -> Result<Self> {
        let directory = config
            .filter(|config| config.length > IN_MEMORY)
            .map(|config| config.directory.clone());
        if let Some(directory) = &directory {
            fs::create_dir_all(directory)?;
        }
        Ok(Self {
            length: config.map_or(0, |config| streams[0].ticks(config.length + MARGIN)),
            streams,
            directory,
            segments: VecDeque::new(),
            open: Open::default(),
            error: None,
        })
    }

    pub fn push(&mut self, stream: usize, packet: &Packet) {
        let raw = packet.view();
        if stream == 0 && packet.is_key() {
            let open = std::mem::take(&mut self.open);
            self.open.start = Some(raw.pts);
            self.close(open);
            self.trim(raw.pts);
        }
        self.open.entries.push(Entry {
            stream,
            key: packet.is_key(),
            pts: raw.pts,
            dts: raw.dts,
            duration: raw.duration,
            offset: self.open.data.len(),
            size: packet.size(),
        });
        self.open.data.extend_from_slice(packet.data());
    }

    fn close(&mut self, open: Open) {
        if open.entries.is_empty() {
            return;
        }
        let mut data = None;
        if let Some(directory) = &self.directory {
            match write_file(directory, &open.data) {
                Ok(file) => {
                    data = Some(Data::Disk {
                        file,
                        size: open.data.len(),
                    })
                }
                Err(e) => {
                    self.error.get_or_insert(e.into());
                }
            }
        }
        let mut memory = open.data;
        self.segments.push_back(Arc::new(Segment {
            start: open.start,
            entries: open.entries,
            data: data.unwrap_or_else(|| {
                memory.shrink_to_fit();
                Data::Memory(memory)
            }),
        }));
    }

    /// Drops what is older than the buffer should reach, now that it has reached `latest`.
    fn trim(&mut self, latest: i64) {
        self.forget(latest - self.length);
        let mut memory: usize = self.segments.iter().map(|s| s.in_memory()).sum();
        while memory > MEMORY_LIMIT {
            let Some(segment) = self.segments.pop_front() else {
                break;
            };
            memory -= segment.in_memory();
        }
    }

    /// Drops what a replay that begins at `from` can do without.
    pub fn forget(&mut self, from: i64) {
        // The segment before the one a replay begins with stays too, for its sound.
        let outdated = |segments: &VecDeque<Arc<Segment>>, open: &Open| {
            let third = match segments.len() {
                0 | 1 => return false,
                2 => open.start,
                _ => segments[2].start,
            };
            third.is_some_and(|start| start <= from)
        };
        while outdated(&self.segments, &self.open) {
            self.segments.pop_front();
        }
    }

    /// Timestamp of the first picture there is.
    pub fn start(&self) -> Option<i64> {
        let closed = self.segments.iter().find_map(|segment| segment.start);
        closed.or(self.open.start)
    }

    /// Everything from the last keyframe at or before `from` on, or from the first one there is.
    /// Of what came before `since` it holds only what the pictures after it cannot do without.
    /// `None` before the first picture.
    pub fn clip(&self, from: i64, since: i64) -> Option<Clip> {
        let open = Arc::new(Segment {
            start: self.open.start,
            entries: self.open.entries.clone(),
            data: Data::Memory(self.open.data.clone()),
        });
        let all: Vec<_> = self.segments.iter().cloned().chain([open]).collect();
        let first = all
            .iter()
            .rposition(|s| s.start.is_some_and(|start| start <= from))
            .or_else(|| all.iter().position(|s| s.start.is_some()))?;
        let allowed = all
            .iter()
            .position(|s| s.start.is_some_and(|start| start >= since))
            .unwrap_or(all.len() - 1);
        let first = first.max(allowed);
        Some(Clip {
            start: all[first].start?,
            segments: all[first.saturating_sub(1)..].to_vec(),
        })
    }

    pub fn streams(&self) -> &Arc<[Stream]> {
        &self.streams
    }
}

/// Windows deletes the file as soon as it is closed, even if that is because of a crash.
fn write_file(directory: &Path, data: &[u8]) -> io::Result<File> {
    // What is left of an earlier session may still lie in the same place.
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    let number = WRITTEN.fetch_add(1, Ordering::Relaxed);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
        .open(directory.join(format!("replay-{}-{number}.tmp", process::id())))?;
    let mut done = 0;
    while done < data.len() {
        done += file.seek_write(&data[done..], done as u64)?;
    }
    Ok(file)
}
