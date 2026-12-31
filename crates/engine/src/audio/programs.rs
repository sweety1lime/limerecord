//! Which programs play sound, and which track each of them belongs to.

use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::thread::{self, Thread};

use windows::Win32::Foundation::FILETIME;
use windows::Win32::Media::Audio::{
    AudioSessionStateExpired, DEVICE_STATE_ACTIVE, IAudioSessionControl, IAudioSessionControl2,
    IAudioSessionManager2, IAudioSessionNotification, IAudioSessionNotification_Impl, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::{Interface, Owned, Ref, implement};

use super::input::device_layout;
use super::layout::Layout;
use crate::Result;

/// What a program's sound is to the viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Game,
    Voice,
    Other,
}

#[derive(Debug, Clone)]
pub(super) struct Process {
    pub parent: u32,
    pub name: String,
    /// Creation time, or 0 when Windows does not tell.
    pub created: u64,
}

/// A process whose sound, with that of everything it started, goes to one track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Program {
    pub pid: u32,
    pub role: Role,
    pub name: String,
}

/// Executable names, compared without regard to case.
#[derive(Debug, Clone)]
pub(super) struct Rules {
    pub games: Vec<String>,
    pub voice: Vec<String>,
    pub ignored: Vec<String>,
}

impl Rules {
    fn ignores(&self, name: &str) -> bool {
        self.ignored.iter().any(|i| i.eq_ignore_ascii_case(name))
    }

    fn role(&self, name: &str) -> Option<Role> {
        if self.games.iter().any(|g| g.eq_ignore_ascii_case(name)) {
            Some(Role::Game)
        } else if self.voice.iter().any(|v| v.eq_ignore_ascii_case(name)) {
            Some(Role::Voice)
        } else {
            None
        }
    }
}

/// The process and its ancestors, nearest first.
fn lineage(processes: &HashMap<u32, Process>, pid: u32) -> Vec<u32> {
    let mut line = Vec::new();
    let mut at = pid;
    while let Some(process) = processes.get(&at)
        && !line.contains(&at)
    {
        line.push(at);
        // Windows reuses process numbers: a "parent" younger than its child is a stranger.
        let parent = processes.get(&process.parent);
        if parent.is_none_or(|p| process.created != 0 && p.created > process.created) {
            break;
        }
        at = process.parent;
    }
    line
}

/// Chooses the processes to capture so that no sound lands in two tracks or twice in one. Windows
/// always captures a process together with everything it started, so a program that started
/// another track's program (a launcher and its game) cannot be captured itself.
///
/// `playing` are processes that have opened an audio stream. Games and voice chats are captured
/// before they do.
pub(super) fn choose(
    processes: &HashMap<u32, Process>,
    playing: &HashSet<u32>,
    rules: &Rules,
    own: u32,
) -> Vec<Program> {
    let lines: HashMap<u32, Vec<u32>> = processes
        .keys()
        .map(|&pid| (pid, lineage(processes, pid)))
        .collect();
    let role = |pid: u32| {
        lines[&pid]
            .iter()
            .find_map(|p| rules.role(&processes[p].name))
            .unwrap_or(Role::Other)
    };
    let matched: Vec<u32> = processes
        .iter()
        .filter(|(_, process)| rules.role(&process.name).is_some())
        .map(|(&pid, _)| pid)
        .collect();
    let mixed = |pid: u32| {
        matched
            .iter()
            .any(|m| lines[m].contains(&pid) && role(*m) != role(pid))
    };

    let mut candidates: Vec<u32> = matched
        .iter()
        .chain(playing.iter().filter(|pid| processes.contains_key(pid)))
        .copied()
        .filter(|&pid| !lines[&pid].contains(&own) && !lines[&own].contains(&pid) && !mixed(pid))
        .filter(|pid| !rules.ignores(&processes[pid].name))
        .collect();
    candidates.sort_unstable();
    candidates.dedup();
    // The topmost process of each family brings the others with it.
    candidates
        .iter()
        .filter(|pid| !lines[pid][1..].iter().any(|p| candidates.contains(p)))
        .map(|&pid| Program {
            pid,
            role: role(pid),
            name: processes[&pid].name.clone(),
        })
        .collect()
}

/// Watches processes and audio sessions.
pub(super) struct Watcher {
    devices: IMMDeviceEnumerator,
    outputs: HashMap<String, Output>,
    processes: HashMap<u32, Process>,
    /// Everything that has opened a stream so far, with the channels of the best device it has
    /// been on.
    playing: HashMap<u32, Layout>,
    /// The thread to wake when a program opens its first stream.
    wake: Thread,
}

/// An output device with its notifications about new sessions.
struct Output {
    sessions: IAudioSessionManager2,
    created: IAudioSessionNotification,
    layout: Layout,
}

impl Output {
    fn new(device: &IMMDevice, wake: Thread) -> Result<Self> {
        let sessions: IAudioSessionManager2 = unsafe { device.Activate(CLSCTX_ALL, None)? };
        let created = SessionCreated(wake).into();
        unsafe { sessions.RegisterSessionNotification(&created)? };
        Ok(Self {
            sessions,
            created,
            layout: device_layout(device)?,
        })
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        unsafe {
            let _ = self.sessions.UnregisterSessionNotification(&self.created);
        }
    }
}

/// Wakes the scanning thread when a program opens its first stream, so that little of it is lost.
#[implement(IAudioSessionNotification)]
struct SessionCreated(Thread);

impl IAudioSessionNotification_Impl for SessionCreated_Impl {
    fn OnSessionCreated(&self, _session: Ref<IAudioSessionControl>) -> windows::core::Result<()> {
        self.0.unpark();
        Ok(())
    }
}

impl Watcher {
    /// New sessions unpark the calling thread.
    pub fn new() -> Result<Self> {
        Ok(Self {
            devices: unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? },
            outputs: HashMap::new(),
            processes: HashMap::new(),
            playing: HashMap::new(),
            wake: thread::current(),
        })
    }

    /// The programs to capture now, each with the channels to ask for.
    pub fn programs(&mut self, rules: &Rules) -> Result<Vec<(Program, Layout)>> {
        self.update_processes()?;
        // Without any output device there is simply nothing playing.
        let _ = self.update_sessions();
        let processes = &self.processes;
        self.playing.retain(|pid, _| processes.contains_key(pid));

        let playing = self.playing.keys().copied().collect();
        Ok(choose(processes, &playing, rules, std::process::id())
            .into_iter()
            .map(|program| {
                let layout = self
                    .playing
                    .iter()
                    .filter(|(pid, _)| lineage(processes, **pid).contains(&program.pid))
                    .map(|(_, layout)| *layout)
                    .max_by_key(|layout| layout.channels)
                    .unwrap_or_else(|| self.output_layout());
                (program, layout)
            })
            .collect())
    }

    /// The channels of the default output device.
    fn output_layout(&self) -> Layout {
        unsafe { self.devices.GetDefaultAudioEndpoint(eRender, eConsole) }
            .map_err(Into::into)
            .and_then(|device| device_layout(&device))
            .unwrap_or(Layout::STEREO)
    }

    /// The default microphone and its identifier, if there is one.
    pub fn microphone(&self) -> Option<(IMMDevice, String)> {
        unsafe {
            let device = self
                .devices
                .GetDefaultAudioEndpoint(eCapture, eConsole)
                .ok()?;
            let id = device_id(&device).ok()?;
            Some((device, id))
        }
    }

    fn update_sessions(&mut self) -> Result<()> {
        let mut present = HashSet::new();
        unsafe {
            let devices = self
                .devices
                .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            for index in 0..devices.GetCount()? {
                let device = devices.Item(index)?;
                let id = device_id(&device)?;
                // A device can disappear at any moment; the others still count.
                if !self.outputs.contains_key(&id)
                    && let Ok(output) = Output::new(&device, self.wake.clone())
                {
                    self.outputs.insert(id.clone(), output);
                }
                present.insert(id);
            }
        }
        // After the audio service has restarted, connections fail and have to be made again.
        let playing = &mut self.playing;
        self.outputs
            .retain(|id, output| present.contains(id) && add_sessions(output, playing).is_ok());
        Ok(())
    }

    fn update_processes(&mut self) -> Result<()> {
        let mut current = HashMap::new();
        let snapshot = unsafe { Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?) };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = unsafe { Process32FirstW(*snapshot, &mut entry) };
        while more.is_ok() {
            let pid = entry.th32ProcessID;
            let name = &entry.szExeFile;
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            let name = String::from_utf16_lossy(&name[..len]);
            let parent = entry.th32ParentProcessID;
            let process = match self.processes.remove(&pid) {
                Some(known) if known.name == name && known.parent == parent => known,
                _ => Process {
                    parent,
                    name,
                    created: creation_time(pid).unwrap_or(0),
                },
            };
            current.insert(pid, process);
            more = unsafe { Process32NextW(*snapshot, &mut entry) };
        }
        self.processes = current;
        Ok(())
    }
}

/// Adds the processes that have a stream on this device, whether it is playing or not: a source
/// opened in advance does not miss the beginning.
fn add_sessions(output: &Output, playing: &mut HashMap<u32, Layout>) -> Result<()> {
    unsafe {
        let sessions = output.sessions.GetSessionEnumerator()?;
        for index in 0..sessions.GetCount()? {
            let session: IAudioSessionControl2 = sessions.GetSession(index)?.cast()?;
            // Windows' own sounds have no process.
            match session.GetProcessId() {
                Ok(pid) if pid != 0 && session.GetState()? != AudioSessionStateExpired => {
                    remember(playing, pid, output.layout);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Programs move between devices. Captured in more channels than the device has, their sound is as
/// it should be; captured in fewer, it is quieter, even long after the move.
fn remember(playing: &mut HashMap<u32, Layout>, pid: u32, layout: Layout) {
    let known = playing.entry(pid).or_insert(layout);
    if known.channels < layout.channels {
        *known = layout;
    }
}

fn device_id(device: &IMMDevice) -> Result<String> {
    unsafe {
        let id = device.GetId()?;
        let text = String::from_utf16_lossy(id.as_wide());
        CoTaskMemFree(Some(id.as_ptr() as *const _));
        Ok(text)
    }
}

fn creation_time(pid: u32) -> windows::core::Result<u64> {
    let mut times = [FILETIME::default(); 4];
    let [creation, exit, kernel, user] = &mut times;
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?);
        GetProcessTimes(*process, creation, exit, kernel, user)?;
    }
    Ok((creation.dwHighDateTime as u64) << 32 | creation.dwLowDateTime as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: u32 = 99;

    /// Processes as (pid, parent, name), created in this order.
    fn chosen(list: &[(u32, u32, &str)], playing: &[u32]) -> Vec<(u32, Role)> {
        let mut processes: HashMap<u32, Process> = list
            .iter()
            .enumerate()
            .map(|(i, &(pid, parent, name))| {
                let process = Process {
                    parent,
                    name: name.into(),
                    created: i as u64 + 1,
                };
                (pid, process)
            })
            .collect();
        processes.entry(OWN).or_insert(Process {
            parent: 1,
            name: "limerecord.exe".into(),
            created: 1000,
        });
        let rules = Rules {
            games: ["game.exe", "idle.exe"].map(String::from).into(),
            voice: vec!["discord.exe".into()],
            ignored: vec!["audiodg.exe".into()],
        };
        choose(&processes, &playing.iter().copied().collect(), &rules, OWN)
            .into_iter()
            .map(|program| (program.pid, program.role))
            .collect()
    }

    #[test]
    fn game_and_voice_chat_are_captured_from_their_root() {
        let list = [
            (1, 0, "explorer.exe"),
            (10, 1, "Discord.exe"),
            (11, 10, "Discord.exe"),
            (20, 1, "Game.exe"),
            (21, 20, "helper.exe"),
            (30, 1, "browser.exe"),
            (31, 30, "browser.exe"),
        ];
        // Neither Discord nor the game has played anything yet.
        assert_eq!(
            chosen(&list, &[31]),
            [(10, Role::Voice), (20, Role::Game), (31, Role::Other)]
        );
        assert_eq!(
            chosen(&list, &[11, 21, 31]),
            [(10, Role::Voice), (20, Role::Game), (31, Role::Other)]
        );
    }

    #[test]
    fn two_games_share_the_track() {
        let list = [
            (10, 0, "game.exe"),
            (20, 0, "Idle.exe"),
            (21, 20, "game.exe"),
        ];
        assert_eq!(
            chosen(&list, &[10, 20, 21]),
            [(10, Role::Game), (20, Role::Game)]
        );
    }

    #[test]
    fn a_launcher_does_not_bring_the_game_into_the_other_track() {
        let list = [(5, 0, "launcher.exe"), (20, 5, "game.exe")];
        assert_eq!(chosen(&list, &[5, 20]), [(20, Role::Game)]);
    }

    #[test]
    fn a_game_started_from_the_voice_chat_stays_apart_from_it() {
        let list = [
            (10, 0, "discord.exe"),
            (11, 10, "discord.exe"),
            (20, 10, "game.exe"),
        ];
        assert_eq!(
            chosen(&list, &[11, 20]),
            [(11, Role::Voice), (20, Role::Game)]
        );
    }

    #[test]
    fn a_family_is_captured_once() {
        let list = [(30, 0, "player.exe"), (31, 30, "player.exe")];
        assert_eq!(chosen(&list, &[30, 31]), [(30, Role::Other)]);
    }

    #[test]
    fn programs_that_play_the_sound_of_others_are_ignored() {
        let list = [
            (1, 0, "svchost.exe"),
            (2, 1, "AUDIODG.EXE"),
            (3, 0, "a.exe"),
        ];
        assert_eq!(chosen(&list, &[2, 3]), [(3, Role::Other)]);
    }

    #[test]
    fn a_reused_parent_number_makes_no_family() {
        // The parent of 20 has exited, and its number went to a later process.
        let list = [(20, 5, "game.exe"), (5, 0, "player.exe")];
        assert_eq!(
            chosen(&list, &[5, 20]),
            [(5, Role::Other), (20, Role::Game)]
        );
    }

    #[test]
    fn a_program_that_has_been_on_a_better_device_keeps_its_channels() {
        let surround = Layout::new(8, 0x63F);
        let mut playing = HashMap::new();
        for (layout, expected) in [
            (Layout::STEREO, Layout::STEREO),
            (surround, surround),
            (Layout::STEREO, surround),
        ] {
            remember(&mut playing, 1, layout);
            assert_eq!(playing[&1], expected);
        }
    }

    #[test]
    fn own_sound_and_whoever_started_us_are_left_out() {
        let list = [(1, 0, "shell.exe"), (98, 99, "ui.exe")];
        let mut with_own = list.to_vec();
        with_own.insert(1, (OWN, 1, "limerecord.exe"));
        assert_eq!(chosen(&with_own, &[1, 98, OWN]), []);
    }
}
