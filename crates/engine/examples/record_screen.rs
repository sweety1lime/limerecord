//! Records a monitor into a video file and reports what the recording cost the machine.
//!
//! ```text
//! cargo run --release --example record_screen -- --seconds 10
//! cargo run --release --example record_screen -- --list
//! ```

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, process};

use anyhow::{Context, Result, bail};
use limerecord_engine::convert::Converter;
use limerecord_engine::d3d::{Gpu, displays};
use limerecord_engine::duplication::{Duplication, Frame};
use limerecord_engine::encode::{EncoderConfig, VideoEncoder, set_ffmpeg_log_level};
use limerecord_engine::mux::Muxer;
use limerecord_engine::pacing::FrameClock;
use limerecord_engine::usage::{Usage, UsageMonitor};

const USAGE: &str = "\
Records a monitor with a hardware encoder and reports the load it caused.

Usage: record_screen [options]

  --seconds S      how long to record (default 10)
  --fps N          frame rate (default 60)
  --display N      monitor number from --list (default 0)
  --encoder NAME   FFmpeg encoder: hevc_amf, h264_amf, hevc_nvenc, hevc_qsv... (default hevc_amf)
  --opt KEY=VALUE  encoder option, repeat for several; replaces the defaults
                   (for AMF: rc=cqp qp_i=20 qp_p=22)
  --out PATH       output file, .mkv or .mp4 (default out/screen-<time>.mkv)
  --list           list monitors and exit
  --verbose        show FFmpeg's debug log
";

struct Options {
    seconds: f64,
    fps: u32,
    display: usize,
    encoder: String,
    encoder_options: Vec<(String, String)>,
    out: Option<PathBuf>,
    list: bool,
    verbose: bool,
}

impl Options {
    fn parse() -> Result<Self> {
        let mut options = Self {
            seconds: 10.0,
            fps: 60,
            display: 0,
            encoder: "hevc_amf".into(),
            encoder_options: Vec::new(),
            out: None,
            list: false,
            verbose: false,
        };
        let mut args = env::args().skip(1);
        while let Some(arg) = args.next() {
            let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "--seconds" => options.seconds = value()?.parse()?,
                "--fps" => options.fps = value()?.parse()?,
                "--display" => options.display = value()?.parse()?,
                "--encoder" => options.encoder = value()?,
                "--opt" => {
                    let pair = value()?;
                    let (key, setting) = pair
                        .split_once('=')
                        .with_context(|| format!("--opt takes KEY=VALUE, not {pair}"))?;
                    options.encoder_options.push((key.into(), setting.into()));
                }
                "--out" => options.out = Some(value()?.into()),
                "--list" => options.list = true,
                "--verbose" => options.verbose = true,
                "--help" | "-h" => {
                    print!("{USAGE}");
                    process::exit(0);
                }
                _ => bail!("unknown option {arg}\n\n{USAGE}"),
            }
        }
        if options.fps == 0 || options.seconds <= 0.0 {
            bail!("--fps and --seconds must be above zero");
        }
        Ok(options)
    }

    fn encoder_options(&self) -> Vec<(String, String)> {
        // A recording should keep its quality however busy the picture gets, so AMF runs at a
        // constant quantizer unless told otherwise.
        if self.encoder_options.is_empty() && self.encoder.ends_with("_amf") {
            return [("rc", "cqp"), ("qp_i", "20"), ("qp_p", "22")]
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .into();
        }
        self.encoder_options.clone()
    }
}

#[derive(Default)]
struct Stats {
    /// Frames sent to the encoder.
    encoded: u64,
    /// Frame slots dropped because the loop fell behind.
    skipped: u64,
    new: u64,
    unchanged: u64,
    unavailable: u64,
    bytes: u64,
    work: Duration,
    worst_work: Duration,
    /// Slot of the slowest frame.
    worst_at: u64,
}

fn main() -> Result<()> {
    let options = Options::parse()?;
    set_ffmpeg_log_level(options.verbose);

    let displays = displays()?;
    if options.list {
        for (index, display) in displays.iter().enumerate() {
            println!(
                "{index}: {} {}x{} on {}",
                display.name, display.width, display.height, display.adapter_name
            );
        }
        return Ok(());
    }
    let display = displays
        .get(options.display)
        .with_context(|| format!("there is no monitor {}; --list shows them", options.display))?;

    let gpu = Gpu::new(&display.adapter)?;
    let mut duplication = Duplication::new(&display.output, &gpu.device)?;
    // NV12 stores colour once per 2x2 block, so the video needs even sides.
    let (width, height) = (duplication.width & !1, duplication.height & !1);
    let mut converter = Converter::new(&gpu.device, width, height)?;

    let out = match &options.out {
        Some(path) => path.clone(),
        None => {
            fs::create_dir_all("out")?;
            let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            PathBuf::from(format!("out/screen-{time}.mkv"))
        }
    };
    let mut muxer = Muxer::create(&out)?;
    let encoder_options = options.encoder_options();
    let mut encoder = VideoEncoder::new(
        &gpu.device,
        &EncoderConfig {
            encoder: &options.encoder,
            width,
            height,
            fps: options.fps,
            keyframe_interval: options.fps * 2,
            options: &encoder_options,
            global_header: muxer.needs_global_header(),
        },
    )?;
    let stream = muxer.add_stream(&encoder)?;
    muxer.start()?;

    let settings: Vec<String> = encoder_options
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    println!(
        "Recording {} ({width}x{height}, {}) for {} s at {} fps with {} {}",
        display.name,
        display.adapter_name,
        options.seconds,
        options.fps,
        options.encoder,
        settings.join(" ")
    );

    let slots = (options.seconds * options.fps as f64).round() as u64;
    let monitor = UsageMonitor::start()?;
    let clock = FrameClock::new(options.fps)?;
    let mut stats = Stats::default();
    let mut index = 0;
    // The latest picture. While the desktop stays the same it is sent again, which costs no
    // conversion at all.
    let mut latest = None;
    while index < slots {
        clock.wait_until(clock.deadline(index))?;
        let woke = Instant::now();
        match duplication.acquire()? {
            Frame::New(image) => {
                let frame = encoder.next_frame()?;
                let (texture, slice) = frame.texture();
                converter.convert(&gpu.device, &gpu.context, image.texture(), texture, slice)?;
                latest = Some(frame);
                stats.new += 1;
            }
            Frame::Unchanged => stats.unchanged += 1,
            Frame::Unavailable => stats.unavailable += 1,
        }
        // Until the first picture arrives there is nothing to send.
        if let Some(frame) = latest.as_mut() {
            encoder.send(frame, index as i64)?;
            encoder.receive(|packet| {
                stats.bytes += packet.size as u64;
                muxer.write(stream, packet)
            })?;
            stats.encoded += 1;
        }
        let work = woke.elapsed();
        stats.work += work;
        if work > stats.worst_work {
            stats.worst_work = work;
            stats.worst_at = index;
        }

        // After a slow frame, drop the slots that have already passed instead of falling further
        // behind; the video then holds the previous frame a little longer.
        index += 1;
        while index < slots && clock.deadline(index + 1) <= Instant::now() {
            index += 1;
            stats.skipped += 1;
        }
    }
    encoder.finish(|packet| {
        stats.bytes += packet.size as u64;
        muxer.write(stream, packet)
    })?;
    let usage = monitor.finish()?;
    muxer.finish()?;

    report(&out, &options, slots, &stats, &usage)
}

fn report(out: &Path, options: &Options, slots: u64, stats: &Stats, usage: &Usage) -> Result<()> {
    let duration = slots as f64 / options.fps as f64;
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    println!(
        "Saved {} ({:.1} MB)",
        out.display(),
        fs::metadata(out)?.len() as f64 / 1e6
    );
    println!(
        "  frames: {} encoded, {} skipped; desktop images: {} new, {} unchanged, {} unavailable",
        stats.encoded, stats.skipped, stats.new, stats.unchanged, stats.unavailable
    );
    println!(
        "  work per frame: {:.2} ms average, {:.2} ms worst (frame {}), {:.2} ms available",
        ms(stats.work) / (slots - stats.skipped).max(1) as f64,
        ms(stats.worst_work),
        stats.worst_at,
        1000.0 / options.fps as f64
    );
    println!(
        "  video bitrate: {:.1} Mbit/s",
        stats.bytes as f64 * 8.0 / duration / 1e6
    );

    let processors = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mb = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
    println!("Load over {:.1} s:", usage.elapsed.as_secs_f64());
    println!(
        "  CPU: {:.2}% of {processors} logical processors",
        usage.cpu_percent
    );
    println!(
        "  RAM: {:.0} MB working set ({:.0} MB peak), {:.0} MB private",
        mb(usage.working_set),
        mb(usage.peak_working_set),
        mb(usage.private_bytes)
    );
    println!("  GPU engine       this process avg / peak    all processes avg / peak");
    for engine in &usage.gpu {
        println!(
            "  {:<16} {:>12.1}% / {:>5.1}%    {:>12.1}% / {:>5.1}%",
            engine.engine,
            engine.own_average,
            engine.own_peak,
            engine.total_average,
            engine.total_peak
        );
    }
    Ok(())
}
