//! Decode source files away from the realtime audio callback.
use crate::mixer::Clip;
use std::{fs::File, path::Path, sync::Arc};
use symphonia::core::{
    audio::SampleBuffer, codecs::DecoderOptions, errors::Error, formats::FormatOptions,
    io::MediaSourceStream, meta::MetadataOptions, probe::Hint,
};

// Keep memory usage bounded until long-form streaming is connected.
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
    if output_rate == 0 {
        return Err("出力サンプルレートが不正です".into());
    }
    let file = File::open(path).map_err(|e| format!("音源を開けません: {e}"))?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("音源形式を読み取れません: {e}"))?
        .format;
    let track = format
        .default_track()
        .ok_or("音声トラックが見つかりません")?;
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("音声デコーダーを開けません: {e}"))?;
    let mut samples = Vec::new();
    let mut rate = None;
    loop {
        if cancelled() {
            return Err("音源の準備を中止しました".into());
        }
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(error) => return Err(format!("音源を読み取れません: {error}")),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = decoder
            .decode(&packet)
            .map_err(|e| format!("音声をデコードできません: {e}"))?;
        let spec = *decoded.spec();
        let channels = spec.channels.count();
        if !(1..=2).contains(&channels) {
            return Err("モノラルまたはステレオの音源を選択してください".into());
        }
        if rate.is_some_and(|previous| previous != spec.rate) {
            return Err("途中でサンプルレートが変わる音源には対応していません".into());
        }
        rate = Some(spec.rate);
        let mut buffer = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        buffer.copy_interleaved_ref(decoded);
        let incoming = buffer.samples().len() / channels * 2;
        if samples.len().saturating_add(incoming) > max_samples {
            return Err("音源がメモリ上限を超えています".into());
        }
        for frame in buffer.samples().chunks_exact(channels) {
            let left = frame[0];
            let right = if channels == 1 { left } else { frame[1] };
            if !left.is_finite() || !right.is_finite() {
                return Err("音源に不正なサンプルが含まれています".into());
            }
            samples.extend_from_slice(&[left, right]);
        }
    }
    let source_rate = rate.ok_or("音声データがありません")?;
    if source_rate == 0 || samples.is_empty() {
        return Err("音声データがありません".into());
    }
    let frames = samples.len() / 2;
    let duration_seconds = frames as f64 / source_rate as f64;
    let output_frames =
        (frames as u128 * output_rate as u128).div_ceil(source_rate as u128) as usize;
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
