use crate::{decode, project::valid_asset_name};
use std::{path::Path, sync::Mutex};

static WAVEFORM_DECODE: Mutex<()> = Mutex::new(());

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Waveform {
    duration_seconds: f64,
    peaks: Vec<f32>,
}

pub fn read(directory: &Path, asset: &str) -> Result<Waveform, String> {
    if !valid_asset_name(asset) {
        return Err("音源名が不正です".into());
    }
    let _guard = WAVEFORM_DECODE.lock().map_err(|e| e.to_string())?;
    let path = directory.join("assets").join(asset);
    let audio = decode::decode(&path, 48_000)?;
    Ok(Waveform {
        duration_seconds: audio.duration_seconds,
        peaks: peaks(&audio.clip.samples, 400),
    })
}

fn peaks(samples: &[f32], bins: usize) -> Vec<f32> {
    let frames = samples.len() / 2;
    let bins = bins.min(frames);
    (0..bins)
        .map(|index| {
            let start = index * frames / bins;
            let end = (index + 1) * frames / bins;
            samples[start * 2..end * 2]
                .iter()
                .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
                .min(1.0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn peaks_include_both_channels_without_losing_short_clips() {
        assert_eq!(peaks(&[0.0, -0.5, 0.25, 0.0], 400), vec![0.5, 0.25]);
        assert_eq!(peaks(&[0.0, -0.5, 0.25, 0.0], 1), vec![0.5]);
        assert!(peaks(&[], 400).is_empty());
    }
    #[test]
    fn asset_name_cannot_escape_the_project() {
        assert!(read(Path::new("/tmp"), "../other.wav").is_err());
        assert!(read(Path::new("/tmp"), "C:other.wav").is_err());
    }
}
