//! Where compressed packets go: into the replay buffer, and from there or directly into files.
//!
//! One thread takes in the packets of all streams. A recording is written as they come. A replay
//! is written by a thread of its own, so that gigabytes of it do not hold up anything else.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use crate::encode::Packet;
use crate::mux::{Muxer, Stream};
use crate::replay::{Clip, ReplayBuffer, ReplayConfig};
use crate::{Error, Result, disk, priority};

/// Sound arrives a quarter of a second after the picture. A file is completed without it when the
/// picture is this far ahead.
const PATIENCE: Duration = Duration::from_secs(2);
/// The same when no packets arrive at all.
const STANDSTILL: Duration = Duration::from_secs(5);

/// Encoders send a picture at most this many pictures late.
const REORDERED: i64 = 8;

/// What a replay needs on the disk beyond its packets: room for the index, and for whatever else
/// is being written at the same time.
const SPARE: u64 = 64 << 20;

pub(crate) enum Message {
    Packet(usize, Packet),
    StartRecording {
        path: PathBuf,
        reply: Sender<Result<()>>,
    },
    StopRecording {
        /// The last moment to include, counted from the start of the session.
        until: Duration,
        reply: Sender<Result<SavedFile>>,
    },
    SaveReplay {
        path: PathBuf,
        /// Nothing from before this moment is wanted.
        since: Duration,
        until: Duration,
        reply: Sender<Result<SavedFile>>,
    },
    /// Marks this moment, counted from the start of the session, in every file it lies in.
    Mark(Duration),
}

#[derive(Debug)]
pub struct SavedFile {
    pub path: PathBuf,
    pub length: Duration,
    /// Size of the video stream alone.
    pub video_bytes: u64,
    /// Why it is shorter than it should be: a recording had to end before it was told to, or a
    /// replay to begin later. The rest is in the file.
    pub cut: Option<Error>,
}

/// A file that is being completed in the background.
pub struct Saving(pub(crate) Receiver<Result<SavedFile>>);

impl Saving {
    pub fn wait(self) -> Result<SavedFile> {
        self.0.recv().unwrap_or(Err(Error::Stopped))
    }

    /// The outcome, or `None` while the file is still being written. Gives it only once.
    pub fn poll(&self) -> Option<Result<SavedFile>> {
        match self.0.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Error::Stopped)),
        }
    }
}

/// The last minutes of a session that has ended. Until they are dropped they can be saved, as a
/// file of their own: what follows them may have another size.
pub struct Rest {
    buffer: ReplayBuffer,
    started: Instant,
    ended: Instant,
}

impl Rest {
    pub(crate) fn new(buffer: ReplayBuffer, started: Instant) -> Self {
        // Not the present: the computer may have slept since the last picture.
        let ended = started + buffer.streams()[0].duration(buffer.end());
        Self {
            buffer,
            started,
            ended,
        }
    }

    /// Drops what came before `since` and tells how much there is after it.
    pub fn trim(&mut self, since: Option<Instant>) -> Duration {
        self.buffer.forget(self.ticks(since));
        self.length(since)
    }

    /// How much there is after `since`.
    pub fn length(&self, since: Option<Instant>) -> Duration {
        let (from, end) = (self.ticks(since), self.ticks(Some(self.ended)));
        let length = self.buffer.start().map_or(0, |start| end - start.max(from));
        self.buffer.streams()[0].duration(length.max(0))
    }

    /// Writes what came after `since` to a file, in the background.
    pub fn save(&self, path: &Path, since: Option<Instant>) -> Result<Saving> {
        let (reply, result) = mpsc::channel();
        let path = path.to_path_buf();
        let streams = Arc::clone(self.buffer.streams());
        let from = self.ticks(since);
        let clip = self.buffer.clip(from, from).ok_or(Error::NothingYet)?;
        let (length, ended) = (self.ended - self.started, self.ended);
        thread::Builder::new()
            .name("replay".into())
            .spawn(move || {
                let saved = write_replay(&streams, &path, &End::new(&streams, length), clip);
                if saved.is_ok() {
                    // Among other files it belongs where it ended, not where it was saved.
                    let ended = SystemTime::now() - ended.elapsed();
                    let file = File::options().write(true).open(&path);
                    let _ = file.and_then(|file| file.set_modified(ended));
                }
                let _ = reply.send(saved);
            })?;
        Ok(Saving(result))
    }

    /// A moment in the time base of the video, or the beginning.
    fn ticks(&self, moment: Option<Instant>) -> i64 {
        let time = moment.map(|moment| moment.saturating_duration_since(self.started));
        self.buffer.streams()[0].ticks(time.unwrap_or_default())
    }
}

/// What has gone wrong with the files while the session itself goes on.
#[derive(Default)]
pub(crate) struct Trouble {
    /// The current recording has broken off.
    pub recording: AtomicBool,
    /// Why the replay could not be kept on disk at some point.
    pub replay: OnceLock<Error>,
}

/// What is left when the session ends.
#[derive(Default)]
pub(crate) struct Ending {
    /// The recording that was still running.
    pub recording: Option<Result<SavedFile>>,
    /// The last minutes, if it was to keep them.
    pub replay: Option<ReplayBuffer>,
}

/// A file under construction. It begins with a keyframe, which becomes time zero.
struct Writer {
    muxer: Muxer,
    streams: Arc<[Stream]>,
    path: PathBuf,
    /// Time zero in the time base of each stream.
    start: Vec<i64>,
    video_bytes: u64,
    /// End of the last picture in the file, in the time base of the video.
    end: i64,
}

impl Writer {
    fn new(streams: &Arc<[Stream]>, path: &Path) -> Result<Self> {
        Ok(Self {
            muxer: Muxer::create(path, streams).map_err(|e| diagnose(path, e))?,
            streams: Arc::clone(streams),
            path: path.into(),
            start: Vec::new(),
            video_bytes: 0,
            end: 0,
        })
    }

    fn begin(&mut self, start: i64) {
        self.start = self
            .streams
            .iter()
            .map(|stream| stream.convert(start, &self.streams[0]))
            .collect();
    }

    /// Whether a packet belongs into a file that stops at `end`.
    fn wants(&self, stream: usize, packet: &Packet, end: &End) -> bool {
        let raw = packet.view();
        if stream != 0 {
            return raw.pts < end.at[stream];
        }
        // Pictures are stored in the order of decoding. One shown after the end can be needed for
        // others shown before it, and once it is in the file so are all that come before it.
        let shown = self
            .start
            .first()
            .map_or(i64::MIN, |start| start + self.end);
        raw.dts < end.at[0] || raw.pts < shown
    }

    /// Whether there is a picture to this sound.
    fn is_shown(&self, stream: usize, packet: &Packet) -> bool {
        let video = &self.streams[0];
        let end = self.start.first().map_or(0, |start| start + self.end);
        packet.view().pts < self.streams[stream].convert(end, video)
    }

    /// Writes a packet unless it lies before the beginning.
    fn write(&mut self, stream: usize, mut packet: Packet) -> Result<()> {
        let Some(start) = self.start.get(stream) else {
            return Ok(());
        };
        let raw = packet.raw();
        raw.pts -= start;
        raw.dts -= start;
        // Decoders need the padding in front of the first sound and leave it out.
        if raw.pts < -self.streams[stream].padding() {
            return Ok(());
        }
        if stream == 0 {
            self.video_bytes += raw.size as u64;
            // One tick is one frame. Some encoders leave the duration out.
            raw.duration = raw.duration.max(1);
            self.end = self.end.max(raw.pts + raw.duration);
        }
        self.muxer.write(stream, &mut packet)
    }

    /// Of `marks`, given like the timestamps of the video, those that lie in the file become part
    /// of it.
    fn finish(mut self, marks: &[i64]) -> Result<SavedFile> {
        let start = self.start.first().copied().unwrap_or_default();
        let mut inside: Vec<i64> = marks
            .iter()
            .map(|mark| mark - start)
            .filter(|mark| (1..self.end).contains(mark))
            .collect();
        inside.dedup();
        // A file without its marks is better than none.
        let _ = self.muxer.set_chapters(&inside, self.end);
        let finished = self.muxer.finish();
        if self.start.is_empty() {
            let _ = fs::remove_file(&self.path);
            return Err(Error::NothingYet);
        }
        Ok(SavedFile {
            path: self.path,
            length: self.streams[0].duration(self.end),
            video_bytes: self.video_bytes,
            cut: finished.err(),
        })
    }
}

/// Fails if a file that is to lie at `path` finds less than `needed` bytes on the disk.
fn check_room(path: &Path, needed: u64) -> Result<()> {
    disk::check(folder_of(path), needed)
}

fn folder_of(path: &Path) -> &Path {
    path.parent().unwrap_or(path)
}

/// What is really wrong when FFmpeg cannot write a file. It takes a disk that has been pulled out
/// for an invalid argument, and a folder that Windows protects for a missing one.
fn diagnose(path: &Path, error: Error) -> Error {
    match fs::metadata(folder_of(path)) {
        Err(gone) => gone.into(),
        Ok(_) if error.file_trouble() == Some(ErrorKind::NotFound) => {
            io::Error::from(ErrorKind::PermissionDenied).into()
        }
        Ok(_) => error,
    }
}

/// The last moment of a file, in the time base of each stream.
struct End {
    at: Vec<i64>,
    given_up: i64,
    asked: Instant,
}

impl End {
    fn new(streams: &[Stream], until: Duration) -> Self {
        Self {
            at: streams.iter().map(|s| s.ticks(until)).collect(),
            given_up: streams[0].ticks(until + PATIENCE),
            asked: Instant::now(),
        }
    }

    /// Whether everything before the end has arrived, given how far each stream has.
    fn reached(&self, progress: &[i64]) -> bool {
        progress[0] >= self.given_up
            || (progress[0] >= self.at[0] + REORDERED
                && progress.iter().zip(&self.at).all(|(p, at)| p >= at))
            || self.asked.elapsed() > STANDSTILL
    }
}

struct Recording {
    writer: Writer,
    /// Sound that waits for its picture. When the computer falls asleep it does so in vain, and the
    /// file ends with the last picture.
    sound: VecDeque<(usize, Packet)>,
    /// Set once it has been told to stop.
    end: Option<(End, Sender<Result<SavedFile>>)>,
    /// Why it broke off.
    error: Option<Error>,
}

impl Recording {
    fn write(&mut self, stream: usize, packet: Packet) {
        if stream == 0 {
            self.pass(stream, packet);
        } else {
            self.sound.push_back((stream, packet));
        }
        while let Some((stream, packet)) = self.sound.pop_front_if(|(stream, packet)| {
            self.end.is_some() || self.writer.is_shown(*stream, packet)
        }) {
            self.pass(stream, packet);
        }
    }

    fn pass(&mut self, stream: usize, packet: Packet) {
        let wanted = match &self.end {
            Some((end, _)) => self.writer.wants(stream, &packet, end),
            None => true,
        };
        if wanted && self.error.is_none() {
            self.error = self.writer.write(stream, packet).err();
        }
    }

    fn finish(self, marks: &[i64]) -> Result<SavedFile> {
        // After an error the file is still completed as far as possible.
        let mut saved = self.writer.finish(marks)?;
        // The first error tells the most.
        let cut = self.error.or(saved.cut);
        saved.cut = cut.map(|e| diagnose(&saved.path, e));
        Ok(saved)
    }
}

struct Replay {
    path: PathBuf,
    end: End,
    from: i64,
    since: i64,
    reply: Sender<Result<SavedFile>>,
}

pub(crate) struct Output {
    buffer: ReplayBuffer,
    replay: Option<ReplayConfig>,
    /// How far each stream has arrived, in its own time base.
    progress: Vec<i64>,
    recordings: Vec<Recording>,
    replays: Vec<Replay>,
    saving: Vec<JoinHandle<()>>,
    trouble: Arc<Trouble>,
}

impl Output {
    /// Stream 0 is the video.
    pub fn new(streams: Vec<Stream>, replay: Option<ReplayConfig>) -> Result<Self> {
        Ok(Self {
            progress: vec![i64::MIN; streams.len()],
            buffer: ReplayBuffer::new(streams.into(), replay.as_ref())?,
            replay,
            recordings: Vec::new(),
            replays: Vec::new(),
            saving: Vec::new(),
            trouble: Arc::default(),
        })
    }

    pub fn trouble(&self) -> Arc<Trouble> {
        Arc::clone(&self.trouble)
    }

    /// Runs until everyone who sends messages hangs up, then completes all files.
    pub fn run(mut self, messages: Receiver<Message>) -> Ending {
        loop {
            match messages.recv_timeout(Duration::from_millis(500)) {
                Ok(Message::Packet(stream, packet)) => self.packet(stream, packet),
                Ok(Message::StartRecording { path, reply }) => {
                    let _ = reply.send(self.start_recording(&path));
                }
                Ok(Message::StopRecording { until, reply }) => self.stop_recording(until, reply),
                Ok(Message::SaveReplay {
                    path,
                    since,
                    until,
                    reply,
                }) => self.save_replay(path, since, until, reply),
                Ok(Message::Mark(moment)) => {
                    let moment = self.buffer.streams()[0].ticks(moment);
                    self.buffer.mark(moment);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.complete(false);
            let broken = |r: &Recording| r.end.is_none() && r.error.is_some();
            let recording = self.recordings.iter().any(broken);
            self.trouble.recording.store(recording, Ordering::Relaxed);
            if let Some(e) = self.buffer.error.take() {
                // Only the first one is kept.
                let _ = self.trouble.replay.set(e);
            }
        }
        self.complete(true);
        for thread in self.saving {
            let _ = thread.join();
        }
        Ending {
            recording: (self.recordings.pop()).map(|r| r.finish(self.buffer.marks())),
            replay: self.replay.is_some().then_some(self.buffer),
        }
    }

    fn packet(&mut self, stream: usize, packet: Packet) {
        let raw = packet.view();
        self.progress[stream] = if stream == 0 {
            raw.dts
        } else {
            raw.pts + raw.duration
        };
        self.buffer.push(stream, &packet);
        if stream == 0 && packet.is_key() {
            self.look_for_room();
        }
        for recording in &mut self.recordings {
            if recording.writer.start.is_empty() {
                // From the buffer rather than directly, for the sound that came before.
                begin(recording, &self.buffer);
            } else if let Ok(copy) = packet.share() {
                recording.write(stream, copy);
            }
        }
    }

    /// Lets a recording end while there is still room to complete it.
    fn look_for_room(&mut self) {
        for recording in &mut self.recordings {
            if recording.end.is_none() && recording.error.is_none() {
                recording.error = check_room(&recording.writer.path, disk::RESERVE).err();
            }
        }
    }

    fn start_recording(&mut self, path: &Path) -> Result<()> {
        if self.recordings.iter().any(|r| r.end.is_none()) {
            return Err(Error::Unsupported("a recording is already running".into()));
        }
        check_room(path, disk::RESERVE)?;
        let mut recording = Recording {
            writer: Writer::new(self.buffer.streams(), path)?,
            sound: VecDeque::new(),
            end: None,
            error: None,
        };
        begin(&mut recording, &self.buffer);
        self.recordings.push(recording);
        Ok(())
    }

    fn stop_recording(&mut self, until: Duration, reply: Sender<Result<SavedFile>>) {
        match self.recordings.iter_mut().find(|r| r.end.is_none()) {
            Some(recording) => {
                recording.end = Some((End::new(self.buffer.streams(), until), reply));
            }
            None => {
                let _ = reply.send(Err(Error::Unsupported("nothing is being recorded".into())));
            }
        }
    }

    fn save_replay(
        &mut self,
        path: PathBuf,
        since: Duration,
        until: Duration,
        reply: Sender<Result<SavedFile>>,
    ) {
        let Some(replay) = &self.replay else {
            let _ = reply.send(Err(Error::Unsupported("replays are turned off".into())));
            return;
        };
        let streams = self.buffer.streams();
        self.replays.push(Replay {
            path,
            end: End::new(streams, until),
            from: streams[0].ticks(until) - streams[0].ticks(replay.length),
            since: streams[0].ticks(since),
            reply,
        });
    }

    /// Completes the files that have everything they need, or simply `all`.
    fn complete(&mut self, all: bool) {
        for recording in self.recordings.extract_if(.., |recording| {
            matches!(&recording.end, Some((end, _)) if all || end.reached(&self.progress))
        }) {
            let mut recording = recording;
            let reply = recording.end.take().map(|(_, reply)| reply);
            let result = recording.finish(self.buffer.marks());
            if let Some(reply) = reply {
                let _ = reply.send(result);
            }
        }
        for replay in self
            .replays
            .extract_if(.., |replay| all || replay.end.reached(&self.progress))
        {
            let streams = Arc::clone(self.buffer.streams());
            let clip = self.buffer.clip(replay.from, replay.since);
            let reply = replay.reply.clone();
            let thread = thread::Builder::new().name("replay".into()).spawn(move || {
                let result = clip
                    .ok_or(Error::NothingYet)
                    .and_then(|clip| write_replay(&streams, &replay.path, &replay.end, clip));
                let _ = replay.reply.send(result);
            });
            match thread {
                Ok(thread) => self.saving.push(thread),
                Err(e) => {
                    let _ = reply.send(Err(e.into()));
                }
            }
        }
        self.saving.retain(|thread| !thread.is_finished());
    }
}

/// Starts a recording with the current keyframe, so that it holds the moment it was asked for.
fn begin(recording: &mut Recording, buffer: &ReplayBuffer) {
    let Some(clip) = buffer.clip(i64::MAX, 0) else {
        return;
    };
    recording.writer.begin(clip.start);
    for segment in clip.segments {
        let read = segment.read(|stream, packet| {
            recording.write(stream, packet);
            Ok(())
        });
        if let Err(e) = read {
            recording.error = Some(e);
            return;
        }
    }
}

fn write_replay(
    streams: &Arc<[Stream]>,
    path: &Path,
    end: &End,
    mut clip: Clip,
) -> Result<SavedFile> {
    // It has a thread of its own wherever it is called from.
    priority::step_back();
    // The latest moments are what the user has just seen, so where not everything fits they are
    // what is kept.
    let mut cut = None;
    if let Err(e) = check_room(path, clip.size() + SPARE) {
        let free = disk::free(folder_of(path)).unwrap_or(0);
        if !clip.shorten(free.saturating_sub(SPARE)) {
            return Err(e);
        }
        cut = Some(e);
    }
    let mut writer = Writer::new(streams, path)?;
    writer.begin(clip.start);
    let written = clip.segments.into_iter().try_for_each(|segment| {
        segment.read(|stream, packet| {
            if writer.wants(stream, &packet, end) {
                writer.write(stream, packet)?;
            }
            Ok(())
        })
    });
    let result = match written {
        Ok(()) => writer
            .finish(&clip.marks)
            .and_then(|saved| match saved.cut {
                Some(e) => Err(e),
                None => Ok(SavedFile { cut, ..saved }),
            }),
        Err(e) => {
            drop(writer);
            Err(e)
        }
    };
    result.map_err(|e| {
        let e = diagnose(path, e);
        // Half a replay is of no use, and on a full disk it is in the way.
        let _ = fs::remove_file(path);
        e
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::mpsc::{SyncSender, sync_channel};
    use std::{env, process, ptr};

    use limerecord_ffmpeg_sys as ff;

    use super::*;
    use crate::aac::AudioEncoder;
    use crate::disk::tests::pretend;
    use crate::encode::{Codec, c_string};
    use crate::error::check;

    pub const FPS: i64 = 10;
    /// About two seconds, as in real recordings, and a multiple of three because every third
    /// picture is no B-frame.
    pub const KEYFRAMES: i64 = 21;

    /// An encoder of small pictures that every computer has.
    pub fn picture_encoder() -> Codec {
        Codec::open("mpeg4", |context| {
            (context.width, context.height) = (64, 64);
            context.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_YUV420P;
            context.time_base = ff::AVRational {
                num: 1,
                den: FPS as i32,
            };
            context.framerate = ff::AVRational {
                num: FPS as i32,
                den: 1,
            };
            context.gop_size = KEYFRAMES as i32;
            context.max_b_frames = 2;
            context.flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
            Ok(())
        })
        .unwrap()
    }

    /// Something to encode.
    pub struct Picture(*mut ff::AVFrame);

    impl Picture {
        pub fn new() -> Self {
            unsafe {
                let frame = ff::av_frame_alloc();
                (*frame).width = 64;
                (*frame).height = 64;
                (*frame).format = ff::AVPixelFormat::AV_PIX_FMT_YUV420P.0;
                check("av_frame_get_buffer", ff::av_frame_get_buffer(frame, 0)).unwrap();
                Self(frame)
            }
        }

        /// The picture with this number.
        pub fn at(&mut self, number: i64) -> *const ff::AVFrame {
            unsafe { (*self.0).pts = number };
            self.0
        }
    }

    impl Drop for Picture {
        fn drop(&mut self) {
            unsafe { ff::av_frame_free(&mut self.0) };
        }
    }

    /// A session of small pictures and one sound track that arrives late, as in real ones.
    struct Session {
        video: Codec,
        picture: Picture,
        audio: AudioEncoder,
        messages: SyncSender<Message>,
        output: JoinHandle<Ending>,
        trouble: Arc<Trouble>,
        shown: i64,
        heard: i64,
    }

    impl Session {
        fn new(replay: Option<ReplayConfig>) -> Self {
            let video = picture_encoder();
            let audio = AudioEncoder::new().unwrap();
            let streams = vec![
                Stream::new(&video, None, true).unwrap(),
                Stream::audio(&audio, "Mix", true).unwrap(),
            ];
            let output = Output::new(streams, replay).unwrap();
            let trouble = output.trouble();
            let (messages, receiver) = sync_channel(100);
            Self {
                video,
                picture: Picture::new(),
                audio,
                messages,
                output: thread::spawn(move || output.run(receiver)),
                trouble,
                shown: 0,
                heard: 0,
            }
        }

        /// Goes on until second `end`; the sound stays 0.3 s behind.
        fn play(&mut self, end: i64) {
            while self.shown < end * FPS {
                self.video.send(self.picture.at(self.shown)).unwrap();
                while let Some(packet) = self.video.receive().unwrap() {
                    self.messages.send(Message::Packet(0, packet)).unwrap();
                }
                self.shown += 1;
                self.hear(self.shown - 3);
            }
        }

        /// Sends the sound up to picture `end`.
        fn hear(&mut self, end: i64) {
            let sound = end * 48_000 / FPS;
            if sound > self.heard {
                let samples = vec![0.1; (sound - self.heard) as usize * 2];
                self.audio
                    .encode(&samples, |packet| {
                        self.messages.send(Message::Packet(1, packet)).unwrap();
                        Ok(())
                    })
                    .unwrap();
                self.heard = sound;
            }
        }

        fn save_replay(&self, path: &Path) -> Saving {
            self.save_replay_since(path, 0)
        }

        /// Leaves out what came before picture `since`.
        fn save_replay_since(&self, path: &Path, since: i64) -> Saving {
            let (reply, result) = mpsc::channel();
            self.messages
                .send(Message::SaveReplay {
                    path: path.into(),
                    since: Duration::from_millis((since * 1000 / FPS) as u64),
                    until: self.time(),
                    reply,
                })
                .unwrap();
            Saving(result)
        }

        fn mark(&self) {
            self.messages.send(Message::Mark(self.time())).unwrap();
        }

        fn start_recording(&self, path: &Path) -> Result<()> {
            let (reply, result) = mpsc::channel();
            let path = path.into();
            self.messages
                .send(Message::StartRecording { path, reply })
                .unwrap();
            result.recv().unwrap()
        }

        fn stop_recording(&self) -> Saving {
            let (reply, result) = mpsc::channel();
            let until = self.time();
            self.messages
                .send(Message::StopRecording { until, reply })
                .unwrap();
            Saving(result)
        }

        fn time(&self) -> Duration {
            Duration::from_millis((self.shown * 1000 / FPS) as u64)
        }

        /// Whether the recording that runs has broken off.
        fn is_broken(&self) -> bool {
            // Everything is carried out in order, so a command that is refused waits for all that
            // came before it. The flag is set after each of them, hence the second one.
            for _ in 0..2 {
                assert!(self.start_recording(Path::new("one at a time")).is_err());
            }
            self.trouble.recording.load(Ordering::Relaxed)
        }

        fn finish(mut self) -> Ending {
            self.hear(self.shown);
            // Both encoders still hold something back.
            self.video.end().unwrap();
            while let Some(packet) = self.video.receive().unwrap() {
                self.messages.send(Message::Packet(0, packet)).unwrap();
            }
            self.audio
                .finish(|packet| {
                    self.messages.send(Message::Packet(1, packet)).unwrap();
                    Ok(())
                })
                .unwrap();
            drop(self.messages);
            self.output.join().unwrap()
        }
    }

    /// First and last moment of each stream in seconds, whether the video begins with a keyframe,
    /// and its number of pictures.
    pub fn inspect(path: &Path) -> ([(f64, f64); 2], bool, usize) {
        let mut pictures = 0;
        let mut spans = [(f64::MAX, f64::MIN); 2];
        let mut first_key = None;
        let name = c_string(path.to_str().unwrap()).unwrap();
        unsafe {
            let mut context = ptr::null_mut();
            check(
                "avformat_open_input",
                ff::avformat_open_input(&mut context, name.as_ptr(), ptr::null(), ptr::null_mut()),
            )
            .unwrap();
            let mut packet = ff::av_packet_alloc();
            while ff::av_read_frame(context, packet) >= 0 {
                let index = (*packet).stream_index as usize;
                let base = (**(*context).streams.add(index)).time_base;
                let seconds = |ticks: i64| ticks as f64 * base.num as f64 / base.den as f64;
                let (pts, duration) = ((*packet).pts, (*packet).duration);
                spans[index].0 = spans[index].0.min(seconds(pts));
                spans[index].1 = spans[index].1.max(seconds(pts + duration));
                if index == 0 {
                    pictures += 1;
                    first_key.get_or_insert((*packet).flags & ff::AV_PKT_FLAG_KEY as i32 != 0);
                }
                ff::av_packet_unref(packet);
            }
            ff::av_packet_free(&mut packet);
            ff::avformat_close_input(&mut context);
        }
        (spans, first_key.unwrap(), pictures)
    }

    /// An empty directory that is removed at the end.
    pub struct Folder(pub PathBuf);

    impl Folder {
        pub fn new(name: &str) -> Self {
            let path = env::temp_dir().join(format!("limerecord-{name}-{}", process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Checks a file that should hold everything from the last keyframe at or before picture
    /// `from` to picture `to`.
    #[track_caller]
    fn assert_clip(path: &Path, from: i64, to: i64) {
        let wanted = (to - from / KEYFRAMES * KEYFRAMES) as usize;
        let ([video, audio], key, pictures) = inspect(path);
        assert!(key);
        assert!(video.0.abs() < 0.001, "video starts at {}", video.0);
        // The next group of three may come along, but no picture may be missing.
        assert!((wanted..=wanted + 3).contains(&pictures), "{pictures}");
        assert_eq!((video.1 * FPS as f64).round() as usize, pictures);
        // One AAC frame of 21 ms more or less, and the padding before the first.
        let seconds = wanted as f64 / FPS as f64;
        assert!((-0.03..0.03).contains(&audio.0), "sound at {}", audio.0);
        assert!((audio.1 - seconds).abs() < 0.03, "sound until {}", audio.1);
    }

    /// Where the chapters of a file begin, in pictures.
    fn chapters(path: &Path) -> Vec<i64> {
        let name = c_string(path.to_str().unwrap()).unwrap();
        unsafe {
            let mut context = ptr::null_mut();
            let opened =
                ff::avformat_open_input(&mut context, name.as_ptr(), ptr::null(), ptr::null_mut());
            check("avformat_open_input", opened).unwrap();
            let pictures = ff::AVRational {
                num: 1,
                den: FPS as i32,
            };
            let starts = (0..(*context).nb_chapters as usize)
                .map(|index| &**(*context).chapters.add(index))
                .map(|chapter| ff::av_rescale_q(chapter.start, chapter.time_base, pictures))
                .collect();
            ff::avformat_close_input(&mut context);
            starts
        }
    }

    #[test]
    fn a_mark_is_in_every_file_that_holds_its_moment() {
        for extension in ["mp4", "mkv"] {
            let folder = Folder::new(&format!("marks-{extension}"));
            let file = |name: &str| folder.0.join(name).with_extension(extension);
            let mut session = Session::new(Some(ReplayConfig {
                length: Duration::from_secs(5),
                directory: folder.0.join("unused"),
            }));
            session.play(1);
            session.mark();
            session.play(5);
            // Begins with picture 42.
            session.start_recording(&file("recording")).unwrap();
            session.play(6);
            session.mark();
            // Twice at once is still one moment.
            session.mark();
            session.play(12);
            session.mark();
            session.play(13);
            // Begins with picture 63.
            let replay = session.save_replay(&file("replay"));
            let recording = session.stop_recording();
            session.play(14);
            session.mark();
            session.play(16);
            replay.wait().unwrap();
            assert_eq!(chapters(&file("replay")), [0, 120 - 63]);
            recording.wait().unwrap();
            assert_eq!(chapters(&file("recording")), [0, 60 - 42, 120 - 42]);
            assert_clip(&file("recording"), 50, 130);

            // What a session leaves knows its marks too, and so does a recording that it ends.
            session.start_recording(&file("ended")).unwrap();
            let ending = session.finish();
            ending.recording.unwrap().unwrap();
            assert_eq!(chapters(&file("ended")), []);
            let rest = Rest::new(ending.replay.unwrap(), Instant::now());
            rest.save(&file("rest"), None).unwrap().wait().unwrap();
            // Begins with picture 21, because it keeps a little more than it has to.
            let marks = [60, 120, 140].map(|picture| picture - 21);
            assert_eq!(chapters(&file("rest"))[1..], marks);
        }
    }

    #[test]
    fn a_replay_holds_the_last_seconds_with_their_sound() {
        let folder = Folder::new("replay");
        let mut session = Session::new(Some(ReplayConfig {
            length: Duration::from_secs(5),
            directory: folder.0.join("unused"),
        }));
        session.play(13);
        for name in ["a.mkv", "a.mp4"] {
            let path = folder.0.join(name);
            let saving = session.save_replay(&path);
            let asked = session.shown;
            session.play(asked / FPS + 3);
            let saved = saving.wait().unwrap();
            assert!(saved.length >= Duration::from_secs(5));
            assert_clip(&path, asked - 5 * FPS, asked);
        }
        assert!(session.finish().recording.is_none());
        assert!(!folder.0.join("unused").exists());
    }

    #[test]
    fn a_replay_leaves_out_what_came_before_the_game() {
        let folder = Folder::new("since");
        let mut session = Session::new(Some(ReplayConfig {
            length: Duration::from_secs(10),
            directory: folder.0.join("unused"),
        }));
        session.play(13);
        let (asked, last) = (session.shown, session.shown / KEYFRAMES * KEYFRAMES);
        // From the next keyframe on, or from the last one if none has come since. A moment from
        // before the replay changes nothing.
        let cases = [(75, 84), (last + 1, last), (3, asked - 10 * FPS)];
        let saving = cases.map(|(since, from)| {
            let path = folder.0.join(format!("{since}.mkv"));
            (session.save_replay_since(&path, since), path, from)
        });
        session.play(16);
        for (saving, path, from) in saving {
            saving.wait().unwrap();
            assert_clip(&path, from, asked);
        }
        session.finish();
    }

    #[test]
    fn a_long_replay_comes_from_the_disk_and_leaves_nothing_there() {
        let folder = Folder::new("disk");
        let directory = folder.0.join("buffer");
        let mut session = Session::new(Some(ReplayConfig {
            length: Duration::from_secs(130),
            directory: directory.clone(),
        }));
        let files = || fs::read_dir(&directory).unwrap().count();
        session.play(150);
        let path = folder.0.join("a.mp4");
        let saving = session.save_replay(&path);
        session.play(200);
        saving.wait().unwrap();
        assert_clip(&path, 200, 1500);
        // 135 seconds, and up to two segments more at either end.
        assert!((64..=68).contains(&files()), "{} files", files());
        assert!(session.trouble.replay.get().is_none());
        session.finish();
        assert_eq!(files(), 0);
    }

    #[test]
    fn what_a_session_leaves_can_be_saved_while_the_next_one_runs() {
        let folder = Folder::new("rest");
        let directory = folder.0.join("buffer");
        let config = ReplayConfig {
            length: Duration::from_secs(130),
            directory: directory.clone(),
        };
        let mut session = Session::new(Some(config.clone()));
        session.play(20);
        let started = Instant::now();
        let at = |seconds| started + Duration::from_secs(seconds);
        let mut rest = Rest::new(session.finish().replay.unwrap(), started);

        let mut next = Session::new(Some(config));
        next.play(10);
        assert_eq!(rest.trim(None), Duration::from_secs(20));
        assert_eq!(rest.trim(Some(at(5))), Duration::from_secs(15));
        // A few seconds first, and then everything all the same.
        let short = folder.0.join("short.mp4");
        assert_eq!(rest.length(Some(at(14))), Duration::from_secs(6));
        let saving = rest.save(&short, Some(at(14))).unwrap();
        let path = folder.0.join("a.mp4");
        rest.save(&path, Some(at(5))).unwrap().wait().unwrap();
        assert_clip(&path, 63, 200);
        saving.wait().unwrap();
        assert_clip(&short, 147, 200);
        drop(rest);
        assert!(next.trouble.replay.get().is_none());
        next.finish();
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);

        let nothing = Session::new(Some(ReplayConfig {
            length: Duration::from_secs(5),
            directory,
        }));
        let mut rest = Rest::new(nothing.finish().replay.unwrap(), started);
        assert_eq!(rest.trim(None), Duration::ZERO);
        assert!(Session::new(None).finish().replay.is_none());
    }

    #[test]
    fn without_the_disk_a_long_replay_stays_in_memory() {
        let folder = Folder::new("lost");
        let directory = folder.0.join("buffer");
        let mut session = Session::new(Some(ReplayConfig {
            length: Duration::from_secs(130),
            directory: directory.clone(),
        }));
        fs::remove_dir(&directory).unwrap();
        session.play(20);
        let path = folder.0.join("a.mp4");
        let saving = session.save_replay(&path);
        session.play(22);
        saving.wait().unwrap();
        assert_clip(&path, 0, 200);
        assert!(session.trouble.replay.get().is_some());
    }

    #[test]
    fn a_recording_ends_with_its_last_picture() {
        let folder = Folder::new("asleep");
        for name in ["a.mp4", "a.mkv"] {
            let path = folder.0.join(name);
            let mut session = Session::new(None);
            session.play(5);
            session.start_recording(&path).unwrap();
            session.play(12);
            // After a sleep the sound makes up for the time in between, and no picture follows.
            session.hear(40 * FPS);
            let saved = session.finish().recording.unwrap().unwrap();
            assert!(saved.cut.is_none(), "{saved:?}");
            assert_clip(&path, 5 * FPS - 1, 12 * FPS);
        }
    }

    #[test]
    fn a_recording_ends_before_the_disk_is_full() {
        let folder = Folder::new("ends");
        let mut session = Session::new(None);
        for name in ["a.mp4", "a.mkv"] {
            let path = folder.0.join(name);
            pretend(&folder.0, disk::RESERVE);
            let from = session.shown;
            session.play(from / FPS + 5);
            session.start_recording(&path).unwrap();
            session.play(from / FPS + 10);
            assert!(!session.is_broken());
            pretend(&folder.0, disk::RESERVE - 1);
            session.play(from / FPS + 15);
            assert!(session.is_broken());
            let saving = session.stop_recording();
            session.play(from / FPS + 18);
            let saved = saving.wait().unwrap();
            assert!(matches!(saved.cut, Some(Error::NoRoom { .. })), "{saved:?}");
            assert!((4..=8).contains(&saved.length.as_secs()), "{saved:?}");
            let (_, key, pictures) = inspect(&path);
            assert!(key && pictures >= 4 * FPS as usize, "{pictures}");
        }
    }

    #[test]
    fn without_room_no_file_is_begun() {
        let folder = Folder::new("no-room");
        let (clips, buffer) = (folder.0.join("clips"), folder.0.join("buffer"));
        for folder in [&clips, &buffer] {
            fs::create_dir_all(folder).unwrap();
            pretend(folder, SPARE);
        }
        let mut session = Session::new(Some(ReplayConfig {
            length: Duration::from_secs(130),
            directory: buffer.clone(),
        }));
        session.play(5);
        let no_room = |e: &Error| matches!(e, Error::NoRoom { .. });
        assert!(no_room(
            &session.start_recording(&clips.join("a.mp4")).unwrap_err()
        ));
        let saving = session.save_replay(&clips.join("a.mp4"));
        session.play(8);
        assert!(no_room(&saving.wait().unwrap_err()));
        // The replay stays in memory instead.
        assert!(no_room(session.trouble.replay.get().unwrap()));
        for folder in [&clips, &buffer] {
            assert_eq!(fs::read_dir(folder).unwrap().count(), 0);
        }
        // Once there is some again it can still be saved.
        pretend(&clips, SPARE + (1 << 20));
        let path = clips.join("a.mp4");
        let saving = session.save_replay(&path);
        session.play(11);
        saving.wait().unwrap();
        assert_clip(&path, 0, 80);
    }

    #[test]
    fn a_replay_that_does_not_fit_keeps_its_end() {
        let folder = Folder::new("fits");
        let mut session = Session::new(Some(ReplayConfig {
            length: Duration::from_secs(60),
            directory: folder.0.join("unused"),
        }));
        session.play(20);
        let mut save = |name: &str, free: u64| {
            pretend(&folder.0, free);
            let path = folder.0.join(name);
            let saving = session.save_replay(&path);
            session.play(session.shown / FPS + 2);
            (saving.wait().unwrap(), path)
        };
        let (whole, path) = save("whole.mp4", u64::MAX);
        assert!(whole.cut.is_none());
        assert_clip(&path, 0, 200);
        let size = fs::metadata(&path).unwrap().len();
        let (part, path) = save("part.mp4", SPARE + size / 2);
        assert!(matches!(part.cut, Some(Error::NoRoom { .. })), "{part:?}");
        assert!((5..=11).contains(&part.length.as_secs()), "{part:?}");
        assert!(fs::metadata(&path).unwrap().len() < size * 6 / 10);
        // It ends where it was asked to, or with the group of three that is shown then.
        let pictures = part.length.as_millis() as i64 * FPS / 1000;
        assert_clip(&path, 220 - pictures + 3, 220);
    }

    #[test]
    fn a_long_replay_gets_shorter_where_the_disk_has_no_room() {
        let folder = Folder::new("shorter");
        let directory = folder.0.join("buffer");
        let mut session = Session::new(Some(ReplayConfig {
            length: Duration::from_secs(130),
            directory: directory.clone(),
        }));
        let files = || fs::read_dir(&directory).unwrap().count();
        let mut play = |free: u64, end: i64| {
            pretend(&directory, free);
            session.play(end);
            // Waits until everything has been carried out.
            let saving = session.save_replay(&folder.0.join("wait.mp4"));
            session.play(end + 2);
            saving.wait().unwrap().length.as_secs()
        };
        assert!(play(u64::MAX, 40) >= 39);
        assert!(files() >= 18);
        // Less than a replay may use, but enough for a recording: the oldest make room.
        let length = play(2 * disk::RESERVE - 1, 60);
        assert!(length <= 6, "{length} s");
        assert!((1..=3).contains(&files()), "{} files", files());
        // Less than anything may use: the memory takes over.
        let length = play(disk::RESERVE - 1, 80);
        assert!((18..=26).contains(&length), "{length} s");
        assert_eq!(files(), 0);
        // With room again it grows on the disk.
        let length = play(u64::MAX, 100);
        assert!((38..=46).contains(&length), "{length} s");
        assert!((8..=12).contains(&files()), "{} files", files());
        let error = session.trouble.replay.get().unwrap();
        assert!(matches!(error, Error::NoRoom { .. }), "{error}");
    }

    /// The checks on GitHub make a disk of a few megabytes for this and name it in
    /// `LIMERECORD_SMALL_DISK`. Elsewhere there is nothing to fill up.
    #[test]
    fn a_disk_that_is_really_full_costs_little() {
        let Some(disk) = env::var_os("LIMERECORD_SMALL_DISK").map(PathBuf::from) else {
            return;
        };
        let is_full = |e: &Error| e.file_trouble() == Some(ErrorKind::StorageFull);
        let buffer = disk.join("buffer");
        // The disk itself is to say when it is full.
        pretend(&disk, u64::MAX);
        pretend(&buffer, u64::MAX);
        let mut session = Session::new(Some(ReplayConfig {
            length: Duration::from_secs(130),
            directory: buffer,
        }));
        session.play(6);
        assert!(session.trouble.replay.get().is_none());
        for name in ["a.mp4", "a.mkv"] {
            let path = disk.join(name);
            let from = session.shown / FPS;
            session.start_recording(&path).unwrap();
            session.play(from + 9);
            // The answer comes when all of this has been written.
            assert!(!session.is_broken());
            let ballast = disk.join("ballast");
            fill(&ballast);
            // By then the file has long outgrown the clusters it had.
            session.play(from + 60);
            assert!(session.is_broken());
            let saving = session.stop_recording();
            let lost = session.save_replay(&disk.join("replay.mp4"));
            session.play(from + 63);
            let saved = saving.wait().unwrap();
            assert!(is_full(saved.cut.as_ref().unwrap()), "{saved:?}");
            let (_, key, pictures) = inspect(&path);
            assert!(key && pictures >= 6 * FPS as usize, "{name}: {pictures}");
            let error = lost.wait().unwrap_err();
            assert!(is_full(&error), "{error}");
            assert!(!disk.join("replay.mp4").exists());
            assert!(is_full(session.trouble.replay.get().unwrap()));
            fs::remove_file(ballast).unwrap();
            fs::remove_file(path).unwrap();
        }
        // With room again, everything works as before.
        let path = disk.join("after.mp4");
        let from = session.shown;
        let saving = session.save_replay_since(&path, from - 5 * FPS);
        session.play(from / FPS + 3);
        assert!(saving.wait().unwrap().cut.is_none());
        session.finish();
        fs::remove_file(path).unwrap();
    }

    /// Takes the last byte of a disk.
    fn fill(ballast: &Path) {
        let file = File::create(ballast).unwrap();
        let mut size = 0;
        for step in (12..30).rev().map(|power| 1u64 << power) {
            while file.set_len(size + step).is_ok() {
                size += step;
            }
        }
        assert!(size > 0);
    }

    #[test]
    fn recording_and_replay_do_not_disturb_each_other() {
        let folder = Folder::new("both");
        let [recorded, replayed, unfinished] =
            ["r.mp4", "p.mp4", "u.mkv"].map(|name| folder.0.join(name));
        let mut session = Session::new(Some(ReplayConfig {
            length: Duration::from_secs(4),
            directory: folder.0.clone(),
        }));
        session.play(7);
        session.start_recording(&recorded).unwrap();
        assert!(session.start_recording(&unfinished).is_err());
        session.play(10);
        let replay = session.save_replay(&replayed);
        session.play(15);
        let recording = session.stop_recording();
        // The next one may begin before the last is complete.
        session.start_recording(&unfinished).unwrap();
        session.play(19);
        replay.wait().unwrap();
        recording.wait().unwrap();
        assert_clip(&replayed, 60, 100);
        assert_clip(&recorded, 70, 150);
        let rest = session.finish().recording.unwrap().unwrap();
        assert!(rest.length >= Duration::from_secs(4));
        assert!(inspect(&unfinished).1);
    }

    #[test]
    fn a_recording_asked_for_before_the_first_picture_waits_for_it() {
        let folder = Folder::new("early");
        let path = folder.0.join("a.mkv");
        let mut session = Session::new(None);
        session.start_recording(&path).unwrap();
        session.play(3);
        assert!(session.save_replay(&path).wait().is_err());
        let saving = session.stop_recording();
        session.play(4);
        saving.wait().unwrap();
        assert_clip(&path, 0, 30);
    }

    #[test]
    fn a_recording_that_breaks_off_is_noticed_at_once() {
        let folder = Folder::new("broken");
        let path = folder.0.join("a.mp4");
        let mut session = Session::new(None);
        session.play(5);
        session.start_recording(&path).unwrap();
        session.play(8);
        assert!(!session.is_broken());
        // The file refuses a picture from the past.
        let mut packet = loop {
            session
                .video
                .send(session.picture.at(session.shown))
                .unwrap();
            session.shown += 1;
            if let Some(packet) = session.video.receive().unwrap() {
                break packet;
            }
        };
        packet.raw().dts -= 20;
        session.messages.send(Message::Packet(0, packet)).unwrap();
        assert!(session.is_broken());
        let saving = session.stop_recording();
        session.play(12);
        let saved = saving.wait().unwrap();
        assert!(matches!(saved.cut, Some(Error::Ffmpeg { .. })), "{saved:?}");
        // What came before the failure is in the file all the same.
        assert!(inspect(&path).2 >= 30);
        assert!(!session.trouble.recording.load(Ordering::Relaxed));
    }

    #[test]
    fn a_replay_that_cannot_be_written_leaves_the_session_alone() {
        let folder = Folder::new("nowhere");
        let mut session = Session::new(Some(ReplayConfig {
            length: Duration::from_secs(4),
            directory: folder.0.clone(),
        }));
        session.play(5);
        let lost = session.save_replay(&folder.0.join("missing").join("a.mp4"));
        session.play(8);
        assert!(lost.wait().is_err());
        let path = folder.0.join("a.mp4");
        let saving = session.save_replay(&path);
        session.play(10);
        saving.wait().unwrap();
        assert_clip(&path, 40, 80);
    }
}
