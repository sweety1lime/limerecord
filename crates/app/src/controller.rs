//! Runs the recorder: starts it, keeps it alive, applies settings and carries out commands. It
//! has a thread of its own, because starting and stopping take up to a second.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use limerecord_common::game::{Detector, Game, folder_name};
use limerecord_common::paths::{self, Paths};
use limerecord_common::settings::{Audio, Replay, Settings, Video};
use limerecord_engine::audio::tracks::{AudioConfig, CurrentGame};
use limerecord_engine::d3d::{display, displays, graphics_cards};
use limerecord_engine::encode::EncoderChoice;
use limerecord_engine::output::{Rest, SavedFile, Saving};
use limerecord_engine::recorder::{Recorder, RecorderConfig};
use limerecord_engine::replay::ReplayConfig;
use limerecord_engine::{Error, Result};

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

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
/// How long the monitor has to show another size before the session adapts to it.
const SETTLED: Duration = Duration::from_secs(2);
/// Less than this from an earlier session is not worth a file of its own.
const WORTH: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    SaveReplay,
    ToggleRecording,
    ToggleReplay,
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
    replay: Option<Replay>,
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
const RESIZED: &str = "сменилось разрешение экрана";
const CHANGED: &str = "сменились настройки";
const SLEPT: &str = "компьютер засыпал";
const FAILED: &str = "случился сбой";

/// Notices that a game has switched the monitor to a size of its own. The video keeps the size it
/// began with, and the game lies between black bars until the session begins anew.
#[derive(Default)]
struct Fit {
    /// How long the size has been another one while it mattered.
    other: Duration,
    /// How long ago this session has seen a game.
    game_ago: Option<Duration>,
}

impl Fit {
    /// Belongs to every look at the window in front. `game` tells whether that is the game, if one
    /// runs, and `kept` is the length of the replay. The answer is whether to begin anew.
    fn look(&mut self, fits: bool, game: Option<bool>, kept: Duration) -> bool {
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
        if fits || !matters {
            self.other = Duration::ZERO;
            return false;
        }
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
    game: CurrentGame,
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
    /// When each game was in front for the first time. Its replays begin there.
    seen: Vec<(Game, Instant)>,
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
            game: CurrentGame::default(),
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
            seen: Vec::new(),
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
                Ok(Command::SaveReplay) => self.save_replay(),
                Ok(Command::ToggleRecording) => self.toggle_recording(),
                Ok(Command::ToggleReplay) => self.toggle_replay(),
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
        let playing = self.detector.update(&self.settings.games).cloned();
        if playing != self.playing {
            self.paths.log(&format!("game: {playing:?}"));
            self.game.set(playing.as_ref().map(|game| game.exe.clone()));
            if let Some(game) = &playing
                && self.seen.iter().all(|(seen, _)| seen != game)
            {
                self.seen.push((game.clone(), Instant::now()));
            }
            self.playing = playing;
        }
        let game = self.playing.as_ref().map(|_| self.detector.is_in_front());
        let (fits, kept) = (self.fits(), self.settings.replay.length());
        // A recording is not cut in two either.
        if self.fit.look(fits, game, kept) && !self.recording && self.saving.is_empty() {
            self.paths.log("the monitor has another size now");
            self.end_session(RESIZED);
        }
    }

    /// When the game was in front for the first time. The desktop from before is none of its replay.
    fn game_began(&self) -> Option<Instant> {
        let playing = self.playing.as_ref()?;
        let (_, since) = self.seen.iter().find(|(game, _)| game == playing)?;
        Some(*since)
    }

    /// Where a replay of this moment begins.
    fn replay_begins(&self) -> Option<Instant> {
        // `None` when Windows itself has not been running for so long.
        let last = Instant::now().checked_sub(self.settings.replay.length());
        last.max(self.game_began())
    }

    fn forget_outdated(&mut self) {
        let since = self.replay_begins();
        let wanted = self.settings.replay.enabled;
        self.earlier
            .retain_mut(|earlier| wanted && earlier.rest.trim(since) >= WORTH);
    }

    /// Whether the monitor still has the size of the video.
    fn fits(&self) -> bool {
        self.session.as_ref().is_none_or(|session| {
            let recorder = &session.recorder;
            recorder.monitor_size() == (recorder.width, recorder.height)
        })
    }

    fn read_settings(&mut self) {
        let result = Settings::load(&self.paths.settings);
        self.settings_changed = modified(&self.paths.settings);
        match result {
            Ok(settings) => {
                self.settings = settings;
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
        Plan {
            replay: Some(settings.replay).filter(|replay| replay.enabled),
            video: settings.video,
            audio: settings.audio,
        }
    }

    /// Whether it worked.
    fn start_session(&mut self, plan: Plan) -> bool {
        let begun = Instant::now();
        match self.open_recorder(&plan) {
            Ok(recorder) => {
                self.paths.log(&format!(
                    "session: {}x{} {}, GPU priority {}, ready in {} ms",
                    recorder.width,
                    recorder.height,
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

    fn open_recorder(&self, plan: &Plan) -> Result<Recorder> {
        Recorder::start(RecorderConfig {
            display: display(plan.video.monitor)?,
            fps: plan.video.fps,
            encoder: Some(plan.video.encoder.as_str())
                .filter(|name| !name.is_empty())
                .map(EncoderChoice::named),
            audio: Some(AudioConfig {
                game: self.game.clone(),
                voice: plan.audio.voice.clone(),
                microphone: plan.audio.microphone,
                ..Default::default()
            }),
            replay: plan.replay.as_ref().map(|replay| ReplayConfig {
                length: replay.length(),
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

    fn save_replay(&mut self) {
        let since = self.replay_begins();
        let mut parts = Vec::new();
        let mut broken = "";
        for Earlier {
            mut rest,
            name,
            why,
        } in std::mem::take(&mut self.earlier)
        {
            if rest.trim(since) >= WORTH {
                broken = why;
                parts.push(self.file(&name).and_then(|path| rest.save(&path, since)));
            }
        }
        if let Some(session) = self.session.as_ref().filter(|s| s.plan.replay.is_some()) {
            let path = self.file(&replay_name());
            parts
                .push(path.and_then(|path| session.recorder.save_replay(&path, self.game_began())));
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
        if self.detector.is_in_front() && !self.fits() {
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
        let started = self
            .file(&format!("Запись {}", paths::time_name()))
            .and_then(|path| session.recorder.start_recording(&path));
        match started {
            Ok(()) => {
                self.recording = true;
                self.signal(Signal::RecordingStarted);
            }
            Err(e) => self.trouble("Запись не началась", &e),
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
    fn file(&self, name: &str) -> Result<PathBuf> {
        let folder = paths::clips(&self.settings).join(match &self.playing {
            Some(game) => folder_name(&game.title),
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
        let answers: Vec<_> = (0..seconds).map(|_| fit.look(fits, game, kept)).collect();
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
