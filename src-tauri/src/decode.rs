//! Decode source files away from the realtime audio callback.
use crate::{mixer::Clip, stream_decode::StreamDecoder};
use std::{path::Path, sync::Arc};

// Limit the size of resident audio and its resampling workspace.
const MAX_SAMPLES: usize = 128 * 1024 * 1024;

pub struct DecodedAudio {
    pub clip: Clip,
    pub source_rate: u32,
    pub duration_seconds: f64,
}

pub fn decode(path: &Path, output_rate: u32) -> Result<DecodedAudio, String> {
    decode_with_limit(path, output_rate, MAX_SAMPLES, || false)
}

/// Limit both the decoded source and resampled output before allocating their buffers.
pub fn decode_with_limit(
    path: &Path,
    output_rate: u32,
    max_samples: usize,
    cancelled: impl Fn() -> bool,
) -> Result<DecodedAudio, String> {
    let max_samples = max_samples.min(MAX_SAMPLES);
    let mut decoder = StreamDecoder::open(path, output_rate)?;
    let mut samples = Vec::new();
    loop {
        if samples.len() % 2048 == 0 && cancelled() {
            return Err("音源の準備を中止しました".into());
        }
        let Some(frame) = decoder.source_frame()? else {
            break;
        };
        if samples.len().saturating_add(2) > max_samples {
            return Err("音源がメモリ上限を超えています".into());
        }
        samples.extend_from_slice(&frame);
    }
    let source_rate = decoder
        .source_rate()
        .filter(|_| !samples.is_empty())
        .ok_or("音声データがありません")?;
    let frames = samples.len() / 2;
    let duration_seconds = frames as f64 / source_rate as f64;
    let output_frames =
        usize::try_from((frames as u128 * output_rate as u128).div_ceil(source_rate as u128))
            .map_err(|_| "音源がメモリ上限を超えています")?;
    if output_frames > max_samples / 2 {
        return Err("音源がメモリ上限を超えています".into());
    }
    let converted = if source_rate == output_rate {
        samples
    } else {
        let mut out = Vec::with_capacity(output_frames * 2);
        for frame in 0..output_frames {
            if frame % 1024 == 0 && cancelled() {
                return Err("音源の準備を中止しました".into());
            }
            let position = frame as f64 * source_rate as f64 / output_rate as f64;
            let first = (position as usize).min(frames - 1);
            let second = (first + 1).min(frames - 1);
            let fraction = position - first as f64;
            for channel in 0..2 {
                let a = f64::from(samples[first * 2 + channel]);
                let b = f64::from(samples[second * 2 + channel]);
                out.push((a + (b - a) * fraction) as f32);
            }
        }
        out
    };
    Ok(DecodedAudio {
        clip: Clip {
            samples: Arc::from(converted),
        },
        source_rate,
        duration_seconds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes_mono_pcm_and_resamples_to_stereo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.wav");
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&40_u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&8000_u32.to_le_bytes());
        wav.extend_from_slice(&16000_u32.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4_u32.to_le_bytes());
        wav.extend_from_slice(&0_i16.to_le_bytes());
        wav.extend_from_slice(&16384_i16.to_le_bytes());
        std::fs::write(&path, wav).unwrap();
        let audio = decode(&path, 16000).unwrap();
        assert_eq!(audio.source_rate, 8000);
        assert_eq!(audio.clip.samples.len(), 8);
        assert!(decode_with_limit(&path, 16000, 6, || false).is_err());
        assert!((audio.clip.samples[2] - 0.25).abs() < 0.001);
        assert_eq!(audio.clip.samples[2], audio.clip.samples[3]);
    }
    #[test]
    fn rejects_invalid_audio() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        use std::io::Write;
        file.write_all(b"not audio").unwrap();
        assert!(decode(file.path(), 48000).is_err());
    }
}
