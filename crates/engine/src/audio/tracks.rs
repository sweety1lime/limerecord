//! Recording sound into a fixed set of tracks.
//!
//! Every program is captured on its own and goes to the track of its role and to the common one.
//! Windows can also capture everything at once, but it interrupts such a capture for some 50 ms
//! whenever any program opens or closes a stream. The capture of one program, from a process of
//! its own, is interrupted only by that program's own streams.

use std::collections::{HashMap, HashSet};
use std::mem;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::input::{AudioInput, AudioThread, Packet};
use super::layout::Layout;
use super::mixer::Mixer;
use super::programs::{Role, Rules, Watcher};
use super::timeline::{Timeline, frames_between};
use super::worker::Worker;
use super::{SAMPLE_RATE, now};
use crate::Result;

/// The tracks in file order. Players play the first one unless told otherwise.
pub const TRACKS: [&str; 5] = ["Mix", "Game", "Voice chat", "Microphone", "Other"];
const MIX: usize = 0;
const GAME: usize = 1;
const VOICE: usize = 2;
const MICROPHONE: usize = 3;
const OTHER: usize = 4;

/// How long to wait for sound from slow sources before a stretch of the tracks is final, in frames.
const LATENCY: i64 = SAMPLE_RATE as i64 / 4;
const POLL: Duration = Duration::from_millis(10);
/// How often to look for changes that Windows does not announce.
const SCAN: Duration = Duration::from_secs(1);
/// Pause before trying a source again that could not be opened.
const RETRY: Duration = Duration::from_secs(5);
/// A source that delivers nothing for this long is opened anew. Normally a packet arrives every
/// 10 ms, in silence too.
const DEAF: Duration = Duration::from_secs(3);
/// When the clock moves on by more than this at once, in frames, the computer has slept. Hours of
/// silence in the tracks would take gigabytes, and the picture has a hole there anyway.
const SLEEP: i64 = SAMPLE_RATE as i64 * 60;

/// Executable names of the games that run, such as `GTA5.exe`. They can change while a session
/// runs; the sound follows within a second. Two games share the track: a sound that moved between
/// tracks with the window in front would have a gap at every switch.
#[derive(Debug, Clone, Default)]
pub struct RunningGames(Arc<Mutex<Vec<String>>>);

impl RunningGames {
    pub fn set(&self, names: Vec<String>) {
        *self.0.lock().expect("nothing panics while holding it") = names;
    }

    fn get(&self) -> Vec<String> {
        self.0
            .lock()
            .expect("nothing panics while holding it")
            .clone()
    }
}

impl From<Option<String>> for RunningGames {
    fn from(name: Option<String>) -> Self {
        Self(Arc::new(Mutex::new(name.into_iter().collect())))
    }
}

#[derive(Debug, Clone)]
pub struct AudioConfig {
    /// While there is none, games go to the last track.
    pub games: RunningGames,
    /// Executable names of voice chats.
    pub voice: Vec<String>,
    /// Executable names of programs that only pass on the sound of others, such as virtual mixers.
    /// Capturing them as well would double it.
    pub ignored: Vec<String>,
    pub microphone: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            games: RunningGames::default(),
            voice: [
                "Discord.exe",
                "DiscordPTB.exe",
                "DiscordCanary.exe",
                "Vesktop.exe",
                "TeamSpeak.exe",
                "ts3client_win64.exe",
                "mumble.exe",
                "Zoom.exe",
            ]
            .map(String::from)
            .into(),
            ignored: [
                // Windows' audio engine; some effects, such as Razer Surround, play through it.
                "audiodg.exe",
                "SteelSeriesSonar.exe",
                "voicemeeter.exe",
                "voicemeeterpro.exe",
                "voicemeeter8.exe",
                "voicemeeter8x64.exe",
            ]
            .map(String::from)
            .into(),
            microphone: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AudioStats {
    /// The loudest sample of each track, full scale being 1.
    pub peaks: [f32; TRACKS.len()],
    pub sources: Vec<SourceStats>,
}

#[derive(Debug, Clone)]
pub struct SourceStats {
    /// Index in [`TRACKS`].
    pub track: usize,
    pub name: String,
    /// Channels it was captured in.
    pub channels: u16,
    /// Interruptions in the middle of sound, each of them corrected by a jump.
    pub jumps: u64,
    /// Why it could not be opened at some point, or had to be opened anew.
    pub error: Option<String>,
}

impl AudioStats {
    fn source(&mut self, track: usize, name: &str) -> &mut SourceStats {
        let known = |s: &SourceStats| s.track == track && s.name == name;
        let index = self.sources.iter().position(known).unwrap_or_else(|| {
            self.sources.push(SourceStats {
                track,
                name: name.into(),
                channels: 0,
                jumps: 0,
                error: None,
            });
            self.sources.len() - 1
        });
        &mut self.sources[index]
    }
}

/// What a source captures. A source is replaced when any of this changes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Program(u32, Role, Layout),
    Microphone(String),
}

impl Key {
    /// Its own track first.
    fn tracks(&self) -> &'static [usize] {
        match self {
            Key::Program(_, Role::Game, _) => &[GAME, MIX],
            Key::Program(_, Role::Voice, _) => &[VOICE, MIX],
            Key::Program(_, Role::Other, _) => &[OTHER, MIX],
            Key::Microphone(_) => &[MICROPHONE, MIX],
        }
    }
}

enum Input {
    Program(Worker),
    Microphone(AudioInput),
}

impl Input {
    fn read(&mut self, sink: impl FnMut(Packet) -> Result<()>) -> Result<()> {
        match self {
            Input::Program(worker) => worker.read(sink),
            Input::Microphone(input) => input.read(Duration::ZERO, sink),
        }
    }

    fn channels(&self) -> u16 {
        match self {
            Input::Program(worker) => worker.channels(),
            Input::Microphone(input) => input.layout().channels,
        }
    }
}

struct Source {
    input: Input,
    key: Key,
    name: String,
    /// Cleared by whoever is done with the source first: the scanner when the program has gone,
    /// the mixing thread when the capture broke off.
    alive: Arc<AtomicBool>,
    /// When its latest packet arrived.
    heard: Instant,
}

enum Event {
    Opened(Source),
    Failed {
        track: usize,
        name: String,
        error: String,
    },
}

/// The thread that looks for sources, stopped when dropped.
struct Scanner {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Scanner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

/// Records all tracks until `stop` is set. Sets it itself when the computer has slept, and ends
/// where it fell asleep.
///
/// `begin` is called once everything that plays now is connected, so that the recording has sound
/// from its first moment; it returns the start of the recording in 100 ns units of the
/// performance counter. `sink` gets the finished pieces of every track, in order and without gaps.
pub fn record(
    config: AudioConfig,
    begin: impl FnOnce() -> i64,
    stop: &AtomicBool,
    mut sink: impl FnMut(usize, &[f32]) -> Result<()>,
) -> Result<AudioStats> {
    let _thread = AudioThread::enter()?;
    let (sender, events) = mpsc::channel();
    let (ready, first_round) = mpsc::channel();
    let _scanner = Scanner::start(config, sender, ready)?;
    // Sound must not hold up the video for long, whatever state the audio service is in.
    let _ = first_round.recv_timeout(Duration::from_secs(3));

    let mut stats = AudioStats::default();
    let mut open = Vec::new();
    receive(&events, &mut open, &mut stats);
    // Their buffers have been filling up since they were opened. Empty them, or the first moments
    // of the recording would find them full.
    open.retain_mut(|source| source.input.read(|_| Ok(())).is_ok());

    let origin = begin();
    let mut mixer = Mixer::new(TRACKS.len());
    let mut open: Vec<(Source, Timeline)> = open
        .into_iter()
        .map(|source| (source, Timeline::new(origin)))
        .collect();
    let mut arrived = Vec::new();
    let mut placed = Vec::new();
    let mut time = 0;
    let mut end = None;
    loop {
        let before = mem::replace(&mut time, frames_between(origin, now()));
        let slept = time - before > SLEEP;
        if slept {
            stop.store(true, Ordering::Relaxed);
            end = Some(end.map_or(before, |end: i64| end.min(before)));
        }
        receive(&events, &mut arrived, &mut stats);
        open.extend(arrived.drain(..).map(|s| (s, Timeline::new(origin))));
        open.retain_mut(|(source, timeline)| {
            let read = source.input.read(|packet| {
                source.heard = Instant::now();
                let at = timeline.place(packet.position, packet.samples, &mut placed);
                // The mixer makes room for everything up to a packet. One from beyond a sleep, or
                // with a time that a driver got wrong, must not cost gigabytes.
                if !slept && at < time + SLEEP {
                    for &track in source.key.tracks() {
                        mixer.add(track, at, &placed);
                    }
                }
                Ok(())
            });
            let deaf = !slept && source.heard.elapsed() > DEAF;
            let keep = read.is_ok() && !deaf && source.alive.load(Ordering::Relaxed);
            if !keep {
                source.alive.store(false, Ordering::Relaxed);
                let stats = stats.source(source.key.tracks()[0], &source.name);
                stats.jumps += timeline.jumps;
                if deaf {
                    stats.error = Some("it stopped delivering packets".into());
                }
            }
            keep
        });

        if end.is_none() && stop.load(Ordering::Relaxed) {
            end = Some(time);
        }
        let ripe = time - LATENCY;
        let until = end.map_or(ripe, |end| ripe.min(end));
        mixer.take(until, |track, samples| {
            let peak = &mut stats.peaks[track];
            *peak = samples.iter().fold(*peak, |peak, s| peak.max(s.abs()));
            sink(track, samples)
        })?;
        if end.is_some_and(|end| ripe >= end) {
            break;
        }
        thread::sleep(POLL);
    }
    for (source, timeline) in &open {
        stats.source(source.key.tracks()[0], &source.name).jumps += timeline.jumps;
    }
    Ok(stats)
}

/// Takes in what the scanner has opened since the last call.
fn receive(events: &Receiver<Event>, open: &mut Vec<Source>, stats: &mut AudioStats) {
    for event in events.try_iter() {
        match event {
            Event::Opened(source) => {
                stats.source(source.key.tracks()[0], &source.name).channels =
                    source.input.channels();
                open.push(source);
            }
            Event::Failed { track, name, error } => {
                stats.source(track, &name).error = Some(error);
            }
        }
    }
}

impl Scanner {
    fn start(config: AudioConfig, sender: Sender<Event>, ready: Sender<()>) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            thread::Builder::new()
                .name("audio sources".into())
                .spawn(move || scan(&config, &stop, &sender, ready))?
        };
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

/// Keeps the open sources in step with what plays, until stopped.
fn scan(config: &AudioConfig, stop: &AtomicBool, sender: &Sender<Event>, ready: Sender<()>) {
    let Ok(_thread) = AudioThread::background() else {
        return;
    };
    let mut rules = Rules {
        games: Vec::new(),
        voice: config.voice.clone(),
        ignored: config.ignored.clone(),
    };
    let mut watcher = None;
    let mut open: HashMap<Key, Arc<AtomicBool>> = HashMap::new();
    let mut failed: HashMap<Key, Instant> = HashMap::new();
    let mut ready = Some(ready);
    while !stop.load(Ordering::Relaxed) {
        rules.games = config.games.get();
        // The audio service can be down or restart; try again on the next round.
        if watcher.is_none() {
            watcher = Watcher::new().ok();
        }
        if let Some(watcher) = &mut watcher {
            let mut wanted: Vec<(Key, String)> = Vec::new();
            // When the list cannot be read, keep what is open.
            match watcher.programs(&rules) {
                Ok(programs) => wanted.extend(programs.into_iter().map(|(program, layout)| {
                    (
                        Key::Program(program.pid, program.role, layout),
                        program.name,
                    )
                })),
                Err(_) => wanted.extend(open.keys().map(|key| (key.clone(), String::new()))),
            }
            let microphone = watcher.microphone().filter(|_| config.microphone);
            if let Some((_, id)) = &microphone {
                wanted.push((Key::Microphone(id.clone()), "default microphone".into()));
            }

            let keys: HashSet<&Key> = wanted.iter().map(|(key, _)| key).collect();
            open.retain(|key, alive| {
                if !keys.contains(key) {
                    alive.store(false, Ordering::Relaxed);
                }
                alive.load(Ordering::Relaxed)
            });
            failed.retain(|key, since| keys.contains(key) && since.elapsed() < RETRY);
            // All at once first and waiting second: each takes a tenth of a second.
            let opening: Vec<_> = wanted
                .iter()
                .filter(|(key, _)| !open.contains_key(key) && !failed.contains_key(key))
                .map(|(key, name)| {
                    let input = match key {
                        Key::Program(pid, _, layout) => {
                            Worker::start(*pid, *layout).map(Input::Program)
                        }
                        Key::Microphone(_) => {
                            let (device, _) = microphone.as_ref().expect("wanted only if present");
                            AudioInput::device(device)
                                .and_then(|input| input.start().map(|()| Input::Microphone(input)))
                        }
                    };
                    (key, name, input)
                })
                .collect();
            for (key, name, input) in opening {
                let input = input.and_then(|input| match input {
                    Input::Program(worker) => worker.connected().map(Input::Program),
                    microphone => Ok(microphone),
                });
                match input {
                    Ok(input) => {
                        let alive = Arc::new(AtomicBool::new(true));
                        open.insert(key.clone(), Arc::clone(&alive));
                        let source = Source {
                            input,
                            key: key.clone(),
                            name: name.clone(),
                            alive,
                            heard: Instant::now(),
                        };
                        if sender.send(Event::Opened(source)).is_err() {
                            return;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(Event::Failed {
                            track: key.tracks()[0],
                            name: name.clone(),
                            error: error.to_string(),
                        });
                        failed.insert(key.clone(), Instant::now());
                    }
                }
            }
        }
        if let Some(ready) = ready.take() {
            let _ = ready.send(());
        }
        thread::park_timeout(SCAN);
    }
}
