//! Direct3D 11 devices and the monitors they can capture.

use windows::Wdk::Graphics::Direct3D::{
    D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH, D3DKMTSetProcessSchedulingPriorityClass,
};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND,
    IDXGIAdapter, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput1,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::core::Interface;

use crate::{Error, Result};

/// A monitor attached to the desktop, together with the adapter that scans it out.
/// Desktop Duplication works only through a device created on that adapter.
#[derive(Clone)]
pub struct Display {
    pub adapter: IDXGIAdapter1,
    pub output: IDXGIOutput1,
    /// Windows device name such as `\\.\DISPLAY1`.
    pub name: String,
    pub adapter_name: String,
    /// PCI vendor of the adapter: 0x10DE NVIDIA, 0x1002 AMD, 0x8086 Intel.
    pub vendor: u32,
    pub width: u32,
    pub height: u32,
    /// Whether this is the main monitor, the one with the origin of the desktop.
    pub primary: bool,
}

/// Monitors attached to the desktop, in adapter order, measured in physical pixels.
pub fn displays() -> Result<Vec<Display>> {
    // A thread that is not DPI aware sees the desktop scaled down by the display scale, 1280x720
    // for 1920x1080 at 150%. Capture works in physical pixels, so the sizes reported here do too.
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let found = enumerate_displays();
    unsafe { SetThreadDpiAwarenessContext(previous) };
    found
}

/// The monitor with this number, counted from 1 in the order of [`displays`], or for 0 the main one.
pub fn display(number: usize) -> Result<Display> {
    let mut found = displays()?.into_iter();
    match number.checked_sub(1) {
        Some(index) => found.nth(index),
        None => found.find(|display| display.primary),
    }
    .ok_or(Error::NoMonitor(number))
}

/// The names of the graphics cards, those without a monitor too: a laptop may have two.
pub fn graphics_cards() -> Result<Vec<String>> {
    let software = DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32;
    Ok(adapters()?
        .iter()
        .filter(|(_, desc)| desc.Flags & software == 0)
        .map(|(_, desc)| wide_to_string(&desc.Description))
        .collect())
}

fn adapters() -> Result<Vec<(IDXGIAdapter1, DXGI_ADAPTER_DESC1)>> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut found = Vec::new();
    for index in 0.. {
        let adapter = match unsafe { factory.EnumAdapters1(index) } {
            Ok(adapter) => adapter,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(e.into()),
        };
        let desc = unsafe { adapter.GetDesc1()? };
        found.push((adapter, desc));
    }
    Ok(found)
}

fn enumerate_displays() -> Result<Vec<Display>> {
    let mut found = Vec::new();
    for (adapter, adapter_desc) in adapters()? {
        let adapter_name = wide_to_string(&adapter_desc.Description);
        for output_index in 0.. {
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(output) => output,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            let desc = unsafe { output.GetDesc()? };
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            let area = desc.DesktopCoordinates;
            found.push(Display {
                adapter: adapter.clone(),
                output: output.cast()?,
                name: wide_to_string(&desc.DeviceName),
                adapter_name: adapter_name.clone(),
                vendor: adapter_desc.VendorId,
                width: area.right.abs_diff(area.left),
                height: area.bottom.abs_diff(area.top),
                primary: (area.left, area.top) == (0, 0),
            });
        }
    }
    Ok(found)
}

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
}

impl Gpu {
    /// A hardware device on `adapter`, able to feed the hardware video encoders.
    pub fn new(adapter: &IDXGIAdapter1) -> Result<Self> {
        Self::create(
            Some(&adapter.cast()?),
            D3D_DRIVER_TYPE_UNKNOWN,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        )
    }

    /// A device on WARP, the software rasterizer, which renders the same on every machine.
    pub fn warp() -> Result<Self> {
        Self::create(None, D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT)
    }

    fn create(
        adapter: Option<&IDXGIAdapter>,
        driver_type: D3D_DRIVER_TYPE,
        flags: D3D11_CREATE_DEVICE_FLAG,
    ) -> Result<Self> {
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                adapter,
                driver_type,
                HMODULE::default(),
                flags,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let device: ID3D11Device = device.expect("D3D11CreateDevice succeeded without a device");
        // Encoder runtimes submit work through this device from their own threads. The call
        // returns the previous setting, which does not matter here.
        let _ = unsafe {
            device
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true)
        };
        Ok(Self {
            device,
            context: context.expect("D3D11CreateDevice succeeded without a context"),
        })
    }

    /// Asks Windows to run this process's GPU work ahead of the game's, so that a game that fills
    /// the GPU does not hold up the capture. The work is small: a shader pass of a millisecond or
    /// less per frame. Returns whether the scheduler agreed for the whole process, which usually
    /// takes administrator rights.
    pub fn raise_priority(&self) -> bool {
        unsafe {
            if let Ok(device) = self.device.cast::<IDXGIDevice>() {
                let _ = device.SetGPUThreadPriority(7);
            }
            // The class above, REALTIME, is known to hang NVENC.
            D3DKMTSetProcessSchedulingPriorityClass(
                GetCurrentProcess(),
                D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH,
            )
            .is_ok()
        }
    }

    /// A single-sample 2D texture in video memory.
    pub fn texture(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        bind: D3D11_BIND_FLAG,
    ) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut texture))?
        };
        Ok(texture.expect("CreateTexture2D succeeded without a texture"))
    }
}

fn wide_to_string(wide: &[u16]) -> String {
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..len])
}
