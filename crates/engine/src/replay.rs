//! The last minutes of a session, kept compressed so that they can be saved at any time.
//!
//! The buffer is a chain of segments, each beginning with a keyframe. Short buffers stay in memory,
//! long ones go to disk one segment at a time, and get shorter where the disk has no room. Saving
//! takes references to the segments, so the buffer moves on meanwhile and a segment is gone when
//! nobody needs it any more.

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
use crate::{Error, Result, disk};

/// Replays up to this long are kept in memory. At 50 Mbit/s that is 750 MB; twenty minutes would
/// be 7.5 GB.
pub const IN_MEMORY: Duration = Duration::from_secs(120);
/// When the disk fails segments stay in memory, and the buffer gets shorter instead of growing
/// past this.
const MEMORY_LIMIT: usize = 1 << 30;
/// Kept beyond the length of the replay, because saving waits for the sound to catch up.
const MARGIN: Duration = Duration::from_secs(5);
/// How many packets of sound are kept from before the first picture, about 40 seconds. Behind the
/// lock screen they arrive for hours, and only the last moment of them is of use.
const UNSEEN: usize = 10_000;
/// What a replay leaves free on its disk. That is more than a recording does: when room gets scarce
/// the replay is to give way.
const RESERVE: u64 = 2 * disk::RESERVE;
/// How many segments make room for a new one at most: for as much as a recording takes meanwhile,
/// and some more. Those that are being saved give no room yet, so there has to be a limit.
const MAKE_ROOM: usize = 3;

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

    /// Bytes of all its packets.
    pub fn size(&self) -> usize {
        match &self.data {
            Data::Memory(data) => data.len(),
            Data::Disk { size, .. } => *size,
        }
    }

    fn in_memory(&self) -> usize {
        if self.is_on_disk() { 0 } else { self.size() }
    }

    fn is_on_disk(&self) -> bool {
        matches!(self.data, Data::Disk { .. })
    }
}

/// A stretch of the buffer that begins with a keyframe.
pub(crate) struct Clip {
    /// Timestamp of the first picture.
    pub start: i64,
    /// The first of them may lie before `start`, for sound that arrived ahead of its picture.
    pub segments: Vec<Arc<Segment>>,
    /// Every mark of the session, also those from outside of this stretch.
    pub marks: Vec<i64>,
}

impl Clip {
    /// Bytes of all packets.
    pub fn size(&self) -> u64 {
        self.segments.iter().map(|s| s.size() as u64).sum()
    }

    /// Begins at a later keyframe, so that no more than `limit` bytes are left. False if not even
    /// the last pictures are that small.
    pub fn shorten(&mut self, limit: u64) -> bool {
        while self.size() > limit {
            // The first segment stays for its sound, the second one brings the first picture.
            let Some(start) = self.segments.get(2).and_then(|segment| segment.start) else {
                return false;
            };
            self.segments.remove(0);
            self.start = start;
        }
        true
    }
}

pub(crate) struct ReplayBuffer {
    streams: Arc<[Stream]>,
    /// How much to keep, in the time base of the video.
    length: i64,
    /// Where to write segments; `None` keeps them in memory.
    directory: Option<PathBuf>,
    segments: VecDeque<Arc<Segment>>,
    open: Open,
    /// Where the last picture ends, in the time base of the video.
    end: i64,
    /// The moments the user has marked. They are never dropped: a recording that runs beside may
    /// have begun long before the replay, and they are few.
    marks: Vec<i64>,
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
            end: 0,
            marks: Vec::new(),
            error: None,
        })
    }

    pub fn push(&mut self, stream: usize, packet: &Packet) {
        let raw = packet.view();
        if stream == 0 {
            // One tick is one frame. Some encoders leave the duration out.
            self.end = self.end.max(raw.pts + raw.duration.max(1));
            if packet.is_key() {
                let open = std::mem::take(&mut self.open);
                self.open.start = Some(raw.pts);
                self.close(open);
                self.trim(raw.pts);
            }
        } else if self.open.start.is_none() && self.open.entries.len() >= UNSEEN {
            self.open = Open::default();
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
        let mut memory = open.data;
        let data = match self.write_to_disk(&memory) {
            Some(file) => Data::Disk {
                file,
                size: memory.len(),
            },
            None => {
                memory.shrink_to_fit();
                Data::Memory(memory)
            }
        };
        self.segments.push_back(Arc::new(Segment {
            start: open.start,
            entries: open.entries,
            data,
        }));
    }

    /// `None` when the data has to stay in memory.
    fn write_to_disk(&mut self, data: &[u8]) -> Option<File> {
        let directory = self.directory.as_ref()?;
        let mut room = disk::check(directory, RESERVE);
        for _ in 0..MAKE_ROOM {
            let Err(e) = room else { break };
            self.error.get_or_insert(e);
            // The oldest ones make room. A shorter replay is better than a full memory.
            self.segments.pop_front_if(|oldest| oldest.is_on_disk());
            room = disk::check(directory, RESERVE);
        }
        disk::check(directory, disk::RESERVE)
            .and_then(|()| Ok(write_file(directory, data)?))
            .map_err(|e| self.error.get_or_insert(e))
            .ok()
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

    /// Where the last picture ends.
    pub fn end(&self) -> i64 {
        self.end
    }

    /// Everything from the last keyframe at or before `from` on, or from the first one there is.
    /// Of what came before `since` it holds only what the pictures after it cannot do without.
    /// `None` before the first picture.
    pub fn clip(&self, from: i64, since: i64) -> Option<Clip> {
        self.start()?;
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
            marks: self.marks.clone(),
        })
    }

    /// Remembers a moment, in the time base of the video.
    pub fn mark(&mut self, moment: i64) {
        self.marks.push(moment);
    }

    pub fn marks(&self) -> &[i64] {
        &self.marks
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aac::AudioEncoder;
    use crate::output::tests::picture_encoder;

    #[test]
    fn sound_without_a_picture_does_not_pile_up() {
        let (video, audio) = (picture_encoder(), AudioEncoder::new().unwrap());
        let streams = [
            Stream::new(&video, None, true).unwrap(),
            Stream::audio(&audio, "Mix", true).unwrap(),
        ];
        let mut buffer = ReplayBuffer::new(streams.into(), None).unwrap();
        for number in 0..3 * UNSEEN as i64 {
            let time = number * 1024;
            let packet = Packet::from_parts(&[0; 10], time, time, 1024, true).unwrap();
            buffer.push(1, &packet);
            assert!(buffer.open.entries.len() <= UNSEEN);
        }
        assert!(buffer.clip(i64::MAX, 0).is_none());
    }
}
