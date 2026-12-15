//! Pure-Rust audio codecs and streaming container muxers for Whisperbook Voice v2.0:
//! - Mono PCM16 WAV (`hound`)
//! - Catmull-Rom cubic sample-rate conversion (`8000..=48000 Hz <-> 48000 Hz`)
//! - Dynamic BSD-3-Clause `libopus` FFI encoder/decoder via `libloading` (ARM64-safe variadic ctl)
//! - Pure-Rust RFC 3533 / RFC 7845 Ogg/Opus muxer & demuxer
//! - Pure-Rust streaming ISO BMFF M4B audiobook muxer (Opus-in-MP4 `Opus`/`dOps`, `edts`/`elst`,
//!   `sgpd`/`sbgp` roll=-4, `co64`, Nero `chpl` chapters, iTunes `meta`/`ilst` title/author/cover)

use libloading::{Library, Symbol};
use sha2::{Digest, Sha256};
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::OnceLock;
use whisperbook_wire::{ArtifactRef, WireError};

/// Canonical Opus internal clock and container sample rate (RFC 7845).
pub const OPUS_SAMPLE_RATE: u32 = 48_000;
/// 20 ms Opus frame size at 48 kHz.
pub const OPUS_FRAME_SAMPLES: usize = 960;
/// Target audiobook speech bitrate (48 kbps VBR — crisp narration, ~10x smaller than WAV).
pub const OPUS_DEFAULT_BITRATE: i32 = 48_000;

const OPUS_APPLICATION_AUDIO: i32 = 2049;
const OPUS_SET_BITRATE_REQUEST: i32 = 4002;
const OPUS_SET_VBR_REQUEST: i32 = 4006;
const OPUS_SET_SIGNAL_REQUEST: i32 = 4024;
const OPUS_SIGNAL_VOICE: i32 = 3001;
const OPUS_GET_LOOKAHEAD_REQUEST: i32 = 4027;
const OPUS_OK: i32 = 0;

/// Encode mono PCM16 samples into an in-memory WAV byte buffer.
pub fn encode_wav(pcm: &[i16], rate: u32) -> Result<Vec<u8>, WireError> {
    if !(8000..=48000).contains(&rate) {
        return Err(WireError::invalid_input(
            "WAV sample rate must be 8000–48000 Hz",
        ));
    }
    let mut cursor = Cursor::new(Vec::with_capacity(44 + pcm.len() * 2));
    {
        let mut writer = hound::WavWriter::new(
            &mut cursor,
            hound::WavSpec {
                channels: 1,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .map_err(|e| WireError::unavailable(format!("WAV header error: {e}")))?;
        for &sample in pcm {
            writer
                .write_sample(sample)
                .map_err(|e| WireError::unavailable(format!("WAV write error: {e}")))?;
        }
        writer
            .finalize()
            .map_err(|e| WireError::unavailable(format!("WAV finalize error: {e}")))?;
    }
    Ok(cursor.into_inner())
}

/// Decode a mono PCM16 WAV byte buffer, returning `(samples, sample_rate)`.
pub fn decode_wav(bytes: &[u8]) -> Result<(Vec<i16>, u32), WireError> {
    let mut reader = hound::WavReader::new(Cursor::new(bytes))
        .map_err(|e| WireError::invalid_input(format!("invalid WAV audio: {e}")))?;
    let spec = reader.spec();
    if spec.channels != 1
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
        || !(8000..=48000).contains(&spec.sample_rate)
    {
        return Err(WireError::invalid_input(
            "expected mono PCM16 WAV at 8000–48000 Hz",
        ));
    }
    let samples = reader
        .samples::<i16>()
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| WireError::invalid_input(format!("corrupt WAV samples: {e}")))?;
    if samples.is_empty() {
        return Err(WireError::invalid_input("empty WAV audio"));
    }
    Ok((samples, spec.sample_rate))
}

/// Resample mono PCM16 using Catmull-Rom cubic interpolation.
pub fn resample_mono_i16(pcm: &[i16], src_rate: u32, dst_rate: u32) -> Vec<i16> {
    if pcm.is_empty() || src_rate == dst_rate || src_rate == 0 || dst_rate == 0 {
        return pcm.to_vec();
    }
    let dst_len = ((pcm.len() as u128 * u128::from(dst_rate) + u128::from(src_rate) / 2)
        / u128::from(src_rate))
    .max(1) as usize;
    let ratio = f64::from(src_rate) / f64::from(dst_rate);
    let last = pcm.len() - 1;
    let sample_at = |idx: isize| -> f64 {
        let clamped = idx.clamp(0, last as isize) as usize;
        f64::from(pcm[clamped])
    };

    let mut out = Vec::with_capacity(dst_len);
    for i in 0..dst_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as isize;
        let t = pos - idx as f64;
        let y0 = sample_at(idx - 1);
        let y1 = sample_at(idx);
        let y2 = sample_at(idx + 1);
        let y3 = sample_at(idx + 2);
        // Catmull-Rom cubic spline
        let a0 = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
        let a1 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let a2 = -0.5 * y0 + 0.5 * y2;
        let a3 = y1;
        let val = ((a0 * t + a1) * t + a2) * t + a3;
        out.push(val.round().clamp(-32768.0, 32767.0) as i16);
    }
    out
}

// ---------------------------------------------------------------------------
// Dynamic libopus FFI (BSD-3-Clause)
// ---------------------------------------------------------------------------

type OpusEncoderCreateFn = unsafe extern "C" fn(i32, i32, i32, *mut i32) -> *mut c_void;
// Variadic C signature is mandatory on Apple Silicon (aarch64-apple-darwin), where
// variadic arguments pass on the stack rather than registers.
type OpusEncoderCtlFn = unsafe extern "C" fn(*mut c_void, i32, ...) -> i32;
type OpusEncodeFloatFn = unsafe extern "C" fn(*mut c_void, *const f32, i32, *mut u8, i32) -> i32;
type OpusEncoderDestroyFn = unsafe extern "C" fn(*mut c_void);

type OpusDecoderCreateFn = unsafe extern "C" fn(i32, i32, *mut i32) -> *mut c_void;
type OpusDecodeFloatFn =
    unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut f32, i32, i32) -> i32;
type OpusDecoderDestroyFn = unsafe extern "C" fn(*mut c_void);

struct OpusLib {
    _lib: Library,
    encoder_create: OpusEncoderCreateFn,
    encoder_ctl: OpusEncoderCtlFn,
    encode_float: OpusEncodeFloatFn,
    encoder_destroy: OpusEncoderDestroyFn,
    decoder_create: OpusDecoderCreateFn,
    decode_float: OpusDecodeFloatFn,
    decoder_destroy: OpusDecoderDestroyFn,
}

// SAFETY: libopus functions themselves are thread-safe as long as distinct encoder/decoder
// handles are used per thread (each OpusEncoder / OpusDecoder is owned uniquely).
unsafe impl Send for OpusLib {}
unsafe impl Sync for OpusLib {}

fn opus_lib() -> Result<&'static OpusLib, WireError> {
    static LIB: OnceLock<Result<OpusLib, String>> = OnceLock::new();
    let res = LIB.get_or_init(|| {
        let mut candidates: Vec<String> = Vec::new();
        if let Ok(explicit) = std::env::var("WB_OPUS_DYLIB_PATH") {
            if !explicit.is_empty() {
                candidates.push(explicit);
            }
        }
        #[cfg(target_os = "macos")]
        {
            candidates.extend([
                "libopus.0.dylib".to_string(),
                "libopus.dylib".to_string(),
                "/opt/homebrew/lib/libopus.dylib".to_string(),
                "/opt/homebrew/opt/opus/lib/libopus.0.dylib".to_string(),
                "/usr/local/lib/libopus.dylib".to_string(),
            ]);
        }
        #[cfg(not(target_os = "macos"))]
        {
            candidates.extend([
                "libopus.so.0".to_string(),
                "libopus.so".to_string(),
                "/usr/lib/x86_64-linux-gnu/libopus.so.0".to_string(),
                "/usr/lib/aarch64-linux-gnu/libopus.so.0".to_string(),
            ]);
        }

        let mut last_err = String::from("no libopus library found");
        for path in candidates {
            match unsafe { Library::new(&path) } {
                Ok(lib) => unsafe {
                    let load = || -> Result<OpusLib, libloading::Error> {
                        let encoder_create: Symbol<OpusEncoderCreateFn> =
                            lib.get(b"opus_encoder_create\0")?;
                        let encoder_ctl: Symbol<OpusEncoderCtlFn> =
                            lib.get(b"opus_encoder_ctl\0")?;
                        let encode_float: Symbol<OpusEncodeFloatFn> =
                            lib.get(b"opus_encode_float\0")?;
                        let encoder_destroy: Symbol<OpusEncoderDestroyFn> =
                            lib.get(b"opus_encoder_destroy\0")?;
                        let decoder_create: Symbol<OpusDecoderCreateFn> =
                            lib.get(b"opus_decoder_create\0")?;
                        let decode_float: Symbol<OpusDecodeFloatFn> =
                            lib.get(b"opus_decode_float\0")?;
                        let decoder_destroy: Symbol<OpusDecoderDestroyFn> =
                            lib.get(b"opus_decoder_destroy\0")?;
                        Ok(OpusLib {
                            encoder_create: *encoder_create,
                            encoder_ctl: *encoder_ctl,
                            encode_float: *encode_float,
                            encoder_destroy: *encoder_destroy,
                            decoder_create: *decoder_create,
                            decode_float: *decode_float,
                            decoder_destroy: *decoder_destroy,
                            _lib: lib,
                        })
                    };
                    match load() {
                        Ok(loaded) => return Ok(loaded),
                        Err(e) => last_err = format!("{path}: {e}"),
                    }
                },
                Err(e) => last_err = format!("{path}: {e}"),
            }
        }
        Err(format!("libopus unavailable: {last_err}"))
    });
    res.as_ref().map_err(|e| WireError::unavailable(e.clone()))
}

/// Returns `true` if `libopus` can be loaded on this host.
pub fn opus_available() -> bool {
    opus_lib().is_ok()
}

/// Owned streaming 48 kHz mono Opus encoder.
pub struct OpusStreamEncoder {
    lib: &'static OpusLib,
    handle: *mut c_void,
    pre_skip: u16,
    pending: Vec<f32>,
    total_input_samples: u64,
    packet_buf: Vec<u8>,
}

impl OpusStreamEncoder {
    pub fn new(bitrate_bps: i32) -> Result<Self, WireError> {
        let lib = opus_lib()?;
        let mut err_code: i32 = 0;
        let handle = unsafe {
            (lib.encoder_create)(
                OPUS_SAMPLE_RATE as i32,
                1,
                OPUS_APPLICATION_AUDIO,
                &mut err_code,
            )
        };
        if handle.is_null() || err_code != OPUS_OK {
            return Err(WireError::unavailable(format!(
                "opus_encoder_create failed (code {err_code})"
            )));
        }
        unsafe {
            let _ = (lib.encoder_ctl)(handle, OPUS_SET_BITRATE_REQUEST, bitrate_bps);
            let _ = (lib.encoder_ctl)(handle, OPUS_SET_VBR_REQUEST, 1i32);
            let _ = (lib.encoder_ctl)(handle, OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_VOICE);
        }
        let mut lookahead: i32 = 312;
        let rc = unsafe { (lib.encoder_ctl)(handle, OPUS_GET_LOOKAHEAD_REQUEST, &mut lookahead) };
        if rc != OPUS_OK || lookahead < 0 {
            lookahead = 312;
        }
        Ok(Self {
            lib,
            handle,
            pre_skip: lookahead as u16,
            pending: Vec::with_capacity(OPUS_FRAME_SAMPLES * 2),
            total_input_samples: 0,
            packet_buf: vec![0u8; 4096],
        })
    }

    pub fn pre_skip(&self) -> u16 {
        self.pre_skip
    }

    pub fn total_input_samples(&self) -> u64 {
        self.total_input_samples
    }

    /// Feed 48 kHz mono PCM16 samples, emitting completed 20 ms Opus packets to `on_packet`.
    pub fn push_pcm_48k<F>(&mut self, pcm_48k: &[i16], mut on_packet: F) -> Result<(), WireError>
    where
        F: FnMut(&[u8]) -> Result<(), WireError>,
    {
        self.total_input_samples = self
            .total_input_samples
            .saturating_add(pcm_48k.len() as u64);
        for &s in pcm_48k {
            self.pending.push(f32::from(s) / 32768.0);
            if self.pending.len() == OPUS_FRAME_SAMPLES {
                let len = self.encode_frame()?;
                on_packet(&self.packet_buf[..len])?;
                self.pending.clear();
            }
        }
        Ok(())
    }

    /// Push `count` samples of 48 kHz digital silence.
    pub fn push_silence_48k<F>(&mut self, count: usize, mut on_packet: F) -> Result<(), WireError>
    where
        F: FnMut(&[u8]) -> Result<(), WireError>,
    {
        let mut remaining = count;
        let zeros = [0i16; 1024];
        while remaining > 0 {
            let chunk = remaining.min(zeros.len());
            self.push_pcm_48k(&zeros[..chunk], &mut on_packet)?;
            remaining -= chunk;
        }
        Ok(())
    }

    /// Flush encoder lookahead (`pre_skip` trailing zeros + final frame zero-padding).
    pub fn finish<F>(mut self, mut on_packet: F) -> Result<(u16, u64), WireError>
    where
        F: FnMut(&[u8]) -> Result<(), WireError>,
    {
        // Append pre_skip zeros so the last real samples emerge through encoder lookahead.
        let mut flush_zeros = usize::from(self.pre_skip);
        while flush_zeros > 0 {
            let space = OPUS_FRAME_SAMPLES - self.pending.len();
            let take = flush_zeros.min(space);
            self.pending.resize(self.pending.len() + take, 0.0);
            flush_zeros -= take;
            if self.pending.len() == OPUS_FRAME_SAMPLES {
                let len = self.encode_frame()?;
                on_packet(&self.packet_buf[..len])?;
                self.pending.clear();
            }
        }
        if !self.pending.is_empty() {
            self.pending.resize(OPUS_FRAME_SAMPLES, 0.0);
            let len = self.encode_frame()?;
            on_packet(&self.packet_buf[..len])?;
            self.pending.clear();
        }
        Ok((self.pre_skip, self.total_input_samples))
    }

    fn encode_frame(&mut self) -> Result<usize, WireError> {
        let written = unsafe {
            (self.lib.encode_float)(
                self.handle,
                self.pending.as_ptr(),
                OPUS_FRAME_SAMPLES as i32,
                self.packet_buf.as_mut_ptr(),
                self.packet_buf.len() as i32,
            )
        };
        if written < 0 {
            return Err(WireError::unavailable(format!(
                "opus_encode_float failed (code {written})"
            )));
        }
        Ok(written as usize)
    }
}

impl Drop for OpusStreamEncoder {
    fn drop(&mut self) {
        unsafe { (self.lib.encoder_destroy)(self.handle) };
    }
}

struct OpusDecoderHandle {
    lib: &'static OpusLib,
    handle: *mut c_void,
}

impl OpusDecoderHandle {
    fn new() -> Result<Self, WireError> {
        let lib = opus_lib()?;
        let mut err_code: i32 = 0;
        let handle = unsafe { (lib.decoder_create)(OPUS_SAMPLE_RATE as i32, 1, &mut err_code) };
        if handle.is_null() || err_code != OPUS_OK {
            return Err(WireError::unavailable(format!(
                "opus_decoder_create failed (code {err_code})"
            )));
        }
        Ok(Self { lib, handle })
    }

    fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize, WireError> {
        let n = unsafe {
            (self.lib.decode_float)(
                self.handle,
                packet.as_ptr(),
                packet.len() as i32,
                out.as_mut_ptr(),
                out.len() as i32,
                0,
            )
        };
        if n < 0 {
            return Err(WireError::invalid_input(format!(
                "opus_decode_float failed (code {n})"
            )));
        }
        Ok(n as usize)
    }
}

impl Drop for OpusDecoderHandle {
    fn drop(&mut self) {
        unsafe { (self.lib.decoder_destroy)(self.handle) };
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust Ogg/Opus Muxer & Demuxer (RFC 3533 + RFC 7845)
// ---------------------------------------------------------------------------

fn ogg_crc32(data: &[u8]) -> u32 {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, slot) in t.iter_mut().enumerate() {
            let mut r = (i as u32) << 24;
            for _ in 0..8 {
                if (r & 0x8000_0000) != 0 {
                    r = (r << 1) ^ 0x04c1_1db7;
                } else {
                    r <<= 1;
                }
            }
            *slot = r;
        }
        t
    });
    let mut crc = 0u32;
    for &b in data {
        crc = (crc << 8) ^ table[((crc >> 24) as u8 ^ b) as usize];
    }
    crc
}

fn build_opus_head(pre_skip: u16, input_sample_rate: u32) -> Vec<u8> {
    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1); // version
    head.push(1); // mono channel count
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&input_sample_rate.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes()); // output gain
    head.push(0); // mapping family 0 (mono/stereo)
    head
}

fn build_opus_tags(vendor: &str) -> Vec<u8> {
    let mut tags = Vec::with_capacity(16 + vendor.len());
    tags.extend_from_slice(b"OpusTags");
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor.as_bytes());
    tags.extend_from_slice(&0u32.to_le_bytes()); // 0 user comments
    tags
}

fn write_ogg_page<W: Write>(
    writer: &mut W,
    header_type: u8,
    granule_position: u64,
    serial: u32,
    page_sequence: u32,
    packets: &[Vec<u8>],
) -> Result<(), WireError> {
    let mut lace: Vec<u8> = Vec::new();
    let mut body_len = 0usize;
    for pkt in packets {
        body_len += pkt.len();
        let mut rem = pkt.len();
        while rem >= 255 {
            lace.push(255);
            rem -= 255;
        }
        lace.push(rem as u8);
    }
    if lace.len() > 255 {
        return Err(WireError::unavailable(
            "Ogg page exceeded 255 lacing segments",
        ));
    }

    let mut page = Vec::with_capacity(27 + lace.len() + body_len);
    page.extend_from_slice(b"OggS");
    page.push(0); // stream_structure_version
    page.push(header_type);
    page.extend_from_slice(&granule_position.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&page_sequence.to_le_bytes());
    page.extend_from_slice(&0u32.to_le_bytes()); // checksum placeholder
    page.push(lace.len() as u8);
    page.extend_from_slice(&lace);
    for pkt in packets {
        page.extend_from_slice(pkt);
    }

    let crc = ogg_crc32(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    writer.write_all(&page).map_err(WireError::from)
}

/// Streaming Ogg/Opus container writer (RFC 3533 + RFC 7845).
pub struct OggOpusWriter<W: Write> {
    writer: W,
    serial: u32,
    page_seq: u32,
    granule: u64,
    buffered_packets: Vec<Vec<u8>>,
    buffered_segments: usize,
}

impl<W: Write> OggOpusWriter<W> {
    pub fn new(writer: W, serial: u32) -> Self {
        Self {
            writer,
            serial,
            page_seq: 0,
            granule: 0,
            buffered_packets: Vec::new(),
            buffered_segments: 0,
        }
    }

    pub fn write_headers(
        &mut self,
        pre_skip: u16,
        input_sample_rate: u32,
    ) -> Result<(), WireError> {
        let head = build_opus_head(pre_skip, input_sample_rate);
        let tags = build_opus_tags(concat!("whisperbook-voice ", env!("CARGO_PKG_VERSION")));
        write_ogg_page(&mut self.writer, 0x02, 0, self.serial, 0, &[head])?;
        write_ogg_page(&mut self.writer, 0x00, 0, self.serial, 1, &[tags])?;
        self.page_seq = 2;
        Ok(())
    }

    pub fn push_packet(&mut self, packet: &[u8]) -> Result<(), WireError> {
        let segs = (packet.len() / 255) + 1;
        // Flush page before exceeding 50 packets (~1 s) or 250 segments.
        if !self.buffered_packets.is_empty()
            && (self.buffered_packets.len() >= 50 || self.buffered_segments + segs > 250)
        {
            self.flush_page(0x00, self.granule)?;
        }
        self.granule = self.granule.saturating_add(OPUS_FRAME_SAMPLES as u64);
        self.buffered_packets.push(packet.to_vec());
        self.buffered_segments += segs;
        Ok(())
    }

    fn flush_page(&mut self, header_type: u8, granule: u64) -> Result<(), WireError> {
        if self.buffered_packets.is_empty() && (header_type & 0x04) == 0 {
            return Ok(());
        }
        write_ogg_page(
            &mut self.writer,
            header_type,
            granule,
            self.serial,
            self.page_seq,
            &self.buffered_packets,
        )?;
        self.page_seq = self.page_seq.saturating_add(1);
        self.buffered_packets.clear();
        self.buffered_segments = 0;
        Ok(())
    }

    /// Finalize stream with EOS page carrying exact end-trimmed granule (`pre_skip + total_48k`).
    pub fn finish(mut self, final_granule: u64) -> Result<W, WireError> {
        self.flush_page(0x04, final_granule)?;
        self.writer.flush().map_err(WireError::from)?;
        Ok(self.writer)
    }
}

/// Encoded Ogg/Opus result for one take or preview.
pub struct EncodedOpus {
    pub bytes: Vec<u8>,
    pub sample_rate: u32,
    pub sample_frames: usize,
    pub pre_skip_frames: u16,
}

/// Resample mono PCM16 to 48 kHz and encode as a compliant Ogg/Opus byte stream.
pub fn encode_ogg_opus(pcm: &[i16], src_rate: u32) -> Result<EncodedOpus, WireError> {
    if pcm.is_empty() || !(8000..=48000).contains(&src_rate) {
        return Err(WireError::invalid_input(
            "expected nonempty mono PCM at 8000–48000 Hz",
        ));
    }
    let pcm_48k = resample_mono_i16(pcm, src_rate, OPUS_SAMPLE_RATE);
    let mut encoder = OpusStreamEncoder::new(OPUS_DEFAULT_BITRATE)?;
    let pre_skip = encoder.pre_skip();
    let mut muxer = OggOpusWriter::new(Vec::with_capacity(pcm_48k.len() / 6 + 256), 0x5742_3230);
    muxer.write_headers(pre_skip, src_rate)?;
    encoder.push_pcm_48k(&pcm_48k, |pkt| muxer.push_packet(pkt))?;
    let (pre_skip, total_48k) = encoder.finish(|pkt| muxer.push_packet(pkt))?;
    let final_granule = u64::from(pre_skip).saturating_add(total_48k);
    let bytes = muxer.finish(final_granule)?;
    Ok(EncodedOpus {
        bytes,
        sample_rate: OPUS_SAMPLE_RATE,
        sample_frames: total_48k as usize,
        pre_skip_frames: pre_skip,
    })
}

/// Decoded Ogg/Opus metadata + raw packets.
pub struct OggOpusInfo {
    pub pre_skip: u16,
    pub input_sample_rate: u32,
    pub eos_granule: u64,
    pub packets: Vec<Vec<u8>>,
}

/// Parse and CRC-verify an Ogg/Opus container into its `OpusHead` metadata and audio packets.
pub fn demux_ogg_opus(bytes: &[u8]) -> Result<OggOpusInfo, WireError> {
    let mut pos = 0usize;
    let mut pre_skip = None;
    let mut input_sample_rate = OPUS_SAMPLE_RATE;
    let mut saw_tags = false;
    let mut eos_granule = 0u64;
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut current_packet: Vec<u8> = Vec::new();

    while pos < bytes.len() {
        if pos + 27 > bytes.len() || &bytes[pos..pos + 4] != b"OggS" {
            return Err(WireError::invalid_input("invalid OggS page magic"));
        }
        let header_type = bytes[pos + 5];
        let granule = u64::from_le_bytes(bytes[pos + 6..pos + 14].try_into().unwrap());
        let expected_crc = u32::from_le_bytes(bytes[pos + 22..pos + 26].try_into().unwrap());
        let page_segments = bytes[pos + 26] as usize;
        let seg_start = pos + 27;
        let body_start = seg_start + page_segments;
        if body_start > bytes.len() {
            return Err(WireError::invalid_input("truncated Ogg segment table"));
        }
        let body_len: usize = bytes[seg_start..body_start]
            .iter()
            .map(|&b| usize::from(b))
            .sum();
        let page_end = body_start + body_len;
        if page_end > bytes.len() {
            return Err(WireError::invalid_input("truncated Ogg page body"));
        }

        // Verify page CRC-32 with checksum bytes zeroed.
        let mut check = bytes[pos..page_end].to_vec();
        check[22..26].fill(0);
        if ogg_crc32(&check) != expected_crc {
            return Err(WireError::integrity_failure("Ogg page CRC-32 mismatch"));
        }

        let mut cursor = body_start;
        for &lacing in &bytes[seg_start..body_start] {
            let len = usize::from(lacing);
            current_packet.extend_from_slice(&bytes[cursor..cursor + len]);
            cursor += len;
            if lacing < 255 {
                let pkt = std::mem::take(&mut current_packet);
                if pre_skip.is_none() {
                    if pkt.len() < 19 || &pkt[..8] != b"OpusHead" {
                        return Err(WireError::invalid_input("missing OpusHead header"));
                    }
                    if pkt[9] != 1 {
                        return Err(WireError::invalid_input(
                            "expected mono OpusHead (channels == 1)",
                        ));
                    }
                    pre_skip = Some(u16::from_le_bytes([pkt[10], pkt[11]]));
                    input_sample_rate = u32::from_le_bytes([pkt[12], pkt[13], pkt[14], pkt[15]]);
                } else if !saw_tags {
                    if pkt.len() < 8 || &pkt[..8] != b"OpusTags" {
                        return Err(WireError::invalid_input("missing OpusTags header"));
                    }
                    saw_tags = true;
                } else {
                    packets.push(pkt);
                }
            }
        }
        if (header_type & 0x04) != 0 {
            eos_granule = granule;
        }
        pos = page_end;
    }

    let pre_skip = pre_skip.ok_or_else(|| WireError::invalid_input("empty Ogg/Opus stream"))?;
    if !saw_tags || packets.is_empty() {
        return Err(WireError::invalid_input(
            "Ogg/Opus stream missing tags or audio packets",
        ));
    }
    Ok(OggOpusInfo {
        pre_skip,
        input_sample_rate,
        eos_granule,
        packets,
    })
}

/// Decode an Ogg/Opus byte stream to exact pre-skip/EOS-trimmed mono 48 kHz PCM16 samples.
/// Returns `(pcm_48k, sample_rate=48000, pre_skip)`.
pub fn decode_ogg_opus(bytes: &[u8]) -> Result<(Vec<i16>, u32, u16), WireError> {
    let info = demux_ogg_opus(bytes)?;
    let mut decoder = OpusDecoderHandle::new()?;
    let mut frame_buf = vec![0.0f32; 5760]; // max Opus frame (120 ms at 48 kHz)
    let mut raw_pcm: Vec<i16> = Vec::with_capacity(info.packets.len() * OPUS_FRAME_SAMPLES);

    for pkt in &info.packets {
        let decoded = decoder.decode(pkt, &mut frame_buf)?;
        for &s in &frame_buf[..decoded] {
            raw_pcm.push((s.clamp(-1.0, 1.0) * 32767.0).round() as i16);
        }
    }

    let skip = usize::from(info.pre_skip).min(raw_pcm.len());
    let expected_end = if info.eos_granule > u64::from(info.pre_skip) {
        (info.eos_granule as usize).min(raw_pcm.len())
    } else {
        raw_pcm.len()
    };
    let trimmed = if expected_end >= skip {
        raw_pcm[skip..expected_end].to_vec()
    } else {
        Vec::new()
    };
    if trimmed.is_empty() {
        return Err(WireError::invalid_input("decoded Ogg/Opus audio is empty"));
    }
    Ok((trimmed, OPUS_SAMPLE_RATE, info.pre_skip))
}

// ---------------------------------------------------------------------------
// Pure-Rust Streaming M4B (ISO BMFF / Opus-in-MP4) Audiobook Muxer
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ChapterMarker {
    pub chapter_id: String,
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct M4bMetadata<'a> {
    pub title: Option<&'a str>,
    pub author: Option<&'a str>,
    pub cover_bytes: Option<&'a [u8]>,
}

fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn mp4_full_box(fourcc: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let size = (12 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(fourcc);
    out.push(version);
    out.push(((flags >> 16) & 0xff) as u8);
    out.push(((flags >> 8) & 0xff) as u8);
    out.push((flags & 0xff) as u8);
    out.extend_from_slice(payload);
    out
}

fn ilst_text_item(fourcc: &[u8; 4], text: &str) -> Vec<u8> {
    let mut data_payload = Vec::with_capacity(8 + text.len());
    data_payload.extend_from_slice(&1u32.to_be_bytes()); // UTF-8
    data_payload.extend_from_slice(&0u32.to_be_bytes()); // locale 0
    data_payload.extend_from_slice(text.as_bytes());
    let data = mp4_box(b"data", &data_payload);
    mp4_box(fourcc, &data)
}

fn ilst_cover_item(bytes: &[u8]) -> Vec<u8> {
    // 14 = PNG, 13 = JPEG (default JPEG when signature isn't PNG).
    let data_type: u32 = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        14
    } else {
        13
    };
    let mut data_payload = Vec::with_capacity(8 + bytes.len());
    data_payload.extend_from_slice(&data_type.to_be_bytes());
    data_payload.extend_from_slice(&0u32.to_be_bytes());
    data_payload.extend_from_slice(bytes);
    let data = mp4_box(b"data", &data_payload);
    mp4_box(b"covr", &data)
}

fn build_ftyp() -> Vec<u8> {
    let mut p = Vec::with_capacity(20);
    p.extend_from_slice(b"M4B ");
    p.extend_from_slice(&0u32.to_be_bytes());
    p.extend_from_slice(b"M4B ");
    p.extend_from_slice(b"mp42");
    p.extend_from_slice(b"isom");
    p.extend_from_slice(b"iso2");
    mp4_box(b"ftyp", &p)
}

const CHUNK_SAMPLES: usize = 50; // 1.0 second per chunk for fast seeking

#[allow(clippy::too_many_arguments)]
fn build_moov(
    pre_skip: u16,
    total_48k_samples: u64,
    packet_sizes: &[u32],
    chunk_offsets: &[u64],
    chapters: &[ChapterMarker],
    metadata: &M4bMetadata<'_>,
) -> Vec<u8> {
    let packet_count = packet_sizes.len() as u32;
    let encoded_samples = u64::from(packet_count) * OPUS_FRAME_SAMPLES as u64;

    // 1. mvhd (version 1, 64-bit duration)
    let mut mvhd_p = Vec::with_capacity(108);
    mvhd_p.extend_from_slice(&0u64.to_be_bytes()); // creation
    mvhd_p.extend_from_slice(&0u64.to_be_bytes()); // modification
    mvhd_p.extend_from_slice(&OPUS_SAMPLE_RATE.to_be_bytes());
    mvhd_p.extend_from_slice(&total_48k_samples.to_be_bytes());
    mvhd_p.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
    mvhd_p.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    mvhd_p.extend_from_slice(&[0u8; 10]); // reserved
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        mvhd_p.extend_from_slice(&v.to_be_bytes());
    }
    mvhd_p.extend_from_slice(&[0u8; 24]); // pre_defined
    mvhd_p.extend_from_slice(&2u32.to_be_bytes()); // next_track_ID
    let mvhd = mp4_full_box(b"mvhd", 1, 0, &mvhd_p);

    // 2. tkhd (version 1, flags=3 enabled|in_movie)
    let mut tkhd_p = Vec::with_capacity(92);
    tkhd_p.extend_from_slice(&0u64.to_be_bytes());
    tkhd_p.extend_from_slice(&0u64.to_be_bytes());
    tkhd_p.extend_from_slice(&1u32.to_be_bytes()); // track_ID
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // reserved
    tkhd_p.extend_from_slice(&total_48k_samples.to_be_bytes());
    tkhd_p.extend_from_slice(&[0u8; 8]); // reserved
    tkhd_p.extend_from_slice(&0i16.to_be_bytes()); // layer
    tkhd_p.extend_from_slice(&0i16.to_be_bytes()); // alternate_group
    tkhd_p.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
    tkhd_p.extend_from_slice(&0u16.to_be_bytes());
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        tkhd_p.extend_from_slice(&v.to_be_bytes());
    }
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // width
    tkhd_p.extend_from_slice(&0u32.to_be_bytes()); // height
    let tkhd = mp4_full_box(b"tkhd", 1, 3, &tkhd_p);

    // 3. edts -> elst (Opus pre-skip edit list)
    let mut elst_p = Vec::with_capacity(24);
    elst_p.extend_from_slice(&1u32.to_be_bytes());
    elst_p.extend_from_slice(&total_48k_samples.to_be_bytes());
    elst_p.extend_from_slice(&i64::from(pre_skip).to_be_bytes());
    elst_p.extend_from_slice(&1i16.to_be_bytes());
    elst_p.extend_from_slice(&0i16.to_be_bytes());
    let edts = mp4_box(b"edts", &mp4_full_box(b"elst", 1, 0, &elst_p));

    // 4. mdia -> mdhd + hdlr + minf
    let mut mdhd_p = Vec::with_capacity(32);
    mdhd_p.extend_from_slice(&0u64.to_be_bytes());
    mdhd_p.extend_from_slice(&0u64.to_be_bytes());
    mdhd_p.extend_from_slice(&OPUS_SAMPLE_RATE.to_be_bytes());
    mdhd_p.extend_from_slice(&encoded_samples.to_be_bytes());
    mdhd_p.extend_from_slice(&0x55c4u16.to_be_bytes()); // "und"
    mdhd_p.extend_from_slice(&0u16.to_be_bytes());
    let mdhd = mp4_full_box(b"mdhd", 1, 0, &mdhd_p);

    let mut hdlr_p = Vec::with_capacity(33);
    hdlr_p.extend_from_slice(&0u32.to_be_bytes());
    hdlr_p.extend_from_slice(b"soun");
    hdlr_p.extend_from_slice(&[0u8; 12]);
    hdlr_p.extend_from_slice(b"SoundHandler\0");
    let hdlr = mp4_full_box(b"hdlr", 0, 0, &hdlr_p);

    let smhd = mp4_full_box(b"smhd", 0, 0, &[0u8; 4]);
    let url_box = mp4_full_box(b"url ", 0, 1, &[]);
    let mut dref_p = Vec::with_capacity(4 + url_box.len());
    dref_p.extend_from_slice(&1u32.to_be_bytes());
    dref_p.extend_from_slice(&url_box);
    let dinf = mp4_box(b"dinf", &mp4_full_box(b"dref", 0, 0, &dref_p));

    // stsd -> Opus -> dOps
    let mut dops_p = Vec::with_capacity(11);
    dops_p.push(0); // Version 0
    dops_p.push(1); // OutputChannelCount = 1 (mono)
    dops_p.extend_from_slice(&pre_skip.to_be_bytes());
    dops_p.extend_from_slice(&OPUS_SAMPLE_RATE.to_be_bytes());
    dops_p.extend_from_slice(&0i16.to_be_bytes()); // OutputGain
    dops_p.push(0); // ChannelMappingFamily = 0
    let dops = mp4_box(b"dOps", &dops_p);

    let mut opus_entry_p = Vec::with_capacity(28 + dops.len());
    opus_entry_p.extend_from_slice(&[0u8; 6]); // reserved
    opus_entry_p.extend_from_slice(&1u16.to_be_bytes()); // data_reference_index
    opus_entry_p.extend_from_slice(&[0u8; 8]); // reserved
    opus_entry_p.extend_from_slice(&1u16.to_be_bytes()); // channelcount
    opus_entry_p.extend_from_slice(&16u16.to_be_bytes()); // samplesize
    opus_entry_p.extend_from_slice(&0u16.to_be_bytes()); // pre_defined
    opus_entry_p.extend_from_slice(&0u16.to_be_bytes()); // reserved
    opus_entry_p.extend_from_slice(&(OPUS_SAMPLE_RATE << 16).to_be_bytes());
    opus_entry_p.extend_from_slice(&dops);
    let opus_entry = mp4_box(b"Opus", &opus_entry_p);

    let mut stsd_p = Vec::with_capacity(4 + opus_entry.len());
    stsd_p.extend_from_slice(&1u32.to_be_bytes());
    stsd_p.extend_from_slice(&opus_entry);
    let stsd = mp4_full_box(b"stsd", 0, 0, &stsd_p);

    // stts
    let mut stts_p = Vec::with_capacity(12);
    stts_p.extend_from_slice(&1u32.to_be_bytes());
    stts_p.extend_from_slice(&packet_count.to_be_bytes());
    stts_p.extend_from_slice(&(OPUS_FRAME_SAMPLES as u32).to_be_bytes());
    let stts = mp4_full_box(b"stts", 0, 0, &stts_p);

    // stsc (chunks of CHUNK_SAMPLES packets)
    let full_chunks = packet_sizes.len() / CHUNK_SAMPLES;
    let remainder = packet_sizes.len() % CHUNK_SAMPLES;
    let mut stsc_entries: Vec<(u32, u32, u32)> = Vec::new();
    if full_chunks > 0 {
        stsc_entries.push((1, CHUNK_SAMPLES as u32, 1));
        if remainder > 0 {
            stsc_entries.push(((full_chunks + 1) as u32, remainder as u32, 1));
        }
    } else if remainder > 0 {
        stsc_entries.push((1, remainder as u32, 1));
    }
    let mut stsc_p = Vec::with_capacity(4 + stsc_entries.len() * 12);
    stsc_p.extend_from_slice(&(stsc_entries.len() as u32).to_be_bytes());
    for (first, count, desc) in stsc_entries {
        stsc_p.extend_from_slice(&first.to_be_bytes());
        stsc_p.extend_from_slice(&count.to_be_bytes());
        stsc_p.extend_from_slice(&desc.to_be_bytes());
    }
    let stsc = mp4_full_box(b"stsc", 0, 0, &stsc_p);

    // stsz
    let mut stsz_p = Vec::with_capacity(8 + packet_sizes.len() * 4);
    stsz_p.extend_from_slice(&0u32.to_be_bytes()); // variable size
    stsz_p.extend_from_slice(&packet_count.to_be_bytes());
    for &sz in packet_sizes {
        stsz_p.extend_from_slice(&sz.to_be_bytes());
    }
    let stsz = mp4_full_box(b"stsz", 0, 0, &stsz_p);

    // co64 (64-bit chunk offsets for multi-GB audiobook safety)
    let mut co64_p = Vec::with_capacity(4 + chunk_offsets.len() * 8);
    co64_p.extend_from_slice(&(chunk_offsets.len() as u32).to_be_bytes());
    for &off in chunk_offsets {
        co64_p.extend_from_slice(&off.to_be_bytes());
    }
    let co64 = mp4_full_box(b"co64", 0, 0, &co64_p);

    // sgpd + sbgp (Opus 80 ms / -4 packet pre-roll compliance)
    let mut sgpd_p = Vec::with_capacity(14);
    sgpd_p.extend_from_slice(b"roll");
    sgpd_p.extend_from_slice(&2u32.to_be_bytes()); // default_length = 2 bytes
    sgpd_p.extend_from_slice(&1u32.to_be_bytes()); // entry_count = 1
    sgpd_p.extend_from_slice(&(-4i16).to_be_bytes()); // -4 packets = -80 ms
    let sgpd = mp4_full_box(b"sgpd", 1, 0, &sgpd_p);

    let mut sbgp_p = Vec::with_capacity(16);
    sbgp_p.extend_from_slice(b"roll");
    sbgp_p.extend_from_slice(&1u32.to_be_bytes());
    sbgp_p.extend_from_slice(&packet_count.to_be_bytes());
    sbgp_p.extend_from_slice(&1u32.to_be_bytes());
    let sbgp = mp4_full_box(b"sbgp", 0, 0, &sbgp_p);

    let mut stbl_p = Vec::new();
    stbl_p.extend_from_slice(&stsd);
    stbl_p.extend_from_slice(&stts);
    stbl_p.extend_from_slice(&stsc);
    stbl_p.extend_from_slice(&stsz);
    stbl_p.extend_from_slice(&co64);
    stbl_p.extend_from_slice(&sgpd);
    stbl_p.extend_from_slice(&sbgp);
    let stbl = mp4_box(b"stbl", &stbl_p);

    let mut minf_p = Vec::new();
    minf_p.extend_from_slice(&smhd);
    minf_p.extend_from_slice(&dinf);
    minf_p.extend_from_slice(&stbl);
    let minf = mp4_box(b"minf", &minf_p);

    let mut mdia_p = Vec::new();
    mdia_p.extend_from_slice(&mdhd);
    mdia_p.extend_from_slice(&hdlr);
    mdia_p.extend_from_slice(&minf);
    let mdia = mp4_box(b"mdia", &mdia_p);

    let mut trak_p = Vec::new();
    trak_p.extend_from_slice(&tkhd);
    trak_p.extend_from_slice(&edts);
    trak_p.extend_from_slice(&mdia);
    let trak = mp4_box(b"trak", &trak_p);

    // 5. udta -> chpl (Nero chapters) + meta/ilst (title, author, cover, tool)
    let mut udta_p = Vec::new();
    if !chapters.is_empty() {
        let capped = chapters.len().min(255);
        let mut chpl_p = Vec::new();
        chpl_p.extend_from_slice(&0u32.to_be_bytes()); // v1 reserved
        chpl_p.push(capped as u8);
        for ch in chapters.iter().take(capped) {
            // Nero chapter timestamps are in 100-nanosecond units (1 ms = 10_000 units).
            let start_100ns = ch.start_ms.saturating_mul(10_000);
            chpl_p.extend_from_slice(&start_100ns.to_be_bytes());
            let mut title_bytes = ch.title.as_bytes();
            if title_bytes.len() > 255 {
                let mut end = 255;
                while !ch.title.is_char_boundary(end) {
                    end -= 1;
                }
                title_bytes = &ch.title.as_bytes()[..end];
            }
            chpl_p.push(title_bytes.len() as u8);
            chpl_p.extend_from_slice(title_bytes);
        }
        udta_p.extend_from_slice(&mp4_full_box(b"chpl", 1, 0, &chpl_p));
    }

    let mut ilst_p = Vec::new();
    if let Some(title) = metadata.title {
        ilst_p.extend_from_slice(&ilst_text_item(b"\xa9nam", title));
    }
    if let Some(author) = metadata.author {
        ilst_p.extend_from_slice(&ilst_text_item(b"\xa9ART", author));
    }
    ilst_p.extend_from_slice(&ilst_text_item(
        b"\xa9too",
        concat!("whisperbook-voice ", env!("CARGO_PKG_VERSION")),
    ));
    if let Some(cover) = metadata.cover_bytes {
        ilst_p.extend_from_slice(&ilst_cover_item(cover));
    }
    let ilst = mp4_box(b"ilst", &ilst_p);

    let mut meta_hdlr_p = Vec::with_capacity(21);
    meta_hdlr_p.extend_from_slice(&0u32.to_be_bytes());
    meta_hdlr_p.extend_from_slice(b"mdir");
    meta_hdlr_p.extend_from_slice(b"appl");
    meta_hdlr_p.extend_from_slice(&[0u8; 8]);
    meta_hdlr_p.push(0);
    let meta_hdlr = mp4_full_box(b"hdlr", 0, 0, &meta_hdlr_p);

    let mut meta_p = Vec::with_capacity(meta_hdlr.len() + ilst.len());
    meta_p.extend_from_slice(&meta_hdlr);
    meta_p.extend_from_slice(&ilst);
    udta_p.extend_from_slice(&mp4_full_box(b"meta", 0, 0, &meta_p));
    let udta = mp4_box(b"udta", &udta_p);

    let mut moov_p = Vec::with_capacity(mvhd.len() + trak.len() + udta.len());
    moov_p.extend_from_slice(&mvhd);
    moov_p.extend_from_slice(&trak);
    moov_p.extend_from_slice(&udta);
    mp4_box(b"moov", &moov_p)
}

/// Streaming M4B builder that spools raw Opus packets to a temporary file on disk
/// (holding only ~4 bytes per 20 ms packet in RAM) and writes fast-start `ftyp + moov + mdat`.
pub struct StreamingM4bMuxer {
    encoder: OpusStreamEncoder,
    mdat_tmp: BufWriter<File>,
    packet_sizes: Vec<u32>,
    relative_chunk_offsets: Vec<u64>,
    mdat_bytes: u64,
}

impl StreamingM4bMuxer {
    pub fn new(work_dir: &Path) -> Result<Self, WireError> {
        let encoder = OpusStreamEncoder::new(OPUS_DEFAULT_BITRATE)?;
        let tmp = tempfile::tempfile_in(work_dir).map_err(WireError::from)?;
        Ok(Self {
            encoder,
            mdat_tmp: BufWriter::new(tmp),
            packet_sizes: Vec::new(),
            relative_chunk_offsets: Vec::new(),
            mdat_bytes: 0,
        })
    }

    pub fn push_pcm_48k(&mut self, pcm_48k: &[i16]) -> Result<(), WireError> {
        let mdat_tmp = &mut self.mdat_tmp;
        let packet_sizes = &mut self.packet_sizes;
        let rel_chunks = &mut self.relative_chunk_offsets;
        let mdat_bytes = &mut self.mdat_bytes;
        self.encoder.push_pcm_48k(pcm_48k, |pkt| {
            if packet_sizes.len().is_multiple_of(CHUNK_SAMPLES) {
                rel_chunks.push(*mdat_bytes);
            }
            mdat_tmp.write_all(pkt).map_err(WireError::from)?;
            packet_sizes.push(pkt.len() as u32);
            *mdat_bytes = mdat_bytes.saturating_add(pkt.len() as u64);
            Ok(())
        })
    }

    pub fn push_silence_48k(&mut self, count: usize) -> Result<(), WireError> {
        let mdat_tmp = &mut self.mdat_tmp;
        let packet_sizes = &mut self.packet_sizes;
        let rel_chunks = &mut self.relative_chunk_offsets;
        let mdat_bytes = &mut self.mdat_bytes;
        self.encoder.push_silence_48k(count, |pkt| {
            if packet_sizes.len().is_multiple_of(CHUNK_SAMPLES) {
                rel_chunks.push(*mdat_bytes);
            }
            mdat_tmp.write_all(pkt).map_err(WireError::from)?;
            packet_sizes.push(pkt.len() as u32);
            *mdat_bytes = mdat_bytes.saturating_add(pkt.len() as u64);
            Ok(())
        })
    }

    pub fn total_48k_samples(&self) -> u64 {
        self.encoder.total_input_samples()
    }

    /// Finalize Opus encoding and stream fast-start `ftyp + moov + mdat` into `dest`.
    pub fn finish_into<W: Write>(
        mut self,
        dest: &mut W,
        chapters: &[ChapterMarker],
        metadata: &M4bMetadata<'_>,
    ) -> Result<(), WireError> {
        let mdat_tmp = &mut self.mdat_tmp;
        let packet_sizes = &mut self.packet_sizes;
        let rel_chunks = &mut self.relative_chunk_offsets;
        let mdat_bytes = &mut self.mdat_bytes;
        let (pre_skip, total_48k_samples) = self.encoder.finish(|pkt| {
            if packet_sizes.len().is_multiple_of(CHUNK_SAMPLES) {
                rel_chunks.push(*mdat_bytes);
            }
            mdat_tmp.write_all(pkt).map_err(WireError::from)?;
            packet_sizes.push(pkt.len() as u32);
            *mdat_bytes = mdat_bytes.saturating_add(pkt.len() as u64);
            Ok(())
        })?;
        if self.packet_sizes.is_empty() {
            return Err(WireError::invalid_input(
                "cannot export empty M4B audiobook",
            ));
        }

        let mut raw_mdat = self
            .mdat_tmp
            .into_inner()
            .map_err(|e| WireError::unavailable(format!("mdat flush failed: {e}")))?;
        raw_mdat.seek(SeekFrom::Start(0)).map_err(WireError::from)?;

        let ftyp = build_ftyp();
        // Probe exact moov length with placeholder chunk offsets (co64 is fixed 8 bytes/chunk).
        let placeholder_moov = build_moov(
            pre_skip,
            total_48k_samples,
            &self.packet_sizes,
            &self.relative_chunk_offsets,
            chapters,
            metadata,
        );
        // 64-bit mdat header: 4 bytes size=1 + 4 bytes "mdat" + 8 bytes largesize = 16 bytes.
        let mdat_header_len = 16u64;
        let mdat_payload_offset =
            ftyp.len() as u64 + placeholder_moov.len() as u64 + mdat_header_len;
        let final_chunks: Vec<u64> = self
            .relative_chunk_offsets
            .iter()
            .map(|&rel| rel + mdat_payload_offset)
            .collect();
        let moov = build_moov(
            pre_skip,
            total_48k_samples,
            &self.packet_sizes,
            &final_chunks,
            chapters,
            metadata,
        );
        debug_assert_eq!(moov.len(), placeholder_moov.len());

        dest.write_all(&ftyp).map_err(WireError::from)?;
        dest.write_all(&moov).map_err(WireError::from)?;
        let mdat_total_size = mdat_header_len.saturating_add(self.mdat_bytes);
        dest.write_all(&1u32.to_be_bytes())
            .map_err(WireError::from)?;
        dest.write_all(b"mdat").map_err(WireError::from)?;
        dest.write_all(&mdat_total_size.to_be_bytes())
            .map_err(WireError::from)?;

        io::copy(&mut raw_mdat, dest).map_err(WireError::from)?;
        dest.flush().map_err(WireError::from)?;
        Ok(())
    }
}

/// Wrapper computing SHA-256 and exact byte count while streaming directly to disk, enforcing
/// optional `max_output_bytes` limits cleanly in O(1) RAM.
pub struct HashingFileWriter<W: Write> {
    inner: W,
    hasher: Sha256,
    written: u64,
    max_bytes: Option<u64>,
}

impl<W: Write> HashingFileWriter<W> {
    pub fn new(inner: W, max_bytes: Option<u64>) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            written: 0,
            max_bytes,
        }
    }

    pub fn finish(mut self) -> Result<(W, String, u64), WireError> {
        self.inner.flush().map_err(WireError::from)?;
        let digest = hex_lower(&self.hasher.finalize());
        Ok((self.inner, digest, self.written))
    }
}

impl<W: Write> Write for HashingFileWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let next = self.written.saturating_add(buf.len() as u64);
        if let Some(limit) = self.max_bytes {
            if next > limit {
                return Err(io::Error::other(format!(
                    "streaming export exceeded max_output_bytes ({next} > {limit})"
                )));
            }
        }
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.written = self.written.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Commit a finished temporary file into `<store_root>/objects/<sha256>` atomically
/// (no-clobber), checking for digest collisions in O(1) RAM if the target already exists.
pub fn commit_streamed_object(
    store_root: &Path,
    tmp: tempfile::NamedTempFile,
    schema_id: &str,
    schema_version: u32,
    media_type: &str,
    sha256: String,
    byte_length: u64,
) -> Result<ArtifactRef, WireError> {
    let objects = store_root.join("objects");
    std::fs::create_dir_all(&objects)?;
    tmp.as_file().sync_all()?;

    let dest = objects.join(&sha256);
    let tmp_path = tmp.into_temp_path();
    match commit_no_replace(tmp_path.as_ref(), &dest) {
        Ok(()) => {
            let _ = tmp_path.close();
            if let Ok(dir) = File::open(&objects) {
                let _ = dir.sync_all();
            }
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let _ = tmp_path.close();
            let existing = File::open(&dest)?;
            if existing.metadata()?.len() != byte_length {
                return Err(WireError::integrity_failure(format!(
                    "digest collision on streamed object {sha256}"
                )));
            }
            let (actual_sha, actual_len) =
                whisperbook_wire::jcs::sha256_reader(existing, byte_length.saturating_add(1))?;
            if actual_len != byte_length || actual_sha != sha256 {
                return Err(WireError::integrity_failure(format!(
                    "digest collision on streamed object {sha256}"
                )));
            }
        }
        Err(e) => {
            let _ = tmp_path.close();
            return Err(WireError::from(e));
        }
    }

    Ok(ArtifactRef {
        schema_id: schema_id.to_string(),
        schema_version,
        sha256,
        media_type: media_type.to_string(),
        byte_length,
    })
}

#[cfg(any(target_os = "android", target_os = "linux"))]
fn commit_no_replace(tmp: &Path, dest: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let tmp_c = CString::new(tmp.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    let dest_c = CString::new(dest.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            tmp_c.as_ptr(),
            libc::AT_FDCWD,
            dest_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "android", target_os = "linux")))]
fn commit_no_replace(tmp: &Path, dest: &Path) -> io::Result<()> {
    std::fs::hard_link(tmp, dest)
}

/// Stream a mono PCM16 WAV file directly to disk without holding the entire file in memory.
/// Caller pushes slices via `feed` and finishes with `finalize()`.
pub struct StreamingWavWriter {
    tmp_path: tempfile::TempPath,
    writer: hound::WavWriter<BufWriter<File>>,
    sample_rate: u32,
}

impl StreamingWavWriter {
    pub fn new(work_dir: &Path, sample_rate: u32) -> Result<Self, WireError> {
        let tmp = tempfile::NamedTempFile::new_in(work_dir)?;
        let (file, tmp_path) = tmp.into_parts();
        let writer = hound::WavWriter::new(
            BufWriter::new(file),
            hound::WavSpec {
                channels: 1,
                sample_rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .map_err(|e| WireError::unavailable(format!("WAV init error: {e}")))?;
        Ok(Self {
            tmp_path,
            writer,
            sample_rate,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn push_pcm(&mut self, pcm: &[i16]) -> Result<(), WireError> {
        for &s in pcm {
            self.writer
                .write_sample(s)
                .map_err(|e| WireError::unavailable(format!("WAV sample write error: {e}")))?;
        }
        Ok(())
    }

    pub fn push_silence(&mut self, count: usize) -> Result<(), WireError> {
        for _ in 0..count {
            self.writer
                .write_sample(0i16)
                .map_err(|e| WireError::unavailable(format!("WAV silence write error: {e}")))?;
        }
        Ok(())
    }

    /// Finalize the RIFF header, compute streaming SHA-256, and commit into `store_root/objects/`.
    pub fn commit(
        self,
        store_root: &Path,
        schema_id: &str,
        schema_version: u32,
        max_output_bytes: Option<u64>,
    ) -> Result<ArtifactRef, WireError> {
        self.writer
            .finalize()
            .map_err(|e| WireError::unavailable(format!("WAV finalize error: {e}")))?;
        let mut f = File::open(&self.tmp_path)?;
        let len = f.metadata()?.len();
        if let Some(limit) = max_output_bytes {
            if len > limit {
                return Err(WireError::resource_exhausted(format!(
                    "WAV export ({len} bytes) exceeds max_output_bytes ({limit})"
                )));
            }
        }
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 65536];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let sha = hex_lower(&hasher.finalize());
        f.sync_all()?;

        let objects = store_root.join("objects");
        std::fs::create_dir_all(&objects)?;
        let dest = objects.join(&sha);
        match commit_no_replace(self.tmp_path.as_ref(), &dest) {
            Ok(()) => {
                let _ = self.tmp_path.close();
                if let Ok(dir) = File::open(&objects) {
                    let _ = dir.sync_all();
                }
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let _ = self.tmp_path.close();
                let existing = File::open(&dest)?;
                let (actual_sha, actual_len) =
                    whisperbook_wire::jcs::sha256_reader(existing, len.saturating_add(1))?;
                if actual_len != len || actual_sha != sha {
                    return Err(WireError::integrity_failure(format!(
                        "digest collision on streamed WAV {sha}"
                    )));
                }
            }
            Err(e) => {
                let _ = self.tmp_path.close();
                return Err(WireError::from(e));
            }
        }
        Ok(ArtifactRef {
            schema_id: schema_id.to_string(),
            schema_version,
            sha256: sha,
            media_type: "audio/wav".to_string(),
            byte_length: len,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;
    use std::process::Command;

    fn tone(rate: u32, seconds: f64, freq: f64) -> Vec<i16> {
        let n = (f64::from(rate) * seconds).round() as usize;
        (0..n)
            .map(|i| ((i as f64 * freq * TAU / f64::from(rate)).sin() * 12_000.0).round() as i16)
            .collect()
    }

    #[test]
    fn resampler_preserves_duration_and_identity() {
        let pcm = tone(44_100, 0.5, 440.0);
        assert_eq!(resample_mono_i16(&pcm, 44_100, 44_100), pcm);
        let up = resample_mono_i16(&pcm, 44_100, 48_000);
        assert_eq!(up.len(), 24_000);
    }

    #[test]
    fn ogg_opus_roundtrip_and_optional_ffmpeg_verify() {
        if !opus_available() {
            return;
        }
        let pcm = tone(44_100, 0.75, 440.0);
        let enc = encode_ogg_opus(&pcm, 44_100).unwrap();
        assert_eq!(enc.sample_rate, 48_000);
        assert_eq!(enc.sample_frames, 36_000);
        assert!(enc.pre_skip_frames > 0);
        assert!(enc.bytes.starts_with(b"OggS"));

        let (dec, rate, pre_skip) = decode_ogg_opus(&enc.bytes).unwrap();
        assert_eq!(rate, 48_000);
        assert_eq!(pre_skip, enc.pre_skip_frames);
        assert_eq!(dec.len(), enc.sample_frames);

        // Verify with ffmpeg if available on host.
        if let Ok(ffmpeg) = Command::new("ffmpeg").arg("-version").output() {
            if ffmpeg.status.success() {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("take.ogg");
                std::fs::write(&path, &enc.bytes).unwrap();
                let out = Command::new("ffmpeg")
                    .args(["-v", "error", "-i"])
                    .arg(&path)
                    .args(["-f", "null", "-"])
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "ffmpeg rejected Ogg/Opus: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
    }

    #[test]
    fn streaming_m4b_with_chapters_and_cover_verifies_with_ffprobe() {
        if !opus_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut muxer = StreamingM4bMuxer::new(dir.path()).unwrap();
        let ch1 = tone(48_000, 1.2, 440.0);
        let ch2 = tone(48_000, 1.3, 554.37);
        muxer.push_pcm_48k(&ch1).unwrap();
        muxer.push_silence_48k(9600).unwrap(); // 200 ms pause
        let ch2_start_ms = muxer.total_48k_samples() * 1000 / u64::from(OPUS_SAMPLE_RATE);
        muxer.push_pcm_48k(&ch2).unwrap();
        let end_ms = muxer.total_48k_samples() * 1000 / u64::from(OPUS_SAMPLE_RATE);

        let chapters = vec![
            ChapterMarker {
                chapter_id: "ch-1".into(),
                title: "Chapter 1: Dawn".into(),
                start_ms: 0,
                end_ms: ch2_start_ms,
            },
            ChapterMarker {
                chapter_id: "ch-2".into(),
                title: "Chapitre 2 : L’Aube".into(),
                start_ms: ch2_start_ms,
                end_ms,
            },
        ];
        // Valid 67-byte 1x1 RGB PNG (IHDR + IDAT + IEND) for real cover art decode verification.
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
            0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R', // IHDR length + type
            0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, // 1x1
            0x08, 0x02, 0x00, 0x00, 0x00, // 8-bit RGB
            0x90, 0x77, 0x53, 0xDE, // IHDR CRC
            0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', // IDAT length + type
            0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01,
            0x00, // zlib 1x1 red pixel
            0x18, 0xDD, 0x8D, 0xB0, // IDAT CRC
            0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', // IEND
            0xAE, 0x42, 0x60, 0x82, // IEND CRC
        ];
        let meta = M4bMetadata {
            title: Some("Whisperbook Demo"),
            author: Some("Jane Austen"),
            cover_bytes: Some(png),
        };

        let m4b_path = dir.path().join("book.m4b");
        let mut out_file = File::create(&m4b_path).unwrap();
        muxer.finish_into(&mut out_file, &chapters, &meta).unwrap();
        drop(out_file);

        let bytes = std::fs::read(&m4b_path).unwrap();
        assert_eq!(&bytes[4..12], b"ftypM4B ");

        if let Ok(ffprobe) = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_format",
                "-show_streams",
                "-show_chapters",
                "-of",
                "json",
            ])
            .arg(&m4b_path)
            .output()
        {
            assert!(
                ffprobe.status.success(),
                "ffprobe failed: {}",
                String::from_utf8_lossy(&ffprobe.stderr)
            );
            let info: serde_json::Value = serde_json::from_slice(&ffprobe.stdout).unwrap();
            assert_eq!(info["streams"][0]["codec_name"], "opus");
            assert_eq!(info["format"]["tags"]["title"], "Whisperbook Demo");
            assert_eq!(info["format"]["tags"]["artist"], "Jane Austen");
            assert_eq!(info["chapters"].as_array().unwrap().len(), 2);
            assert_eq!(info["chapters"][1]["tags"]["title"], "Chapitre 2 : L’Aube");

            // Also run full audio decode verification through ffmpeg.
            let dec = Command::new("ffmpeg")
                .args(["-v", "error", "-i"])
                .arg(&m4b_path)
                .args(["-f", "null", "-"])
                .output()
                .unwrap();
            assert!(
                dec.status.success(),
                "ffmpeg decode of M4B failed: {}",
                String::from_utf8_lossy(&dec.stderr)
            );
        }
    }
}
