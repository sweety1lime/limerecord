//! Keeps the last minutes of a monitor and its sound and saves them on demand.
//!
//! ```text
//! cargo run --release --example replay -- --minutes 5 --game GTA5.exe
//! ```

use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, process, thread};

use anyhow::{Context, Result, bail};
use limerecord_engine::audio::tracks::AudioConfig;
use limerecord_engine::audio::worker;
use limerecord_engine::d3d::displays;
use limerecord_engine::encode::set_ffmpeg_log_level;
use limerecord_engine::output::Saving;
use limerecord_engine::recorder::{Recorder, RecorderConfig};
use limerecord_engine::replay::{IN_MEMORY, ReplayConfig};
use limerecord_engine::usage::UsageMonitor;
use limerecord_engine::window::Followed;

const USAGE: &str = "\
Keeps the last minutes of a monitor and saves them on demand.

Usage: replay [options]

  --minutes M    length of a replay (default 5, at most 20)
  --game NAME    executable of the game, such as GTA5.exe, for the game track
  --display N    monitor number (default 0)
  --out DIR      where to save (default out)
  --buffer DIR   where replays over two minutes are kept until then
                 (default: LimeRecord in the folder for temporary files)

While it runs, type a letter and press Enter:

  s, or nothing  save a replay
  r              start or stop a recording
  q              quit
";

fn main() -> Result<()> {
    worker::init();
    set_ffmpeg_log_level(false);
    let mut minutes = 5.0;
    let mut game = None;
    let mut display = 0;
    let mut out = PathBuf::from("out");
    let mut directory = env::temp_dir().join("LimeRecord");
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--minutes" => minutes = value()?.parse()?,
            "--game" => game = Some(value()?),
            "--display" => display = value()?.parse()?,
            "--out" => out = value()?.into(),
            "--buffer" => directory = value()?.into(),
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(());
            }
            _ => bail!("unknown option {arg}\n\n{USAGE}"),
        }
    }
    if !(minutes > 0.0 && minutes <= 20.0) {
        bail!("--minutes must be above 0 and at most 20");
    }
    fs::create_dir_all(&out)?;
    let length = Duration::from_secs_f64(minutes * 60.0);
    let recorder = Recorder::start(RecorderConfig {
        window: Followed::default(),
        display: displays()?
            .into_iter()
            .nth(display)
            .with_context(|| format!("there is no monitor {display}"))?,
        fps: 60,
        encoder: None,
        audio: Some(AudioConfig {
            games: game.into(),
            ..Default::default()
        }),
        replay: Some(ReplayConfig {
            length,
            directory: directory.clone(),
        }),
    })?;
    let monitor = UsageMonitor::start()?;
    println!(
        "Keeping the last {minutes} min with {} in {}. Enter saves them, r records, q quits.",
        recorder.encoder.name,
        if length > IN_MEMORY {
            directory.display().to_string()
        } else {
            "memory".into()
        }
    );

    let (typed, commands) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if typed.send(line).is_err() {
                break;
            }
        }
    });
    let mut saving: Vec<(Saving, Instant)> = Vec::new();
    let mut recording = false;
    while recorder.is_running() {
        match commands.recv_timeout(Duration::from_millis(50)) {
            Ok(line) => match line.trim() {
                "" | "s" => {
                    let saved = recorder.save_replay(&file(&out, "replay")?, None)?;
                    saving.push((saved, Instant::now()));
                }
                "r" if recording => {
                    saving.push((recorder.stop_recording()?, Instant::now()));
                    recording = false;
                }
                "r" => {
                    let path = file(&out, "recording")?;
                    match recorder.start_recording(&path) {
                        Ok(()) => {
                            println!("Recording into {}", path.display());
                            recording = true;
                        }
                        Err(e) => println!("Cannot record: {e}"),
                    }
                }
                "q" => break,
                other => println!("Unknown command {other}"),
            },
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        saving.retain(|(saving, since)| match saving.poll() {
            Some(result) => {
                report(result, *since);
                false
            }
            None => true,
        });
    }

    let usage = monitor.finish()?;
    if let Some(e) = recorder.replay_error() {
        println!("The disk did not take all of the replay: {e}");
    }
    let ended = recorder.finish();
    for (saving, since) in saving {
        report(saving.wait(), since);
    }
    if let Some(result) = ended.recording {
        report(result, Instant::now());
    }
    let stats = ended.session?.capture;
    println!(
        "Frames: {} due, {} late, {} dropped. CPU {:.2}%, RAM {:.0} MB private, {:.0} MB peak",
        stats.slots,
        stats.late,
        stats.dropped,
        usage.cpu_percent,
        usage.private_bytes as f64 / 1048576.0,
        usage.peak_working_set as f64 / 1048576.0,
    );
    process::exit(0);
}

fn file(directory: &Path, kind: &str) -> Result<PathBuf> {
    let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    Ok(directory.join(format!("{kind}-{time}.mp4")))
}

fn report(result: limerecord_engine::Result<limerecord_engine::output::SavedFile>, since: Instant) {
    match result {
        Ok(saved) => println!(
            "Saved {}: {:.1} s, {:.1} Mbit/s, in {:.1} s{}",
            saved.path.display(),
            saved.length.as_secs_f64(),
            saved.video_bytes as f64 * 8.0 / saved.length.as_secs_f64().max(0.001) / 1e6,
            since.elapsed().as_secs_f64(),
            saved
                .cut
                .map_or(String::new(), |e| format!(", shorter than asked for: {e}"))
        ),
        Err(e) => println!("Not saved: {e}"),
    }
}
