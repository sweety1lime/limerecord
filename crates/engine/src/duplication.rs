//! Desktop Duplication: the image of one monitor as a GPU texture, without touching any game.

use std::ffi::c_void;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ACCESSDENIED, RECT};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    IDXGIOutput1, IDXGIOutputDuplication,
};
use windows::core::Interface;

use crate::d3d::{Display, displays};
use crate::pointer::{Pointer, PointerShape};
use crate::window::PhysicalPixels;
use crate::{Error, Result};

/// How often to try again while the desktop is out of reach. A mode switch is over in a moment.
const RETRY: Duration = Duration::from_millis(50);
/// After as many tries it is more likely the lock screen, which can stay for hours.
const PATIENCE: u32 = 100;
const RARE_RETRY: Duration = Duration::from_millis(500);

pub struct Duplication {
    output: IDXGIOutput1,
    /// Windows device name of the monitor, to find it again after the outputs were re-created.
    name: String,
    device: ID3D11Device,
    active: Option<IDXGIOutputDuplication>,
    /// Whether the active duplication has delivered a picture. Until then its texture is blank.
    has_image: bool,
    /// How often the desktop has been refused in a row, and when to try again.
    refused: u32,
    retry_at: Instant,
    pointer: Pointer,
    /// Where the corner of the monitor lies on the desktop.
    corner: (i32, i32),
    /// Size of the monitor, which a game can change.
    pub width: u32,
    pub height: u32,
}

pub enum Frame<'a> {
    /// The desktop or the pointer on it changed since the previous call.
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
    screen: RECT,
    pointer: &'a Pointer,
}

impl DesktopImage<'_> {
    /// Its size follows the monitor's, which can change from one image to the next.
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }

    /// Which part of the desktop it shows.
    pub fn screen(&self) -> RECT {
        self.screen
    }

    /// The mouse pointer, which is not part of the texture.
    pub fn pointer(&self) -> &Pointer {
        self.pointer
    }
}

impl Drop for DesktopImage<'_> {
    fn drop(&mut self) {
        // Release fails only when access was lost, and the next acquire reports that.
        let _ = unsafe { self.duplication.ReleaseFrame() };
    }
}

impl Duplication {
    pub fn new(display: &Display, device: &ID3D11Device) -> Result<Self> {
        let mut duplication = Self {
            output: display.output.clone(),
            name: display.name.clone(),
            device: device.clone(),
            active: None,
            has_image: false,
            refused: 0,
            retry_at: Instant::now(),
            pointer: Pointer::default(),
            corner: corner(&display.output)?,
            width: display.width,
            height: display.height,
        };
        match duplication.connect() {
            // The lock screen and UAC prompts let nobody look, but they pass.
            Err(e) if e.code() == E_ACCESSDENIED => {}
            connected => connected.map_err(Error::Screen)?,
        }
        Ok(duplication)
    }

    fn connect(&mut self) -> windows::core::Result<()> {
        let active = unsafe { self.output.DuplicateOutput(&self.device)? };
        let mode = unsafe { active.GetDesc() }.ModeDesc;
        (self.width, self.height) = (mode.Width, mode.Height);
        self.corner = corner(&self.output)?;
        self.active = Some(active);
        self.has_image = false;
        Ok(())
    }

    /// Which part of the desktop the monitor shows.
    pub fn screen(&self) -> RECT {
        let (left, top) = self.corner;
        RECT {
            left,
            top,
            right: left + self.width as i32,
            bottom: top + self.height as i32,
        }
    }

    /// Takes the desktop image if it changed since the previous call. Never waits: the caller
    /// decides when a frame is due and reuses the previous one when nothing changed.
    ///
    /// GPU work that reads the image only has to be submitted before the image is dropped.
    /// Fails only when the GPU device itself is gone; anything else is worth another try.
    pub fn acquire(&mut self) -> Result<Frame<'_>> {
        if self.active.is_none() && !self.reconnect()? {
            return Ok(Frame::Unavailable);
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let acquired = unsafe {
            self.active
                .as_ref()
                .expect("reconnect() set it")
                .AcquireNextFrame(0, &mut info, &mut resource)
        };
        match acquired {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Frame::Unchanged),
            Err(_) => {
                // Mostly DXGI_ERROR_ACCESS_LOST: a mode switch, a full-screen game, a UAC prompt.
                self.active = None;
                return Ok(Frame::Unavailable);
            }
        }

        let screen = self.screen();
        let active = self.active.as_ref().expect("acquired from it above");
        let pointer_changed = update_pointer(&mut self.pointer, active, &info);
        self.has_image |= info.LastPresentTime != 0;
        if !self.has_image || (info.LastPresentTime == 0 && !pointer_changed) {
            // A failure here means access was lost, and the next acquire reports that.
            let _ = unsafe { active.ReleaseFrame() };
            return Ok(Frame::Unchanged);
        }
        let texture = resource
            .expect("AcquireNextFrame succeeded without a resource")
            .cast()?;
        Ok(Frame::New(DesktopImage {
            duplication: active,
            texture,
            screen,
            pointer: &self.pointer,
        }))
    }

    fn reconnect(&mut self) -> Result<bool> {
        if Instant::now() < self.retry_at {
            return Ok(false);
        }
        unsafe { self.device.GetDeviceRemovedReason()? };
        if self.connect().is_ok() {
            self.refused = 0;
            return Ok(true);
        }
        // Refused by the secure desktop or in the middle of a mode switch. A monitor that was
        // unplugged or switched off comes back as a new output under the same name.
        if let Ok(found) = displays()
            && let Some(display) = found.into_iter().find(|d| d.name == self.name)
        {
            self.output = display.output;
        }
        self.refused = self.refused.saturating_add(1);
        let wait = if self.refused < PATIENCE {
            RETRY
        } else {
            RARE_RETRY
        };
        self.retry_at = Instant::now() + wait;
        Ok(false)
    }
}

/// Where the corner of a monitor lies on the desktop.
fn corner(output: &IDXGIOutput1) -> windows::core::Result<(i32, i32)> {
    let _pixels = PhysicalPixels::enter();
    let area = unsafe { output.GetDesc()? }.DesktopCoordinates;
    Ok((area.left, area.top))
}

/// Brings `pointer` up to date and tells whether the picture changed because of it.
fn update_pointer(
    pointer: &mut Pointer,
    active: &IDXGIOutputDuplication,
    info: &DXGI_OUTDUPL_FRAME_INFO,
) -> bool {
    if info.LastMouseUpdateTime == 0 {
        return false;
    }
    let before = (pointer.visible, pointer.position);
    let position = info.PointerPosition;
    pointer.visible = position.Visible.as_bool();
    if pointer.visible {
        pointer.position = [position.Position.x, position.Position.y];
    }
    let mut changed = before != (pointer.visible, pointer.position);

    if info.PointerShapeBufferSize > 0 {
        let mut data = vec![0u8; info.PointerShapeBufferSize as usize];
        let mut needed = 0;
        let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        let fetched = unsafe {
            active.GetFramePointerShape(
                data.len() as u32,
                data.as_mut_ptr() as *mut c_void,
                &mut needed,
                &mut shape,
            )
        };
        // Without the new shape the old one is the best guess.
        if fetched.is_ok()
            && let Some(shape) = PointerShape::decode(&shape, &data)
        {
            pointer.shape = Some(Arc::new(shape));
            changed |= pointer.visible;
        }
    }
    changed
}
