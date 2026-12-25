//! LimeRecord: keeps the last minutes of the game ready and records on demand, from an icon in
//! the notification area.
//!
//! `limerecord --data FOLDER` keeps settings, log and buffer in that folder.

#![windows_subsystem = "windows"]

mod controller;
mod game;
mod icon;
mod sound;
mod tray;

use std::sync::mpsc;
use std::{panic, thread};

use limerecord_common::paths::Paths;
use limerecord_common::recorder;
use limerecord_engine::audio::worker;
use limerecord_engine::encode::log_ffmpeg;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{HSTRING, Owned, w};

use crate::controller::Controller;

fn main() {
    worker::init();
    if let Err(e) = run() {
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(e),
                w!("LimeRecord не запустился"),
                MB_OK | MB_ICONERROR,
            )
        };
    }
}

fn run() -> Result<(), String> {
    // Held until the program exits.
    let _only = unsafe {
        let mutex = CreateMutexW(None, false, w!("Local\\LimeRecord"));
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let mutex = Owned::new(mutex.map_err(|e| e.message())?);
        if exists {
            recorder::announce();
            return Ok(());
        }
        // Window sizes are compared with monitors in physical pixels.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        mutex
    };

    let paths = Paths::from_arguments()?;
    let log = paths.clone();
    panic::set_hook(Box::new(move |info| log.log(&format!("panic: {info}"))));
    let log = paths.clone();
    log_ffmpeg(move |line| log.log(line));

    let (commands_in, commands) = mpsc::channel();
    let (events_in, events) = mpsc::channel();
    let waker = tray::create(paths.clone(), commands_in, events).map_err(|e| e.message())?;
    let controller = thread::Builder::new()
        .name("controller".into())
        .spawn(move || {
            let tell = |event| {
                let _ = events_in.send(event);
                waker.wake();
            };
            Controller::new(paths, tell).run(commands);
        })
        .map_err(|e| e.to_string())?;
    tray::run();
    let _ = controller.join();
    Ok(())
}
