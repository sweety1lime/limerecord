//! Recording a monitor and its sound into files, continuously or as replays of the last minutes.
//!
//! Four threads share the work, so that a stall in one does not cost frames in another: the
//! capture thread takes a picture for every slot of the frame grid, the encoder thread feeds the
//! hardware encoder, the audio thread records and compresses the sound tracks, and the output
//! thread keeps the replay buffer and writes files. Frames travel between them as references to
//! textures, never as copies.
//!
//! Picture and sound share one clock, the performance counter, and one starting point on it.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::aac::AudioEncoder;
use crate::audio::tracks::{self, AudioConfig, AudioStats, TRACKS};
use crate::convert::Converter;
use crate::d3d::{Display, Gpu};
use crate::duplication::{Duplication, Frame};
use crate::encode::{
    EncoderChoice, EncoderConfig, EncoderFrame, FramePool, VideoEncoder, default_encoders,
};
use crate::mux::Stream;
use crate::output::{Ending, Message, Output, Rest, SavedFile, Saving, Trouble};
use crate::pacing::FrameClock;
use crate::priority::{RaisedProcess, RealtimeThread};
use crate::replay::ReplayConfig;
use crate::window::{Followed, PhysicalPixels};
use crate::{Error, Result, audio};

/// Packets the output may lag behind: about ten seconds of 60 fps video and five sound tracks.
/// They are small, and a sleeping hard disk takes seconds to answer.
const PACKET_QUEUE: usize = 3000;
/// The stream of the video; the sound tracks follow in the order of [`TRACKS`].
const VIDEO: usize = 0;
/// A capture that has stood still for this long ends the session: the computer has slept. Nothing
/// is known about the time in between, and what follows belongs into a file of its own.
const STANDSTILL: Duration = Duration::from_secs(10);

pub struct RecorderConfig {
    pub display: Display,
    /// The window to record instead of the monitor, as long as it is there to be seen.
    pub window: Followed,
    pub fps: u32,
    /// `None` picks the encoder that fits the monitor's GPU.
    pub encoder: Option<EncoderChoice>,
    /// `None` records without sound.
    pub audio: Option<AudioConfig>,
    /// `None` keeps no replay.
    pub replay: Option<ReplayConfig>,
}

/// Captures and encodes from start to finish. What becomes of it is up to
/// [`start_recording`](Self::start_recording) and [`save_replay`](Self::save_replay), which work
/// independently of each other.
pub struct Recorder {
    stop: Arc<AtomicBool>,
    threads: Option<Threads>,
    messages: Option<SyncSender<Message>>,
    trouble: Arc<Trouble>,
    /// See [`pack`].
    picture: Arc<AtomicU64>,
    /// When capturing began.
    pub started: Instant,
    pub encoder: EncoderChoice,
    /// Size of the video. It stays the same when the monitor or the window changes its own.
    pub width: u32,
    pub height: u32,
    /// Whether the video began as that of a window.
    pub of_window: bool,
    /// Whether Windows let the process run its GPU work ahead of the game's.
    pub gpu_priority: bool,
    _priority: RaisedProcess,
}

struct Threads {
    capture: JoinHandle<Result<CaptureStats>>,
    encoder: JoinHandle<Result<()>>,
    audio: Option<JoinHandle<Result<AudioStats>>>,
    output: JoinHandle<Ending>,
}

#[derive(Debug, Clone, Default)]
pub struct CaptureStats {
    /// Slots of the frame grid that passed.
    pub slots: u64,
    /// Slots for which the capture woke up too late. They repeat the picture before them.
    pub late: u64,
    /// Slots left out of the video: the encoder's queue was full or the capture stood still for
    /// more than a second.
    pub dropped: u64,
    pub new: u64,
    pub unchanged: u64,
    pub unavailable: u64,
    /// Time from waking up to handing the frame over.
    pub work: Duration,
    pub worst_work: Duration,
    /// How long after its deadline the capture woke up at worst.
    pub worst_wake: Duration,
}

#[derive(Debug)]
pub struct Session {
    pub capture: CaptureStats,
    /// `None` without sound.
    pub audio: Option<AudioStats>,
}

/// What a recorder leaves behind.
pub struct Finished {
    /// How it went, or what ended it.
    pub session: Result<Session>,
    /// The recording that was still running. It holds everything up to the end, whatever that was.
    pub recording: Option<Result<SavedFile>>,
    /// The last minutes, if it was to keep them.
    pub rest: Option<Rest>,
}

impl Recorder {
    pub fn start(config: RecorderConfig) -> Result<Self> {
        let priority = RaisedProcess::enter();
        let gpu = Gpu::new(&config.display.adapter)?;
        let gpu_priority = gpu.raise_priority();
        let duplication = Duplication::new(&config.display, &gpu.device)?;
        let area = {
            let _pixels = PhysicalPixels::enter();
            config.window.area(duplication.screen())
        };
        let (width, height) = even(area.size);
        let of_window = area.size != [duplication.width, duplication.height];
        let picture = Arc::new(AtomicU64::new(pack(width, height)));
        let converter = Converter::new(&gpu.device, width, height)?;
        let pool = FramePool::new(&gpu.device, width, height)?;

        let asked = config.encoder.is_some();
        let choices = match config.encoder {
            Some(choice) => vec![choice],
            None => default_encoders(config.display.vendor),
        };
        let (video, encoder) =
            open_encoder(choices, &pool, config.fps, &config.display.adapter_name).map_err(
                |e| Error::Encoder {
                    asked,
                    cause: Box::new(e),
                },
            )?;
        let mut streams = vec![Stream::video(&video)?];
        let mut audio_encoders = Vec::new();
        if config.audio.is_some() {
            for title in TRACKS {
                let encoder = AudioEncoder::new()?;
                streams.push(Stream::audio(&encoder, title, streams.len() == 1)?);
                audio_encoders.push(encoder);
            }
        }
        let output = Output::new(streams, config.replay)?;
        let trouble = output.trouble();

        // A quarter of a second of frames: enough to ride out a busy encoder, little enough video
        // memory to keep.
        let (frames_in, frames_out) = sync_channel(config.fps.div_ceil(4) as usize);
        let (packets_in, packets_out) = sync_channel(PACKET_QUEUE);
        let stop = Arc::new(AtomicBool::new(false));

        // The audio thread names the moment to start, because connecting to programs takes a while.
        let (begun_in, begun) = mpsc::channel();
        let audio = config
            .audio
            .map(|audio| {
                let (stop, packets) = (Arc::clone(&stop), packets_in.clone());
                spawn("audio", move || {
                    record_audio(audio, audio_encoders, begun_in, &stop, packets)
                })
            })
            .transpose()?;
        let start = match audio {
            // If the audio thread has failed, finish() reports it; the video goes on.
            Some(_) => begun.recv().unwrap_or_else(|_| Instant::now()),
            None => Instant::now(),
        };

        let encoder_packets = packets_in.clone();
        let capture = Capture {
            gpu,
            duplication,
            converter,
            pool,
            clock: FrameClock::new(config.fps, start)?,
            fps: config.fps,
            stop: Arc::clone(&stop),
            window: config.window,
            picture: Arc::clone(&picture),
            frames: frames_in,
        };
        Ok(Self {
            stop,
            threads: Some(Threads {
                capture: spawn("capture", move || capture.run())?,
                encoder: spawn("encoder", move || {
                    encode(video, frames_out, encoder_packets)
                })?,
                audio,
                output: spawn("output", move || output.run(packets_out))?,
            }),
            messages: Some(packets_in),
            trouble,
            picture,
            started: start,
            encoder,
            width,
            height,
            of_window,
            gpu_priority,
            _priority: priority,
        })
    }

    /// False once it has ended by itself. If [`finish`](Self::finish) then knows of no error, the
    /// computer has slept.
    pub fn is_running(&self) -> bool {
        self.threads
            .as_ref()
            .is_some_and(|t| !t.capture.is_finished() && !t.output.is_finished())
    }

    /// Size of what is recorded now, the monitor or the window, comparable to that of the video.
    /// When it has become another one, the picture lies between black bars.
    pub fn picture_size(&self) -> (u32, u32) {
        let size = self.picture.load(Ordering::Relaxed);
        ((size >> 32) as u32, size as u32)
    }

    /// Whether the current recording has broken off, for example because the disk is full. The
    /// result of [`Recorder::stop_recording`] says why.
    pub fn is_recording_broken(&self) -> bool {
        self.trouble.recording.load(Ordering::Relaxed)
    }

    /// Why the replay is shorter than asked for: the disk did not take all of it.
    pub fn replay_error(&self) -> Option<&Error> {
        self.trouble.replay.get()
    }

    /// Starts writing everything to a file, beginning with the last keyframe: up to two seconds
    /// before this call. The container follows from the extension: `.mkv` or `.mp4`.
    pub fn start_recording(&self, path: &Path) -> Result<()> {
        let (reply, result) = mpsc::channel();
        self.send(Message::StartRecording {
            path: path.into(),
            reply,
        })?;
        result.recv().unwrap_or(Err(Error::Stopped))
    }

    /// Ends the recording with this moment. Its last sound is still on the way, so the file is
    /// complete a little later.
    pub fn stop_recording(&self) -> Result<Saving> {
        let (reply, result) = mpsc::channel();
        self.send(Message::StopRecording {
            until: self.started.elapsed(),
            reply,
        })?;
        Ok(Saving(result))
    }

    /// Writes the last minutes up to this moment to a file, in the background. The replay begins
    /// with a keyframe and can be up to two seconds longer than configured. What came before
    /// `since` is left out, and so are up to two seconds after it.
    pub fn save_replay(&self, path: &Path, since: Option<Instant>) -> Result<Saving> {
        let (reply, result) = mpsc::channel();
        let since = since.map(|since| since.saturating_duration_since(self.started));
        self.send(Message::SaveReplay {
            path: path.into(),
            since: since.unwrap_or_default(),
            until: self.started.elapsed(),
            reply,
        })?;
        Ok(Saving(result))
    }

    /// Marks this moment. It becomes a chapter of the recording that runs and of every replay that
    /// holds it.
    pub fn mark(&self) -> Result<()> {
        self.send(Message::Mark(self.started.elapsed()))
    }

    fn send(&self, message: Message) -> Result<()> {
        self.messages
            .as_ref()
            .and_then(|messages| messages.send(message).ok())
            .ok_or(Error::Stopped)
    }

    /// Stops and completes all files. After an error they still hold everything up to it, and so
    /// does what is left of the replay.
    pub fn finish(mut self) -> Finished {
        self.end().expect("finish() runs once")
    }

    fn end(&mut self) -> Option<Finished> {
        let threads = self.threads.take()?;
        self.stop.store(true, Ordering::Relaxed);
        self.messages = None;
        // Each thread ends when the one before it hangs up. When one fails, its neighbours stop
        // without an error of their own. A panic is a failure like any other: whoever records can
        // begin anew.
        let capture = threads.capture.join().unwrap_or(Err(Error::Stopped));
        let encoder = threads.encoder.join().unwrap_or(Err(Error::Stopped));
        let audio = threads
            .audio
            .map(|audio| audio.join().unwrap_or(Err(Error::Stopped)));
        let output = threads.output.join();
        // When the graphics card is gone the encoder fails as well, but only the capture says so.
        let session = capture.and_then(|capture| {
            encoder?;
            if output.is_err() {
                return Err(Error::Stopped);
            }
            Ok(Session {
                capture,
                audio: audio.transpose()?,
            })
        });
        let ending = output.unwrap_or_default();
        Some(Finished {
            session,
            recording: ending.recording,
            rest: ending.replay.map(|buffer| Rest::new(buffer, self.started)),
        })
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.end();
    }
}

fn spawn<T: Send + 'static>(
    name: &str,
    body: impl FnOnce() -> T + Send + 'static,
) -> Result<JoinHandle<T>> {
    Ok(thread::Builder::new().name(name.into()).spawn(body)?)
}

/// Opens the first encoder that this GPU and driver accept.
fn open_encoder(
    choices: Vec<EncoderChoice>,
    pool: &FramePool,
    fps: u32,
    adapter: &str,
) -> Result<(VideoEncoder, EncoderChoice)> {
    let mut failure = None;
    for choice in choices {
        let config = EncoderConfig {
            encoder: &choice.name,
            fps,
            keyframe_interval: fps * 2,
            options: &choice.options,
        };
        match VideoEncoder::new(pool, &config) {
            Ok(encoder) => return Ok((encoder, choice)),
            // The first one suits the card best, so its reason tells the most.
            Err(e) => {
                failure.get_or_insert(e);
            }
        }
    }
    Err(failure.unwrap_or_else(|| Error::Unsupported(format!("no encoder is known for {adapter}"))))
}

/// NV12 stores colour once per 2x2 block, so the video needs even sides.
fn even([width, height]: [u32; 2]) -> (u32, u32) {
    (width & !1, height & !1)
}

/// Both sides in one number, which another thread can read at once.
fn pack(width: u32, height: u32) -> u64 {
    (width as u64) << 32 | height as u64
}

struct Capture {
    gpu: Gpu,
    duplication: Duplication,
    converter: Converter,
    pool: FramePool,
    clock: FrameClock,
    fps: u32,
    stop: Arc<AtomicBool>,
    window: Followed,
    picture: Arc<AtomicU64>,
    frames: SyncSender<(EncoderFrame, i64)>,
}

impl Capture {
    fn run(mut self) -> Result<CaptureStats> {
        let _priority = RealtimeThread::enter();
        let _pixels = PhysicalPixels::enter();
        let mut stats = CaptureStats::default();
        // The latest picture. While the desktop stays the same it is sent again, which costs no
        // conversion at all.
        let mut latest: Option<EncoderFrame> = None;
        let mut slot = 0;
        while !self.stop.load(Ordering::Relaxed) {
            let deadline = self.clock.deadline(slot);
            self.clock.wait_until(deadline)?;
            let woke = Instant::now();
            match self.duplication.acquire()? {
                Frame::New(image) => {
                    let frame = self.pool.frame()?;
                    self.converter.convert(
                        &self.gpu.device,
                        &self.gpu.context,
                        image.texture(),
                        self.window.area(image.screen()),
                        image.pointer(),
                        frame.texture(),
                    )?;
                    latest = Some(frame);
                    stats.new += 1;
                }
                Frame::Unchanged => stats.unchanged += 1,
                Frame::Unavailable => stats.unavailable += 1,
            }
            let (width, height) = even(self.window.area(self.duplication.screen()).size);
            self.picture.store(pack(width, height), Ordering::Relaxed);

            // Slots that ran out meanwhile hold the same picture, which keeps the frame rate
            // constant. After more than a second they stay a gap.
            let next = self.clock.current(Instant::now()).max(slot + 1);
            let late = next - slot - 1;
            if late > STANDSTILL.as_secs() * self.fps as u64 {
                // The picture just taken comes from after the sleep.
                break;
            }
            stats.late += late;
            let filled = if late > self.fps as u64 {
                slot + 1
            } else {
                next
            };
            stats.dropped += next - filled;
            // Until the first picture arrives there is nothing to send.
            if let Some(latest) = &latest {
                for slot in slot..filled {
                    match self.frames.try_send((latest.share()?, slot as i64)) {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => stats.dropped += 1,
                        // The encoder has failed and reports why.
                        Err(TrySendError::Disconnected(_)) => return Ok(stats),
                    }
                }
            }
            stats.slots = next;
            stats.work += woke.elapsed();
            stats.worst_work = stats.worst_work.max(woke.elapsed());
            stats.worst_wake = stats.worst_wake.max(woke - deadline);
            slot = next;
        }
        Ok(stats)
    }
}

fn encode(
    mut encoder: VideoEncoder,
    frames: Receiver<(EncoderFrame, i64)>,
    packets: SyncSender<Message>,
) -> Result<()> {
    let _priority = RealtimeThread::enter();
    for (mut frame, slot) in frames {
        encoder.send(&mut frame, slot)?;
        forward(&mut encoder, &packets)?;
    }
    encoder.end()?;
    forward(&mut encoder, &packets)
}

/// Passes on every packet that is ready.
fn forward(encoder: &mut VideoEncoder, packets: &SyncSender<Message>) -> Result<()> {
    while let Some(packet) = encoder.receive()? {
        let _ = packets.send(Message::Packet(VIDEO, packet));
    }
    Ok(())
}

/// Records every sound track into its stream. `encoders` are in the order of [`TRACKS`].
fn record_audio(
    config: AudioConfig,
    mut encoders: Vec<AudioEncoder>,
    begun: mpsc::Sender<Instant>,
    stop: &AtomicBool,
    packets: SyncSender<Message>,
) -> Result<AudioStats> {
    let begin = || {
        let (start, origin) = (Instant::now(), audio::now());
        let _ = begun.send(start);
        origin
    };
    let send = |track: usize, packet| {
        let _ = packets.send(Message::Packet(VIDEO + 1 + track, packet));
        Ok(())
    };
    let stats = tracks::record(config, begin, stop, |track, samples| {
        encoders[track].encode(samples, |packet| send(track, packet))
    })?;
    for (track, encoder) in encoders.into_iter().enumerate() {
        encoder.finish(|packet| send(track, packet))?;
    }
    Ok(stats)
}
