//! Independent monitor (audition) output on channels separate from the live venue.
//!
//! The monitor is a bounded preview stream: it plays either a short test tone or a
//! decoded cue clip on an explicitly selected device and channel pair. It owns its own
//! stop generation and failure flag, so a monitor disconnect stops only the monitor
//! while a healthy venue output keeps playing.
use crate::{
    decode,
    devices::{self, output_config},
};
use cpal::{
    FromSample, SampleFormat, SizedSample, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const AUDITION_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorStatus {
    pub failed: bool,
    pub playing: bool,
    pub applied_rate: Option<u32>,
}

/// What the monitor stream plays. Clip samples are already resampled to the device rate.
enum Source {
    Tone,
    Clip {
        samples: Arc<[f32]>,
        start: usize,
        end: usize,
    },
}

pub struct AuditionRequest<'a> {
    pub directory: &'a str,
    pub asset: &'a str,
    pub start_seconds: f64,
    pub end_seconds: Option<f64>,
    pub device_id: &'a str,
    pub first_channel: usize,
    pub gain: f32,
}

struct StreamState {
    signal: Arc<AtomicU64>,
    failed: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    first_channel: usize,
    token: u64,
    gain: f32,
}

#[derive(Default)]
pub struct Monitor {
    generation: Arc<AtomicU64>,
    start_lock: Mutex<()>,
    worker: Mutex<Option<JoinHandle<()>>>,
    failed: Arc<AtomicBool>,
    active_token: Arc<AtomicU64>,
    applied_rate: Arc<Mutex<Option<u32>>>,
}

fn cancel_if_current(generation: &AtomicU64, token: u64) {
    let _ = generation.compare_exchange(
        token,
        token.wrapping_add(1),
        Ordering::SeqCst,
        Ordering::SeqCst,
    );
}

impl Monitor {
    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn status(&self) -> MonitorStatus {
        MonitorStatus {
            failed: self.failed.load(Ordering::SeqCst),
            playing: self.active_token.load(Ordering::SeqCst) != 0,
            applied_rate: *self.applied_rate.lock().unwrap_or_else(|e| e.into_inner()),
        }
    }

    /// Play a one-second, low-level test tone on the monitor channel.
    pub fn test(&self, device_id: &str, first_channel: usize, gain: f32) -> Result<u32, String> {
        self.start(
            SourceRequest::Tone,
            device_id,
            first_channel,
            gain,
            Duration::from_secs(5),
        )
    }

    /// Decode a project asset and play it once on the monitor channel, from `start_seconds`
    /// to `end_seconds` (or the end of the clip). Bounded by the stop token.
    pub fn audition(&self, request: AuditionRequest<'_>) -> Result<u32, String> {
        if !crate::project::valid_asset_name(request.asset) {
            return Err("音源名が不正です".into());
        }
        if !request.start_seconds.is_finite() || request.start_seconds < 0.0 {
            return Err("開始位置が不正です".into());
        }
        let path = Path::new(request.directory)
            .join("assets")
            .join(request.asset);
        let source = SourceRequest::Clip {
            path,
            start_seconds: request.start_seconds,
            end_seconds: request.end_seconds,
        };
        self.start(
            source,
            request.device_id,
            request.first_channel,
            request.gain,
            AUDITION_TIMEOUT,
        )
    }

    fn start(
        &self,
        request: SourceRequest,
        device_id: &str,
        first_channel: usize,
        gain: f32,
        timeout: Duration,
    ) -> Result<u32, String> {
        if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
            return Err("試聴音量が不正です".into());
        }
        let token = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        let _guard = self.start_lock.lock().map_err(|e| e.to_string())?;
        if self.generation.load(Ordering::SeqCst) != token {
            return Err("試聴の開始中に停止しました".into());
        }
        self.failed.store(false, Ordering::SeqCst);
        *self.applied_rate.lock().unwrap_or_else(|e| e.into_inner()) = None;

        let device_id = device_id.to_string();
        let worker_generation = self.generation.clone();
        let worker_failed = self.failed.clone();
        let worker_applied = self.applied_rate.clone();
        let worker_active_token = self.active_token.clone();
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = finished.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let state = StreamState {
                signal: worker_generation.clone(),
                failed: worker_failed,
                finished: worker_finished,
                first_channel,
                token,
                gain,
            };
            let result = open_monitor(&device_id, request, state, worker_applied);
            match result {
                Ok(stream) => {
                    if tx.send(Ok(())).is_err() {
                        cancel_if_current(&worker_generation, token);
                        let _ = worker_active_token.compare_exchange(
                            token,
                            0,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        );
                        drop(stream);
                        return;
                    }
                    worker_active_token.store(token, Ordering::SeqCst);
                    // Keep the stream alive until stopped or the audio finishes.
                    loop {
                        if worker_generation.load(Ordering::SeqCst) != token
                            || finished.load(Ordering::Relaxed)
                        {
                            break;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                    cancel_if_current(&worker_generation, token);
                    drop(stream);
                    let _ = worker_active_token.compare_exchange(
                        token,
                        0,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    );
                }
                Err(error) => {
                    cancel_if_current(&worker_generation, token);
                    let _ = worker_active_token.compare_exchange(
                        token,
                        0,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    );
                    let _ = tx.send(Err(error));
                }
            }
        });
        *self.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);
        match rx.recv_timeout(timeout) {
            Ok(Ok(())) if self.generation.load(Ordering::SeqCst) == token => {
                let applied = self
                    .applied_rate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .unwrap_or(48_000);
                Ok(applied)
            }
            Ok(Ok(())) => Err("試聴の開始中に停止しました".into()),
            Ok(Err(error)) => Err(error),
            Err(_) => {
                cancel_if_current(&self.generation, token);
                Err("出力機器の開始がタイムアウトしました".into())
            }
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop();
        if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = handle.join();
        }
    }
}

enum SourceRequest {
    Tone,
    Clip {
        path: PathBuf,
        start_seconds: f64,
        end_seconds: Option<f64>,
    },
}

fn open_monitor(
    id: &str,
    request: SourceRequest,
    state: StreamState,
    applied_rate: Arc<Mutex<Option<u32>>>,
) -> Result<cpal::Stream, String> {
    let id: cpal::DeviceId = id.parse().map_err(|e: cpal::Error| e.to_string())?;
    let host = cpal::host_from_id(id.host()).map_err(|e| e.to_string())?;
    let device = host.device_by_id(&id).ok_or("試聴機器が見つかりません")?;
    let supported = output_config(&device, state.first_channel)?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    if config.channels < 2 || config.sample_rate == 0 {
        return Err("ステレオ出力が必要です".into());
    }
    let rate = config.sample_rate as usize;
    *applied_rate.lock().unwrap_or_else(|e| e.into_inner()) = Some(config.sample_rate);

    let source = build_source(request, rate)?;

    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, config, source, state)?,
        SampleFormat::F64 => build::<f64>(&device, config, source, state)?,
        SampleFormat::I16 => build::<i16>(&device, config, source, state)?,
        SampleFormat::I32 => build::<i32>(&device, config, source, state)?,
        SampleFormat::U16 => build::<u16>(&device, config, source, state)?,
        other => return Err(format!("このサンプル形式には対応していません: {other}")),
    };
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

fn build_source(request: SourceRequest, rate: usize) -> Result<Source, String> {
    match request {
        SourceRequest::Tone => Ok(Source::Tone),
        SourceRequest::Clip {
            path,
            start_seconds,
            end_seconds,
        } => {
            let audio = decode::decode_with_limit(&path, rate as u32, 128 * 1024 * 1024)?;
            let total_samples = audio.clip.samples.len();
            let total_frames = total_samples / 2;
            let start_frames = (start_seconds * rate as f64).floor() as usize;
            let end_frames = match end_seconds {
                Some(end) if end.is_finite() && end >= start_seconds => {
                    (end * rate as f64).floor() as usize
                }
                Some(_) => return Err("終了位置が不正です".into()),
                None => total_frames,
            };
            if start_frames >= end_frames || end_frames > total_frames {
                return Err("再生範囲が音源の長さを超えています".into());
            }
            Ok(Source::Clip {
                samples: audio.clip.samples,
                start: start_frames * 2,
                end: end_frames * 2,
            })
        }
    }
}

fn source_value(
    source: &Source,
    position: usize,
    rate: usize,
    enabled: bool,
    gain: f32,
) -> (f32, f32) {
    if !enabled || gain == 0.0 {
        return (0.0, 0.0);
    }
    match source {
        Source::Tone => {
            if position >= rate {
                return (0.0, 0.0);
            }
            let edge = (rate / 100).max(1);
            let envelope = (position as f32 / edge as f32)
                .min(1.0)
                .min((rate.saturating_sub(position)) as f32 / edge as f32);
            let value = ((position as f32 * 440.0 * std::f32::consts::TAU) / rate as f32).sin()
                * 0.03
                * envelope
                * gain;
            (value, value)
        }
        Source::Clip {
            samples,
            start,
            end,
        } => {
            let index = start + position * 2;
            if index + 1 >= *end {
                (0.0, 0.0)
            } else {
                (samples[index] * gain, samples[index + 1] * gain)
            }
        }
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    source: Source,
    state: StreamState,
) -> Result<cpal::Stream, String> {
    let StreamState {
        signal,
        failed,
        finished,
        first_channel,
        token,
        gain,
    } = state;
    let rate = config.sample_rate as usize;
    let channels = config.channels as usize;
    let error_signal = signal.clone();
    let error_failed = failed.clone();
    let callback_finished = finished.clone();
    let mut position = 0usize;
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _| {
                for frame in output.chunks_mut(channels) {
                    let enabled = signal.load(Ordering::Relaxed) == token;
                    let (left, right) = source_value(&source, position, rate, enabled, gain);
                    position = position.saturating_add(1);
                    if is_finished(&source, position, rate) {
                        callback_finished.store(true, Ordering::Relaxed);
                    }
                    for (index, sample) in frame.iter_mut().enumerate() {
                        *sample = T::from_sample(devices::routed_sample(
                            index,
                            first_channel,
                            left,
                            right,
                        ));
                    }
                }
            },
            move |_| {
                error_failed.store(true, Ordering::SeqCst);
                cancel_if_current(&error_signal, token);
            },
            None,
        )
        .map_err(|e| e.to_string())
}

/// True once the source has produced its final sample at the given frame position.
fn is_finished(source: &Source, position: usize, rate: usize) -> bool {
    match source {
        Source::Tone => position >= rate,
        Source::Clip { start, end, .. } => start + position * 2 >= *end,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_value_is_bounded_and_quiet() {
        let rate = 48_000;
        let source = Source::Tone;
        let mid = source_value(&source, rate / 2, rate, true, 1.0);
        assert!(mid.0.abs() <= 0.04);
        assert_eq!(mid.0, mid.1);
        let beyond = source_value(&source, rate + 10, rate, true, 1.0);
        assert_eq!(beyond, (0.0, 0.0));
    }

    #[test]
    fn clip_value_respects_start_end_and_gain() {
        let samples = Arc::from([0.5f32, -0.5, 0.25, -0.25]);
        let source = Source::Clip {
            samples,
            start: 2,
            end: 4,
        };
        assert_eq!(source_value(&source, 0, 48_000, true, 1.0), (0.25, -0.25));
        assert_eq!(source_value(&source, 1, 48_000, true, 1.0), (0.0, 0.0));
        let half = source_value(&source, 0, 48_000, true, 0.5);
        assert_eq!(half, (0.125, -0.125));
        let disabled = source_value(&source, 0, 48_000, false, 1.0);
        assert_eq!(disabled, (0.0, 0.0));
    }

    #[test]
    fn stop_increments_generation_only_once() {
        let monitor = Monitor::default();
        let before = monitor.generation.load(Ordering::SeqCst);
        monitor.stop();
        assert_eq!(monitor.generation.load(Ordering::SeqCst), before + 1);
    }

    #[test]
    fn finished_is_detected_at_source_boundary() {
        let rate = 48_000;
        let tone = Source::Tone;
        assert!(!is_finished(&tone, rate - 1, rate));
        assert!(is_finished(&tone, rate, rate));

        let clip = Source::Clip {
            samples: Arc::from([0.0f32, 0.0, 0.0, 0.0]),
            start: 0,
            end: 4,
        };
        assert!(!is_finished(&clip, 1, rate)); // samples 0..2
        assert!(is_finished(&clip, 2, rate)); // reaches end at sample 4
    }
}
