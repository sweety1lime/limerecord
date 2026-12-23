//! Writing encoded streams into MKV or MP4 through libavformat.

use std::ffi::{CStr, CString};
use std::path::Path;
use std::ptr;
use std::time::Duration;

use limerecord_ffmpeg_sys as ff;

use crate::aac::AudioEncoder;
use crate::encode::{Codec, Packet, VideoEncoder, c_string};
use crate::error::check;
use crate::{Error, Result};

/// What a file has to know about a stream before its first packet.
pub(crate) struct Stream {
    parameters: *mut ff::AVCodecParameters,
    /// The unit of the timestamps on its packets, in seconds.
    time_base: ff::AVRational,
    frame_rate: ff::AVRational,
    title: Option<CString>,
    default: bool,
}

// SAFETY: nothing changes the parameters after they are filled in.
unsafe impl Send for Stream {}
unsafe impl Sync for Stream {}

const MICROSECONDS: ff::AVRational = ff::AVRational {
    num: 1,
    den: 1_000_000,
};

impl Stream {
    pub fn video(encoder: &VideoEncoder) -> Result<Self> {
        Self::new(encoder.codec(), None, true)
    }

    /// Players start with the default sound track.
    pub fn audio(encoder: &AudioEncoder, title: &str, default: bool) -> Result<Self> {
        Self::new(encoder.codec(), Some(c_string(title)?), default)
    }

    pub fn new(codec: &Codec, title: Option<CString>, default: bool) -> Result<Self> {
        let context = codec.context();
        let stream = Self {
            parameters: unsafe { ff::avcodec_parameters_alloc() },
            time_base: context.time_base,
            frame_rate: context.framerate,
            title,
            default,
        };
        if stream.parameters.is_null() {
            return Err(Error::Unsupported("cannot allocate a stream".into()));
        }
        check("avcodec_parameters_from_context", unsafe {
            ff::avcodec_parameters_from_context(stream.parameters, context)
        })?;
        Ok(stream)
    }

    /// `time` in this stream's units.
    pub fn ticks(&self, time: Duration) -> i64 {
        unsafe { ff::av_rescale_q(time.as_micros() as i64, MICROSECONDS, self.time_base) }
    }

    pub fn duration(&self, ticks: i64) -> Duration {
        let micros = unsafe { ff::av_rescale_q(ticks, self.time_base, MICROSECONDS) };
        Duration::from_micros(micros.max(0) as u64)
    }

    /// `ticks` of another stream in the units of this one.
    pub fn convert(&self, ticks: i64, other: &Self) -> i64 {
        unsafe { ff::av_rescale_q(ticks, other.time_base, self.time_base) }
    }

    /// What the encoder puts in front of the first sound, in ticks.
    pub fn padding(&self) -> i64 {
        unsafe { (*self.parameters).initial_padding as i64 }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe { ff::avcodec_parameters_free(&mut self.parameters) };
    }
}

pub(crate) struct Muxer {
    context: *mut ff::AVFormatContext,
    /// Time base of the encoder behind each stream; packets arrive in it.
    source_time_bases: Vec<ff::AVRational>,
    file_open: bool,
}

// SAFETY: FFmpeg ties a format context to no particular thread; it only must not be shared.
unsafe impl Send for Muxer {}

impl Muxer {
    /// Creates a file whose container follows from the extension (`.mkv`, `.mp4`).
    pub fn create(path: &Path, streams: &[Stream]) -> Result<Self> {
        // FFmpeg takes UTF-8 paths on Windows and converts them to UTF-16 itself.
        let path = path.to_str().ok_or_else(|| {
            Error::Unsupported(format!("{} is not valid Unicode", path.display()))
        })?;
        let path = c_string(path)?;
        let mut context = ptr::null_mut();
        check("avformat_alloc_output_context2", unsafe {
            ff::avformat_alloc_output_context2(
                &mut context,
                ptr::null(),
                ptr::null(),
                path.as_ptr(),
            )
        })?;
        let mut muxer = Self {
            context,
            source_time_bases: Vec::new(),
            file_open: false,
        };
        for stream in streams {
            muxer.add(stream)?;
        }
        muxer.start()?;
        Ok(muxer)
    }

    fn add(&mut self, source: &Stream) -> Result<()> {
        unsafe {
            let stream = ff::avformat_new_stream(self.context, ptr::null());
            if stream.is_null() {
                return Err(Error::Unsupported("cannot add a stream".into()));
            }
            check(
                "avcodec_parameters_copy",
                ff::avcodec_parameters_copy((*stream).codecpar, source.parameters),
            )?;
            (*stream).time_base = source.time_base;
            // Matroska rounds timestamps to milliseconds, so without this players and editors
            // guess 62.5 fps for 60.
            (*stream).avg_frame_rate = source.frame_rate;
            if source.default {
                (*stream).disposition |= ff::AV_DISPOSITION_DEFAULT as i32;
            }
            if let Some(title) = &source.title {
                // Matroska and MP4 keep the name in different places; some editors read only the
                // handler of an MP4.
                for key in [c"title", c"handler_name"] {
                    check(
                        "av_dict_set",
                        ff::av_dict_set(&mut (*stream).metadata, key.as_ptr(), title.as_ptr(), 0),
                    )?;
                }
            }
            // FFmpeg marks HEVC in MP4 as `hev1` by default, which Apple's players refuse.
            let format = CStr::from_ptr((*(*self.context).oformat).name);
            let codec = (*(*stream).codecpar).codec_id;
            if format == c"mp4" && codec == ff::AVCodecID::AV_CODEC_ID_HEVC {
                (*(*stream).codecpar).codec_tag = u32::from_le_bytes(*b"hvc1");
            }
        }
        self.source_time_bases.push(source.time_base);
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        unsafe {
            if (*(*self.context).oformat).flags & ff::AVFMT_NOFILE as i32 == 0 {
                check(
                    "avio_open",
                    ff::avio_open(
                        &mut (*self.context).pb,
                        (*self.context).url,
                        ff::AVIO_FLAG_WRITE as i32,
                    ),
                )?;
                self.file_open = true;
            }
            check(
                "avformat_write_header",
                ff::avformat_write_header(self.context, ptr::null_mut()),
            )?;
        }
        Ok(())
    }

    pub fn write(&mut self, stream: usize, packet: &mut Packet) -> Result<()> {
        let packet = packet.raw();
        unsafe {
            // The header may have changed the stream's time base (Matroska counts milliseconds).
            let target = (**(*self.context).streams.add(stream)).time_base;
            ff::av_packet_rescale_ts(packet, self.source_time_bases[stream], target);
            packet.stream_index = stream as i32;
            check(
                "av_interleaved_write_frame",
                ff::av_interleaved_write_frame(self.context, packet),
            )?;
        }
        Ok(())
    }

    /// Writes the index and closes the file. Without this an MP4 cannot be played.
    pub fn finish(mut self) -> Result<()> {
        check("av_write_trailer", unsafe {
            ff::av_write_trailer(self.context)
        })?;
        self.close();
        Ok(())
    }

    fn close(&mut self) {
        unsafe {
            if self.file_open {
                ff::avio_closep(&mut (*self.context).pb);
                self.file_open = false;
            }
            ff::avformat_free_context(self.context);
            self.context = ptr::null_mut();
        }
    }
}

impl Drop for Muxer {
    fn drop(&mut self) {
        if !self.context.is_null() {
            self.close();
        }
    }
}
