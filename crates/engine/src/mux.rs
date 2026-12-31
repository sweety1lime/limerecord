//! Writing encoded streams into MKV or MP4 through libavformat.

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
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

/// How much of an MP4 changes its meaning when the file is finished: the file type and two headers
/// behind it.
const BEGINNING: usize = 64;

pub(crate) struct Muxer {
    context: *mut ff::AVFormatContext,
    path: PathBuf,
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
        let name = path.to_str().ok_or_else(|| {
            Error::Unsupported(format!("{} is not valid Unicode", path.display()))
        })?;
        let name = c_string(name)?;
        let mut context = ptr::null_mut();
        check("avformat_alloc_output_context2", unsafe {
            ff::avformat_alloc_output_context2(
                &mut context,
                ptr::null(),
                ptr::null(),
                name.as_ptr(),
            )
        })?;
        let mut muxer = Self {
            context,
            path: path.into(),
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
            let codec = (*(*stream).codecpar).codec_id;
            if self.is_mp4() && codec == ff::AVCodecID::AV_CODEC_ID_HEVC {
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
            let mut options = ptr::null_mut();
            if self.is_mp4() {
                // An ordinary MP4 cannot be read before its index is written at the very end. This
                // one grows in pieces that can, from one keyframe to the next, and becomes an
                // ordinary file when it is finished. Without the delay the sound would begin with
                // the encoder's padding and the picture that much later.
                let flags = c"hybrid_fragmented+frag_keyframe+delay_moov";
                check(
                    "av_dict_set",
                    ff::av_dict_set(&mut options, c"movflags".as_ptr(), flags.as_ptr(), 0),
                )?;
            }
            // FFmpeg would keep up to 256 KB of what is finished back, and that is lost when the
            // program is killed or somebody else fills the disk.
            (*self.context).flush_packets = 1;
            let written = ff::avformat_write_header(self.context, &mut options);
            ff::av_dict_free(&mut options);
            check("avformat_write_header", written)?;
        }
        Ok(())
    }

    fn is_mp4(&self) -> bool {
        // SAFETY: a context for writing always has a format, and its name is a constant.
        unsafe { CStr::from_ptr((*(*self.context).oformat).name) == c"mp4" }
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

    /// Divides the file into chapters that begin at these moments, given in the time base of the
    /// video and in their order. To be called before [`finish`](Self::finish), which writes them.
    pub fn set_chapters(&mut self, marks: &[i64], end: i64) -> Result<()> {
        if marks.is_empty() {
            return Ok(());
        }
        // Without a chapter at its very beginning an MP4 cannot tell where the first one starts:
        // whatever copies the file moves that one to zero.
        let starts: Vec<i64> = [0].into_iter().chain(marks.iter().copied()).collect();
        // Everything here belongs to the context at once, so that it is freed with it.
        unsafe {
            let size = starts.len() * size_of::<*mut ff::AVChapter>();
            (*self.context).chapters = ff::av_mallocz(size).cast();
            if (*self.context).chapters.is_null() {
                return Err(Error::Unsupported("cannot allocate chapters".into()));
            }
            for (number, &start) in starts.iter().enumerate() {
                let chapter: *mut ff::AVChapter = ff::av_mallocz(size_of::<ff::AVChapter>()).cast();
                if chapter.is_null() {
                    return Err(Error::Unsupported("cannot allocate a chapter".into()));
                }
                *(*self.context).chapters.add(number) = chapter;
                (*self.context).nb_chapters += 1;
                (*chapter).id = number as i64 + 1;
                (*chapter).time_base = self.source_time_bases[0];
                (*chapter).start = start;
                (*chapter).end = starts.get(number + 1).copied().unwrap_or(end).max(start);
                // Players show these names to the user.
                let title = match number {
                    0 => "Начало".into(),
                    _ => format!("Метка {number}"),
                };
                let title = c_string(&title)?;
                check(
                    "av_dict_set",
                    ff::av_dict_set(
                        &mut (*chapter).metadata,
                        c"title".as_ptr(),
                        title.as_ptr(),
                        0,
                    ),
                )?;
            }
        }
        Ok(())
    }

    /// Writes the index and closes the file. When that fails, as on a full disk, everything
    /// written before can still be read.
    pub fn finish(mut self) -> Result<()> {
        // FFmpeg first declares the pieces of an MP4 to be plain data, and then the index does not
        // fit. In that case they have to become pieces again.
        let pieces = if self.is_mp4() {
            self.beginning().ok()
        } else {
            None
        };
        let finished = check("av_write_trailer", unsafe {
            ff::av_write_trailer(self.context)
        });
        self.close();
        if let (Err(_), Some(pieces)) = (&finished, pieces) {
            let file = File::options().write(true).open(&self.path);
            let _ = file.and_then(|mut file| file.write_all(&pieces));
        }
        finished.map(|_| ())
    }

    fn beginning(&self) -> io::Result<[u8; BEGINNING]> {
        let mut beginning = [0; BEGINNING];
        File::open(&self.path)?.read_exact(&mut beginning)?;
        Ok(beginning)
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

#[cfg(test)]
mod tests {
    use std::ffi::{c_int, c_void};
    use std::os::windows::fs::FileExt;
    use std::slice;

    use super::*;
    use crate::output::tests::{FPS, Folder, KEYFRAMES, Picture, inspect, picture_encoder};

    /// The packets of a clip with pictures and one sound track, in the order they would arrive.
    struct Clip {
        streams: Vec<Stream>,
        packets: Vec<(usize, Packet)>,
    }

    impl Clip {
        fn new(seconds: i64) -> Self {
            let mut video = picture_encoder();
            let mut audio = AudioEncoder::new().unwrap();
            let streams = vec![
                Stream::new(&video, None, true).unwrap(),
                Stream::audio(&audio, "Mix", true).unwrap(),
            ];
            let mut packets = Vec::new();
            let mut picture = Picture::new();
            for number in 0..seconds * FPS {
                video.send(picture.at(number)).unwrap();
                while let Some(packet) = video.receive().unwrap() {
                    packets.push((0, packet));
                }
                let sound = vec![0.1; 48_000 / FPS as usize * 2];
                let mut sink = |packet| {
                    packets.push((1, packet));
                    Ok(())
                };
                audio.encode(&sound, &mut sink).unwrap();
            }
            Self { streams, packets }
        }

        /// Writes everything, or as much as the muxer takes, and finishes.
        fn write(&self, mut muxer: Muxer) -> Result<()> {
            let written = self.packets.iter().try_for_each(|(stream, packet)| {
                let mut packet = packet.share()?;
                muxer.write(*stream, &mut packet)
            });
            let finished = muxer.finish();
            written.and(finished)
        }
    }

    /// Stands between a muxer and its file: a disk that has room for so many bytes.
    struct SmallDisk {
        file: File,
        at: u64,
        room: u64,
        /// What FFmpeg writes through. It outlives the muxer.
        io: *mut ff::AVIOContext,
    }

    impl SmallDisk {
        fn under(muxer: &mut Muxer, room: u64) -> Box<Self> {
            const BUFFER: usize = 4096;
            // What has been written so far is on the disk once the file is closed.
            unsafe { ff::avio_closep(&mut (*muxer.context).pb) };
            muxer.file_open = false;
            let file = File::options().write(true).open(&muxer.path).unwrap();
            let written = file.metadata().unwrap().len() as i64;
            let mut disk = Box::new(Self {
                file,
                at: 0,
                room,
                io: ptr::null_mut(),
            });
            unsafe {
                disk.io = ff::avio_alloc_context(
                    ff::av_malloc(BUFFER) as *mut u8,
                    BUFFER as c_int,
                    1,
                    &raw mut *disk as *mut c_void,
                    None,
                    Some(Self::write),
                    Some(Self::seek),
                );
                (*muxer.context).pb = disk.io;
                assert_eq!(ff::avio_seek(disk.io, written, 0), written);
            }
            disk
        }

        unsafe extern "C" fn write(disk: *mut c_void, data: *const u8, size: c_int) -> c_int {
            let disk = unsafe { &mut *(disk as *mut Self) };
            let data = unsafe { slice::from_raw_parts(data, size as usize) };
            let fits = data.len().min(disk.room.saturating_sub(disk.at) as usize);
            disk.file.seek_write(&data[..fits], disk.at).unwrap();
            disk.at += fits as u64;
            if fits < data.len() {
                return ff::AVERROR(ff::ENOSPC);
            }
            size
        }

        unsafe extern "C" fn seek(disk: *mut c_void, offset: i64, whence: c_int) -> i64 {
            const SIZE: c_int = 0x10000;
            let disk = unsafe { &mut *(disk as *mut Self) };
            match whence {
                SIZE => disk.file.metadata().unwrap().len() as i64,
                _ => {
                    assert_eq!(whence, 0, "FFmpeg seeks from the beginning");
                    disk.at = offset as u64;
                    offset
                }
            }
        }
    }

    impl Drop for SmallDisk {
        fn drop(&mut self) {
            unsafe {
                ff::av_freep(&raw mut (*self.io).buffer as *mut c_void);
                ff::avio_context_free(&mut self.io);
            }
        }
    }

    #[test]
    fn a_recording_that_breaks_off_can_be_read() {
        let folder = Folder::new("broken-off");
        let clip = Clip::new(9);
        for name in ["a.mp4", "a.mkv"] {
            let path = folder.0.join(name);
            let mut muxer = Muxer::create(&path, &clip.streams).unwrap();
            for (stream, packet) in &clip.packets {
                muxer.write(*stream, &mut packet.share().unwrap()).unwrap();
            }
            let size = || std::fs::metadata(&path).unwrap().len();
            let written = size();
            // Nobody completes the file.
            drop(muxer);
            assert_eq!(size(), written, "{name} was not on the disk yet");
            let (_, key, pictures) = inspect(&path);
            assert!(key);
            assert!(
                pictures as i64 >= 8 * FPS - 2,
                "{name}: {pictures} pictures"
            );
        }
    }

    #[test]
    fn a_disk_can_get_full_at_any_moment() {
        let folder = Folder::new("full");
        let clip = Clip::new(9);
        let path = folder.0.join("whole.mp4");
        clip.write(Muxer::create(&path, &clip.streams).unwrap())
            .unwrap();
        let whole = std::fs::metadata(&path).unwrap().len();
        let (_, _, all) = inspect(&path);

        // While it grows, and then byte by byte while the index is being written.
        let index = whole - 4_000;
        let rooms = (3..10).map(|tenth| whole * tenth / 10);
        for room in rooms.chain((index..whole).step_by(97)) {
            let path = folder.0.join(format!("{room}.mp4"));
            let mut muxer = Muxer::create(&path, &clip.streams).unwrap();
            let _disk = SmallDisk::under(&mut muxer, room);
            let error = clip.write(muxer).unwrap_err();
            assert_eq!(
                error.file_trouble(),
                Some(std::io::ErrorKind::StorageFull),
                "{error}"
            );
            let (_, key, pictures) = inspect(&path);
            assert!(key);
            // At most the piece under way is lost.
            let fits = all as f64 * room as f64 / whole as f64;
            assert!(
                pictures as f64 >= fits - KEYFRAMES as f64 - 2.0,
                "{pictures} pictures of {all} with {room} bytes of {whole}"
            );
        }
    }
}
