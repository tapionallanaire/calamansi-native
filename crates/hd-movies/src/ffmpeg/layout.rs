//! Where the fields the import reads and writes are in FFmpeg 7.1's public structures, on 64-bit targets.
//! FFmpeg keeps them there within a major version, and `Ffmpeg::load` refuses libraries of another.
//! `tools/build_ffmpeg.py` checks every row against the headers it builds with.

pub const FORMAT_PB: usize = 32; // AVFormatContext.pb
pub const FORMAT_NB_STREAMS: usize = 44; // AVFormatContext.nb_streams
pub const FORMAT_STREAMS: usize = 48; // AVFormatContext.streams
pub const FORMAT_DURATION: usize = 104; // AVFormatContext.duration
pub const STREAM_CODECPAR: usize = 16; // AVStream.codecpar
pub const STREAM_TIME_BASE: usize = 32; // AVStream.time_base
pub const STREAM_START_TIME: usize = 40; // AVStream.start_time
pub const STREAM_AVG_FRAME_RATE: usize = 88; // AVStream.avg_frame_rate
pub const STREAM_R_FRAME_RATE: usize = 216; // AVStream.r_frame_rate
pub const PARAMETERS_CODEC_ID: usize = 4; // AVCodecParameters.codec_id
pub const PARAMETERS_FIELD_ORDER: usize = 96; // AVCodecParameters.field_order
pub const PARAMETERS_WIDTH: usize = 72; // AVCodecParameters.width
pub const PARAMETERS_HEIGHT: usize = 76; // AVCodecParameters.height
pub const PARAMETERS_SAMPLE_ASPECT_RATIO: usize = 80; // AVCodecParameters.sample_aspect_ratio
pub const CODEC_PIX_FMT: usize = 140; // AVCodecContext.pix_fmt
pub const CODEC_WIDTH: usize = 116; // AVCodecContext.width
pub const CODEC_HEIGHT: usize = 120; // AVCodecContext.height
pub const CODEC_THREAD_COUNT: usize = 656; // AVCodecContext.thread_count
pub const CODEC_THREAD_TYPE: usize = 660; // AVCodecContext.thread_type
pub const CODEC_PKT_TIMEBASE: usize = 92; // AVCodecContext.pkt_timebase
pub const PACKET_STREAM_INDEX: usize = 36; // AVPacket.stream_index
pub const FRAME_DATA: usize = 0; // AVFrame.data
pub const FRAME_LINESIZE: usize = 64; // AVFrame.linesize
pub const FRAME_WIDTH: usize = 104; // AVFrame.width
pub const FRAME_HEIGHT: usize = 108; // AVFrame.height
pub const FRAME_PTS: usize = 136; // AVFrame.pts
pub const FRAME_BEST_EFFORT_TIMESTAMP: usize = 320; // AVFrame.best_effort_timestamp
pub const FRAME_METADATA: usize = 336; // AVFrame.metadata
pub const IO_BUFFER: usize = 8; // AVIOContext.buffer
pub const INOUT_NAME: usize = 0; // AVFilterInOut.name
pub const INOUT_FILTER_CTX: usize = 8; // AVFilterInOut.filter_ctx
pub const INOUT_PAD_IDX: usize = 16; // AVFilterInOut.pad_idx
pub const INOUT_NEXT: usize = 24; // AVFilterInOut.next
pub const ENTRY_VALUE: usize = 8; // AVDictionaryEntry.value
