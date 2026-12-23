//! Captures the sound of one application, or of everything except it, into a WAV file.
//!
//! ```text
//! cargo run --release --example app_audio -- --self-test
//! cargo run --release --example app_audio -- --exe firefox.exe --seconds 10
//! cargo run --release --example app_audio -- --pid 1234 --exclude
//! ```

use std::f64::consts::{SQRT_2, TAU};
use std::fmt::Display;
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, ScopedJoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, process};

use anyhow::{Context, Result, bail};
use limerecord_engine::audio::wav::WavWriter;
use limerecord_engine::audio::{
    self, AudioInput, AudioThread, CHANNELS, Layout, LoopbackMode, Packet, SAMPLE_RATE, Timeline,
    frames_between,
};
use limerecord_engine::usage::UsageMonitor;
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioRenderClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::core::Owned;

const USAGE: &str = "\
Captures the sound of one application into a WAV file.

Usage: app_audio (--pid N | --exe NAME) [options]
       app_audio --self-test

  --pid N        process to capture, together with the processes it started
  --exe NAME     the same, by executable name such as firefox.exe
  --exclude      capture everything that plays except that process instead
  --seconds S    how long to capture (default 10)
  --out PATH     WAV file to write (default out/app-<time>.wav)
  --self-test    play a quiet 1 kHz tone from a child process and check that it is
                 captured from that process alone, at the right time
";

const TONE_HZ: f64 = 1000.0;
/// -20 dBFS: clearly measurable, quiet in the speakers.
const TONE_AMPLITUDE: f64 = 0.1;
const TONE: Duration = Duration::from_secs(2);
/// Silence captured before the tone, to check that it lands at the right time.
const LEAD_IN: Duration = Duration::from_millis(500);
/// Capture after the tone ends, to check the silence that follows.
const TAIL: Duration = Duration::from_millis(700);
/// Below -80 dBFS: silence as far as these checks go.
const SILENT: f32 = 1e-4;

fn main() -> Result<()> {
    let mut pid = None;
    let mut exe = None;
    let mut mode = LoopbackMode::Include;
    let mut seconds = 10.0;
    let mut out = None;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--self-test" => process::exit(if self_test()? { 0 } else { 1 }),
            // The children of the self-test.
            "--play-tone" => return play_tone(value()?.parse()?),
            "--idle" => return idle(),
            "--pid" => pid = Some(value()?.parse()?),
            "--exe" => exe = Some(value()?),
            "--exclude" => mode = LoopbackMode::Exclude,
            "--seconds" => seconds = value()?.parse()?,
            "--out" => out = Some(PathBuf::from(value()?)),
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(());
            }
            _ => bail!("unknown option {arg}\n\n{USAGE}"),
        }
    }
    let pid = match (pid, exe) {
        (Some(pid), None) => pid,
        (None, Some(exe)) => find_process(&exe)?,
        _ => bail!("give either --pid or --exe\n\n{USAGE}"),
    };
    let out = match out {
        Some(path) => path,
        None => {
            fs::create_dir_all("out")?;
            let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            PathBuf::from(format!("out/app-{time}.wav"))
        }
    };
    record(pid, mode, seconds, &out)
}

#[derive(Debug, Default)]
struct Capture {
    start: i64,
    end: i64,
    packets: u64,
    silent_packets: u64,
    untimed_packets: u64,
    silence_added: u64,
    jumps: u64,
    frames: u64,
}

/// Captures into `path` until `stop` is set, and tells `running` once the capture has started.
fn capture(
    pid: u32,
    mode: LoopbackMode,
    path: &Path,
    stop: &AtomicBool,
    running: mpsc::Sender<()>,
) -> Result<Capture> {
    let _thread = AudioThread::enter()?;
    let mut loopback = AudioInput::process(pid, mode, output_layout())?;
    let mut wav = WavWriter::create(path)?;
    loopback.start()?;
    let start = audio::now();
    let mut timeline = Timeline::new(start);
    let mut capture = Capture {
        start,
        ..Default::default()
    };
    // Nobody listens any more only if the caller has given up waiting.
    let _ = running.send(());

    let mut placed = Vec::new();
    let mut take = |packet: Packet| -> limerecord_engine::Result<()> {
        capture.packets += 1;
        capture.silent_packets += packet.silent as u64;
        capture.untimed_packets += packet.position.is_none() as u64;
        let at = timeline.place(packet.position, packet.samples, &mut placed);
        // Sound from before the start is left out.
        let early = (-at).max(0) as usize * CHANNELS as usize;
        let samples = &placed[early.min(placed.len())..];
        if !samples.is_empty() {
            let gap = (at.max(0) as u64).saturating_sub(wav.frames());
            capture.silence_added += gap;
            wav.write_silence(gap)?;
            wav.write(samples)?;
        }
        Ok(())
    };
    while !stop.load(Ordering::Relaxed) {
        loopback.read(Duration::from_millis(50), &mut take)?;
    }
    // Whatever arrived just before the stop.
    loopback.read(Duration::ZERO, &mut take)?;
    loopback.stop()?;
    capture.end = audio::now();
    capture.jumps = timeline.jumps;
    let length = frames_between(start, capture.end) as u64;
    wav.write_silence(length.saturating_sub(wav.frames()))?;
    capture.frames = wav.frames();
    wav.finish()?;
    Ok(capture)
}

/// Waits until every capture has started, or one of them has given up.
fn wait_until_running<T>(
    handles: &[ScopedJoinHandle<'_, T>],
    running: &mpsc::Receiver<()>,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut started = 0;
    while started < handles.len() {
        if Instant::now() > deadline || handles.iter().any(|handle| handle.is_finished()) {
            return false;
        }
        if running.recv_timeout(Duration::from_millis(50)).is_ok() {
            started += 1;
        }
    }
    true
}

fn record(pid: u32, mode: LoopbackMode, seconds: f64, path: &Path) -> Result<()> {
    let stop = AtomicBool::new(false);
    let (running_tx, running) = mpsc::channel();
    let monitor = UsageMonitor::start()?;
    let result = thread::scope(|scope| {
        let stop = &stop;
        let handle = scope.spawn(move || capture(pid, mode, path, stop, running_tx));
        if wait_until_running(std::slice::from_ref(&handle), &running) {
            let what = match mode {
                LoopbackMode::Include => format!("process {pid} and its children"),
                LoopbackMode::Exclude => format!("everything except process {pid}"),
            };
            println!("Capturing {what} for {seconds} s");
            let until = Instant::now() + Duration::from_secs_f64(seconds);
            while Instant::now() < until && !handle.is_finished() {
                thread::sleep(Duration::from_millis(50));
            }
        }
        stop.store(true, Ordering::Relaxed);
        handle.join().expect("the capture thread panicked")
    });
    let usage = monitor.finish()?;
    let capture = result?;

    let left = read_left_channel(path)?;
    println!("Saved {}", path.display());
    print_capture("  ", &capture);
    println!(
        "  level: {} peak, {} RMS",
        dbfs(peak(&left) as f64),
        dbfs(rms(&left))
    );
    println!(
        "Load: CPU {:.2}% of all logical processors, RAM {:.0} MB working set",
        usage.cpu_percent,
        usage.working_set as f64 / (1024.0 * 1024.0)
    );
    Ok(())
}

fn self_test() -> Result<bool> {
    println!(
        "A child process plays a 1 kHz tone at -20 dBFS for {} s while three captures run:",
        TONE.as_secs_f64()
    );
    println!("the tone's process, a silent process, and everything except the tone's process.\n");

    let exe = env::current_exe()?;
    let mut tone = Command::new(&exe)
        .args(["--play-tone", &TONE.as_secs_f64().to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut idle = Command::new(&exe)
        .arg("--idle")
        .stdin(Stdio::piped())
        .spawn()?;

    fs::create_dir_all("out")?;
    let jobs = [
        (
            "tone",
            tone.id(),
            LoopbackMode::Include,
            PathBuf::from("out/self-test-tone.wav"),
        ),
        (
            "silent",
            idle.id(),
            LoopbackMode::Include,
            PathBuf::from("out/self-test-silent.wav"),
        ),
        (
            "all but tone",
            tone.id(),
            LoopbackMode::Exclude,
            PathBuf::from("out/self-test-others.wav"),
        ),
    ];
    let stop = AtomicBool::new(false);
    let (running_tx, running) = mpsc::channel();
    let mut tone_input = tone.stdin.take().expect("stdin is piped");
    let results = thread::scope(|scope| -> Result<Vec<Result<Capture>>> {
        let handles: Vec<_> = jobs
            .iter()
            .map(|(_, pid, mode, path)| {
                let (stop, running_tx) = (&stop, running_tx.clone());
                scope.spawn(move || capture(*pid, *mode, path, stop, running_tx))
            })
            .collect();
        let went = if wait_until_running(&handles, &running) {
            thread::sleep(LEAD_IN);
            let went = writeln!(tone_input, "go");
            thread::sleep(TONE + TAIL);
            went
        } else {
            Ok(())
        };
        stop.store(true, Ordering::Relaxed);
        let results = handles
            .into_iter()
            .map(|handle| handle.join().expect("a capture thread panicked"))
            .collect();
        went?;
        Ok(results)
    })?;
    // Closing their input lets the children exit.
    drop(tone_input);
    drop(idle.stdin.take());
    let mut tone_said = String::new();
    tone.stdout
        .take()
        .expect("stdout is piped")
        .read_to_string(&mut tone_said)?;
    let tone_exit = tone.wait()?;
    idle.wait()?;

    println!("{:<14}{}", "track", CAPTURE_COLUMNS);
    let mut captures = Vec::new();
    for ((name, ..), result) in jobs.iter().zip(results) {
        match result {
            Ok(capture) => {
                print_capture(&format!("{name:<14}"), &capture);
                captures.push(capture);
            }
            Err(e) => println!("{name:<14}failed: {e:#}"),
        }
    }
    println!();
    let [tone_capture, _, others_capture] = &captures[..] else {
        return Ok(false);
    };
    let played_from = tone_said
        .lines()
        .find_map(|line| line.strip_prefix("playing from "))
        .and_then(|time| time.trim().parse::<i64>().ok());
    let Some(played_from) = played_from.filter(|_| tone_exit.success()) else {
        println!("FAIL the tone process did not play ({tone_exit})");
        return Ok(false);
    };

    let tone_track = read_left_channel(&jobs[0].3)?;
    let silent_track = read_left_channel(&jobs[1].3)?;
    let others_track = read_left_channel(&jobs[2].3)?;
    let frames = |seconds: f64| (seconds * SAMPLE_RATE as f64) as usize;
    let index_at = |capture: &Capture, time: i64| {
        ((time - capture.start) * SAMPLE_RATE as i64 / 10_000_000).max(0) as usize
    };
    let ms = |frames: i64| frames as f64 * 1000.0 / SAMPLE_RATE as f64;
    let mut checks = Checks { passed: true };

    let Some(onset) = tone_track.iter().position(|x| x.abs() > 0.01) else {
        checks.check(false, "the tone's track holds the tone");
        return Ok(false);
    };
    let late = onset as i64 - index_at(tone_capture, played_from) as i64;
    checks.check(
        (-(frames(0.005) as i64)..=frames(0.1) as i64).contains(&late),
        format!(
            "the tone starts {:.1} ms after the process started playing it (allowed: -5 to 100 ms)",
            ms(late)
        ),
    );
    let steady = onset + frames(0.1)..onset + frames(TONE.as_secs_f64() - 0.1);
    let Some(steady_tone) = tone_track.get(steady.clone()) else {
        checks.check(false, "the tone lasts as long as it was played");
        return Ok(false);
    };
    let level = rms(steady_tone);
    checks.check(
        level > 0.02,
        format!(
            "tone level {} RMS, played at {}",
            dbfs(level),
            dbfs(TONE_AMPLITUDE / SQRT_2)
        ),
    );
    let hz = frequency(steady_tone);
    checks.check(
        (hz - TONE_HZ).abs() < 5.0,
        format!("tone frequency {hz:.1} Hz"),
    );
    let before = peak(&tone_track[..onset.saturating_sub(frames(0.005))]);
    checks.check(
        before < SILENT,
        format!("silence before the tone: peak {}", dbfs(before as f64)),
    );
    let after = peak(
        tone_track
            .get(onset + frames(TONE.as_secs_f64() + 0.1)..)
            .unwrap_or(&[]),
    );
    checks.check(
        after < SILENT,
        format!("silence after the tone: peak {}", dbfs(after as f64)),
    );

    let silent = peak(&silent_track);
    checks.check(
        silent < SILENT,
        format!(
            "the silent process's track is silent: peak {}",
            dbfs(silent as f64)
        ),
    );

    // The same stretch of time in the capture that leaves the tone's process out.
    let steady_time = tone_capture.start + steady.start as i64 * 10_000_000 / SAMPLE_RATE as i64;
    let from = index_at(others_capture, steady_time);
    let others = &others_track
        [from.min(others_track.len())..(from + steady_tone.len()).min(others_track.len())];
    let leak = amplitude_at(others, TONE_HZ);
    checks.check(
        leak < TONE_AMPLITUDE / 20.0,
        format!(
            "the capture without the tone's process holds the tone at {}",
            dbfs(leak)
        ),
    );

    for ((name, ..), capture) in jobs.iter().zip(&captures) {
        let expected = (capture.end - capture.start) as f64 / 1e7;
        let length = capture.frames as f64 / SAMPLE_RATE as f64;
        checks.check(
            (length - expected).abs() < 0.02,
            format!("the {name} track lasts {length:.3} s of {expected:.3} s captured"),
        );
    }
    println!("\nTracks are in out/self-test-*.wav");
    Ok(checks.passed)
}

struct Checks {
    passed: bool,
}

impl Checks {
    fn check(&mut self, ok: bool, what: impl Display) {
        println!("{} {what}", if ok { "PASS" } else { "FAIL" });
        self.passed &= ok;
    }
}

const CAPTURE_COLUMNS: &str = "packets  silent  untimed  silence added    jumps     length";

fn print_capture(prefix: &str, capture: &Capture) {
    let seconds = |frames: u64| frames as f64 / SAMPLE_RATE as f64;
    println!(
        "{prefix}{:>7} {:>7} {:>8} {:>12.3} s {:>8} {:>8.3} s",
        capture.packets,
        capture.silent_packets,
        capture.untimed_packets,
        seconds(capture.silence_added),
        capture.jumps,
        seconds(capture.frames)
    );
}

fn output_device() -> windows::core::Result<IMMDevice> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        devices.GetDefaultAudioEndpoint(eRender, eConsole)
    }
}

fn output_layout() -> Layout {
    output_device()
        .map_err(Into::into)
        .and_then(|device| audio::device_layout(&device))
        .unwrap_or(Layout::STEREO)
}

/// The self-test's tone: waits for "go" on stdin, plays, and prints when playback started.
fn play_tone(seconds: f64) -> Result<()> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    if line.trim() != "go" {
        return Ok(());
    }

    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let client: IAudioClient = unsafe { output_device()?.Activate(CLSCTX_ALL, None)? };
    let format = audio::wave_format(Layout::STEREO);
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            1_000_000,
            0,
            &format as *const WAVEFORMATEXTENSIBLE as *const WAVEFORMATEX,
            None,
        )?
    };
    let render: IAudioRenderClient = unsafe { client.GetService()? };
    let buffer = unsafe { client.GetBufferSize()? };

    let total = (seconds * SAMPLE_RATE as f64) as u64;
    let mut written = 0;
    let mut playing = false;
    while written < total {
        let free = buffer - unsafe { client.GetCurrentPadding()? };
        let count = (free as u64).min(total - written) as u32;
        if count > 0 {
            unsafe {
                let data = render.GetBuffer(count)? as *mut f32;
                let samples =
                    std::slice::from_raw_parts_mut(data, count as usize * CHANNELS as usize);
                let frames = samples.as_chunks_mut::<{ CHANNELS as usize }>().0;
                for (i, frame) in frames.iter_mut().enumerate() {
                    frame.fill(tone_sample(written + i as u64, total));
                }
                render.ReleaseBuffer(count, 0)?;
            }
            written += count as u64;
        }
        if !playing {
            let started = audio::now();
            unsafe { client.Start()? };
            println!("playing from {started}");
            playing = true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    // Let the end of the tone reach the speakers before the stream closes.
    while unsafe { client.GetCurrentPadding()? } > 0 {
        thread::sleep(Duration::from_millis(10));
    }
    unsafe { client.Stop()? };
    Ok(())
}

/// A sine with 5 ms fades at both ends, so the speakers do not click.
fn tone_sample(index: u64, total: u64) -> f32 {
    let fade = SAMPLE_RATE as f64 / 200.0;
    let envelope = (index as f64 / fade)
        .min((total - index) as f64 / fade)
        .min(1.0);
    let phase = TAU * TONE_HZ * index as f64 / SAMPLE_RATE as f64;
    (TONE_AMPLITUDE * envelope * phase.sin()) as f32
}

/// The self-test's silent process: stays alive until its input closes.
fn idle() -> Result<()> {
    io::copy(&mut io::stdin(), &mut io::sink())?;
    Ok(())
}

/// The process named `exe` whose parent has another name: the root of the tree, which brings the
/// rest of the tree with it.
fn find_process(exe: &str) -> Result<u32> {
    let snapshot = unsafe { Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut processes = Vec::new();
    unsafe { Process32FirstW(*snapshot, &mut entry)? };
    loop {
        let name = &entry.szExeFile;
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        processes.push((
            entry.th32ProcessID,
            entry.th32ParentProcessID,
            String::from_utf16_lossy(&name[..len]),
        ));
        if unsafe { Process32NextW(*snapshot, &mut entry) }.is_err() {
            break;
        }
    }
    let named: Vec<_> = processes
        .iter()
        .filter(|(_, _, name)| name.eq_ignore_ascii_case(exe))
        .collect();
    let roots: Vec<u32> = named
        .iter()
        .filter(|(_, parent, _)| !named.iter().any(|(pid, _, _)| pid == parent))
        .map(|(pid, _, _)| *pid)
        .collect();
    match roots[..] {
        [] => bail!("no running process is named {exe}"),
        [pid] => Ok(pid),
        _ => bail!("separate processes are named {exe} ({roots:?}); choose one with --pid"),
    }
}

/// The left channel of a WAV file written by `WavWriter`.
fn read_left_channel(path: &Path) -> Result<Vec<f32>> {
    let bytes = fs::read(path)?;
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        bail!("{} is not a WAV file", path.display());
    }
    let mut at = 12;
    let mut float_stereo = false;
    while let Some(header) = bytes.get(at..at + 8) {
        let size = u32::from_le_bytes(header[4..8].try_into()?) as usize;
        let body = bytes
            .get(at + 8..at + 8 + size)
            .with_context(|| format!("{} is cut short", path.display()))?;
        match &header[0..4] {
            b"fmt " => {
                float_stereo = body.get(0..2) == Some(&3u16.to_le_bytes())
                    && body.get(2..4) == Some(&CHANNELS.to_le_bytes())
                    && body.get(4..8) == Some(&SAMPLE_RATE.to_le_bytes())
                    && body.get(14..16) == Some(&32u16.to_le_bytes());
            }
            b"data" if float_stereo => {
                return Ok(body
                    .as_chunks::<{ 4 * CHANNELS as usize }>()
                    .0
                    .iter()
                    .map(|frame| f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]))
                    .collect());
            }
            b"data" => bail!("{} is not 48 kHz stereo float", path.display()),
            _ => {}
        }
        // Chunks are padded to an even size.
        at += 8 + size + size % 2;
    }
    bail!("{} holds no audio", path.display())
}

fn rms(signal: &[f32]) -> f64 {
    let sum: f64 = signal.iter().map(|&x| (x as f64) * (x as f64)).sum();
    (sum / signal.len().max(1) as f64).sqrt()
}

fn peak(signal: &[f32]) -> f32 {
    signal.iter().fold(0.0, |peak, &x| peak.max(x.abs()))
}

/// Frequency from the count of upward zero crossings; exact enough for a clean sine.
fn frequency(signal: &[f32]) -> f64 {
    let rising = signal
        .windows(2)
        .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
        .count();
    rising as f64 * SAMPLE_RATE as f64 / signal.len() as f64
}

/// Amplitude of the `frequency` component of `signal`, by the Goertzel algorithm.
fn amplitude_at(signal: &[f32], frequency: f64) -> f64 {
    let coefficient = 2.0 * (TAU * frequency / SAMPLE_RATE as f64).cos();
    let (mut previous, mut before_previous) = (0.0, 0.0);
    for &x in signal {
        let current = x as f64 + coefficient * previous - before_previous;
        before_previous = previous;
        previous = current;
    }
    let power = previous * previous + before_previous * before_previous
        - coefficient * previous * before_previous;
    2.0 * power.max(0.0).sqrt() / signal.len().max(1) as f64
}

fn dbfs(level: f64) -> String {
    format!("{:.1} dBFS", 20.0 * level.log10())
}
