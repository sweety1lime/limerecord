//! Sound from Windows: of one application or of everything but it, through the process loopback
//! mode of WASAPI, which needs no drivers and does not touch the application; and of a microphone.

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
    IAudioCaptureClient, IAudioClient, IMMDevice,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{
    BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    IAgileObject, IAgileObject_Impl,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, Interface, Owned, PCWSTR, Ref, implement, w};

use super::layout::Layout;
use super::{CHANNELS, WAVE_FORMAT_EXTENSIBLE, wave_format};
use crate::{Error, Result};

/// How much audio WASAPI holds for us, in 100 ns units. A capture thread that the system keeps
/// waiting for less than this loses nothing.
const BUFFER_DURATION: i64 = 2_000_000;

/// Samples 40 dB above full scale and more are not sound.
const GARBAGE: f32 = 100.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopbackMode {
    /// The process and every process it started, such as a game and its helpers.
    Include,
    /// Everything that plays except the process and the processes it started.
    Exclude,
}

pub struct AudioInput {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    ready: Owned<HANDLE>,
    layout: Layout,
    stereo: Vec<f32>,
}

// SAFETY: the interfaces belong to the multithreaded apartment, which every thread prepared with
// AudioThread::enter shares.
unsafe impl Send for AudioInput {}

pub struct Packet<'a> {
    /// Interleaved stereo.
    pub samples: &'a [f32],
    pub silent: bool,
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
        let mut thread = Self::background()?;
        let mut task = 0;
        // The multimedia scheduler keeps a busy game from starving the capture. Capture still
        // works without it, as on systems where the scheduler service is turned off.
        thread.mmcss = unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut task) }.ok();
        Ok(thread)
    }

    /// For threads that only look for sources and open them.
    pub fn background() -> Result<Self> {
        // Audio clients live in the multithreaded apartment; the activation callback arrives on a
        // thread of its own.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self { mmcss: None })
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

impl AudioInput {
    /// Connects to the sound of process `pid` and its children, or of everything else. Call on a
    /// thread prepared with [`AudioThread::enter`]; the process does not have to be playing yet.
    ///
    /// `layout` should be that of the device the sound goes to. Then its channels arrive as they
    /// are; asked for fewer, Windows folds them down and lowers the level.
    pub fn process(pid: u32, mode: LoopbackMode, layout: Layout) -> Result<Self> {
        match Self::activate_process(pid, mode, layout) {
            // Windows refuses more channels than the device has.
            Err(_) if layout != Layout::STEREO => Self::activate_process(pid, mode, Layout::STEREO),
            result => result,
        }
    }

    fn activate_process(pid: u32, mode: LoopbackMode, layout: Layout) -> Result<Self> {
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

        Self::initialize(client, AUDCLNT_STREAMFLAGS_LOOPBACK, layout)
    }

    /// Connects to a recording device such as a microphone.
    pub fn device(device: &IMMDevice) -> Result<Self> {
        let layout = device_layout(device)?;
        let client = unsafe { device.Activate(CLSCTX_ALL, None)? };
        Self::initialize(client, 0, layout)
    }

    fn initialize(client: IAudioClient, flags: u32, layout: Layout) -> Result<Self> {
        let format = wave_format(layout);
        let ready = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER_DURATION,
                0,
                &format as *const WAVEFORMATEXTENSIBLE as *const WAVEFORMATEX,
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
            layout,
            stereo: Vec::new(),
        })
    }

    /// The channels the sound arrives in before it is folded down to stereo.
    pub fn layout(&self) -> Layout {
        self.layout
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
            self.stereo.clear();
            if silent {
                self.stereo.resize(frames as usize * CHANNELS as usize, 0.0);
            } else {
                // SAFETY: the buffer holds `frames` frames in the format asked for in
                // initialize() and stays valid until ReleaseBuffer.
                let samples = unsafe {
                    std::slice::from_raw_parts(
                        data as *const f32,
                        frames as usize * self.layout.channels as usize,
                    )
                };
                self.layout.fold(samples, &mut self.stereo);
                // A broken program can play anything; the encoder refuses NaN and huge values.
                for sample in &mut self.stereo {
                    if sample.is_nan() || sample.abs() > GARBAGE {
                        *sample = 0.0;
                    }
                }
            }
            let packet = Packet {
                samples: &self.stereo,
                silent,
                position: timed.then_some(position as i64),
            };
            let delivered = sink(packet);
            unsafe { self.capture.ReleaseBuffer(frames)? };
            delivered?;
        }
        Ok(())
    }
}

/// The channels a device works with.
pub fn device_layout(device: &IMMDevice) -> Result<Layout> {
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = client.GetMixFormat()?;
        let channels = (*format).nChannels;
        let mask = if (*format).wFormatTag == WAVE_FORMAT_EXTENSIBLE {
            (*(format as *const WAVEFORMATEXTENSIBLE)).dwChannelMask
        } else {
            0
        };
        CoTaskMemFree(Some(format as *const _));
        Ok(Layout::new(channels, mask))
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
