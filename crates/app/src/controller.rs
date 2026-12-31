//! Runs the recorder: starts it, keeps it alive, applies settings and carries out commands. It
//! has a thread of its own, because starting and stopping take up to a second.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use limerecord_common::game::{Detector, Game, folder_name};
use limerecord_common::paths::{self, Paths};
use limerecord_common::room;
use limerecord_common::settings::{Audio, Settings, Video};
use limerecord_engine::audio::tracks::{AudioConfig, RunningGames};
use limerecord_engine::d3d::{display, displays, graphics_cards};
use limerecord_engine::encode::EncoderChoice;
use limerecord_engine::output::{Rest, SavedFile, Saving};
use limerecord_engine::recorder::{Recorder, RecorderConfig};
use limerecord_engine::replay::ReplayConfig;
use limerecord_engine::window::Followed;
use limerecord_engine::{Error, Result};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

use crate::history::History;
use crate::reason::{self, explain};
use crate::sound::{self, Signal};

const TICK: Duration = Duration::from_millis(250);
/// How often to look at the window in front and at the settings file.
const LOOK: Duration = Duration::from_secs(1);
/// How long to wait before starting the recorder again after a failure. The wait doubles as long as
/// it keeps failing, up to a minute.
const RETRY: Duration = Duration::from_secs(5);
const LONGEST_RETRY: Duration = Duration::from_secs(60);
/// A failure is worth a notice when there has been another one within this time. A driver that
/// restarts, or Windows that is not ready yet, is over by the next attempt.
const AGAIN: Duration = Duration::from_secs(10 * 60);
/// A session of this length works. An encoder may open and still fail at its first frame.
const PROOF: Duration = Duration::from_secs(10);
/// How long the monitor or the window has to keep another size before the session adapts to it.
const SETTLED: Duration = Duration::from_secs(2);
/// Less than this from an earlier session is not worth a file of its own.
const WORTH: Duration = Duration::from_secs(5);
/// Pictures between two keyframes. A replay can begin with one of those only, so a short one asks
/// for as much more: the moment it is for may be the first.
const KEYFRAMES: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    SaveReplay,
    SaveShort,
    ToggleRecording,
    ToggleReplay,
    Mark,
    Quit,
}

pub enum Event {
    Status(Status),
    /// Something has gone wrong.
    Notice {
        title: String,
        text: String,
    },
    /// Something is good to know.
    Hint {
        title: String,
        text: String,
    },
    Settings(Box<Settings>),
    /// The program runs for the first time.
    Welcome,
    /// The controller has finished; the program can exit.
    Stopped,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    /// Whether a replay should be kept.
    pub wanted: bool,
    /// Whether it is.
    pub ready: bool,
    pub minutes: f64,
    pub recording: bool,
    pub game: Option<String>,
}

/// The settings a session was started with. It has to be started again when they change.
#[derive(Clone, PartialEq)]
struct Plan {
    /// Its length, if one is kept.
    replay: Option<Duration>,
    video: Video,
    audio: Audio,
}

struct Session {
    recorder: Recorder,
    plan: Plan,
    begun: Instant,
    /// Whether the user knows that the disk does not take the whole replay.
    cut: bool,
}

/// What a file is that is being completed.
#[derive(Clone, Copy)]
enum Kind {
    Replay,
    Recording,
}

/// What a session that has ended still has of the last minutes.
struct Earlier {
    rest: Rest,
    /// Of its file, after the time it ended.
    name: String,
    why: &'static str,
}

/// Why sessions end while the recorder goes on, in words for the middle of a sentence.
const RESIZED: &str = "сменился размер картинки";
const CHANGED: &str = "сменились настройки";
const SLEPT: &str = "компьютер засыпал";
const FAILED: &str = "случился сбой";

/// Notices that a game has a size of its own, that of its window or the one it has switched the
/// monitor to. The video keeps the size it began with, and the game lies between black bars until
/// the session begins anew.
#[derive(Default)]
struct Fit {
    /// How long the size has been another one while it mattered.
    other: Duration,
    /// Which one. A window that is being resized has a new one all the time.
    size: (u32, u32),
    /// How long ago this session has seen a game.
    game_ago: Option<Duration>,
}

impl Fit {
    /// Belongs to every look at the window in front. `other` is the size of the picture if it is
    /// not that of the video. `game` tells whether the window in front is that of the game the
    /// replay belongs to, if one runs, and `kept` is the length of the replay. The answer is
    /// whether to begin anew.
    fn look(&mut self, other: Option<(u32, u32)>, game: Option<bool>, kept: Duration) -> bool {
        self.game_ago = match game {
            Some(true) => Some(Duration::ZERO),
            Some(false) => self.game_ago,
            None => self.game_ago.map(|time| time + LOOK),
        };
        let matters = match game {
            Some(in_front) => in_front,
            // What is left of a game that has ended stays in one piece until it is outdated.
            None => self.game_ago.is_none_or(|time| time >= kept),
        };
        let Some(size) = other.filter(|_| matters) else {
            self.other = Duration::ZERO;
            return false;
        };
        if size != self.size {
            self.other = Duration::ZERO;
        }
        self.size = size;
        self.other += LOOK;
        self.other >= SETTLED
    }
}

pub struct Controller<E: Fn(Event)> {
    paths: Paths,
    settings: Settings,
    settings_changed: Option<SystemTime>,
    events: E,
    detector: Detector,
    games: RunningGames,
    window: Followed,
    /// The graphics card did not take a video of the size of a window, so it is the whole monitor
    /// until the settings change or the program starts again.
    windowless: bool,
    session: Option<Session>,
    recording: bool,
    saving: Vec<(Kind, Saving)>,
    /// The oldest first.
    earlier: Vec<Earlier>,
    /// When to try again, after a failure, and how long to wait after the next one.
    retry: Option<Instant>,
    wait: Duration,
    /// Why there is no session, and whether the user knows.
    failure: Option<(String, bool)>,
    failed: Option<Instant>,
    looked: Option<Instant>,
    playing: Option<Game>,
    history: History,
    fit: Fit,
    status: Status,
}

impl<E: Fn(Event)> Controller<E> {
    pub fn new(paths: Paths, events: E) -> Self {
        let mut controller = Self {
            settings: Settings::default(),
            settings_changed: None,
            events,
            detector: Detector::default(),
            games: RunningGames::default(),
            window: Followed::default(),
            windowless: false,
            session: None,
            recording: false,
            saving: Vec::new(),
            earlier: Vec::new(),
            retry: None,
            wait: RETRY,
            failure: None,
            failed: None,
            looked: None,
            playing: None,
            history: History::default(),
            fit: Fit::default(),
            status: Status::default(),
            paths,
        };
        let first = !controller.paths.settings.exists();
        controller.read_settings();
        if first {
            (controller.events)(Event::Welcome);
        }
        controller
    }

    pub fn run(mut self, commands: &Receiver<Command>) {
        self.introduce();
        loop {
            self.tick();
            match commands.recv_timeout(TICK) {
                Ok(Command::SaveReplay) => self.save_replay(false),
                Ok(Command::SaveShort) => self.save_replay(true),
                Ok(Command::ToggleRecording) => self.toggle_recording(),
                Ok(Command::ToggleReplay) => self.toggle_replay(),
                Ok(Command::Mark) => self.mark(),
                Err(RecvTimeoutError::Timeout) => {}
                Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.end_session(CHANGED);
        self.paths.log("stopped");
        (self.events)(Event::Stopped);
    }

    /// Writes down what a problem on this computer may depend on.
    fn introduce(&self) {
        let mut windows = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        let _ = unsafe { RtlGetVersion(&mut windows) };
        self.paths.log(&format!(
            "started, version {}, Windows {}.{}.{}",
            env!("CARGO_PKG_VERSION"),
            windows.dwMajorVersion,
            windows.dwMinorVersion,
            windows.dwBuildNumber
        ));
        for card in graphics_cards().unwrap_or_default() {
            self.paths.log(&format!("graphics card: {card}"));
        }
        for display in displays().unwrap_or_default() {
            self.paths.log(&format!(
                "monitor: {}x{} on {}{}",
                display.width,
                display.height,
                display.adapter_name,
                if display.primary { ", main" } else { "" }
            ));
        }
    }

    fn tick(&mut self) {
        if self.looked.is_none_or(|time| time.elapsed() >= LOOK) {
            self.looked = Some(Instant::now());
            if modified(&self.paths.settings) != self.settings_changed {
                self.read_settings();
                // Whoever has just changed something wants to know at once if it does not work.
                self.failed = Some(Instant::now());
            }
            self.look_for_game();
            self.forget_outdated();
        }
        for index in (0..self.saving.len()).rev() {
            if let Some(result) = self.saving[index].1.poll() {
                let (kind, _) = self.saving.remove(index);
                self.report(kind, result);
            }
        }
        self.keep_session();

        let status = Status {
            wanted: self.settings.replay.enabled,
            ready: self
                .session
                .as_ref()
                .is_some_and(|session| session.plan.replay.is_some()),
            minutes: self.settings.replay.minutes,
            recording: self.recording,
            game: self.playing.as_ref().map(|game| game.title.clone()),
        };
        if status != self.status {
            (self.events)(Event::Status(status.clone()));
        }
        self.status = status;
    }

    fn look_for_game(&mut self) {
        self.detector.update(&self.settings.games);
        let running: Vec<Game> = self.detector.running().cloned().collect();
        let in_front = self.detector.is_in_front();
        let kept = self.settings.replay.length();
        self.history.look(&running, in_front, Instant::now(), kept);
        self.games
            .set(running.iter().map(|game| game.exe.clone()).collect());
        self.window.set(
            self.detector
                .window()
                .filter(|_| self.settings.video.game_window && !self.windowless),
        );
        let playing = running.last().cloned();
        if playing != self.playing {
            self.paths.log(&format!("game: {playing:?}"));
            self.playing = playing;
        }

        let game = self
            .playing
            .as_ref()
            .map(|game| in_front && self.history.leads(&game.title, self.replay_begins(kept)));
        // A recording is not cut in two either.
        if self.fit.look(self.other_size(), game, kept) && !self.recording && self.saving.is_empty()
        {
            let (width, height) = self.fit.size;
            self.paths
                .log(&format!("the picture is {width}x{height} now"));
            self.end_session(RESIZED);
        }
    }

    /// Where a replay of this length begins that is saved now.
    fn replay_begins(&self, length: Duration) -> Option<Instant> {
        // `None` when Windows itself has not been running for so long.
        let last = Instant::now().checked_sub(length);
        last.max(self.history.began(last))
    }

    fn forget_outdated(&mut self) {
        // By age alone. Where a replay begins can still move back, to the game before this one.
        let since = Instant::now().checked_sub(self.settings.replay.length());
        let wanted = self.settings.replay.enabled;
        self.earlier
            .retain_mut(|earlier| wanted && earlier.rest.trim(since) >= WORTH);
    }

    /// Size of the picture, unless it is that of the video.
    fn other_size(&self) -> Option<(u32, u32)> {
        let recorder = &self.session.as_ref()?.recorder;
        let size = recorder.picture_size();
        (size != (recorder.width, recorder.height)).then_some(size)
    }

    fn read_settings(&mut self) {
        let result = Settings::load(&self.paths.settings);
        self.settings_changed = modified(&self.paths.settings);
        match result {
            Ok(settings) => {
                self.settings = settings;
                self.windowless = false;
                self.make_room();
                self.forget_failures();
                (self.events)(Event::Settings(Box::new(self.settings.clone())));
            }
            Err(e) => self.notice("Ошибка в настройках, действуют прежние", e),
        }
    }

    /// Starts, restarts or ends the session so that it fits the settings.
    fn keep_session(&mut self) {
        if let Some(session) = &self.session {
            let running = session.recorder.is_running();
            if session.begun.elapsed() >= PROOF {
                self.forget_failures();
            }
            if !running {
                self.end_session(SLEPT);
            }
        }
        if let Some(session) = &mut self.session
            && !session.cut
            && let Some(e) = session.recorder.replay_error()
        {
            session.cut = true;
            self.paths.log(&format!("replay not kept on disk: {e}"));
            let (title, text) = reason::explain_buffer(e);
            self.warn(title, text);
        }
        if self.recording
            && let Some(session) = &self.session
            && session.recorder.is_recording_broken()
        {
            // Completes the file and tells why it broke off.
            self.stop_recording();
        }
        // A recording is not cut in two for new settings; they wait until its file is complete.
        if self.recording || !self.saving.is_empty() {
            return;
        }
        let plan = self.plan();
        // Without a replay the session is there for the recording alone.
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.plan != plan || plan.replay.is_none())
        {
            self.end_session(CHANGED);
        }
        if self.session.is_none()
            && plan.replay.is_some()
            && self.retry.is_none_or(|time| time <= Instant::now())
        {
            self.start_session(plan);
        }
    }

    fn plan(&self) -> Plan {
        let settings = self.settings.clone();
        let replay = &settings.replay;
        Plan {
            replay: replay.enabled.then(|| replay.length()),
            video: settings.video,
            audio: settings.audio,
        }
    }

    /// Whether it worked.
    fn start_session(&mut self, plan: Plan) -> bool {
        let begun = Instant::now();
        let mut opened = self.open_recorder(&plan);
        if let Err(e @ Error::Encoder { .. }) = &opened
            && self.window.is_set()
        {
            self.give_up_window(&e.to_string());
            opened = self.open_recorder(&plan);
            // If that does not work either, the window was not to blame.
            self.windowless = opened.is_ok();
        }
        match opened {
            Ok(recorder) => {
                self.paths.log(&format!(
                    "session: {}x{}{} {}, GPU priority {}, ready in {} ms",
                    recorder.width,
                    recorder.height,
                    if recorder.of_window { " window" } else { "" },
                    recorder.encoder.name,
                    recorder.gpu_priority,
                    begun.elapsed().as_millis()
                ));
                self.session = Some(Session {
                    recorder,
                    plan,
                    begun,
                    cut: false,
                });
                self.fit = Fit::default();
                self.retry = None;
                true
            }
            Err(e) => {
                self.fail(&e, false);
                false
            }
        }
    }

    /// Not every graphics card has been tried with every size. The whole monitor works.
    fn give_up_window(&mut self, why: &str) {
        self.paths.log(&format!(
            "recording the whole monitor instead of the window: {why}"
        ));
        self.windowless = true;
        self.window.set(None);
    }

    fn open_recorder(&self, plan: &Plan) -> Result<Recorder> {
        Recorder::start(RecorderConfig {
            display: display(plan.video.monitor)?,
            window: self.window.clone(),
            fps: plan.video.fps,
            encoder: Some(plan.video.encoder.as_str())
                .filter(|name| !name.is_empty())
                .map(EncoderChoice::named),
            audio: Some(AudioConfig {
                games: self.games.clone(),
                voice: plan.audio.voice.clone(),
                microphone: plan.audio.microphone,
                ..Default::default()
            }),
            replay: plan.replay.map(|length| ReplayConfig {
                length,
                directory: self.paths.buffer.clone(),
            }),
        })
    }

    /// Ends the session and completes its files.
    fn end_session(&mut self, why: &'static str) {
        let Some(session) = self.session.take() else {
            return;
        };
        let recorded = std::mem::take(&mut self.recording);
        let by_itself = !session.recorder.is_running();
        let young = session.begun.elapsed() < PROOF;
        let of_window = session.recorder.of_window;
        let ended = session.recorder.finish();
        for (kind, saving) in std::mem::take(&mut self.saving) {
            self.report(kind, saving.wait());
        }
        // Whatever ended the session, its last minutes can still be asked for.
        self.earlier.extend(ended.rest.map(|rest| Earlier {
            rest,
            name: replay_name(),
            why: if ended.session.is_ok() { why } else { FAILED },
        }));
        match ended.session {
            Ok(end) => {
                let capture = &end.capture;
                self.paths.log(&format!(
                    "session ended{}: {} frames, {} late, {} dropped",
                    if by_itself { " by a sleep" } else { "" },
                    capture.slots,
                    capture.late,
                    capture.dropped
                ));
                for source in end.audio.iter().flat_map(|audio| &audio.sources) {
                    if source.jumps > 0 || source.error.is_some() {
                        self.paths.log(&format!("  sound: {source:?}"));
                    }
                }
                if let Some(recording) = ended.recording {
                    let saved = recording.is_ok();
                    self.report(Kind::Recording, recording);
                    if by_itself && saved {
                        (self.events)(Event::Hint {
                            title: "Запись остановилась".into(),
                            text: "Компьютер засыпал. Всё до этого момента сохранено.".into(),
                        });
                    }
                }
            }
            Err(e) => {
                // An encoder may open and still refuse its first picture.
                if young && of_window {
                    self.give_up_window(&e.to_string());
                }
                // After a bug nothing may be left to tell what has become of it.
                let recording = ended
                    .recording
                    .or_else(|| recorded.then_some(Err(Error::Stopped)));
                // The user hears of both together.
                self.fail(&e, recording.is_some());
                if let Some(recording) = recording {
                    let cut = recording.map(|saved| SavedFile {
                        cut: Some(saved.cut.unwrap_or(e)),
                        ..saved
                    });
                    self.report(Kind::Recording, cut);
                }
            }
        }
    }

    /// The whole replay, or only its last seconds.
    fn save_replay(&mut self, short: bool) {
        let replay = &self.settings.replay;
        let since = self.replay_begins(if short {
            replay.short_length() + KEYFRAMES
        } else {
            replay.length()
        });
        let folder = self.history.owner(since).map(String::from);
        let mut parts = Vec::new();
        let mut broken = "";
        for Earlier { rest, name, why } in &self.earlier {
            if rest.length(since) >= WORTH {
                broken = why;
                let path = self.file(folder.as_deref(), name);
                parts.push(path.and_then(|path| rest.save(&path, since)));
            }
        }
        // A short one leaves them for the whole one, which may be wanted next.
        if !short {
            self.earlier.clear();
        }
        if let Some(session) = self.session.as_ref().filter(|s| s.plan.replay.is_some()) {
            let path = self.file(folder.as_deref(), &replay_name());
            // The whole one is as long as the recorder keeps it, up to a keyframe more.
            let since = if short {
                since
            } else {
                self.history.began(since)
            };
            parts.push(path.and_then(|path| session.recorder.save_replay(&path, since)));
        }
        if parts.is_empty() {
            let text = match &self.failure {
                _ if !self.settings.replay.enabled => "Откат сейчас выключен.".into(),
                Some((reason, _)) => reason.clone(),
                None => explain(&Error::NothingYet),
            };
            self.notice("Откат не сохранён", text);
        }
        if parts.len() > 1 {
            (self.events)(Event::Hint {
                title: "Откат сохраняется по частям".into(),
                text: format!(
                    "Посреди него запись началась заново: {broken}. Начало лежит отдельным клипом."
                ),
            });
        }
        for part in parts {
            match part {
                Ok(saving) => self.saving.push((Kind::Replay, saving)),
                Err(e) => self.report(Kind::Replay, Err(e)),
            }
        }
    }

    fn stop_recording(&mut self) {
        self.recording = false;
        if let Some(session) = &self.session {
            match session.recorder.stop_recording() {
                Ok(saving) => self.saving.push((Kind::Recording, saving)),
                Err(e) => self.report(Kind::Recording, Err(e)),
            }
        }
    }

    fn toggle_recording(&mut self) {
        if self.recording {
            self.stop_recording();
            self.signal(Signal::RecordingStopped);
            return;
        }
        // The video keeps the size it begins with.
        if self.detector.is_in_front() && self.other_size().is_some() {
            self.end_session(RESIZED);
        }
        if self.session.is_none() {
            // The user is waiting for it, so a failure is to be told at once.
            self.failed = Some(Instant::now());
            if !self.start_session(self.plan()) {
                return;
            }
        }
        let Some(session) = &self.session else {
            return;
        };
        let game = self.playing.as_ref().map(|game| game.title.as_str());
        let started = self
            .file(game, &format!("Запись {}", paths::time_name()))
            .and_then(|path| session.recorder.start_recording(&path));
        match started {
            Ok(()) => {
                self.recording = true;
                self.signal(Signal::RecordingStarted);
            }
            Err(e) => self.trouble("Запись не началась", &e),
        }
    }

    /// Marks this moment in the recording and in the replay, whichever there is.
    fn mark(&mut self) {
        let kept = |session: &&Session| self.recording || session.plan.replay.is_some();
        let marked = match self.session.as_ref().filter(kept) {
            Some(session) => session.recorder.mark(),
            None => Err(Error::NothingYet),
        };
        match (marked, &self.failure) {
            (Ok(()), _) => self.signal(Signal::Marked),
            (Err(_), Some((reason, _))) => self.notice("Метка не поставлена", reason.clone()),
            (Err(_), None) => self.notice(
                "Метка не поставлена",
                "Её некуда ставить: запись не идёт, и отката наготове нет.".into(),
            ),
        }
    }

    fn toggle_replay(&mut self) {
        self.settings.replay.enabled = !self.settings.replay.enabled;
        if let Err(e) = self.settings.save(&self.paths.settings) {
            self.notice("Настройки не сохранены", e);
        }
        self.retry = None;
    }

    /// A new file in the folder of the game.
    fn file(&self, game: Option<&str>, name: &str) -> Result<PathBuf> {
        let folder = paths::clips(&self.settings).join(match game {
            Some(title) => folder_name(title),
            None => "Рабочий стол".into(),
        });
        fs::create_dir_all(&folder)?;
        let extension = self.settings.files.format.extension();
        Ok(paths::new_file(&folder, name, extension))
    }

    fn report(&self, kind: Kind, result: Result<SavedFile>) {
        let saved = match (result, kind) {
            (Ok(saved), _) => saved,
            (Err(e), Kind::Replay) => return self.trouble("Откат не сохранён", &e),
            (Err(e), Kind::Recording) => return self.trouble("Запись не сохранена", &e),
        };
        self.paths.log(&format!(
            "saved {} ({:.1} s)",
            saved.path.display(),
            saved.length.as_secs_f64()
        ));
        self.make_room();
        let Some(e) = saved.cut else {
            return self.signal(Signal::Saved);
        };
        self.paths.log(&format!("shorter than it should be: {e}"));
        let reason = explain(&e);
        match kind {
            Kind::Replay => {
                let length = reason::length(saved.length);
                let text = format!("{reason} Поместились последние {length}.");
                self.warn("Откат сохранён не целиком", text);
            }
            // A disk that has been pulled out may have lost anything.
            Kind::Recording if !saved.path.exists() => {
                self.warn("Запись оборвалась", reason);
            }
            Kind::Recording => {
                let text = format!("{reason} Всё до этого момента сохранено.");
                self.warn("Запись остановилась", text);
            }
        }
    }

    /// Old clips go when there are too many. A long list on a slow disk must not hold up anything.
    fn make_room(&self) {
        static ONE: Mutex<()> = Mutex::new(());
        let (paths, settings) = (self.paths.clone(), self.settings.clone());
        thread::spawn(move || {
            let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            room::tidy(&paths, &settings);
        });
    }

    fn forget_failures(&mut self) {
        self.failure = None;
        self.retry = None;
        self.wait = RETRY;
    }

    /// There is no session because of this error; it is tried again later. Unless the user is
    /// `told` in another way there is one notice, and only if it is not over soon.
    fn fail(&mut self, error: &Error, told: bool) {
        self.retry = Some(Instant::now() + self.wait);
        self.wait = (self.wait * 2).min(LONGEST_RETRY);

        let before = self.failed.replace(Instant::now());
        let again = before.is_some_and(|time| time.elapsed() < AGAIN);
        let text = explain(error);
        let known = self.failure.take_if(|(known, _)| *known == text);
        if known.is_none() {
            self.paths.log(&format!("no session: {error}"));
        }
        let mut told = told || known.is_some_and(|(_, told)| told);
        if again && !told {
            self.warn("Экран не записывается", text.clone());
            told = true;
        }
        self.failure = Some((text, told));
    }

    /// Explains an error to the user. The log gets the original.
    fn trouble(&self, title: &str, error: &Error) {
        self.paths.log(&format!("{title}: {error}"));
        self.warn(title, explain(error));
    }

    fn notice(&self, title: &str, text: String) {
        self.paths.log(&format!("{title}: {text}"));
        self.warn(title, text);
    }

    fn warn(&self, title: &str, text: String) {
        self.signal(Signal::Failed);
        (self.events)(Event::Notice {
            title: title.into(),
            text,
        });
    }

    fn signal(&self, signal: Signal) {
        if self.settings.sounds.enabled {
            sound::play(signal);
        }
    }
}

fn replay_name() -> String {
    format!("Откат {}", paths::time_name())
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lets that many seconds pass and tells whether the session began anew at the last one.
    fn pass(fit: &mut Fit, seconds: u64, fits: bool, game: Option<bool>) -> bool {
        let kept = Duration::from_secs(300);
        let other = (!fits).then_some((1440, 1080));
        let answers: Vec<_> = (0..seconds).map(|_| fit.look(other, game, kept)).collect();
        let (last, others) = answers.split_last().unwrap();
        assert!(!others.contains(&true), "{answers:?}");
        *last
    }

    #[test]
    fn the_video_takes_the_size_of_the_game() {
        let mut fit = Fit::default();
        assert!(!pass(&mut fit, 1000, true, None));
        assert!(!pass(&mut fit, 600, true, Some(true)));
        // Sizes that come and go while the monitor switches do not count.
        assert!(!pass(&mut fit, 1, false, Some(true)));
        assert!(!pass(&mut fit, 1, true, Some(true)));
        assert!(pass(&mut fit, 2, false, Some(true)));

        // Dragged by its corner, a window has a new size at every look.
        let mut fit = Fit::default();
        let kept = Duration::from_secs(300);
        for width in 1000..1100 {
            assert!(!fit.look(Some((width, 720)), Some(true), kept));
        }
        assert!(fit.look(Some((1099, 720)), Some(true), kept));
    }

    #[test]
    fn the_desktop_around_a_game_does_not_break_up_its_replay() {
        let mut fit = Fit::default();
        assert!(!pass(&mut fit, 600, true, Some(true)));
        // Switched to another window, then back.
        assert!(!pass(&mut fit, 5000, false, Some(false)));
        assert!(!pass(&mut fit, 10, true, Some(true)));
        // Ended: the last minutes stay until the desktop has replaced them.
        assert!(!pass(&mut fit, 300, false, None));
        assert!(pass(&mut fit, 1, false, None));
    }

    #[test]
    fn settings_and_engine_know_the_same_voice_chats() {
        assert_eq!(Audio::default().voice, AudioConfig::default().voice);
    }
}
