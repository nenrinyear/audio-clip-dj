use crate::{project::valid_asset_name, stream_decode::StreamDecoder};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

const BINS: usize = 400;
const CACHE_SIZE: usize = 32;
static WAVEFORMS: Mutex<VecDeque<CachedWaveform>> = Mutex::new(VecDeque::new());

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Waveform {
    duration_seconds: f64,
    peaks: Vec<f32>,
}

struct CachedWaveform {
    path: PathBuf,
    stamp: (u64, SystemTime),
    waveform: Waveform,
}

fn file_stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let metadata = path.metadata().ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

pub fn read(
    directory: &Path,
    asset: &str,
    cancelled: impl Fn() -> bool,
) -> Result<Waveform, String> {
    if !valid_asset_name(asset) {
        return Err("音源名が不正です".into());
    }
    let mut cache = WAVEFORMS.lock().map_err(|e| e.to_string())?;
    if cancelled() {
        return Err("波形の読み取りを中止しました".into());
    }
    let path = directory.join("assets").join(asset);
    let stamp = file_stamp(&path);
    if let Some(index) = cache.iter().position(|entry| entry.path == path) {
        let entry = cache.remove(index).expect("the entry index is valid");
        if stamp == Some(entry.stamp) {
            let waveform = entry.waveform.clone();
            cache.push_front(entry);
            return Ok(waveform);
        }
    }

    let waveform = calculate(&path, cancelled)?;
    if let Some(stamp) = stamp.filter(|stamp| file_stamp(&path) == Some(*stamp)) {
        if cache.len() >= CACHE_SIZE {
            cache.pop_back();
        }
        cache.push_front(CachedWaveform {
            path,
            stamp,
            waveform: waveform.clone(),
        });
    }
    Ok(waveform)
}

// When header length is exact, collect all peaks in one pass. If it is missing
// or differs from the decoded length, use the observed length on a second pass.
fn calculate(path: &Path, cancelled: impl Fn() -> bool) -> Result<Waveform, String> {
    // Inspect source samples directly so resampling cannot hide transient peaks.
    let mut decoder = StreamDecoder::open(path, 48_000)?;
    let estimated = decoder.estimated_source_frames().unwrap_or(0);
    let (frames, peaks) = scan(&mut decoder, estimated, &cancelled)?;
    let rate = decoder.source_rate().ok_or("音声データがありません")?;
    let peaks = if estimated == frames {
        peaks
    } else {
        let mut decoder = StreamDecoder::open(path, 48_000)?;
        let (observed, peaks) = scan(&mut decoder, frames, &cancelled)?;
        if observed != frames || decoder.source_rate() != Some(rate) {
            return Err("波形の読み取り中に音源が変更されました".into());
        }
        peaks
    };
    Ok(Waveform {
        duration_seconds: frames as f64 / f64::from(rate),
        peaks,
    })
}

fn scan(
    decoder: &mut StreamDecoder,
    expected_frames: u64,
    cancelled: &impl Fn() -> bool,
) -> Result<(u64, Vec<f32>), String> {
    let bins = BINS.min(usize::try_from(expected_frames).unwrap_or(usize::MAX));
    let mut peaks = vec![0_f32; bins];
    let mut index = 0_u64;
    let mut bin = 0;
    let boundary =
        |bin: usize| ((bin as u128 + 1) * u128::from(expected_frames) / bins as u128) as u64;
    let mut bin_end = if bins == 0 { 0 } else { boundary(bin) };
    loop {
        if cancelled() {
            return Err("波形の読み取りを中止しました".into());
        }
        let Some(packet) = decoder.source_packet()? else {
            break;
        };
        let usable = (packet.len() as u64).min(expected_frames.saturating_sub(index));
        let mut start = 0;
        while start < usable {
            let end = usable.min(bin_end - index);
            for frame in &packet[start as usize..end as usize] {
                peaks[bin] = peaks[bin].max(frame[0].abs()).max(frame[1].abs()).min(1.0);
            }
            start = end;
            if index + end == bin_end {
                bin += 1;
                if bin < bins {
                    bin_end = boundary(bin);
                }
            }
        }
        index = index
            .checked_add(packet.len() as u64)
            .ok_or("音源が長すぎます")?;
    }
    Ok((index, peaks))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn streaming_waveform_preserves_peaks_and_duration() {
        use std::io::Write;
        let mut file = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
        let rate = 96_000_u32;
        let samples = [0_i16, -16384, 8192, 0];
        let size = (samples.len() * 2) as u32;
        file.write_all(b"RIFF").unwrap();
        file.write_all(&(36 + size).to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16_u32.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&2_u16.to_le_bytes()).unwrap();
        file.write_all(&rate.to_le_bytes()).unwrap();
        file.write_all(&(rate * 4).to_le_bytes()).unwrap();
        file.write_all(&4_u16.to_le_bytes()).unwrap();
        file.write_all(&16_u16.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&size.to_le_bytes()).unwrap();
        for sample in samples {
            file.write_all(&sample.to_le_bytes()).unwrap();
        }
        file.flush().unwrap();
        let result = calculate(file.path(), || false).unwrap();
        assert_eq!(result.peaks, vec![0.5, 0.25]);
        assert_eq!(result.duration_seconds, 2.0 / f64::from(rate));
    }
    #[test]
    fn asset_name_cannot_escape_the_project() {
        assert!(read(Path::new("/tmp"), "../other.wav", || false).is_err());
        assert!(read(Path::new("/tmp"), "C:other.wav", || false).is_err());
    }
}
