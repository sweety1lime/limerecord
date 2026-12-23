//! Recording a monitor into a file.
//!
//! Three threads share the work, so that a stall in one does not cost frames in another: the
//! capture thread takes a picture for every slot of the frame grid, the encoder thread feeds the
//! hardware encoder, and the writer thread does everything that touches the disk. Frames travel
//! between them as references to textures, never as copies.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::convert::Converter;
use crate::d3d::{Display, Gpu};
use crate::duplication::{Duplication, Frame};
use crate::encode::{
    EncoderChoice, EncoderConfig, EncoderFrame, FramePool, Packet, VideoEncoder, default_encoders,
};
use crate::mux::Muxer;
use crate::pacing::FrameClock;
use crate::priority::RealtimeThread;
use crate::{Error, Result};

/// Packets the writer may lag behind: about ten seconds of video at 60 fps. They are small, and
/// a sleeping hard disk takes seconds to answer.
const PACKET_QUEUE: usize = 600;

pub struct RecorderConfig {
    pub display: Display,
    pub fps: u32,
    /// `None` picks the encoder that fits the monitor's GPU.
    pub encoder: Option<EncoderChoice>,
    /// The container follows from the extension: `.mkv` or `.mp4`.
    pub path: PathBuf,
}

pub struct Recorder {
    stop: Arc<AtomicBool>,
    threads: Option<Threads>,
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
        let stream = muxer.add_stream(&video)?;
        muxer.start()?;

        // A quarter of a second of frames: enough to ride out a busy encoder, little enough video
        // memory to keep.
        let (frames_in, frames_out) = sync_channel(config.fps.div_ceil(4) as usize);
        let (packets_in, packets_out) = sync_channel(PACKET_QUEUE);
        let stop = Arc::new(AtomicBool::new(false));
        let capture = Capture {
            gpu,
            duplication,
            converter,
            pool,
            fps: config.fps,
            stop: Arc::clone(&stop),
            frames: frames_in,
        };
        Ok(Self {
            stop,
            threads: Some(Threads {
                capture: spawn("capture", move || capture.run())?,
                encoder: spawn("encoder", move || encode(video, frames_out, packets_in))?,
                writer: spawn("writer", move || write(muxer, stream, packets_out))?,
            }),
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
        let writer = threads.writer.join().expect("the writer thread panicked");
        Some(writer.and_then(|bytes| {
            encoder?;
            Ok(Recording {
                capture: capture?,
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
    fps: u32,
    stop: Arc<AtomicBool>,
    frames: SyncSender<(EncoderFrame, i64)>,
}

impl Capture {
    fn run(mut self) -> Result<CaptureStats> {
        let _priority = RealtimeThread::enter();
        let clock = FrameClock::new(self.fps)?;
        let mut stats = CaptureStats::default();
        // The latest picture. While the desktop stays the same it is sent again, which costs no
        // conversion at all.
        let mut latest: Option<EncoderFrame> = None;
        let mut slot = 0;
        while !self.stop.load(Ordering::Relaxed) {
            let deadline = clock.deadline(slot);
            clock.wait_until(deadline)?;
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
            let next = clock.current(Instant::now()).max(slot + 1);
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
    frames: Receiver<(EncoderFrame, i64)>,
    packets: SyncSender<Packet>,
) -> Result<()> {
    let _priority = RealtimeThread::enter();
    for (mut frame, slot) in frames {
        encoder.send(&mut frame, slot)?;
        if !forward(&mut encoder, &packets)? {
            // The writer has failed and reports why.
            return Ok(());
        }
    }
    encoder.end()?;
    forward(&mut encoder, &packets)?;
    Ok(())
}

/// Passes on every packet that is ready; false when nobody takes them any more.
fn forward(encoder: &mut VideoEncoder, packets: &SyncSender<Packet>) -> Result<bool> {
    while let Some(packet) = encoder.receive()? {
        if packets.send(packet).is_err() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Writes until the encoder hangs up, then completes the file. Returns the bytes of video.
fn write(mut muxer: Muxer, stream: usize, packets: Receiver<Packet>) -> Result<u64> {
    let mut bytes = 0;
    for mut packet in packets {
        bytes += packet.size() as u64;
        muxer.write(stream, &mut packet)?;
    }
    muxer.finish()?;
    Ok(bytes)
}
