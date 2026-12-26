use std::fs::File;
use std::io::Write;
use std::num::NonZeroU32;
use std::path::Path;

use mp3lame_encoder::{Bitrate, Builder, FlushNoGap, InterleavedPcm, MonoPcm, Quality};

use super::{AudioDecoder, PcmFrame, StreamInfo};
use crate::codecs::symphonia_impl::SymphoniaDecoder;
use crate::core::audio::{
    AudioError, EncoderSettings, TranscodeReport, DURATION_DELTA_THRESHOLD_SEC,
};

/// Encode an interleaved-PCM stream to MP3.
///
/// Callers must ensure `info` describes the frames yielded by `stream`.
/// If `enc.channels` differs from the source, frames are downmixed or upmixed
/// first. LAME resamples to `enc.sample_rate`: its band-limiting filter keeps
/// state across calls, so packet boundaries stay seamless.
pub fn encode_mp3<S: Iterator<Item = PcmFrame>>(
    stream: S,
    info: &StreamInfo,
    dst: &Path,
    enc: &EncoderSettings,
) -> Result<TranscodeReport, AudioError> {
    let bitrate = parse_bitrate(&enc.bitrate)?;
    let mut encoder = Builder::new()
        .ok_or_else(|| AudioError::Encode("lame init failed".into()))?
        .with_num_channels(enc.channels)
        .map_err(|e| AudioError::Encode(format!("channels: {e}")))?
        .with_sample_rate(info.sample_rate)
        .map_err(|e| AudioError::Encode(format!("sample_rate: {e}")))?
        .with_output_sample_rate(NonZeroU32::new(enc.sample_rate))
        .map_err(|e| AudioError::Encode(format!("output_sample_rate: {e}")))?
        .with_brate(bitrate)
        .map_err(|e| AudioError::Encode(format!("brate: {e}")))?
        .with_quality(Quality::Good)
        .map_err(|e| AudioError::Encode(format!("quality: {e}")))?
        .build()
        .map_err(|e| AudioError::Encode(format!("build: {e}")))?;

    let in_channels = info.channels as usize;
    let out_channels = enc.channels as usize;
    let upsample = (f64::from(enc.sample_rate) / f64::from(info.sample_rate)).max(1.0);
    let mut mp3_buf: Vec<u8> = Vec::new();
    let mut total_frames: u64 = 0;

    for frame in stream {
        let samples = adapt_channels(&frame.samples, frame.frames, in_channels, out_channels);
        total_frames += frame.frames as u64;
        let encoded_frames = (frame.frames as f64 * upsample).ceil() as usize;
        mp3_buf.reserve(mp3lame_encoder::max_required_buffer_size(encoded_frames));
        if out_channels == 1 {
            encoder
                .encode_to_vec(MonoPcm(samples.as_slice()), &mut mp3_buf)
                .map_err(|e| AudioError::Encode(format!("encode: {e:?}")))?;
        } else {
            encoder
                .encode_to_vec(InterleavedPcm(samples.as_slice()), &mut mp3_buf)
                .map_err(|e| AudioError::Encode(format!("encode: {e:?}")))?;
        }
    }

    encoder
        .flush_to_vec::<FlushNoGap>(&mut mp3_buf)
        .map_err(|e| AudioError::Encode(format!("flush: {e:?}")))?;

    let mut out = File::create(dst).map_err(|e| AudioError::Io(e.to_string()))?;
    out.write_all(&mp3_buf)
        .map_err(|e| AudioError::Io(e.to_string()))?;
    out.sync_all().map_err(|e| AudioError::Io(e.to_string()))?;
    drop(out);

    let src_duration = total_frames as f64 / f64::from(info.sample_rate);
    let dst_duration = SymphoniaDecoder::open(dst)?.info().duration_sec;
    let delta = dst_duration - src_duration;
    if delta.abs() > DURATION_DELTA_THRESHOLD_SEC {
        return Err(AudioError::DurationMismatch {
            delta_sec: delta,
            threshold_sec: DURATION_DELTA_THRESHOLD_SEC,
        });
    }

    Ok(TranscodeReport {
        src_duration_sec: src_duration,
        dst_duration_sec: dst_duration,
        delta_sec: delta,
    })
}

/// Parse a bitrate string like "96k" or "96" into a `Bitrate` enum value.
fn parse_bitrate(s: &str) -> Result<Bitrate, AudioError> {
    let kbps: u32 = s
        .trim_end_matches('k')
        .parse()
        .map_err(|_| AudioError::Encode(format!("invalid bitrate: {s}")))?;
    match kbps {
        8 => Ok(Bitrate::Kbps8),
        16 => Ok(Bitrate::Kbps16),
        24 => Ok(Bitrate::Kbps24),
        32 => Ok(Bitrate::Kbps32),
        40 => Ok(Bitrate::Kbps40),
        48 => Ok(Bitrate::Kbps48),
        64 => Ok(Bitrate::Kbps64),
        80 => Ok(Bitrate::Kbps80),
        96 => Ok(Bitrate::Kbps96),
        112 => Ok(Bitrate::Kbps112),
        128 => Ok(Bitrate::Kbps128),
        160 => Ok(Bitrate::Kbps160),
        192 => Ok(Bitrate::Kbps192),
        224 => Ok(Bitrate::Kbps224),
        256 => Ok(Bitrate::Kbps256),
        320 => Ok(Bitrate::Kbps320),
        _ => Err(AudioError::Encode(format!("unsupported bitrate: {kbps}k"))),
    }
}

fn adapt_channels(
    samples: &[f32],
    frames: usize,
    in_channels: usize,
    out_channels: usize,
) -> Vec<f32> {
    if in_channels == out_channels {
        return samples.to_vec();
    }
    let mut v = Vec::with_capacity(frames * out_channels);
    for i in 0..frames {
        if out_channels == 1 && in_channels > 1 {
            let sum: f32 = (0..in_channels)
                .map(|c| samples.get(i * in_channels + c).copied().unwrap_or(0.0))
                .sum();
            v.push(sum / in_channels as f32);
            continue;
        }
        for c in 0..out_channels {
            v.push(
                samples
                    .get(i * in_channels + c.min(in_channels.saturating_sub(1)))
                    .copied()
                    .unwrap_or(0.0),
            );
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use hound::{SampleFormat, WavSpec, WavWriter};
    use tempfile::tempdir;

    fn write_sine(path: &Path, seconds: u32, freq: f32, sr: u32, channels: u16) -> StreamInfo {
        let spec = WavSpec {
            channels,
            sample_rate: sr,
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
        };
        let mut w = WavWriter::create(path, spec).expect("wav writer");
        let total_frames = seconds * sr;
        for i in 0..total_frames {
            let t = i as f32 / sr as f32;
            let s = (2.0 * std::f32::consts::PI * freq * t).sin() * 0.5;
            for _ in 0..channels {
                w.write_sample((s * i16::MAX as f32) as i16).expect("write");
            }
        }
        w.finalize().expect("finalize");
        StreamInfo {
            sample_rate: sr,
            channels: channels as u8,
            duration_sec: seconds as f64,
            codec: "wav",
        }
    }

    fn decode_all(path: &Path) -> (StreamInfo, Vec<f32>) {
        let mut dec = SymphoniaDecoder::open(path).expect("open");
        let info = dec.info();
        let mut out: Vec<f32> = Vec::new();
        while let Some(f) = dec.next_frame().expect("frame") {
            out.extend_from_slice(&f.samples);
        }
        (info, out)
    }

    #[test]
    fn encode_30s_sine_roundtrip_duration_within_threshold() {
        let dir = tempdir().expect("tmp");
        let src = dir.path().join("sine_30s.wav");
        write_sine(&src, 30, 440.0, 22_050, 2);
        let dst = dir.path().join("sine_30s.mp3");

        let (info, _) = decode_all(&src);
        let enc = EncoderSettings::default();
        let mut dec = SymphoniaDecoder::open(&src).expect("re-open");
        let mut frames: Vec<PcmFrame> = Vec::new();
        while let Some(f) = dec.next_frame().expect("frame") {
            frames.push(f);
        }
        let report = encode_mp3(frames.into_iter(), &info, &dst, &enc).expect("encode");
        assert!(report.delta_sec.abs() < 0.5, "delta {}", report.delta_sec);
        let probed = SymphoniaDecoder::open(&dst).expect("probe mp3").info();
        assert_eq!(probed.sample_rate, enc.sample_rate);
        assert_eq!(probed.channels, enc.channels);
        assert_eq!(probed.codec, "mp3");
    }

    // Decoded-PCM md5 drifts across mp3lame-sys builds (psy-acoustic
    // tuning shifts per LAME build). Cross-OS golden is unportable; gate
    // to the seeding host. Run locally with `--ignored` to re-seed.
    #[test]
    #[ignore = "mp3lame build-specific golden; runs locally, not in CI"]
    fn encode_is_deterministic_md5_pcm() {
        let dir = tempdir().expect("tmp");
        let src = dir.path().join("sine_30s.wav");
        write_sine(&src, 30, 440.0, 22_050, 2);

        let mut dec = SymphoniaDecoder::open(&src).expect("open");
        let info = dec.info();
        let mut frames: Vec<PcmFrame> = Vec::new();
        while let Some(f) = dec.next_frame().expect("frame") {
            frames.push(f);
        }
        let dst = dir.path().join("sine_30s.mp3");
        encode_mp3(frames.into_iter(), &info, &dst, &EncoderSettings::default()).expect("encode");

        let (_, pcm) = decode_all(&dst);
        let i16_pcm: Vec<i16> = pcm
            .iter()
            .map(|s| (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
            .collect();
        let bytes: Vec<u8> = i16_pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        let md5 = format!("{:x}", md5::compute(&bytes));

        let golden_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/audio/sine_30s.golden.md5");
        if !golden_path.exists() {
            std::fs::write(&golden_path, &md5).expect("seed golden");
        }
        let expected = std::fs::read_to_string(&golden_path).expect("read golden");
        assert_eq!(md5, expected.trim(), "encoder output drifted from golden");
    }

    #[test]
    fn stereo_to_mono_averages_channels() {
        let out = adapt_channels(&[1.0, -1.0, 0.5, 0.5], 2, 2, 1);
        assert_eq!(out, [0.0, 0.5]);
    }

    /// Encode a half-scale tone in decoder-sized packets, then split the decoded
    /// left channel into the RMS of the tone itself and of everything else.
    fn tone_and_residual_rms(freq: f64, in_sr: u32, enc: &EncoderSettings) -> (f64, f64) {
        const PACKET: usize = 1024;
        const SECONDS: usize = 10;
        let w = std::f64::consts::TAU * freq / f64::from(in_sr);
        let packets = (in_sr as usize * SECONDS / PACKET) as u32;
        let stream = (0..packets).map(|p| PcmFrame {
            samples: (0..PACKET)
                .map(|i| (0.5 * (w * (p as usize * PACKET + i) as f64).sin()) as f32)
                .collect(),
            frames: PACKET,
        });
        let info = StreamInfo {
            sample_rate: in_sr,
            channels: 1,
            duration_sec: f64::from(packets) * PACKET as f64 / f64::from(in_sr),
            codec: "pcm",
        };
        let dir = tempdir().expect("tmp");
        let dst = dir.path().join("tone.mp3");
        let report = encode_mp3(stream, &info, &dst, enc).expect("encode");
        assert!((report.src_duration_sec - info.duration_sec).abs() < 1e-6);
        assert!(report.delta_sec.abs() < 0.2, "delta {}", report.delta_sec);

        let (out, pcm) = decode_all(&dst);
        assert_eq!(out.sample_rate, enc.sample_rate);
        let mono: Vec<f64> = pcm
            .iter()
            .step_by(out.channels as usize)
            .map(|&s| f64::from(s))
            .collect();
        let edge = enc.sample_rate as usize / 2;
        let mid = &mono[edge..mono.len() - edge];
        let w = std::f64::consts::TAU * freq / f64::from(enc.sample_rate);
        let n = mid.len() as f64;
        let (mut re, mut im, mut power) = (0.0, 0.0, 0.0);
        for (i, s) in mid.iter().enumerate() {
            let (sin, cos) = (w * i as f64).sin_cos();
            re += s * cos;
            im += s * sin;
            power += s * s;
        }
        let tone = 2.0 * (re * re + im * im) / (n * n);
        (tone.sqrt(), (power / n - tone).max(0.0).sqrt())
    }

    #[test]
    fn downsampling_removes_tones_above_output_nyquist() {
        let (tone, rest) = tone_and_residual_rms(15_000.0, 44_100, &EncoderSettings::default());
        let rms = tone.hypot(rest);
        assert!(rms < 0.005, "15 kHz aliased through at rms {rms}");
    }

    #[test]
    fn resampled_tone_stays_clean_across_packets() {
        for (in_sr, sample_rate) in [
            (44_100, 22_050),
            (48_000, 22_050),
            (44_100, 16_000),
            (16_000, 22_050),
        ] {
            let enc = EncoderSettings {
                sample_rate,
                ..EncoderSettings::default()
            };
            let (tone, rest) = tone_and_residual_rms(1_000.0, in_sr, &enc);
            assert!(tone > 0.33, "{in_sr} -> {sample_rate}: tone rms {tone}");
            assert!(
                rest < 0.001,
                "{in_sr} -> {sample_rate}: residual rms {rest}"
            );
        }
    }
}
