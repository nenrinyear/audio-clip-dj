//! Incremental decoding and resampling for non-realtime worker threads.
//!
//! Only the current decoded packet is retained. The caller decides how much audio to
//! buffer and must never invoke this decoder from an audio callback.
use std::{fs::File, path::Path};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::{Decoder, DecoderOptions},
    errors::Error,
    formats::{FormatOptions, FormatReader},
    io::{MediaSource, MediaSourceStream, ReadOnlySource},
    meta::MetadataOptions,
    probe::Hint,
};

pub struct StreamDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    output_rate: u32,
    estimated_source_frames: Option<u64>,
    expected_frames: Option<u64>,
    decoded_frames: u64,
    source_rate: Option<u32>,
    conversion_buffer: Option<SampleBuffer<f32>>,
    packet: Vec<[f32; 2]>,
    packet_pos: usize,
    source_index: u64,
    output_index: u64,
    current: Option<[f32; 2]>,
    next: Option<[f32; 2]>,
    initialized: bool,
    eof: bool,
}

impl StreamDecoder {
    pub fn open(path: &Path, output_rate: u32) -> Result<Self, String> {
        if output_rate == 0 {
            return Err("出力サンプルレートが不正です".into());
        }
        let file = File::open(path).map_err(|e| format!("音源を開けません: {e}"))?;
        let extension = path.extension().and_then(|extension| extension.to_str());
        let mp3 = extension.is_some_and(|extension| extension.eq_ignore_ascii_case("mp3"));
        let wav = extension.is_some_and(|extension| extension.eq_ignore_ascii_case("wav"));
        // Sequential MP3 decoding prevents Symphonia from estimating a frame
        // count from bitrate. An available count then comes from the file header.
        let source: Box<dyn MediaSource> = if mp3 {
            Box::new(ReadOnlySource::new(file))
        } else {
            Box::new(file)
        };
        let stream = MediaSourceStream::new(source, Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = extension {
            hint.with_extension(ext);
        }
        let format = symphonia::default::get_probe()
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
        let estimated_source_frames = track.codec_params.n_frames;
        let expected_frames = if mp3 || wav {
            estimated_source_frames
        } else {
            None
        };
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .map_err(|e| format!("音声デコーダーを開けません: {e}"))?;
        Ok(Self {
            format,
            decoder,
            track_id,
            output_rate,
            estimated_source_frames,
            expected_frames,
            decoded_frames: 0,
            source_rate: None,
            conversion_buffer: None,
            packet: Vec::new(),
            packet_pos: 0,
            source_index: 0,
            output_index: 0,
            current: None,
            next: None,
            initialized: false,
            eof: false,
        })
    }

    /// Open at an output-frame offset without resampling the discarded audio.
    /// Decode preceding packets so codecs such as MP3 retain their history.
    pub(crate) fn open_at(
        path: &Path,
        output_rate: u32,
        offset: u64,
        cancelled: impl Fn() -> bool,
    ) -> Result<Self, String> {
        if cancelled() {
            return Err("先読みを中止しました".into());
        }
        let mut decoder = Self::open(path, output_rate)?;
        if offset == 0 {
            return Ok(decoder);
        }

        let range_error = || "再生範囲が音源の長さを超えています".to_string();
        let mut frame = decoder.source_frame()?.ok_or_else(range_error)?;
        let rate = decoder.source_rate.ok_or_else(range_error)?;
        let source_index =
            u64::try_from(u128::from(offset) * u128::from(rate) / u128::from(output_rate))
                .map_err(|_| range_error())?;
        let mut remaining = source_index;
        while remaining != 0 {
            if cancelled() {
                return Err("先読みを中止しました".into());
            }
            let available = (decoder.packet.len() - decoder.packet_pos) as u64;
            let skip = (remaining - 1).min(available);
            decoder.packet_pos += skip as usize;
            remaining -= skip + 1;
            frame = decoder.source_frame()?.ok_or_else(range_error)?;
        }
        if rate == output_rate {
            // Return the selected frame through the normal unresampled path.
            decoder.packet_pos -= 1;
        } else {
            decoder.current = Some(frame);
            decoder.next = decoder.source_frame()?;
            decoder.source_index = source_index;
            decoder.output_index = offset;
            decoder.initialized = true;
        }
        Ok(decoder)
    }

    pub(crate) fn estimated_source_frames(&self) -> Option<u64> {
        self.estimated_source_frames
    }

    pub(crate) fn source_rate(&self) -> Option<u32> {
        self.source_rate
    }

    pub(crate) fn source_frame(&mut self) -> Result<Option<[f32; 2]>, String> {
        loop {
            if let Some(frame) = self.packet.get(self.packet_pos).copied() {
                self.packet_pos += 1;
                return Ok(Some(frame));
            }
            if self.eof {
                return Ok(None);
            }
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(Error::IoError(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                    if self
                        .expected_frames
                        .is_some_and(|expected| self.decoded_frames < expected)
                    {
                        return Err("音声データが途中で終了しています".into());
                    }
                    self.eof = true;
                    return Ok(None);
                }
                Err(error) => return Err(format!("音源を読み取れません: {error}")),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let decoded = self
                .decoder
                .decode(&packet)
                .map_err(|e| format!("音声をデコードできません: {e}"))?;
            let spec = *decoded.spec();
            let channels = spec.channels.count();
            if !(1..=2).contains(&channels) {
                return Err("モノラルまたはステレオの音源を選択してください".into());
            }
            if spec.rate == 0 || self.source_rate.is_some_and(|rate| rate != spec.rate) {
                return Err("途中でサンプルレートが変わる音源には対応していません".into());
            }
            self.source_rate = Some(spec.rate);
            let required = decoded.capacity().saturating_mul(channels);
            if self
                .conversion_buffer
                .as_ref()
                .is_none_or(|buffer| buffer.capacity() < required)
            {
                self.conversion_buffer = Some(SampleBuffer::new(decoded.capacity() as u64, spec));
            }
            let buffer = self
                .conversion_buffer
                .as_mut()
                .expect("conversion buffer initialized");
            buffer.copy_interleaved_ref(decoded);
            self.packet.clear();
            for frame in buffer.samples().chunks_exact(channels) {
                let pair = [frame[0], if channels == 1 { frame[0] } else { frame[1] }];
                if !pair[0].is_finite() || !pair[1].is_finite() {
                    return Err("音源に不正なサンプルが含まれています".into());
                }
                self.packet.push(pair);
            }
            self.decoded_frames = self
                .decoded_frames
                .checked_add(self.packet.len() as u64)
                .ok_or("音源が長すぎます")?;
            self.packet_pos = 0;
        }
    }

    /// Consume the remaining decoded samples of the next source packet.
    pub(crate) fn source_packet(&mut self) -> Result<Option<&[[f32; 2]]>, String> {
        if self.source_frame()?.is_none() {
            return Ok(None);
        }
        let start = self.packet_pos - 1;
        self.packet_pos = self.packet.len();
        Ok(Some(&self.packet[start..]))
    }

    /// Returns one stereo frame, or `None` at end of stream.
    pub fn next_frame(&mut self) -> Result<Option<[f32; 2]>, String> {
        if !self.initialized {
            self.current = self.source_frame()?;
            if self.current.is_none() {
                return Err("音声データがありません".into());
            }
            self.initialized = true;
            if self.source_rate == Some(self.output_rate) {
                return Ok(self.current.take());
            }
            self.next = self.source_frame()?;
        } else if self.source_rate == Some(self.output_rate) {
            return self.source_frame();
        }
        let rate = self.source_rate.ok_or("音声データがありません")?;
        let numerator = u128::from(self.output_index) * u128::from(rate);
        let target = numerator / u128::from(self.output_rate);
        while u128::from(self.source_index) < target {
            let Some(frame) = self.next else {
                return Ok(None);
            };
            self.current = Some(frame);
            self.source_index += 1;
            self.next = self.source_frame()?;
        }
        let Some(current) = self.current else {
            return Ok(None);
        };
        let next = self.next.unwrap_or(current);
        let fraction =
            (numerator % u128::from(self.output_rate)) as f64 / f64::from(self.output_rate);
        let interpolate = |channel: usize| {
            (f64::from(current[channel])
                + (f64::from(next[channel]) - f64::from(current[channel])) * fraction)
                as f32
        };
        self.output_index = self.output_index.checked_add(1).ok_or("音源が長すぎます")?;
        Ok(Some([interpolate(0), interpolate(1)]))
    }
}

/// Decode and validate the entire file without resampling or retaining its audio.
pub(crate) fn validated_output_frames(
    path: &Path,
    output_rate: u32,
    cancelled: impl Fn() -> bool,
) -> Result<u64, String> {
    let mut decoder = StreamDecoder::open(path, output_rate)?;
    let mut frames = 0_u64;
    loop {
        if cancelled() {
            return Err("音源の準備を中止しました".into());
        }
        let Some(packet) = decoder.source_packet()? else {
            break;
        };
        frames = frames
            .checked_add(packet.len() as u64)
            .ok_or("音源が長すぎます")?;
    }
    let source_rate = decoder
        .source_rate
        .filter(|_| frames != 0)
        .ok_or("音声データがありません")?;
    let frames = (u128::from(frames) * u128::from(output_rate)).div_ceil(u128::from(source_rate));
    u64::try_from(frames).map_err(|_| "音源が長すぎます".into())
}

pub fn validate(path: &Path) -> Result<(), String> {
    validated_output_frames(path, 48_000, || false).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_file(samples: &[i16], rate: u32) -> tempfile::NamedTempFile {
        use std::io::Write;
        let mut file = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
        let size = (samples.len() * 2) as u32;
        file.write_all(b"RIFF").unwrap();
        file.write_all(&(36 + size).to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16_u32.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&rate.to_le_bytes()).unwrap();
        file.write_all(&(rate * 2).to_le_bytes()).unwrap();
        file.write_all(&2_u16.to_le_bytes()).unwrap();
        file.write_all(&16_u16.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&size.to_le_bytes()).unwrap();
        for sample in samples {
            file.write_all(&sample.to_le_bytes()).unwrap();
        }
        file.flush().unwrap();
        file
    }

    #[test]
    fn streaming_resampling_matches_full_decode_across_packets_and_rates() {
        let samples: Vec<_> = (0..10_003)
            .map(|i| ((i * 719 % 50_000) - 25_000) as i16)
            .collect();
        let file = wav_file(&samples, 11_025);
        for output_rate in [8_000, 11_025, 16_000, 48_000] {
            let expected = crate::decode::decode(file.path(), output_rate).unwrap();
            let mut decoder = StreamDecoder::open(file.path(), output_rate).unwrap();
            let mut actual = Vec::new();
            while let Some(frame) = decoder.next_frame().unwrap() {
                actual.extend_from_slice(&frame);
            }
            assert_eq!(actual.len(), expected.clip.samples.len());
            for (a, b) in actual.iter().zip(expected.clip.samples.iter()) {
                assert!((a - b).abs() < 0.000_01, "{output_rate}: {a} != {b}");
            }
            assert!(decoder.next_frame().unwrap().is_none());
            for offset in [1, 1023, 4097, actual.len() / 2 - 1] {
                let mut decoder =
                    StreamDecoder::open_at(file.path(), output_rate, offset as u64, || false)
                        .unwrap();
                for frame in actual[offset * 2..].chunks_exact(2).take(8) {
                    assert_eq!(decoder.next_frame().unwrap(), Some([frame[0], frame[1]]));
                }
            }
        }
    }

    #[test]
    fn empty_and_invalid_audio_are_rejected() {
        let empty = wav_file(&[], 8_000);
        assert!(validate(empty.path()).is_err());
        let invalid = tempfile::NamedTempFile::new().unwrap();
        assert!(validate(invalid.path()).is_err());
    }
}
