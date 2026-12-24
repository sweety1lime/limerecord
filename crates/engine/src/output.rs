//! Where compressed packets go: into the replay buffer, and from there or directly into files.
//!
//! One thread takes in the packets of all streams. A recording is written as they come. A replay
//! is written by a thread of its own, so that gigabytes of it do not hold up anything else.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::encode::Packet;
use crate::mux::{Muxer, Stream};
use crate::replay::{Clip, ReplayBuffer, ReplayConfig};
use crate::{Error, Result};

/// Sound arrives a quarter of a second after the picture. A file is completed without it when the
/// picture is this far ahead.
const PATIENCE: Duration = Duration::from_secs(2);
/// The same when no packets arrive at all.
const STANDSTILL: Duration = Duration::from_secs(5);

/// Encoders send a picture at most this many pictures late.
const REORDERED: i64 = 8;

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
        until: Duration,
        reply: Sender<Result<SavedFile>>,
    },
}

#[derive(Debug, Clone)]
pub struct SavedFile {
    pub path: PathBuf,
    pub length: Duration,
    /// Size of the video stream alone.
    pub video_bytes: u64,
}

/// A file that is being completed in the background.
pub struct Saving(pub(crate) Receiver<Result<SavedFile>>);

impl Saving {
    pub fn wait(self) -> Result<SavedFile> {
        self.0.recv().unwrap_or_else(|_| Err(gone()))
    }

    /// The outcome, or `None` while the file is still being written. Gives it only once.
    pub fn poll(&self) -> Option<Result<SavedFile>> {
        match self.0.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(gone())),
        }
    }
}

pub(crate) fn gone() -> Error {
    Error::Unsupported("the recorder has stopped".into())
}

/// What has gone wrong with the files while the session itself goes on.
#[derive(Default)]
pub(crate) struct Trouble {
    /// The current recording has broken off.
    pub recording: AtomicBool,
    /// The replay cannot be kept on disk.
    pub replay: AtomicBool,
}

/// What is left to tell when the session ends.
#[derive(Default)]
pub(crate) struct Ending {
    /// The recording that was still running.
    pub recording: Option<Result<SavedFile>>,
    pub replay_error: Option<Error>,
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
            muxer: Muxer::create(path, streams)?,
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

    fn finish(self) -> Result<SavedFile> {
        if self.start.is_empty() {
            return Err(nothing_yet());
        }
        self.muxer.finish()?;
        Ok(SavedFile {
            path: self.path,
            length: self.streams[0].duration(self.end),
            video_bytes: self.video_bytes,
        })
    }
}

fn nothing_yet() -> Error {
    Error::Unsupported("there is no picture to save yet".into())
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
    /// Set once it has been told to stop.
    end: Option<(End, Sender<Result<SavedFile>>)>,
    /// Why it broke off.
    error: Option<Error>,
}

impl Recording {
    fn write(&mut self, stream: usize, packet: Packet) {
        let wanted = match &self.end {
            Some((end, _)) => self.writer.wants(stream, &packet, end),
            None => true,
        };
        if wanted && self.error.is_none() {
            self.error = self.writer.write(stream, packet).err();
        }
    }

    fn finish(self) -> Result<SavedFile> {
        // After an error the file is still completed as far as possible.
        let saved = self.writer.finish();
        self.error.map_or(saved, Err)
    }
}

struct Replay {
    path: PathBuf,
    end: End,
    from: i64,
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
                Ok(Message::SaveReplay { path, until, reply }) => {
                    self.save_replay(path, until, reply)
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.complete(false);
            let broken = |r: &Recording| r.end.is_none() && r.error.is_some();
            let recording = self.recordings.iter().any(broken);
            self.trouble.recording.store(recording, Ordering::Relaxed);
            let replay = self.buffer.error.is_some();
            self.trouble.replay.store(replay, Ordering::Relaxed);
        }
        self.complete(true);
        for thread in self.saving {
            let _ = thread.join();
        }
        Ending {
            recording: self.recordings.pop().map(Recording::finish),
            replay_error: self.buffer.error,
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
        for recording in &mut self.recordings {
            if recording.writer.start.is_empty() {
                // From the buffer rather than directly, for the sound that came before.
                begin(recording, &self.buffer);
            } else if let Ok(copy) = packet.share() {
                recording.write(stream, copy);
            }
        }
    }

    fn start_recording(&mut self, path: &Path) -> Result<()> {
        if self.recordings.iter().any(|r| r.end.is_none()) {
            return Err(Error::Unsupported("a recording is already running".into()));
        }
        let mut recording = Recording {
            writer: Writer::new(self.buffer.streams(), path)?,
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

    fn save_replay(&mut self, path: PathBuf, until: Duration, reply: Sender<Result<SavedFile>>) {
        let Some(replay) = &self.replay else {
            let _ = reply.send(Err(Error::Unsupported("replays are turned off".into())));
            return;
        };
        let streams = self.buffer.streams();
        self.replays.push(Replay {
            path,
            end: End::new(streams, until),
            from: streams[0].ticks(until) - streams[0].ticks(replay.length),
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
            let result = recording.finish();
            if let Some(reply) = reply {
                let _ = reply.send(result);
            }
        }
        for replay in self
            .replays
            .extract_if(.., |replay| all || replay.end.reached(&self.progress))
        {
            let streams = Arc::clone(self.buffer.streams());
            let clip = self.buffer.clip(replay.from);
            let reply = replay.reply.clone();
            let thread = thread::Builder::new().name("replay".into()).spawn(move || {
                let result = clip
                    .ok_or_else(nothing_yet)
                    .and_then(|clip| write_replay(&streams, &replay, clip));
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
    let Some(clip) = buffer.clip(i64::MAX) else {
        return;
    };
    recording.writer.begin(clip.start);
    for segment in clip.segments {
        let read = segment.read(|stream, packet| recording.writer.write(stream, packet));
        if let Err(e) = read {
            recording.error = Some(e);
            return;
        }
    }
}

fn write_replay(streams: &Arc<[Stream]>, replay: &Replay, clip: Clip) -> Result<SavedFile> {
    let mut writer = Writer::new(streams, &replay.path)?;
    writer.begin(clip.start);
    let written = clip.segments.into_iter().try_for_each(|segment| {
        segment.read(|stream, packet| {
            if writer.wants(stream, &packet, &replay.end) {
                writer.write(stream, packet)?;
            }
            Ok(())
        })
    });
    let result = match written {
        Ok(()) => writer.finish(),
        Err(e) => {
            drop(writer);
            Err(e)
        }
    };
    if result.is_err() {
        // Half a replay is of no use, and on a full disk it is in the way.
        let _ = fs::remove_file(&replay.path);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, SyncSender, sync_channel};
    use std::{env, process, ptr};

    use limerecord_ffmpeg_sys as ff;

    use super::*;
    use crate::aac::AudioEncoder;
    use crate::encode::{Codec, c_string};
    use crate::error::check;

    const FPS: i64 = 10;
    /// About two seconds, as in real recordings, and a multiple of three because every third
    /// picture is no B-frame.
    const KEYFRAMES: i64 = 21;

    /// A session of small pictures and one sound track that arrives late, as in real ones.
    struct Session {
        video: Codec,
        frame: *mut ff::AVFrame,
        audio: AudioEncoder,
        messages: SyncSender<Message>,
        output: JoinHandle<Ending>,
        trouble: Arc<Trouble>,
        shown: i64,
        heard: i64,
    }

    impl Session {
        fn new(replay: Option<ReplayConfig>) -> Self {
            let video = Codec::open("mpeg4", |context| {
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
            .unwrap();
            let audio = AudioEncoder::new().unwrap();
            let streams = vec![
                Stream::new(&video, None, true).unwrap(),
                Stream::audio(&audio, "Mix", true).unwrap(),
            ];
            let output = Output::new(streams, replay).unwrap();
            let trouble = output.trouble();
            let (messages, receiver) = sync_channel(100);
            let frame = unsafe {
                let frame = ff::av_frame_alloc();
                (*frame).width = 64;
                (*frame).height = 64;
                (*frame).format = ff::AVPixelFormat::AV_PIX_FMT_YUV420P.0;
                check("av_frame_get_buffer", ff::av_frame_get_buffer(frame, 0)).unwrap();
                frame
            };
            Self {
                video,
                frame,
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
                unsafe { (*self.frame).pts = self.shown };
                self.video.send(self.frame).unwrap();
                while let Some(packet) = self.video.receive().unwrap() {
                    self.messages.send(Message::Packet(0, packet)).unwrap();
                }
                self.shown += 1;
                let sound = (self.shown - 3) * 48_000 / FPS;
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
        }

        fn save_replay(&self, path: &Path) -> Saving {
            let (reply, result) = mpsc::channel();
            let (path, until) = (path.into(), self.time());
            self.messages
                .send(Message::SaveReplay { path, until, reply })
                .unwrap();
            Saving(result)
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

        fn finish(mut self) -> Ending {
            unsafe { ff::av_frame_free(&mut self.frame) };
            drop(self.messages);
            self.output.join().unwrap()
        }
    }

    /// First and last moment of each stream in seconds, whether the video begins with a keyframe,
    /// and its number of pictures.
    fn inspect(path: &Path) -> ([(f64, f64); 2], bool, usize) {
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
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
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
        assert!(session.finish().replay_error.is_none());
        assert_eq!(files(), 0);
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
        assert!(session.trouble.replay.load(Ordering::Relaxed));
        assert!(session.finish().replay_error.is_some());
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
        // Commands are carried out in order, so this waits for everything before it.
        let broken = |session: &Session| {
            let _ = session.start_recording(&folder.0.join("other.mp4"));
            session.trouble.recording.load(Ordering::Relaxed)
        };
        session.play(5);
        session.start_recording(&path).unwrap();
        session.play(8);
        assert!(!broken(&session));
        // The file refuses a picture from the past.
        let mut packet = loop {
            unsafe { (*session.frame).pts = session.shown };
            session.video.send(session.frame).unwrap();
            session.shown += 1;
            if let Some(packet) = session.video.receive().unwrap() {
                break packet;
            }
        };
        packet.raw().dts -= 20;
        session.messages.send(Message::Packet(0, packet)).unwrap();
        // The flag follows the command after the one that broke it.
        let _ = broken(&session);
        assert!(broken(&session));
        let saving = session.stop_recording();
        session.play(12);
        assert!(saving.wait().is_err());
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
