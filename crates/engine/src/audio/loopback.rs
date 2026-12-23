//! The sound of one application, or of everything but it, through the process loopback mode of
//! WASAPI. It works without drivers and without touching the application's process.

use std::mem::{ManuallyDrop, size_of};
use std::ptr;
use std::sync::mpsc;
use std::time::Duration;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{
    BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, IAgileObject, IAgileObject_Impl,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, Interface, Owned, PCWSTR, Ref, implement, w};

use super::{CHANNELS, wave_format};
use crate::{Error, Result};

/// How much audio WASAPI holds for us, in 100 ns units. A capture thread that the system keeps
/// waiting for less than this loses nothing.
const BUFFER_DURATION: i64 = 1_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopbackMode {
    /// The process and every process it started, such as a game and its helpers.
    Include,
    /// Everything that plays except the process and the processes it started.
    Exclude,
}

pub struct ProcessLoopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    ready: Owned<HANDLE>,
}

pub struct Packet<'a> {
    /// Interleaved stereo samples, or `None` when the packet is silence.
    pub samples: Option<&'a [f32]>,
    pub frames: u32,
    /// When the first frame was captured, in 100 ns units of the performance counter, unless
    /// WASAPI could not tell.
    pub position: Option<i64>,
}

/// Prepares the calling thread for audio capture and undoes it when dropped.
pub struct AudioThread {
    mmcss: Option<HANDLE>,
}

impl AudioThread {
    pub fn enter() -> Result<Self> {
        // Audio clients live in the multithreaded apartment; the activation callback arrives on a
        // thread of its own.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        let mut task = 0;
        // The multimedia scheduler keeps a busy game from starving the capture. Capture still
        // works without it, as on systems where the scheduler service is turned off.
        let mmcss = unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut task) }.ok();
        Ok(Self { mmcss })
    }
}

impl Drop for AudioThread {
    fn drop(&mut self) {
        unsafe {
            if let Some(mmcss) = self.mmcss {
                let _ = AvRevertMmThreadCharacteristics(mmcss);
            }
            CoUninitialize();
        }
    }
}

impl ProcessLoopback {
    /// Connects to the sound of process `pid` and its children, or of everything else. Call on a
    /// thread prepared with [`AudioThread::enter`]; the process does not have to be playing yet.
    pub fn new(pid: u32, mode: LoopbackMode) -> Result<Self> {
        let params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: match mode {
                        LoopbackMode::Include => PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                        LoopbackMode::Exclude => PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
                    },
                },
            },
        };
        // The parameters travel as a blob that points at `params` on the stack. Dropping a
        // PROPVARIANT clears it, and clearing hands the blob to CoTaskMemFree, so this one is
        // never dropped.
        let activation = ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    Anonymous: PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: &params as *const AUDIOCLIENT_ACTIVATION_PARAMS as *mut u8,
                        },
                    },
                    ..Default::default()
                }),
            },
        });

        let (done, completed) = mpsc::channel();
        let handler: IActivateAudioInterfaceCompletionHandler = Activation(done).into();
        let operation = unsafe {
            ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*activation as *const PROPVARIANT),
                &handler,
            )?
        };
        completed
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| {
                Error::Unsupported("Windows did not finish connecting to the audio in 5 s".into())
            })?;
        let mut activated = HRESULT::default();
        let mut client = None;
        unsafe { operation.GetActivateResult(&mut activated, &mut client)? };
        activated.ok()?;
        let client: IAudioClient = client
            .expect("activation succeeded without an interface")
            .cast()?;

        let format = wave_format();
        let ready = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER_DURATION,
                0,
                &format,
                None,
            )?;
            let ready = Owned::new(CreateEventW(None, false, false, PCWSTR::null())?);
            client.SetEventHandle(*ready)?;
            ready
        };
        let capture = unsafe { client.GetService::<IAudioCaptureClient>()? };
        Ok(Self {
            client,
            capture,
            ready,
        })
    }

    pub fn start(&self) -> Result<()> {
        unsafe { self.client.Start()? };
        Ok(())
    }

    pub fn stop(&self) -> Result<()> {
        unsafe { self.client.Stop()? };
        Ok(())
    }

    /// Waits up to `timeout` for audio, then hands every packet that is ready to `sink`.
    pub fn read(
        &mut self,
        timeout: Duration,
        mut sink: impl FnMut(Packet) -> Result<()>,
    ) -> Result<()> {
        unsafe { WaitForSingleObject(*self.ready, timeout.as_millis() as u32) };
        while unsafe { self.capture.GetNextPacketSize()? } > 0 {
            let mut data = ptr::null_mut();
            let mut frames = 0;
            let mut flags = 0;
            let mut position = 0;
            unsafe {
                self.capture.GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut flags,
                    None,
                    Some(&mut position),
                )?
            };
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            let timed = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0;
            let packet = Packet {
                // SAFETY: the buffer holds `frames` frames in the format asked for in new() and
                // stays valid until ReleaseBuffer.
                samples: (!silent).then(|| unsafe {
                    std::slice::from_raw_parts(
                        data as *const f32,
                        frames as usize * CHANNELS as usize,
                    )
                }),
                frames,
                position: timed.then_some(position as i64),
            };
            let delivered = sink(packet);
            unsafe { self.capture.ReleaseBuffer(frames)? };
            delivered?;
        }
        Ok(())
    }
}

/// Receives the end of activation. WASAPI calls it on a thread of its own and refuses handlers
/// that are not agile.
#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Activation(mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activation_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        // The receiver is gone only when activation took too long and the caller gave up.
        let _ = self.0.send(());
        Ok(())
    }
}

impl IAgileObject_Impl for Activation_Impl {}
