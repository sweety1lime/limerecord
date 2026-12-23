//! Capturing each program from a process of its own.
//!
//! Windows runs all process loopback captures of one process through a common chain and restarts
//! it, for all of them, whenever one of the captured programs opens or closes a stream: a
//! notification in the voice chat would tear a hole of some 50 ms into the game. Captures in
//! different processes leave each other alone. So the recorder starts its own executable once more
//! for every program and gets the sound through a pipe.

use std::env;
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{self, Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Pipes::PeekNamedPipe;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use super::CHANNELS;
use super::input::{AudioInput, AudioThread, LoopbackMode, Packet};
use super::layout::Layout;
use crate::{Error, Result};

const ARGUMENT: &str = "--limerecord-capture-audio";
/// How long a worker may take to connect.
const CONNECT: Duration = Duration::from_secs(5);
/// Position and length in front of every packet.
const HEADER: usize = 12;
const FRAME: usize = CHANNELS as usize * size_of::<f32>();
/// The position of packets that Windows could not time.
const UNTIMED: i64 = i64::MIN;

static READY: AtomicBool = AtomicBool::new(false);

/// Must be the first thing `main` does in a program that records sound. In a process that was
/// started to capture a program this does the capturing and never returns.
pub fn init() {
    let mut args = env::args().skip(1);
    if args.next().as_deref() != Some(ARGUMENT) {
        READY.store(true, Ordering::Relaxed);
        return;
    }
    let mut number = || args.next().and_then(|arg| arg.parse::<u32>().ok());
    let (Some(pid), Some(channels), Some(mask)) = (number(), number(), number()) else {
        process::exit(2);
    };
    let layout = Layout::new(channels as u16, mask);
    let mut out = io::stdout().lock();
    match connect(pid, layout) {
        Ok((thread, mut input)) => {
            // Ends when the recorder closes the pipe or is gone.
            let _ = greet(&mut out, input.layout().channels, "")
                .and_then(|()| forward(&mut input, &mut out));
            drop((input, thread));
            process::exit(0);
        }
        Err(error) => {
            let _ = greet(&mut out, 0, &error.to_string());
            process::exit(1);
        }
    }
}

fn connect(pid: u32, layout: Layout) -> Result<(AudioThread, AudioInput)> {
    let thread = AudioThread::enter()?;
    let input = AudioInput::process(pid, LoopbackMode::Include, layout)?;
    input.start()?;
    Ok((thread, input))
}

/// The first message: the channels captured, or none and the reason.
fn greet(out: &mut impl Write, channels: u16, error: &str) -> Result<()> {
    let length = error.len().min(u16::MAX as usize);
    out.write_all(&channels.to_le_bytes())?;
    out.write_all(&(length as u16).to_le_bytes())?;
    out.write_all(&error.as_bytes()[..length])?;
    out.flush()?;
    Ok(())
}

fn forward(input: &mut AudioInput, out: &mut impl Write) -> Result<()> {
    let mut message = Vec::new();
    loop {
        input.read(Duration::from_millis(100), |packet| {
            encode(&packet, &mut message);
            out.write_all(&message)?;
            out.flush()?;
            Ok(())
        })?;
    }
}

fn encode(packet: &Packet, message: &mut Vec<u8>) {
    message.clear();
    message.extend(packet.position.unwrap_or(UNTIMED).to_le_bytes());
    message.extend(((packet.samples.len() / CHANNELS as usize) as u32).to_le_bytes());
    message.extend(packet.samples.iter().flat_map(|s| s.to_le_bytes()));
}

/// Hands every complete message at the start of `bytes` to `sink` and removes it.
fn decode(
    bytes: &mut Vec<u8>,
    samples: &mut Vec<f32>,
    mut sink: impl FnMut(Packet) -> Result<()>,
) -> Result<()> {
    let mut done = 0;
    while let Some((header, rest)) = bytes[done..].split_first_chunk::<HEADER>() {
        let position = i64::from_le_bytes(header[..8].try_into().expect("eight bytes"));
        let frames = u32::from_le_bytes(header[8..].try_into().expect("four bytes"));
        let Some(body) = rest.get(..frames as usize * FRAME) else {
            break;
        };
        samples.clear();
        samples.extend(body.as_chunks().0.iter().map(|b| f32::from_le_bytes(*b)));
        done += HEADER + body.len();
        sink(Packet {
            silent: samples.iter().all(|&sample| sample == 0.0),
            samples,
            position: (position != UNTIMED).then_some(position),
        })?;
    }
    bytes.drain(..done);
    Ok(())
}

/// A process that captures one program. It ends when this is dropped.
pub(super) struct Worker {
    child: Child,
    output: ChildStdout,
    started: Instant,
    channels: u16,
    /// Received but not complete.
    bytes: Vec<u8>,
    samples: Vec<f32>,
}

impl Worker {
    /// Starts capturing `pid` and its children; [`connected`](Self::connected) tells how it went.
    pub fn start(pid: u32, layout: Layout) -> Result<Self> {
        if !READY.load(Ordering::Relaxed) {
            // The new process would run the whole program again instead of capturing.
            return Err(Error::Unsupported(
                "audio::worker::init() was not called at the start of main".into(),
            ));
        }
        let mut child = Command::new(env::current_exe()?)
            .arg(ARGUMENT)
            .args([pid, layout.channels as u32, layout.mask].map(|n| n.to_string()))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()?;
        Ok(Self {
            output: child.stdout.take().expect("stdout is piped"),
            child,
            started: Instant::now(),
            channels: 0,
            bytes: Vec::new(),
            samples: Vec::new(),
        })
    }

    /// Waits until the capture runs or has failed.
    pub fn connected(mut self) -> Result<Self> {
        loop {
            self.receive()?;
            if let Some((head, rest)) = self.bytes.split_first_chunk::<4>() {
                let channels = u16::from_le_bytes([head[0], head[1]]);
                let length = u16::from_le_bytes([head[2], head[3]]) as usize;
                if let Some(error) = rest.get(..length) {
                    if channels == 0 {
                        return Err(Error::Unsupported(
                            String::from_utf8_lossy(error).into_owned(),
                        ));
                    }
                    self.channels = channels;
                    self.bytes.drain(..4 + length);
                    return Ok(self);
                }
            }
            if self.started.elapsed() > CONNECT {
                return Err(Error::Unsupported(
                    "the capture process did not answer in 5 s".into(),
                ));
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// The channels the sound was captured in.
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Hands every packet that has arrived to `sink`, without waiting for more.
    pub fn read(&mut self, sink: impl FnMut(Packet) -> Result<()>) -> Result<()> {
        self.receive()?;
        decode(&mut self.bytes, &mut self.samples, sink)
    }

    /// Takes in what is in the pipe. Fails once the other end is closed.
    fn receive(&mut self) -> Result<()> {
        loop {
            let mut waiting = 0;
            unsafe {
                PeekNamedPipe(
                    HANDLE(self.output.as_raw_handle()),
                    None,
                    0,
                    None,
                    Some(&mut waiting),
                    None,
                )?
            };
            if waiting == 0 {
                return Ok(());
            }
            let from = self.bytes.len();
            self.bytes.resize(from + waiting as usize, 0);
            self.output.read_exact(&mut self.bytes[from..])?;
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_survive_a_pipe_that_cuts_them_anywhere() {
        let sent = [
            (Some(123_456_789), vec![0.25, -0.5, 1.0, -1.0]),
            (None, vec![0.0, 0.0]),
        ];
        let mut stream = Vec::new();
        let mut message = Vec::new();
        for (position, samples) in &sent {
            let packet = Packet {
                samples,
                silent: false,
                position: *position,
            };
            encode(&packet, &mut message);
            stream.extend_from_slice(&message);
        }
        for cut in 0..=stream.len() {
            let mut bytes = Vec::new();
            let mut received = Vec::new();
            for part in [&stream[..cut], &stream[cut..]] {
                bytes.extend_from_slice(part);
                decode(&mut bytes, &mut Vec::new(), |packet| {
                    received.push((packet.position, packet.samples.to_vec()));
                    Ok(())
                })
                .unwrap();
            }
            assert!(bytes.is_empty());
            assert_eq!(received, sent);
        }
    }
}
