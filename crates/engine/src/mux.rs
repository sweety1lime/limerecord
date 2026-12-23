//! Writing encoded streams into MKV or MP4 through libavformat.

use std::ffi::CStr;
use std::path::Path;
use std::ptr;

use limerecord_ffmpeg_sys as ff;

use crate::encode::{Packet, VideoEncoder, c_string};
use crate::error::check;
use crate::{Error, Result};

pub struct Muxer {
    context: *mut ff::AVFormatContext,
    /// Time base of the encoder behind each stream; packets arrive in it.
    source_time_bases: Vec<ff::AVRational>,
    file_open: bool,
}

// SAFETY: FFmpeg ties a format context to no particular thread; it only must not be shared.
unsafe impl Send for Muxer {}

impl Muxer {
    /// Prepares a file whose container follows from the extension (`.mkv`, `.mp4`).
    pub fn create(path: &Path) -> Result<Self> {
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
        Ok(Self {
            context,
            source_time_bases: Vec::new(),
            file_open: false,
        })
    }

    /// Whether encoders must put codec headers in extradata for this container.
    pub fn needs_global_header(&self) -> bool {
        unsafe { (*(*self.context).oformat).flags & ff::AVFMT_GLOBALHEADER as i32 != 0 }
    }

    /// Adds a stream carrying `encoder`'s output and returns its index.
    pub fn add_stream(&mut self, encoder: &VideoEncoder) -> Result<usize> {
        unsafe {
            let stream = ff::avformat_new_stream(self.context, ptr::null());
            if stream.is_null() {
                return Err(Error::Unsupported("cannot add a stream".into()));
            }
            check(
                "avcodec_parameters_from_context",
                ff::avcodec_parameters_from_context((*stream).codecpar, encoder.codec_context()),
            )?;
            (*stream).time_base = encoder.time_base();
            // Matroska rounds timestamps to milliseconds, so without this players and editors
            // guess 62.5 fps for 60.
            (*stream).avg_frame_rate = (*encoder.codec_context()).framerate;
            // FFmpeg marks HEVC in MP4 as `hev1` by default, which Apple's players refuse.
            let format = CStr::from_ptr((*(*self.context).oformat).name);
            if format == c"mp4" && (*(*stream).codecpar).codec_id == ff::AVCodecID::AV_CODEC_ID_HEVC
            {
                (*(*stream).codecpar).codec_tag = u32::from_le_bytes(*b"hvc1");
            }
        }
        self.source_time_bases.push(encoder.time_base());
        Ok(self.source_time_bases.len() - 1)
    }

    /// Opens the file and writes the header; call after adding every stream.
    pub fn start(&mut self) -> Result<()> {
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
