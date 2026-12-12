//! Independent monitor (audition) output on channels separate from the live venue.
//!
//! The monitor is a bounded preview stream: it plays either a short test tone or a
//! decoded cue clip on an explicitly selected device and channel pair. It owns its own
//! stop generation and failure flag, so a monitor disconnect stops only the monitor
//! while a healthy venue output keeps playing.
use crate::{
    devices::{self, output_config},
    prefetch::{self, ReadResult, StreamOwner, StreamReader},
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
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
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
    pub elapsed_seconds: f64,
    pub token: u64,
    pub paused: bool,
    pub peak: f32,
}

/// Audio sources are prepared away from the realtime callback.
enum Source {
    Tone,
    Clip(StreamReader),
}

pub struct AuditionRequest<'a> {
    pub fade_ms: [u32; 2],
    pub directory: &'a str,
    pub asset: &'a str,
    pub start_seconds: f64,
    pub end_seconds: Option<f64>,
    pub device_id: &'a str,
    pub first_channel: usize,
    pub gain: f32,
    pub generation: u64,
}

struct StreamState {
    paused_token: Arc<AtomicU64>,
    elapsed_frames: Arc<AtomicU64>,
    peak: Arc<AtomicU32>,
    signal: Arc<AtomicU64>,
    failed: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    first_channel: usize,
    token: u64,
    gain: f32,
    fade_ms: [u32; 2],
}

#[derive(Default)]
pub struct Monitor {
    generation: Arc<AtomicU64>,
    start_lock: Mutex<()>,
    worker: Mutex<Option<JoinHandle<()>>>,
    failed: Arc<AtomicBool>,
    active_token: Arc<AtomicU64>,
    paused_token: Arc<AtomicU64>,
    elapsed_frames: Arc<AtomicU64>,
    peak: Arc<AtomicU32>,
    applied_rate: Arc<Mutex<Option<u32>>>,
}

fn cancel_if_current(generation: &AtomicU64, token: u64) {
    let _ = generation.compare_exchange(
        token,
        token.wrapping_add(2),
        Ordering::SeqCst,
        Ordering::SeqCst,
    );
}

#[derive(Clone)]
pub struct HaltSignal(Arc<AtomicU64>);
impl HaltSignal {
    pub fn halt(&self) -> u64 {
        let halted = |value: u64| value.wrapping_add(2) | 1;
        let previous = self
            .0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |value| {
                Some(halted(value))
            })
            .expect("the halt update always supplies a new generation");
        halted(previous)
    }
}

impl Monitor {
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn stop(&self) {
        self.generation.fetch_add(2, Ordering::SeqCst);
    }

    pub fn halt_signal(&self) -> HaltSignal {
        HaltSignal(self.generation.clone())
    }

    pub fn halt(&self) -> u64 {
        self.halt_signal().halt()
    }

    pub fn resume(&self, expected: u64) -> Result<(), String> {
        self.generation
            .compare_exchange(expected, expected & !1, Ordering::SeqCst, Ordering::SeqCst)
            .map(|_| ())
            .map_err(|_| "停止後に操作が変更されました。再度操作を再開してください".into())
    }

    pub fn status(&self) -> MonitorStatus {
        let token = self.active_token.load(Ordering::SeqCst);
        let applied_rate = *self.applied_rate.lock().unwrap_or_else(|e| e.into_inner());
        MonitorStatus {
            failed: self.failed.load(Ordering::SeqCst),
            playing: token != 0 && self.generation.load(Ordering::SeqCst) == token,
            applied_rate,
            elapsed_seconds: applied_rate.map_or(0.0, |rate| {
                self.elapsed_frames.load(Ordering::Relaxed) as f64 / f64::from(rate)
            }),
            token,
            peak: f32::from_bits(self.peak.load(Ordering::Relaxed)),
            paused: token != 0 && self.paused_token.load(Ordering::Relaxed) == token,
        }
    }

    pub fn set_paused(&self, token: u64, paused: bool) -> Result<(), String> {
        if token == 0
            || self.active_token.load(Ordering::SeqCst) != token
            || self.generation.load(Ordering::SeqCst) != token
        {
            return Err("試聴は終了しています".into());
        }
        if paused {
            self.paused_token.store(token, Ordering::SeqCst);
        } else {
            let _ =
                self.paused_token
                    .compare_exchange(token, 0, Ordering::SeqCst, Ordering::SeqCst);
        }
        Ok(())
    }

    /// Play a one-second, low-level test tone on the monitor channel.
    pub fn test(&self, device_id: &str, first_channel: usize, gain: f32) -> Result<u32, String> {
        self.start(
            SourceRequest::Tone,
            device_id,
            first_channel,
            gain,
            Duration::from_secs(5),
            None,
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
            fade_ms: request.fade_ms,
        };
        self.start(
            source,
            request.device_id,
            request.first_channel,
            request.gain,
            AUDITION_TIMEOUT,
            Some(request.generation),
        )
    }

    fn start(
        &self,
        request: SourceRequest,
        device_id: &str,
        first_channel: usize,
        gain: f32,
        timeout: Duration,
        expected_generation: Option<u64>,
    ) -> Result<u32, String> {
        if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
            return Err("試聴音量が不正です".into());
        }
        let expected = expected_generation.unwrap_or_else(|| self.generation());
        if expected & 1 != 0 {
            return Err("全停止中です。操作を再開してください".into());
        }
        let token = expected.wrapping_add(2);
        self.generation
            .compare_exchange(expected, token, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| "全停止後の試聴指示は無効です")?;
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
        let paused_token = self.paused_token.clone();
        let elapsed_frames = self.elapsed_frames.clone();
        let peak = self.peak.clone();
        peak.store(0, Ordering::Relaxed);
        elapsed_frames.store(0, Ordering::Relaxed);
        let finished = Arc::new(AtomicBool::new(false));
        let worker_finished = finished.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let state = StreamState {
                paused_token,
                elapsed_frames,
                peak,
                signal: worker_generation.clone(),
                failed: worker_failed,
                finished: worker_finished,
                first_channel,
                token,
                gain,
                fade_ms: [0; 2],
            };
            let result = open_monitor(&device_id, request, state, worker_applied);
            match result {
                Ok((stream, owner)) => {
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
                    drop(owner);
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
        fade_ms: [u32; 2],
    },
}

fn open_monitor(
    id: &str,
    request: SourceRequest,
    mut state: StreamState,
    applied_rate: Arc<Mutex<Option<u32>>>,
) -> Result<(cpal::Stream, Option<StreamOwner>), String> {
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

    if let SourceRequest::Clip { fade_ms, .. } = &request {
        state.fade_ms = *fade_ms;
    }
    let (source, owner) = build_source(request, rate)?;

    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, config, source, state)?,
        SampleFormat::F64 => build::<f64>(&device, config, source, state)?,
        SampleFormat::I16 => build::<i16>(&device, config, source, state)?,
        SampleFormat::I24 => build::<cpal::I24>(&device, config, source, state)?,
        SampleFormat::I32 => build::<i32>(&device, config, source, state)?,
        SampleFormat::U16 => build::<u16>(&device, config, source, state)?,
        other => return Err(format!("このサンプル形式には対応していません: {other}")),
    };
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, owner))
}

fn build_source(
    request: SourceRequest,
    rate: usize,
) -> Result<(Source, Option<StreamOwner>), String> {
    match request {
        SourceRequest::Tone => Ok((Source::Tone, None)),
        SourceRequest::Clip {
            path,
            start_seconds,
            end_seconds,
            ..
        } => {
            let start_frames = (start_seconds * rate as f64).floor() as u64;
            let end_frames = match end_seconds {
                Some(end) if end.is_finite() && end > start_seconds => {
                    Some((end * rate as f64).floor() as u64)
                }
                Some(_) => return Err("終了位置が不正です".into()),
                None => None,
            };
            let (owner, reader) = prefetch::prepare(
                &path,
                rate as u32,
                start_frames,
                end_frames,
                false,
                rate,
                rate * 3,
            )?;
            Ok((Source::Clip(reader), Some(owner)))
        }
    }
}

fn source_value(
    source: &mut Source,
    position: usize,
    rate: usize,
    enabled: bool,
    gain: f32,
) -> (f32, f32, bool, bool) {
    if !enabled {
        return (0.0, 0.0, false, false);
    }
    match source {
        Source::Tone => {
            if position >= rate {
                return (0.0, 0.0, true, false);
            }
            let edge = (rate / 100).max(1);
            let envelope = (position as f32 / edge as f32)
                .min(1.0)
                .min((rate.saturating_sub(position)) as f32 / edge as f32);
            let value = ((position as f32 * 440.0 * std::f32::consts::TAU) / rate as f32).sin()
                * 0.03
                * envelope
                * gain;
            (value, value, position + 1 >= rate, false)
        }
        Source::Clip(reader) => match reader.next_frame() {
            ReadResult::Frame([left, right]) => (left * gain, right * gain, false, false),
            ReadResult::End => (0.0, 0.0, true, false),
            ReadResult::Underrun | ReadResult::Failed => (0.0, 0.0, true, true),
        },
    }
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    mut source: Source,
    state: StreamState,
) -> Result<cpal::Stream, String> {
    let StreamState {
        paused_token,
        elapsed_frames,
        peak,
        signal,
        failed,
        finished,
        first_channel,
        token,
        gain,
        fade_ms,
    } = state;
    let rate = config.sample_rate as usize;
    let channels = config.channels as usize;
    let error_signal = signal.clone();
    let error_failed = failed.clone();
    let callback_finished = finished.clone();
    let mut position = 0usize;
    let mut held_peak = 0.0_f32;
    let mut pause_gain = 1.0;
    let pause_step = crate::mixer::transport_fade_step(rate);
    let fade_frames = fade_ms.map(|ms| (u64::from(ms) * rate as u64 / 1000) as usize);
    let length = match &source {
        Source::Clip(reader) => usize::try_from(reader.length()).unwrap_or(usize::MAX),
        Source::Tone => rate,
    };
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _| {
                held_peak = if paused_token.load(Ordering::Relaxed) == token {
                    0.0
                } else {
                    held_peak * 0.95
                };
                for frame in output.chunks_mut(channels) {
                    let paused = paused_token.load(Ordering::Relaxed) == token;
                    let previous_pause_gain = pause_gain;
                    pause_gain = crate::mixer::transport_level(pause_gain, paused, pause_step);
                    let enabled =
                        signal.load(Ordering::Relaxed) == token && (!paused || pause_gain > 0.0);
                    let fade_in = if fade_frames[0] == 0 {
                        1.0
                    } else {
                        (position as f32 / fade_frames[0] as f32).min(1.0)
                    };
                    let fade_out = if fade_frames[1] == 0 {
                        1.0
                    } else {
                        (length.saturating_sub(position) as f32 / fade_frames[1] as f32).min(1.0)
                    };
                    let transport = if paused {
                        pause_gain
                    } else {
                        previous_pause_gain
                    };
                    let (left, right, ended, source_failed) = source_value(
                        &mut source,
                        position,
                        rate,
                        enabled,
                        gain * fade_in * fade_out * transport,
                    );
                    held_peak = held_peak.max(left.abs().max(right.abs()).min(1.0));
                    if enabled && !ended {
                        position = position.saturating_add(1);
                    }
                    if ended {
                        callback_finished.store(true, Ordering::Relaxed);
                    }
                    if source_failed {
                        failed.store(true, Ordering::SeqCst);
                        cancel_if_current(&signal, token);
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
                if signal.load(Ordering::Relaxed) == token {
                    elapsed_frames.store(position as u64, Ordering::Relaxed);
                    peak.store(held_peak.to_bits(), Ordering::Relaxed);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_value_is_bounded_and_quiet() {
        let rate = 48_000;
        let mut source = Source::Tone;
        let mid = source_value(&mut source, rate / 2, rate, true, 1.0);
        assert!(mid.0.abs() <= 0.04);
        assert_eq!(mid.0, mid.1);
        let beyond = source_value(&mut source, rate + 10, rate, true, 1.0);
        assert_eq!(beyond, (0.0, 0.0, true, false));
    }

    #[test]
    fn streamed_preview_respects_range_gain_and_stop() {
        use std::io::Write;
        let mut file = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
        let samples = [0_i16, 8192, 16384, 24576];
        file.write_all(b"RIFF").unwrap();
        file.write_all(&44_u32.to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16_u32.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&8_000_u32.to_le_bytes()).unwrap();
        file.write_all(&16_000_u32.to_le_bytes()).unwrap();
        file.write_all(&2_u16.to_le_bytes()).unwrap();
        file.write_all(&16_u16.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&8_u32.to_le_bytes()).unwrap();
        for sample in samples {
            file.write_all(&sample.to_le_bytes()).unwrap();
        }
        file.flush().unwrap();
        let (mut source, owner) = build_source(
            SourceRequest::Clip {
                path: file.path().to_owned(),
                start_seconds: 1.0 / 8_000.0,
                fade_ms: [0; 2],
                end_seconds: Some(3.0 / 8_000.0),
            },
            8_000,
        )
        .unwrap();
        assert_eq!(
            source_value(&mut source, 0, 8_000, false, 1.0),
            (0.0, 0.0, false, false)
        );
        assert_eq!(
            source_value(&mut source, 0, 8_000, true, 0.5),
            (0.125, 0.125, false, false)
        );
        assert_eq!(
            source_value(&mut source, 1, 8_000, true, 0.5),
            (0.25, 0.25, false, false)
        );
        assert_eq!(
            source_value(&mut source, 2, 8_000, true, 0.5),
            (0.0, 0.0, true, false)
        );
        drop(source);
        drop(owner);
    }

    #[test]
    fn halt_blocks_new_auditions_until_explicit_current_resume() {
        let monitor = Monitor::default();
        monitor.halt();
        let stopped = monitor.generation();
        assert_eq!(stopped & 1, 1);
        let error = monitor
            .start(
                SourceRequest::Tone,
                "",
                0,
                1.0,
                Duration::from_millis(1),
                Some(stopped),
            )
            .unwrap_err();
        assert_eq!(error, "全停止中です。操作を再開してください");
        monitor.halt();
        assert!(monitor.resume(stopped).is_err());
        let current = monitor.generation();
        monitor.resume(current).unwrap();
        assert_eq!(monitor.generation() & 1, 0);
        assert!(monitor.resume(current).is_err());
    }

    #[test]
    fn pending_audition_is_rejected_after_stop() {
        let monitor = Monitor::default();
        let generation = monitor.generation();
        monitor.stop();
        let error = monitor
            .start(
                SourceRequest::Tone,
                "",
                0,
                1.0,
                Duration::from_millis(1),
                Some(generation),
            )
            .unwrap_err();
        assert_eq!(error, "全停止後の試聴指示は無効です");
    }

    #[test]
    fn stop_increments_generation_only_once() {
        let monitor = Monitor::default();
        let before = monitor.generation.load(Ordering::SeqCst);
        monitor.stop();
        assert_eq!(monitor.generation.load(Ordering::SeqCst), before + 2);
    }
}
