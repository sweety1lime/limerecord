//! Records a monitor and the sound of its programs into a video file and reports what the recording cost the machine.
//!
//! ```text
//! cargo run --release --example record_screen -- --seconds 10
//! cargo run --release --example record_screen -- --game GTA5.exe --out clip.mp4
//! cargo run --release --example record_screen -- --list
//! ```

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, process, thread};

use anyhow::{Context, Result, bail};
use limerecord_engine::audio::tracks::{AudioConfig, AudioStats, TRACKS};
use limerecord_engine::audio::worker;
use limerecord_engine::d3d::displays;
use limerecord_engine::encode::{EncoderChoice, set_ffmpeg_log_level};
use limerecord_engine::output::SavedFile;
use limerecord_engine::recorder::{Recorder, RecorderConfig, Session};
use limerecord_engine::usage::{Usage, UsageMonitor};
use limerecord_engine::window::Followed;
use windows::Win32::Foundation::HWND;

const USAGE: &str = "\
Records a monitor with a hardware encoder and reports the load it caused.
Sound goes into five tracks: everything mixed, game, voice chat, microphone, the rest.

Usage: record_screen [options]

  --seconds S      how long to record (default 10)
  --fps N          frame rate (default 60)
  --display N      monitor number from --list (default 0)
  --window HANDLE  number of a window to record instead of the monitor it is on
  --encoder NAME   FFmpeg encoder: hevc_nvenc, h264_amf... (default: by graphics card)
  --opt KEY=VALUE  encoder option, repeat for several; replaces the built-in ones,
                   takes --encoder
  --game NAME      executable of the game, such as GTA5.exe, for the game track
  --no-mic         leave the microphone out
  --no-audio       record without sound
  --out PATH       output file, .mkv or .mp4 (default out/screen-<time>.mkv)
  --list           list monitors and exit
  --verbose        show FFmpeg's debug log
";

struct Options {
    seconds: f64,
    fps: u32,
    display: usize,
    window: Followed,
    encoder: Option<String>,
    encoder_options: Vec<(String, String)>,
    audio: Option<AudioConfig>,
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
            window: Followed::default(),
            encoder: None,
            encoder_options: Vec::new(),
            audio: None,
            out: None,
            list: false,
            verbose: false,
        };
        let (mut game, mut microphone, mut sound) = (None, true, true);
        let mut args = env::args().skip(1);
        while let Some(arg) = args.next() {
            let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "--seconds" => options.seconds = value()?.parse()?,
                "--fps" => options.fps = value()?.parse()?,
                "--window" => {
                    let handle: isize = value()?.parse()?;
                    options.window.set(Some(HWND(handle as *mut _)));
                }
                "--display" => options.display = value()?.parse()?,
                "--encoder" => options.encoder = Some(value()?),
                "--opt" => {
                    let pair = value()?;
                    let (key, setting) = pair
                        .split_once('=')
                        .with_context(|| format!("--opt takes KEY=VALUE, not {pair}"))?;
                    options.encoder_options.push((key.into(), setting.into()));
                }
                "--game" => game = Some(value()?),
                "--no-mic" => microphone = false,
                "--no-audio" => sound = false,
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
        if options.encoder.is_none() && !options.encoder_options.is_empty() {
            bail!("--opt needs --encoder: every encoder has options of its own");
        }
        options.audio = sound.then(|| AudioConfig {
            games: game.into(),
            microphone,
            ..Default::default()
        });
        Ok(options)
    }

    fn encoder(&self) -> Option<EncoderChoice> {
        let mut choice = EncoderChoice::named(self.encoder.as_deref()?);
        if !self.encoder_options.is_empty() {
            choice.options = self.encoder_options.clone();
        }
        Some(choice)
    }
}

fn main() -> Result<()> {
    worker::init();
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

    let out = match &options.out {
        Some(path) => path.clone(),
        None => {
            fs::create_dir_all("out")?;
            let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            PathBuf::from(format!("out/screen-{time}.mkv"))
        }
    };
    let recorder = Recorder::start(RecorderConfig {
        display: display.clone(),
        window: options.window.clone(),
        fps: options.fps,
        encoder: options.encoder(),
        audio: options.audio.clone(),
        replay: None,
    })?;
    recorder.start_recording(&out)?;
    let monitor = UsageMonitor::start()?;
    let settings: Vec<String> = recorder
        .encoder
        .options
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    println!(
        "Recording {} ({}x{}, {}) for {} s at {} fps with {} {}",
        display.name,
        recorder.width,
        recorder.height,
        display.adapter_name,
        options.seconds,
        options.fps,
        recorder.encoder.name,
        settings.join(" ")
    );
    println!(
        "GPU priority over other programs: {}",
        if recorder.gpu_priority { "yes" } else { "no" }
    );

    let until = Instant::now() + Duration::from_secs_f64(options.seconds);
    while Instant::now() < until && recorder.is_running() {
        thread::sleep(Duration::from_millis(20));
    }
    let saved = recorder.stop_recording()?.wait();
    let session = recorder.finish().session?;
    report(&saved?, &options, &session, &monitor.finish()?)
}

fn report(saved: &SavedFile, options: &Options, session: &Session, usage: &Usage) -> Result<()> {
    let stats = &session.capture;
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    println!(
        "Saved {} ({:.1} s, {:.1} MB)",
        saved.path.display(),
        saved.length.as_secs_f64(),
        fs::metadata(&saved.path)?.len() as f64 / 1e6
    );
    println!(
        "  frames: {} due, {} late, {} dropped; desktop images: {} new, {} unchanged, {} unavailable",
        stats.slots, stats.late, stats.dropped, stats.new, stats.unchanged, stats.unavailable
    );
    println!(
        "  work per frame: {:.2} ms average, {:.2} ms worst, {:.2} ms available; worst wake-up {:.2} ms late",
        ms(stats.work) / (stats.slots - stats.late).max(1) as f64,
        ms(stats.worst_work),
        1000.0 / options.fps as f64,
        ms(stats.worst_wake)
    );
    println!(
        "  video bitrate: {:.1} Mbit/s",
        saved.video_bytes as f64 * 8.0 / saved.length.as_secs_f64().max(0.001) / 1e6
    );

    if let Some(audio) = &session.audio {
        report_audio(audio);
    }

    let processors = thread::available_parallelism().map_or(1, |n| n.get());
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

fn report_audio(audio: &AudioStats) {
    println!("Sound tracks:");
    for (index, title) in TRACKS.iter().enumerate() {
        let sources: Vec<String> = audio
            .sources
            .iter()
            .filter(|source| source.track == index)
            .map(|source| match (&source.error, source.jumps) {
                (Some(error), _) => format!("{} (failed: {error})", source.name),
                (None, 0) => format!("{} ({} ch)", source.name, source.channels),
                (None, n) => format!("{} ({} ch, {n} gaps)", source.name, source.channels),
            })
            .collect();
        let peak = match audio.peaks[index] {
            0.0 => "silent".into(),
            peak => format!("{:.1} dBFS", 20.0 * peak.log10()),
        };
        println!(
            "  {} {title:<11} peak {peak:<11} {}",
            index + 1,
            sources.join(", ")
        );
    }
}
