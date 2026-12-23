//! Recording a monitor into a file.
//!
//! Four threads share the work, so that a stall in one does not cost frames in another: the
//! capture thread takes a picture for every slot of the frame grid, the encoder thread feeds the
//! hardware encoder, the audio thread records and compresses the sound tracks, and the writer
//! thread does everything that touches the disk. Frames travel between them as references to
//! textures, never as copies.
//!
//! Picture and sound share one clock, the performance counter, and one starting point on it.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::aac::AudioEncoder;
use crate::audio::tracks::{self, AudioConfig, AudioStats, TRACKS};
use crate::convert::Converter;
use crate::d3d::{Display, Gpu};
use crate::duplication::{Duplication, Frame};
use crate::encode::{
    EncoderChoice, EncoderConfig, EncoderFrame, FramePool, Packet, VideoEncoder, default_encoders,
};
use crate::mux::Muxer;
use crate::pacing::FrameClock;
use crate::priority::RealtimeThread;
use crate::{Error, Result, audio};

/// Packets the writer may lag behind: about ten seconds of 60 fps video and five sound tracks.
/// They are small, and a sleeping hard disk takes seconds to answer.
const PACKET_QUEUE: usize = 3000;

/// A packet and the stream it belongs to.
type StreamPacket = (usize, Packet);

pub struct RecorderConfig {
    pub display: Display,
    pub fps: u32,
    /// `None` picks the encoder that fits the monitor's GPU.
    pub encoder: Option<EncoderChoice>,
    /// The container follows from the extension: `.mkv` or `.mp4`.
    pub path: PathBuf,
    /// `None` records without sound.
    pub audio: Option<AudioConfig>,
}

pub struct Recorder {
    stop: Arc<AtomicBool>,
    threads: Option<Threads>,
    /// When the first moment of the file was recorded.
    pub started: Instant,
    pub encoder: EncoderChoice,
    /// Size of the video. It stays the same when the monitor changes its mode.
    pub width: u32,
    pub height: u32,
    /// Whether Windows let the process run its GPU work ahead of the game's.
    pub gpu_priority: bool,
}

struct Threads {
    capture: JoinHandle<Result<CaptureStats>>,
    encoder: JoinHandle<Result<()>>,
    audio: Option<JoinHandle<Result<AudioStats>>>,
    writer: JoinHandle<Result<u64>>,
}

#[derive(Debug, Clone, Default)]
pub struct CaptureStats {
    /// Slots of the frame grid that passed while recording.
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
pub struct Recording {
    pub capture: CaptureStats,
    /// `None` when recorded without sound.
    pub audio: Option<AudioStats>,
    /// Size of the encoded video.
    pub bytes: u64,
}

impl Recorder {
    pub fn start(config: RecorderConfig) -> Result<Self> {
        let gpu = Gpu::new(&config.display.adapter)?;
        let gpu_priority = gpu.raise_priority();
        let duplication = Duplication::new(&config.display, &gpu.device)?;
        // NV12 stores colour once per 2x2 block, so the video needs even sides.
        let (width, height) = (duplication.width & !1, duplication.height & !1);
        let converter = Converter::new(&gpu.device, width, height)?;
        let pool = FramePool::new(&gpu.device, width, height)?;

        let mut muxer = Muxer::create(&config.path)?;
        let choices = match config.encoder {
            Some(choice) => vec![choice],
            None => default_encoders(config.display.vendor),
        };
        let (video, encoder) = open_encoder(
            choices,
            &pool,
            config.fps,
            muxer.needs_global_header(),
            &config.display.adapter_name,
        )?;
        let video_stream = muxer.add_video(&video)?;
        let mut audio_encoders = Vec::new();
        if config.audio.is_some() {
            for (index, title) in TRACKS.iter().enumerate() {
                let encoder = AudioEncoder::new(muxer.needs_global_header())?;
                let stream = muxer.add_audio(&encoder, title, index == 0)?;
                audio_encoders.push((stream, encoder));
            }
        }
        muxer.start()?;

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

        let capture = Capture {
            gpu,
            duplication,
            converter,
            pool,
            clock: FrameClock::new(config.fps, start)?,
            fps: config.fps,
            stop: Arc::clone(&stop),
            frames: frames_in,
        };
        Ok(Self {
            stop,
            threads: Some(Threads {
                capture: spawn("capture", move || capture.run())?,
                encoder: spawn("encoder", move || {
                    encode(video, video_stream, frames_out, packets_in)
                })?,
                audio,
                writer: spawn("writer", move || write(muxer, video_stream, packets_out))?,
            }),
            started: start,
            encoder,
            width,
            height,
            gpu_priority,
        })
    }

    /// False once recording has ended by itself, which only an error makes it do.
    pub fn is_running(&self) -> bool {
        self.threads
            .as_ref()
            .is_some_and(|t| !t.capture.is_finished())
    }

    /// Stops and completes the file. After an error the file still holds everything up to it.
    pub fn finish(mut self) -> Result<Recording> {
        self.end().expect("finish() runs once")
    }

    fn end(&mut self) -> Option<Result<Recording>> {
        let threads = self.threads.take()?;
        self.stop.store(true, Ordering::Relaxed);
        // Each thread ends when the one before it hangs up. When one fails, its neighbours stop
        // without an error of their own.
        let capture = threads.capture.join().expect("the capture thread panicked");
        let encoder = threads.encoder.join().expect("the encoder thread panicked");
        let audio = threads
            .audio
            .map(|audio| audio.join().expect("the audio thread panicked"));
        let writer = threads.writer.join().expect("the writer thread panicked");
        Some(writer.and_then(|bytes| {
            encoder?;
            Ok(Recording {
                capture: capture?,
                audio: audio.transpose()?,
                bytes,
            })
        }))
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
    global_header: bool,
    adapter: &str,
) -> Result<(VideoEncoder, EncoderChoice)> {
    let mut failure = Error::Unsupported(format!(
        "no encoder is set up for {adapter} yet; name one explicitly"
    ));
    for choice in choices {
        let config = EncoderConfig {
            encoder: &choice.name,
            fps,
            keyframe_interval: fps * 2,
            options: &choice.options,
            global_header,
        };
        match VideoEncoder::new(pool, &config) {
            Ok(encoder) => return Ok((encoder, choice)),
            Err(e) => failure = e,
        }
    }
    Err(failure)
}

struct Capture {
    gpu: Gpu,
    duplication: Duplication,
    converter: Converter,
    pool: FramePool,
    clock: FrameClock,
    fps: u32,
    stop: Arc<AtomicBool>,
    frames: SyncSender<(EncoderFrame, i64)>,
}

impl Capture {
    fn run(mut self) -> Result<CaptureStats> {
        let _priority = RealtimeThread::enter();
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
                    let (texture, slice) = frame.texture();
                    self.converter.convert(
                        &self.gpu.device,
                        &self.gpu.context,
                        image.texture(),
                        image.pointer(),
                        texture,
                        slice,
                    )?;
                    latest = Some(frame);
                    stats.new += 1;
                }
                Frame::Unchanged => stats.unchanged += 1,
                Frame::Unavailable => stats.unavailable += 1,
            }

            // Slots that ran out meanwhile hold the same picture, which keeps the frame rate
            // constant. A long standstill, such as the computer sleeping, stays a gap.
            let next = self.clock.current(Instant::now()).max(slot + 1);
            let late = next - slot - 1;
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
    stream: usize,
    frames: Receiver<(EncoderFrame, i64)>,
    packets: SyncSender<StreamPacket>,
) -> Result<()> {
    let _priority = RealtimeThread::enter();
    for (mut frame, slot) in frames {
        encoder.send(&mut frame, slot)?;
        if !forward(&mut encoder, stream, &packets)? {
            // The writer has failed and reports why.
            return Ok(());
        }
    }
    encoder.end()?;
    forward(&mut encoder, stream, &packets)?;
    Ok(())
}

/// Passes on every packet that is ready; false when nobody takes them any more.
fn forward(
    encoder: &mut VideoEncoder,
    stream: usize,
    packets: &SyncSender<StreamPacket>,
) -> Result<bool> {
    while let Some(packet) = encoder.receive()? {
        if packets.send((stream, packet)).is_err() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Records every sound track into its stream. `encoders` are in the order of [`TRACKS`].
fn record_audio(
    config: AudioConfig,
    mut encoders: Vec<(usize, AudioEncoder)>,
    begun: mpsc::Sender<Instant>,
    stop: &AtomicBool,
    packets: SyncSender<StreamPacket>,
) -> Result<AudioStats> {
    let begin = || {
        let (start, origin) = (Instant::now(), audio::now());
        let _ = begun.send(start);
        origin
    };
    // When the writer has failed, packets go nowhere; it reports why, and the recording is about
    // to be stopped.
    let stats = tracks::record(config, begin, stop, |track, samples| {
        let (stream, encoder) = &mut encoders[track];
        encoder.encode(samples, |packet| {
            let _ = packets.send((*stream, packet));
            Ok(())
        })
    })?;
    for (stream, encoder) in encoders {
        encoder.finish(|packet| {
            let _ = packets.send((stream, packet));
            Ok(())
        })?;
    }
    Ok(stats)
}

/// Writes until everyone who sends packets hangs up, then completes the file. Returns the bytes
/// of video.
fn write(mut muxer: Muxer, video: usize, packets: Receiver<StreamPacket>) -> Result<u64> {
    let mut bytes = 0;
    for (stream, mut packet) in packets {
        if stream == video {
            bytes += packet.size() as u64;
        }
        muxer.write(stream, &mut packet)?;
    }
    muxer.finish()?;
    Ok(bytes)
}
