//! Desktop Duplication: the image of one monitor as a GPU texture, without touching any game.

use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIOutput1,
    IDXGIOutputDuplication,
};
use windows::core::Interface;

use crate::{Error, Result};

pub struct Duplication {
    output: IDXGIOutput1,
    device: ID3D11Device,
    active: Option<IDXGIOutputDuplication>,
    pub width: u32,
    pub height: u32,
}

pub enum Frame<'a> {
    /// The desktop changed since the previous call.
    New(DesktopImage<'a>),
    /// Nothing changed since the previous call.
    Unchanged,
    /// The desktop is out of reach for now (a UAC prompt, the lock screen, a mode switch).
    Unavailable,
}

/// The desktop image, a BGRA texture that can be bound as a shader resource. Windows cannot
/// update it while it is held, so read it and let it go: dropping this value releases it.
pub struct DesktopImage<'a> {
    duplication: &'a IDXGIOutputDuplication,
    texture: ID3D11Texture2D,
}

impl DesktopImage<'_> {
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }
}

impl Drop for DesktopImage<'_> {
    fn drop(&mut self) {
        // Release fails only when access was lost, and the next acquire reports that.
        let _ = unsafe { self.duplication.ReleaseFrame() };
    }
}

impl Duplication {
    pub fn new(output: &IDXGIOutput1, device: &ID3D11Device) -> Result<Self> {
        let active = unsafe { output.DuplicateOutput(device)? };
        let mode = unsafe { active.GetDesc() }.ModeDesc;
        Ok(Self {
            output: output.clone(),
            device: device.clone(),
            active: Some(active),
            width: mode.Width,
            height: mode.Height,
        })
    }

    /// Takes the desktop image if it changed since the previous call. Never waits: the caller
    /// decides when a frame is due and reuses the previous one when nothing changed.
    ///
    /// GPU work that reads the image only has to be submitted before the image is dropped.
    pub fn acquire(&mut self) -> Result<Frame<'_>> {
        if self.active.is_none() && !self.reconnect()? {
            return Ok(Frame::Unavailable);
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let acquired = unsafe {
            self.active
                .as_ref()
                .expect("reconnect() set the duplication")
                .AcquireNextFrame(0, &mut info, &mut resource)
        };
        match acquired {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Frame::Unchanged),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                self.active = None;
                return Ok(Frame::Unavailable);
            }
            Err(e) => return Err(e.into()),
        }

        let active = self.active.as_ref().expect("acquired from it above");
        // An update can carry only a new mouse position, leaving the image as it was.
        if info.LastPresentTime == 0 {
            unsafe { active.ReleaseFrame()? };
            return Ok(Frame::Unchanged);
        }
        let texture = resource
            .expect("AcquireNextFrame succeeded without a resource")
            .cast()?;
        Ok(Frame::New(DesktopImage {
            duplication: active,
            texture,
        }))
    }

    fn reconnect(&mut self) -> Result<bool> {
        let active = match unsafe { self.output.DuplicateOutput(&self.device) } {
            Ok(active) => active,
            // The secure desktop (UAC, lock screen) refuses duplication until it closes.
            Err(e) if e.code() == E_ACCESSDENIED => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let mode = unsafe { active.GetDesc() }.ModeDesc;
        if (mode.Width, mode.Height) != (self.width, self.height) {
            return Err(Error::Unsupported(format!(
                "the monitor switched from {}x{} to {}x{} during recording",
                self.width, self.height, mode.Width, mode.Height
            )));
        }
        self.active = Some(active);
        Ok(true)
    }
}
