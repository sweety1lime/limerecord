//! Hardware video encoding through FFmpeg. Frames live in a pool of NV12 textures on the capture GPU:
//! the converter writes each one into a texture and the encoder reads it in place.

use std::collections::BTreeSet;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::{Mutex, OnceLock};

use limerecord_ffmpeg_sys as ff;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_UNORDERED_ACCESS, ID3D11Device, ID3D11Texture2D,
};
use windows::core::Interface;

use crate::error::check;
use crate::{Error, Result};

pub struct EncoderConfig<'a> {
    /// FFmpeg encoder name: `hevc_amf`, `h264_nvenc`, `av1_qsv`...
    pub encoder: &'a str,
    pub fps: u32,
    /// Frames between keyframes. A saved clip can only start on a keyframe.
    pub keyframe_interval: u32,
    /// Options for the encoder as FFmpeg names them (`rc` = `cqp`, `qp_i` = `22`...).
    pub options: &'a [(String, String)],
}

/// An encoder with its settings, both as FFmpeg names them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncoderChoice {
    pub name: String,
    pub options: Vec<(String, String)>,
}

impl EncoderChoice {
    /// `name` with the settings LimeRecord has for it, if any.
    pub fn named(name: &str) -> Self {
        let options: &[(&str, &str)] = match name {
            // A recording should keep its quality however busy the picture gets, so all of these
            // hold quality rather than bitrate. Without options NVENC would stay near 2 Mbit/s.
            "hevc_nvenc" | "h264_nvenc" => NVENC,
            // AV1 counts quantizers up to 255, so it gets a quality target on the usual scale.
            "av1_nvenc" => &[
                ("preset", "p5"),
                ("tune", "hq"),
                ("rc", "vbr"),
                ("cq", "24"),
                ("b", "0"),
            ],
            "hevc_amf" | "h264_amf" => &[("rc", "cqp"), ("qp_i", "20"), ("qp_p", "22")],
            // What the graphics driver offers to Windows. This quality looks like the settings for
            // NVENC. Drivers that cannot hold quality keep to the bitrate, others ignore it.
            "hevc_mf" => &[
                ("hw_encoding", "1"),
                ("rate_control", "quality"),
                ("quality", "70"),
                ("b", "50000000"),
            ],
            "h264_mf" => &[
                ("hw_encoding", "1"),
                ("rate_control", "quality"),
                ("quality", "70"),
                ("b", "50000000"),
                // High. By itself it takes Baseline, which needs the most bits.
                ("profile", "100"),
            ],
            _ => &[],
        };
        Self {
            name: name.into(),
            options: options
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
        }
    }
}

const NVENC: &[(&str, &str)] = &[
    ("preset", "p5"),
    ("tune", "hq"),
    ("rc", "constqp"),
    ("qp", "21"),
];

/// Encoders to try on a GPU from this PCI vendor, best first. H.264 covers cards that are too old
/// for HEVC. Media Foundation serves Intel, whose own encoder in FFmpeg does not take Direct3D 11
/// textures, and drivers too old for the interfaces of NVIDIA and AMD.
pub fn default_encoders(vendor: u32) -> Vec<EncoderChoice> {
    let names: &[&str] = match vendor {
        0x10DE => &["hevc_nvenc", "h264_nvenc", "hevc_mf", "h264_mf"],
        0x1002 => &["hevc_amf", "h264_amf", "hevc_mf", "h264_mf"],
        _ => &["hevc_mf", "h264_mf"],
    };
    names
        .iter()
        .map(|name| EncoderChoice::named(name))
        .collect()
}

/// An opened FFmpeg encoder of any kind.
pub(crate) struct Codec {
    context: *mut ff::AVCodecContext,
}

pub struct VideoEncoder {
    codec: Codec,
}

/// NV12 textures on the capture GPU that the converter draws into and the encoder reads in place.
pub struct FramePool {
    frames: *mut ff::AVBufferRef,
    width: u32,
    height: u32,
}

/// A texture from the pool. It returns there when the last reference to it is gone.
pub struct EncoderFrame {
    frame: *mut ff::AVFrame,
}

/// A piece of compressed video or sound.
pub struct Packet {
    packet: *mut ff::AVPacket,
}

// SAFETY: FFmpeg ties none of these to a thread, its buffer pools and reference counts are
// thread-safe, and the Direct3D device behind them is multithread-protected.
unsafe impl Send for Codec {}
unsafe impl Send for FramePool {}
unsafe impl Send for EncoderFrame {}
unsafe impl Send for Packet {}

/// FFmpeg log verbosity. AMF and NVENC report setup problems only through this log.
pub fn set_ffmpeg_log_level(verbose: bool) {
    let level = if verbose {
        ff::AV_LOG_DEBUG
    } else {
        ff::AV_LOG_WARNING
    };
    unsafe { ff::av_log_set_level(level as i32) };
}

type Log = Box<dyn Fn(&str) + Send + Sync>;
static LOG: OnceLock<Log> = OnceLock::new();

/// Gives FFmpeg's errors to `log`, each one once, for programs without a console. The encoder that
/// Media Foundation has chosen comes along: with two graphics cards it may be that of the wrong one.
pub fn log_ffmpeg(log: impl Fn(&str) + Send + Sync + 'static) {
    if LOG.set(Box::new(log)).is_ok() {
        unsafe { ff::av_log_set_callback(Some(write_log)) };
    }
}

unsafe extern "C" fn write_log(
    source: *mut c_void,
    level: c_int,
    format: *const c_char,
    arguments: ff::va_list,
) {
    /// An encoder that fails is tried again and again and says the same each time.
    static WRITTEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    const LIMIT: usize = 100;

    // The upper bits of the level may hold a colour.
    // SAFETY: a format is a string that ends with a NUL.
    let choice = unsafe { CStr::from_ptr(format) }
        .to_bytes()
        .starts_with(b"MFT name");
    if level & 0xff > ff::AV_LOG_ERROR as c_int && !choice {
        return;
    }
    let mut line = [0; 1024];
    let mut begins = 1;
    // SAFETY: FFmpeg hands over a valid format with its arguments, and ends the line with a NUL.
    let line = unsafe {
        let size = line.len() as c_int;
        ff::av_log_format_line2(
            source,
            level,
            format,
            arguments,
            line.as_mut_ptr(),
            size,
            &mut begins,
        );
        CStr::from_ptr(line.as_ptr()).to_string_lossy()
    };
    // `[hevc_nvenc @ 000001bc0454d0c0] message`: the address differs each time.
    let text = match line.split_once(" @ ") {
        Some((name, rest)) => match rest.split_once("] ") {
            Some((_, message)) => format!("{name}] {message}"),
            None => line.to_string(),
        },
        None => line.to_string(),
    };
    let text = text.trim();
    let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    if !text.is_empty()
        && written.len() < LIMIT
        && written.insert(text.into())
        && let Some(log) = LOG.get()
    {
        log(text);
    }
}

impl Codec {
    /// Opens the encoder called `name` after `configure` has filled in its settings.
    pub(crate) fn open(
        name: &str,
        configure: impl FnOnce(&mut ff::AVCodecContext) -> Result<()>,
    ) -> Result<Self> {
        let name_c = c_string(name)?;
        let codec = unsafe { ff::avcodec_find_encoder_by_name(name_c.as_ptr()) };
        if codec.is_null() {
            return Err(Error::Unsupported(format!(
                "this FFmpeg build has no encoder named {name}"
            )));
        }
        let context = unsafe { ff::avcodec_alloc_context3(codec) };
        if context.is_null() {
            return Err(Error::Unsupported("cannot allocate a codec context".into()));
        }
        let this = Self { context };
        // SAFETY: the context was just allocated and nothing else refers to it.
        configure(unsafe { &mut *context })?;
        check("avcodec_open2", unsafe {
            ff::avcodec_open2(context, codec, ptr::null_mut())
        })?;
        Ok(this)
    }

    pub(crate) fn send(&mut self, frame: *const ff::AVFrame) -> Result<()> {
        check("avcodec_send_frame", unsafe {
            ff::avcodec_send_frame(self.context, frame)
        })?;
        Ok(())
    }

    pub(crate) fn end(&mut self) -> Result<()> {
        self.send(ptr::null())
    }

    pub(crate) fn receive(&mut self) -> Result<Option<Packet>> {
        let packet = Packet {
            packet: unsafe { ff::av_packet_alloc() },
        };
        let received = unsafe { ff::avcodec_receive_packet(self.context, packet.packet) };
        if received == ff::AVERROR(ff::EAGAIN) || received == ff::AVERROR_EOF {
            return Ok(None);
        }
        check("avcodec_receive_packet", received)?;
        Ok(Some(packet))
    }

    pub(crate) fn context(&self) -> &ff::AVCodecContext {
        // SAFETY: the context lives as long as this value.
        unsafe { &*self.context }
    }
}

impl Drop for Codec {
    fn drop(&mut self) {
        unsafe { ff::avcodec_free_context(&mut self.context) };
    }
}

impl VideoEncoder {
    pub fn new(pool: &FramePool, config: &EncoderConfig) -> Result<Self> {
        let codec = Codec::open(config.encoder, |context| {
            context.width = pool.width as i32;
            context.height = pool.height as i32;
            context.time_base = ff::AVRational {
                num: 1,
                den: config.fps as i32,
            };
            context.framerate = ff::AVRational {
                num: config.fps as i32,
                den: 1,
            };
            context.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_D3D11;
            context.sw_pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_NV12;
            context.gop_size = config.keyframe_interval as i32;
            // What the converter produces; written into the stream so players decode the colours right.
            context.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
            context.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            context.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
            context.color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
            context.chroma_sample_location = ff::AVChromaLocation::AVCHROMA_LOC_LEFT;
            // MP4 and Matroska want codec headers in the file header, not in the stream.
            context.flags |= ff::AV_CODEC_FLAG_GLOBAL_HEADER as i32;
            context.hw_frames_ctx = unsafe { ff::av_buffer_ref(pool.frames) };

            for (key, value) in config.options {
                let (key_c, value_c) = (c_string(key)?, c_string(value)?);
                let set = unsafe {
                    ff::av_opt_set(
                        context as *mut ff::AVCodecContext as *mut c_void,
                        key_c.as_ptr(),
                        value_c.as_ptr(),
                        ff::AV_OPT_SEARCH_CHILDREN as i32,
                    )
                };
                if set < 0 {
                    return Err(Error::Unsupported(format!(
                        "{} rejected the option {key}={value}",
                        config.encoder
                    )));
                }
            }
            Ok(())
        })?;
        Ok(Self { codec })
    }

    /// Queues a frame shown at `pts`, counted in frames from the start.
    pub fn send(&mut self, frame: &mut EncoderFrame, pts: i64) -> Result<()> {
        unsafe {
            (*frame.frame).pts = pts;
            (*frame.frame).duration = 1;
        }
        self.codec.send(frame.frame)
    }

    /// The next packet the encoder has ready, if any.
    pub fn receive(&mut self) -> Result<Option<Packet>> {
        self.codec.receive()
    }

    /// Tells the encoder that no frames follow; [`receive`](Self::receive) then gives the rest.
    pub fn end(&mut self) -> Result<()> {
        self.codec.end()
    }

    pub(crate) fn codec(&self) -> &Codec {
        &self.codec
    }
}

impl FramePool {
    pub fn new(device: &ID3D11Device, width: u32, height: u32) -> Result<Self> {
        Ok(Self {
            frames: frames_on(device, width, height)?,
            width,
            height,
        })
    }

    /// A free texture.
    pub fn frame(&self) -> Result<EncoderFrame> {
        let frame = EncoderFrame {
            frame: unsafe { ff::av_frame_alloc() },
        };
        check("av_hwframe_get_buffer", unsafe {
            ff::av_hwframe_get_buffer(self.frames, frame.frame, 0)
        })?;
        Ok(frame)
    }
}

impl Drop for FramePool {
    fn drop(&mut self) {
        unsafe { ff::av_buffer_unref(&mut self.frames) };
    }
}

impl Packet {
    pub fn size(&self) -> usize {
        unsafe { (*self.packet).size as usize }
    }

    /// A packet with a copy of `data`.
    pub(crate) fn from_parts(
        data: &[u8],
        pts: i64,
        dts: i64,
        duration: i64,
        key: bool,
    ) -> Result<Self> {
        let mut packet = Self {
            packet: unsafe { ff::av_packet_alloc() },
        };
        if packet.packet.is_null() {
            return Err(Error::Unsupported("cannot allocate a packet".into()));
        }
        check("av_new_packet", unsafe {
            ff::av_new_packet(packet.packet, data.len() as i32)
        })?;
        let raw = packet.raw();
        // SAFETY: av_new_packet allocated as many bytes as asked for.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), raw.data, data.len()) };
        (raw.pts, raw.dts, raw.duration) = (pts, dts, duration);
        if key {
            raw.flags |= ff::AV_PKT_FLAG_KEY as i32;
        }
        Ok(packet)
    }

    /// Another reference to the same data with timestamps of its own.
    pub(crate) fn share(&self) -> Result<Self> {
        let packet = unsafe { ff::av_packet_clone(self.packet) };
        if packet.is_null() {
            return Err(Error::Unsupported("cannot allocate a packet".into()));
        }
        Ok(Self { packet })
    }

    pub(crate) fn data(&self) -> &[u8] {
        let raw = self.view();
        if raw.size == 0 {
            return &[];
        }
        // SAFETY: a packet with a size holds that many bytes.
        unsafe { std::slice::from_raw_parts(raw.data, raw.size as usize) }
    }

    /// Whether decoding can begin here.
    pub(crate) fn is_key(&self) -> bool {
        self.view().flags & ff::AV_PKT_FLAG_KEY as i32 != 0
    }

    pub(crate) fn view(&self) -> &ff::AVPacket {
        // SAFETY: the packet is allocated for as long as this value lives.
        unsafe { &*self.packet }
    }

    pub(crate) fn raw(&mut self) -> &mut ff::AVPacket {
        // SAFETY: the packet is allocated for as long as this value lives.
        unsafe { &mut *self.packet }
    }
}

impl Drop for Packet {
    fn drop(&mut self) {
        unsafe { ff::av_packet_free(&mut self.packet) };
    }
}

impl EncoderFrame {
    /// Another reference to the same texture, to show its picture once more.
    pub fn share(&self) -> Result<Self> {
        let frame = unsafe { ff::av_frame_clone(self.frame) };
        if frame.is_null() {
            return Err(Error::Unsupported("cannot allocate a frame".into()));
        }
        Ok(Self { frame })
    }

    /// The texture to draw into and its slice in the texture array.
    pub fn texture(&self) -> (&ID3D11Texture2D, u32) {
        // SAFETY: for AV_PIX_FMT_D3D11, data[0] is the ID3D11Texture2D and data[1] the array
        // index; the frame holds a reference to the texture for as long as it lives.
        unsafe {
            let data = &(*self.frame).data;
            let texture = ID3D11Texture2D::from_raw_borrowed(
                &*(&data[0] as *const *mut u8 as *const *mut c_void),
            )
            .expect("a D3D11 frame always carries a texture");
            (texture, data[1] as usize as u32)
        }
    }
}

impl Drop for EncoderFrame {
    fn drop(&mut self) {
        unsafe { ff::av_frame_free(&mut self.frame) };
    }
}

/// An FFmpeg frames context of NV12 textures on `device` that the converter can write to.
fn frames_on(device: &ID3D11Device, width: u32, height: u32) -> Result<*mut ff::AVBufferRef> {
    unsafe {
        let mut device_ref =
            ff::av_hwdevice_ctx_alloc(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA);
        if device_ref.is_null() {
            return Err(Error::Unsupported(
                "FFmpeg was built without D3D11 support".into(),
            ));
        }
        let device_context = (*device_ref).data as *mut ff::AVHWDeviceContext;
        let d3d11 = (*device_context).hwctx as *mut ff::AVD3D11VADeviceContext;
        // FFmpeg releases this reference when the device context is freed.
        (*d3d11).device = device.clone().into_raw();
        if let Err(e) = check("av_hwdevice_ctx_init", ff::av_hwdevice_ctx_init(device_ref)) {
            ff::av_buffer_unref(&mut device_ref);
            return Err(e);
        }

        let mut frames = ff::av_hwframe_ctx_alloc(device_ref);
        // The frames context keeps its own reference to the device.
        ff::av_buffer_unref(&mut device_ref);
        let frames_context = (*frames).data as *mut ff::AVHWFramesContext;
        (*frames_context).format = ff::AVPixelFormat::AV_PIX_FMT_D3D11;
        (*frames_context).sw_format = ff::AVPixelFormat::AV_PIX_FMT_NV12;
        (*frames_context).width = width as i32;
        (*frames_context).height = height as i32;
        // Zero lets FFmpeg allocate textures as they are needed: how many frames an encoder keeps
        // in flight differs between vendors, and a fixed pool that runs dry stops the recording.
        (*frames_context).initial_pool_size = 0;
        let d3d11_frames = (*frames_context).hwctx as *mut ff::AVD3D11VAFramesContext;
        (*d3d11_frames).BindFlags = D3D11_BIND_UNORDERED_ACCESS.0 as u32;
        if let Err(e) = check("av_hwframe_ctx_init", ff::av_hwframe_ctx_init(frames)) {
            ff::av_buffer_unref(&mut frames);
            return Err(e);
        }
        Ok(frames)
    }
}

pub(crate) fn c_string(value: &str) -> Result<CString> {
    CString::new(value).map_err(|_| Error::Unsupported(format!("{value:?} contains a NUL byte")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_of_ffmpeg_are_logged_once() {
        static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
        log_ffmpeg(|line| SEEN.lock().unwrap().push(line.into()));
        for _ in 0..2 {
            // No AAC encoder takes one sample a second, and FFmpeg says so in its log.
            unsafe {
                let codec = ff::avcodec_find_encoder_by_name(c"aac".as_ptr());
                let mut context = ff::avcodec_alloc_context3(codec);
                (*context).sample_rate = 1;
                assert!(ff::avcodec_open2(context, codec, ptr::null_mut()) < 0);
                ff::avcodec_free_context(&mut context);
            }
        }
        let seen = SEEN.lock().unwrap();
        let ours: Vec<_> = seen.iter().filter(|l| l.starts_with("[aac]")).collect();
        assert!(!ours.is_empty(), "{seen:?}");
        let different: BTreeSet<_> = ours.iter().collect();
        assert_eq!(different.len(), ours.len(), "{seen:?}");
    }
}
