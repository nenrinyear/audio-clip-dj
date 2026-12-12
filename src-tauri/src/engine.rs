//! Realtime output session. Decoding and device creation occur on worker threads.
use crate::{
    decode,
    mixer::{Clip, Mixer, StopSignal, Voice},
    monitor::HaltSignal,
    prefetch::{self, StreamOwner, StreamReader},
    project::{Pad, PadKind, RepeatAction},
};
use cpal::{
    FromSample, SampleFormat, SizedSample, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const VOICES: usize = 32;
const QUEUE: usize = 128;
// 256 MiB of decoded samples across the whole project.
const MAX_PREPARED_SAMPLES: usize = 64 * 1024 * 1024;

struct Telemetry {
    voices: [AtomicU64; VOICES],
    positions: [AtomicU64; VOICES],
    levels: [AtomicU64; VOICES],
    peak: AtomicU32,
    callback_frames: AtomicU32,
    callback_count: AtomicU64,
    master: AtomicU32,
    bgm_gain: AtomicU32,
    effect_gain: AtomicU32,
}
impl Default for Telemetry {
    fn default() -> Self {
        Self {
            voices: std::array::from_fn(|_| AtomicU64::new(0)),
            positions: std::array::from_fn(|_| AtomicU64::new(0)),
            levels: std::array::from_fn(|_| AtomicU64::new(0)),
            peak: AtomicU32::new(0),
            callback_frames: AtomicU32::new(0),
            callback_count: AtomicU64::new(0),
            master: AtomicU32::new(1.0_f32.to_bits()),
            bgm_gain: AtomicU32::new(1.0_f32.to_bits()),
            effect_gain: AtomicU32::new(1.0_f32.to_bits()),
        }
    }
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceStatus {
    pub id: usize,
    pub remaining_seconds: f64,
    pub position_seconds: f64,
    pub paused: bool,
    pub peak: f32,
    pub looping: bool,
    pub bgm: bool,
}
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    pub failed: bool,
    pub failure_reason: Option<&'static str>,
    pub peak: f32,
    pub callback_frames: Option<u32>,
    pub voices: Vec<VoiceStatus>,
    pub errors: Vec<(usize, &'static str)>,
}

enum Command {
    Resume(u64),
    Play(Voice, u64),
    StopVoice(Option<usize>, u64),
    PauseVoice(usize, u64),
    UpdateVoiceMix(usize, crate::mixer::VoiceMix, u64),
}
struct PreparedClip {
    clip: Clip,
    resident_asset: Option<PathBuf>,
    stream: Option<Arc<Mutex<StreamReader>>>,
    range: std::ops::Range<usize>,
    samples_reserved: usize,
    stream_owner: Option<StreamOwner>,
}
struct Session {
    commands: Producer<Command>,
    errors: Consumer<(usize, u8, u64)>,
    stop: StopSignal,
    alive: Arc<AtomicBool>,
    failed: Arc<AtomicU8>,
    worker: Option<JoinHandle<()>>,
    rate: u32,
    device_id: String,
    first_channel: usize,
    clips: Vec<Option<PreparedClip>>,
    retired_clips: Vec<usize>,
    validated_bgm_frames: std::collections::HashMap<PathBuf, u64>,
    telemetry: Arc<Telemetry>,
}
impl Session {
    fn request_close(&self) {
        if self.alive.swap(false, Ordering::SeqCst) {
            self.stop.stop();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.request_close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
#[derive(Default)]
pub struct Engine {
    session: Mutex<Option<Session>>,
    retiring_output: Mutex<Option<JoinHandle<()>>>,
    stop: StopSignal,
}
impl Engine {
    pub fn open(
        &self,
        id: String,
        first_channel: usize,
        monitor_stop: HaltSignal,
        cancelled: impl Fn() -> bool,
    ) -> Result<u32, String> {
        let mut session = self.session.lock().map_err(|e| e.to_string())?;
        let mut retiring = self
            .retiring_output
            .lock()
            .map_err(|error| error.to_string())?;
        if output_is_retiring(&retiring) {
            return Err("前の会場出力の解放を待っています。再試行してください".into());
        }
        if let Some(worker) = retiring.take() {
            let _ = worker.join();
        }
        if session.is_some() {
            return Err("既に会場出力が開いています".into());
        }
        let (producer, consumer) = RingBuffer::new(QUEUE);
        let (error_producer, error_consumer) = RingBuffer::new(QUEUE);
        let stop = self.stop.clone();
        let thread_stop = stop.clone();
        let alive = Arc::new(AtomicBool::new(true));
        let thread_alive = alive.clone();
        let failed = Arc::new(AtomicU8::new(0));
        let thread_failed = failed.clone();
        let telemetry = Arc::new(Telemetry::default());
        let thread_telemetry = telemetry.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker_device_id = id.clone();
        let worker = thread::spawn(move || {
            #[cfg(windows)]
            if let Some(endpoint) = crate::devices::exclusive_base_id(&worker_device_id) {
                match crate::devices::open_exclusive(endpoint, first_channel) {
                    Ok(mut stream) => {
                        let mut render = output_renderer::<i16>(
                            2,
                            consumer,
                            error_producer,
                            thread_stop.clone(),
                            monitor_stop.clone(),
                            thread_failed.clone(),
                            thread_telemetry,
                            first_channel,
                        );
                        let ready = match stream.render_next(&mut render) {
                            Ok(true) => Ok(stream.rate),
                            Ok(false) => Err(
                                "WASAPI 排他の最初の出力バッファを待機中にタイムアウトしました"
                                    .into(),
                            ),
                            Err(error) => Err(format!(
                                "WASAPI 排他の最初の出力バッファを書き込めません: {error}"
                            )),
                        };
                        let started = ready.is_ok();
                        if tx.send(ready).is_ok() && started {
                            while thread_alive.load(Ordering::SeqCst) {
                                let reason = match stream.render_next(&mut render) {
                                    Ok(true) => continue,
                                    Ok(false) => INTERRUPTION,
                                    Err(_) => DRIVER_ERROR,
                                };
                                if thread_alive.load(Ordering::SeqCst) {
                                    report_output_failure(
                                        &thread_failed,
                                        &thread_stop,
                                        &monitor_stop,
                                        reason,
                                    );
                                }
                                break;
                            }
                        }
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error));
                    }
                }
                return;
            }
            match open_stream(
                &worker_device_id,
                first_channel,
                consumer,
                error_producer,
                thread_stop.clone(),
                monitor_stop.clone(),
                thread_failed.clone(),
                thread_telemetry.clone(),
            ) {
                Ok((stream, rate)) => {
                    if tx.send(Ok(rate)).is_ok() {
                        let mut last_count =
                            thread_telemetry.callback_count.load(Ordering::Relaxed);
                        let mut last_progress = std::time::Instant::now();
                        while thread_alive.load(Ordering::SeqCst)
                            && thread_failed.load(Ordering::SeqCst) == 0
                        {
                            let count = thread_telemetry.callback_count.load(Ordering::Relaxed);
                            if count != last_count {
                                last_count = count;
                                last_progress = std::time::Instant::now();
                            } else if last_progress.elapsed() > Duration::from_secs(1) {
                                report_output_failure(
                                    &thread_failed,
                                    &thread_stop,
                                    &monitor_stop,
                                    INTERRUPTION,
                                );
                                break;
                            }
                            thread::sleep(Duration::from_millis(10));
                        }
                    }
                    drop(stream);
                }
                Err(error) => {
                    let _ = tx.send(Err(error));
                }
            }
        });
        let startup = (|| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let rate = loop {
                if cancelled() {
                    return Err("音源の準備を中止しました".into());
                }
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return Err("出力機器の開始がタイムアウトしました".into());
                }
                match rx.recv_timeout(remaining.min(Duration::from_millis(20))) {
                    Ok(result) => break result?,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err("出力機器の起動処理が中断されました".into());
                    }
                }
            };

            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            loop {
                if failed.load(Ordering::SeqCst) != 0 {
                    return Err("会場出力から音声バッファの開始を確認できませんでした".into());
                }
                if cancelled() {
                    return Err("音源の準備を中止しました".into());
                }
                if telemetry.callback_count.load(Ordering::Acquire) != 0 {
                    return Ok(rate);
                }
                if std::time::Instant::now() >= deadline {
                    return Err("会場出力から音声バッファの開始を確認できませんでした".into());
                }
                thread::sleep(Duration::from_millis(5));
            }
        })();
        let rate = match startup {
            Ok(rate) => rate,
            Err(error) => {
                alive.store(false, Ordering::SeqCst);
                // Opening or closing a stalled driver may take longer than the caller can wait.
                *retiring = Some(worker);
                return Err(error);
            }
        };
        *session = Some(Session {
            commands: producer,
            errors: error_consumer,
            stop,
            alive,
            failed,
            worker: Some(worker),
            rate,
            device_id: id,
            first_channel,
            clips: Vec::new(),
            retired_clips: Vec::new(),
            validated_bgm_frames: std::collections::HashMap::new(),
            telemetry,
        });
        Ok(rate)
    }
    pub fn routing(&self) -> Result<Option<(String, usize)>, String> {
        let guard = self.session.lock().map_err(|e| e.to_string())?;
        let retiring = self
            .retiring_output
            .lock()
            .map_err(|error| error.to_string())?;
        if output_is_retiring(&retiring) {
            return Err("前の会場出力の解放を待っています。再試行してください".into());
        }
        Ok(guard
            .as_ref()
            .map(|session| (session.device_id.clone(), session.first_channel)))
    }
    pub fn prepare(&self, path: &Path, pad: &Pad, generation: u64) -> Result<usize, String> {
        let mut guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_mut().ok_or("出力が開始されていません")?;
        if session.failed.load(Ordering::SeqCst) != 0 {
            return Err("出力機器に異常があります".into());
        }
        if session.stop.generation() != generation {
            return Err("音源の準備を中止しました".into());
        }
        session.retired_clips.retain(|&index| {
            let slot = &mut session.clips[index];
            if slot
                .as_ref()
                .and_then(|clip| clip.stream.as_ref())
                .is_some_and(|stream| Arc::strong_count(stream) > 1)
            {
                return true;
            }
            *slot = None;
            false
        });
        let used: usize = session
            .clips
            .iter()
            .flatten()
            .map(|clip| clip.samples_reserved)
            .sum();
        let remaining = MAX_PREPARED_SAMPLES.saturating_sub(used);
        let start = (pad.start_seconds * session.rate as f64).floor() as usize;
        let end = pad
            .end_seconds
            .map(|value| (value * session.rate as f64).floor() as usize);
        let prepared = if matches!(pad.kind, PadKind::Bgm) {
            let prefix = session.rate as usize;
            let queue = prefix * 3;
            let total = if let Some(&frames) = session.validated_bgm_frames.get(path) {
                frames
            } else {
                let frames =
                    crate::stream_decode::validated_output_frames(path, session.rate, || {
                        session.stop.generation() != generation
                            || session.failed.load(Ordering::SeqCst) != 0
                    })?;
                session.validated_bgm_frames.insert(path.to_owned(), frames);
                frames
            };
            let range = start as u64..end.map(|value| value as u64).unwrap_or(total);
            if range.start >= range.end || range.end > total {
                return Err("再生範囲が音源の長さを超えています".into());
            }
            let length = range.end - range.start;
            let prefix_len = length.min(prefix as u64) as usize;
            let queue_len = prefetch::queue_capacity(length, prefix, queue, pad.looping);
            // Each queue entry carries an epoch and a stereo frame (16 bytes).
            let reserved = prefix_len * 2 + queue_len * 4;
            if reserved > remaining {
                return Err("音源を準備するためのメモリ上限に達しました".into());
            }
            let (owner, reader) = prefetch::prepare_validated(
                path,
                session.rate,
                range,
                total,
                pad.looping,
                prefix,
                queue,
                || {
                    session.stop.generation() != generation
                        || session.failed.load(Ordering::SeqCst) != 0
                },
            )?;
            let samples = usize::try_from(reader.length())
                .ok()
                .and_then(|value| value.checked_mul(2))
                .ok_or("音源が長すぎます")?;
            PreparedClip {
                clip: Clip {
                    samples: Arc::from([]),
                },
                resident_asset: None,
                stream: Some(Arc::new(Mutex::new(reader))),
                range: 0..samples,
                samples_reserved: reserved,
                stream_owner: Some(owner),
            }
        } else {
            let shared = session
                .clips
                .iter()
                .flatten()
                .find(|clip| clip.resident_asset.as_deref() == Some(path));
            let (clip, samples_reserved) = if let Some(shared) = shared {
                (shared.clip.clone(), 0)
            } else {
                if remaining < 2 {
                    return Err("音源を準備するためのメモリ上限に達しました".into());
                }
                let clip = decode::decode_with_limit(path, session.rate, remaining, || {
                    session.stop.generation() != generation
                        || session.failed.load(Ordering::SeqCst) != 0
                })?
                .clip;
                let samples_reserved = clip.samples.len();
                (clip, samples_reserved)
            };
            let total = clip.samples.len() / 2;
            let end = end.unwrap_or(total);
            if start >= end || end > total {
                return Err("再生範囲が音源の長さを超えています".into());
            }
            PreparedClip {
                samples_reserved,
                resident_asset: Some(path.to_owned()),
                clip,
                stream: None,
                range: start * 2..end * 2,
                stream_owner: None,
            }
        };
        if let Some(index) = session.clips.iter().position(Option::is_none) {
            session.clips[index] = Some(prepared);
            return Ok(index);
        }
        session.clips.push(Some(prepared));
        Ok(session.clips.len() - 1)
    }
    pub fn retire_clip(&self, index: usize) {
        if let Ok(mut guard) = self.session.lock()
            && let Some(session) = guard.as_mut()
        {
            session.retired_clips.push(index);
        }
    }
    pub fn failed_prepared_clips(&self) -> Result<Vec<usize>, String> {
        let guard = self.session.lock().map_err(|error| error.to_string())?;
        let session = guard.as_ref().ok_or("出力が開始されていません")?;
        if session.failed.load(Ordering::SeqCst) != 0 {
            return Err("出力機器に異常があります".into());
        }
        Ok(session
            .clips
            .iter()
            .enumerate()
            .filter(|(_, clip)| {
                clip.as_ref()
                    .and_then(|clip| clip.stream_owner.as_ref())
                    .is_some_and(StreamOwner::has_failed)
            })
            .map(|(index, _)| index)
            .collect())
    }
    pub fn resume(&self, generation: u64) -> Result<(), String> {
        let mut guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_mut().ok_or("出力が開始されていません")?;
        if session.failed.load(Ordering::SeqCst) != 0 {
            return Err("出力機器に異常があります".into());
        }
        if session.stop.generation() != generation {
            return Err("停止後の操作です".into());
        }
        session
            .commands
            .push(Command::Resume(generation))
            .map_err(|_| "操作が混み合っています".to_string())
    }
    #[cfg(test)]
    pub fn play(&self, index: usize, pad: &Pad, generation: u64) -> Result<(), String> {
        self.play_prepared(index, index, pad, generation)
    }
    pub fn play_prepared(
        &self,
        index: usize,
        voice_id: usize,
        pad: &Pad,
        generation: u64,
    ) -> Result<(), String> {
        let mut guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_mut().ok_or("出力が開始されていません")?;
        if session.failed.load(Ordering::SeqCst) != 0 {
            return Err("出力機器に異常があります".into());
        }
        if !pad.enabled
            || !pad.gain.is_finite()
            || !(0.0..=1.0).contains(&pad.gain)
            || !pad.start_seconds.is_finite()
            || pad.start_seconds < 0.0
        {
            return Err("パッド設定が不正です".into());
        }
        let prepared = session
            .clips
            .get(index)
            .and_then(Option::as_ref)
            .ok_or("音源が準備されていません")?;
        let frames = |ms| (u64::from(ms) * u64::from(session.rate) / 1000) as usize;
        if session.stop.generation() != generation {
            return Err("停止後の操作です".into());
        }
        let mut voice = Voice::new(
            prepared.clip.clone(),
            voice_id,
            prepared.range.clone(),
            pad.gain,
            pad.looping,
            matches!(pad.kind, PadKind::Bgm),
            frames(pad.fade_out_ms.unwrap_or(pad.fade_ms)),
        );
        voice.pause_step = crate::mixer::transport_fade_step(session.rate as usize);
        voice.fade_in_frames = Some(frames(
            pad.fade_in_ms
                .unwrap_or_else(|| if voice.bgm { pad.fade_ms } else { 0 }),
        ));
        voice.fade_at_end = pad.fade_out_ms.is_some();
        voice.stream = prepared.stream.clone();
        if voice.stream.is_some() {
            voice.source_offset_frames =
                (pad.start_seconds * f64::from(session.rate)).floor() as usize;
        }
        voice.restart_on_repeat = matches!(pad.repeat, RepeatAction::Restart);
        session
            .commands
            .push(Command::Play(voice, generation))
            .map_err(|_| "操作が混み合っています".into())
    }
    pub fn stop_voice(&self, id: Option<usize>, generation: u64) -> Result<(), String> {
        let mut guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_mut().ok_or("出力が開始されていません")?;
        if session.stop.generation() != generation {
            return Err("停止後の操作です".into());
        }
        session
            .commands
            .push(Command::StopVoice(id, generation))
            .map_err(|_| "操作が混み合っています".into())
    }
    pub fn update_voice_mix(&self, id: usize, pad: &Pad, generation: u64) -> Result<(), String> {
        let mut guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_mut().ok_or("出力が開始されていません")?;
        if session.stop.generation() != generation || session.failed.load(Ordering::SeqCst) != 0 {
            return Err("再生の準備ができていません".into());
        }
        let frames = |ms| (u64::from(ms) * u64::from(session.rate) / 1000) as usize;
        let mix = crate::mixer::VoiceMix {
            gain: pad.gain,
            fade_in: frames(
                pad.fade_in_ms
                    .unwrap_or(if matches!(pad.kind, PadKind::Bgm) {
                        pad.fade_ms
                    } else {
                        0
                    }),
            ),
            fade_out: frames(pad.fade_out_ms.unwrap_or(pad.fade_ms)),
            fade_at_end: pad.fade_out_ms.is_some(),
            smoothing_frames: frames(10).max(1),
        };
        session
            .commands
            .push(Command::UpdateVoiceMix(id, mix, generation))
            .map_err(|_| "操作が混み合っています".to_string())
    }
    pub fn pause_voice(&self, id: usize, generation: u64) -> Result<(), String> {
        let mut guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_mut().ok_or("出力が開始されていません")?;
        if session.stop.generation() != generation {
            return Err("停止後の操作です".into());
        }
        session
            .commands
            .push(Command::PauseVoice(id, generation))
            .map_err(|_| "操作が混み合っています".to_string())
    }
    pub fn set_master(&self, gain: f32) -> Result<(), String> {
        if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
            return Err("音量が不正です".into());
        }
        let guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_ref().ok_or("出力が開始されていません")?;
        session
            .telemetry
            .master
            .store(gain.to_bits(), Ordering::Relaxed);
        Ok(())
    }
    pub fn set_group_gain(&self, bgm: bool, gain: f32) -> Result<(), String> {
        if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
            return Err("音量が不正です".into());
        }
        let guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_ref().ok_or("出力が開始されていません")?;
        let target = if bgm {
            &session.telemetry.bgm_gain
        } else {
            &session.telemetry.effect_gain
        };
        target.store(gain.to_bits(), Ordering::Relaxed);
        Ok(())
    }
    pub fn status(&self) -> Result<EngineStatus, String> {
        let mut guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_mut().ok_or("出力が開始されていません")?;
        let voices = session
            .telemetry
            .voices
            .iter()
            .zip(&session.telemetry.positions)
            .zip(&session.telemetry.levels)
            .filter_map(|((slot, position), level)| {
                let value = slot.load(Ordering::Acquire);
                if value == 0 {
                    return None;
                }
                let position = position.load(Ordering::Relaxed);
                if position >> 32 != value >> 32 {
                    return None;
                }
                Some(VoiceStatus {
                    id: ((value >> 32) - 1) as usize,
                    remaining_seconds: (value as u32 & 0x1fff_ffff) as f64 / session.rate as f64,
                    position_seconds: f64::from(position as u32) / f64::from(session.rate),
                    peak: {
                        let level = level.load(Ordering::Relaxed);
                        if level >> 32 == value >> 32 {
                            f32::from_bits(level as u32)
                        } else {
                            0.0
                        }
                    },
                    paused: value & (1 << 29) != 0,
                    looping: value & (1 << 31) != 0,
                    bgm: value & (1 << 30) != 0,
                })
            })
            .collect();
        let failure = session.failed.load(Ordering::SeqCst);
        Ok(EngineStatus {
            failed: failure != 0,
            failure_reason: match failure {
                DRIVER_ERROR => Some("オーディオドライバーが出力異常を報告しました"),
                INTERRUPTION => Some("音声出力が途切れました"),
                _ => None,
            },
            callback_frames: std::num::NonZeroU32::new(
                session.telemetry.callback_frames.load(Ordering::Relaxed),
            )
            .map(std::num::NonZeroU32::get),
            peak: if failure == 0 {
                f32::from_bits(session.telemetry.peak.load(Ordering::Relaxed))
            } else {
                0.0
            },
            voices: if failure == 0 { voices } else { Vec::new() },
            errors: std::iter::from_fn(|| session.errors.pop().ok())
                .filter_map(|(id, code, generation)| {
                    (generation == session.stop.generation())
                        .then(|| error_message(code).map(|message| (id, message)))
                        .flatten()
                })
                .collect(),
        })
    }
    pub fn stop(&self) {
        self.stop.stop();
    }
    pub fn generation(&self) -> u64 {
        self.stop.generation()
    }
    pub fn failed(&self) -> bool {
        self.session
            .lock()
            .map(|guard| {
                guard
                    .as_ref()
                    .is_none_or(|session| session.failed.load(Ordering::SeqCst) != 0)
            })
            .unwrap_or(true)
    }
    pub fn close(&self) {
        if let Ok(mut guard) = self.session.lock()
            && let Ok(mut retiring) = self.retiring_output.lock()
            && let Some(session) = guard.take()
        {
            session.request_close();
            // Keep clip storage alive until the driver can no longer invoke the renderer.
            *retiring = Some(thread::spawn(move || drop(session)));
        }
    }
}

fn output_is_retiring(worker: &Option<JoinHandle<()>>) -> bool {
    worker.as_ref().is_some_and(|worker| !worker.is_finished())
}

// Repeated pads, discarded crossfade requests and stale commands are intentional no-ops.
fn error_code(reason: &str) -> Option<u8> {
    match reason {
        "voice limit reached" => Some(1),
        "invalid clip" => Some(2),
        "BGM prefetch failed" => Some(4),
        _ => None,
    }
}
fn error_message(code: u8) -> Option<&'static str> {
    match code {
        1 => Some("同時再生数の上限に達しています"),
        2 => Some("音源の再生設定が不正です"),
        3 => Some("BGMの先読みが途切れたため再生を停止しました"),
        4 => Some("BGMの先読みに失敗したため切り替えられません"),
        _ => None,
    }
}

const DRIVER_ERROR: u8 = 1;
const INTERRUPTION: u8 = 2;

fn report_output_failure(
    failed: &AtomicU8,
    stop: &StopSignal,
    monitor_stop: &HaltSignal,
    reason: u8,
) {
    if failed
        .compare_exchange(0, reason, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    stop.stop();
    monitor_stop.halt();
}

fn open_stream(
    id: &str,
    first_channel: usize,
    commands: Consumer<Command>,
    errors: Producer<(usize, u8, u64)>,
    stop: StopSignal,
    monitor_stop: HaltSignal,
    failed: Arc<AtomicU8>,
    telemetry: Arc<Telemetry>,
) -> Result<(cpal::Stream, u32), String> {
    let id: cpal::DeviceId = id.parse().map_err(|e: cpal::Error| e.to_string())?;
    let host = cpal::host_from_id(id.host()).map_err(|e| e.to_string())?;
    let device = host.device_by_id(&id).ok_or("出力機器が見つかりません")?;
    let supported = crate::devices::output_config(&device, first_channel)?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    if config.channels < 2 || config.sample_rate == 0 {
        return Err("ステレオ出力が必要です".into());
    }
    let rate = config.sample_rate;
    let stream = match format {
        SampleFormat::F32 => build::<f32>(
            &device,
            config,
            commands,
            errors,
            stop,
            monitor_stop,
            failed,
            telemetry,
            first_channel,
        )?,
        SampleFormat::F64 => build::<f64>(
            &device,
            config,
            commands,
            errors,
            stop,
            monitor_stop,
            failed,
            telemetry,
            first_channel,
        )?,
        SampleFormat::I16 => build::<i16>(
            &device,
            config,
            commands,
            errors,
            stop,
            monitor_stop,
            failed,
            telemetry,
            first_channel,
        )?,
        SampleFormat::I24 => build::<cpal::I24>(
            &device,
            config,
            commands,
            errors,
            stop,
            monitor_stop,
            failed,
            telemetry,
            first_channel,
        )?,
        SampleFormat::I32 => build::<i32>(
            &device,
            config,
            commands,
            errors,
            stop,
            monitor_stop,
            failed,
            telemetry,
            first_channel,
        )?,
        SampleFormat::U16 => build::<u16>(
            &device,
            config,
            commands,
            errors,
            stop,
            monitor_stop,
            failed,
            telemetry,
            first_channel,
        )?,
        other => return Err(format!("このサンプル形式には対応していません: {other}")),
    };
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, rate))
}

fn build<T: SizedSample + FromSample<f32> + 'static>(
    device: &cpal::Device,
    config: StreamConfig,
    commands: Consumer<Command>,
    errors: Producer<(usize, u8, u64)>,
    stop: StopSignal,
    monitor_stop: HaltSignal,
    failed: Arc<AtomicU8>,
    telemetry: Arc<Telemetry>,
    first_channel: usize,
) -> Result<cpal::Stream, String> {
    let render_stop = stop.clone();
    let render_failed = failed.clone();
    let mut render = output_renderer(
        config.channels as usize,
        commands,
        errors,
        render_stop,
        monitor_stop.clone(),
        render_failed,
        telemetry,
        first_channel,
    );
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _| render(output),
            move |_| report_output_failure(&failed, &stop, &monitor_stop, DRIVER_ERROR),
            None,
        )
        .map_err(|error| error.to_string())
}

fn output_renderer<T: SizedSample + FromSample<f32>>(
    channels: usize,
    mut commands: Consumer<Command>,
    mut errors: Producer<(usize, u8, u64)>,
    stop: StopSignal,
    monitor_stop: HaltSignal,
    failed: Arc<AtomicU8>,
    telemetry: Arc<Telemetry>,
    first_channel: usize,
) -> impl FnMut(&mut [T]) + use<T> {
    let mut mixer = Mixer::new(VOICES, stop.clone());
    let mut last_callback = None;
    move |output| {
        // Wall time includes system suspend. A clock jump also fails closed.
        let now = std::time::SystemTime::now();
        if let Some(last) = last_callback.replace(now)
            && now
                .duration_since(last)
                .map_or(true, |gap| gap > Duration::from_secs(1))
            && failed.load(Ordering::SeqCst) == 0
        {
            report_output_failure(&failed, &stop, &monitor_stop, INTERRUPTION);
        }

        // Observe emergency stop before consuming commands, including a subsequent resume.
        mixer.render(&mut []);
        // Leave commands arriving during this callback for the next buffer.
        // A producer refilling the ring cannot delay rendering indefinitely.
        for _ in 0..commands.slots() {
            let Ok(command) = commands.pop() else { break };
            match command {
                Command::Resume(generation) => {
                    let _ = mixer.resume(generation);
                }
                Command::Play(voice, generation) => {
                    let id = voice.id;
                    if let Err(reason) = mixer.play(voice, generation)
                        && let Some(code) = error_code(reason)
                    {
                        let _ = errors.push((id, code, generation));
                    }
                }
                Command::StopVoice(id, generation) => mixer.stop_voice(id, generation),
                Command::PauseVoice(id, generation) => mixer.pause_voice(id, generation),
                Command::UpdateVoiceMix(id, mix, generation) => {
                    mixer.update_voice_mix(id, mix, generation)
                }
            }
        }
        let _ = mixer.set_master(f32::from_bits(telemetry.master.load(Ordering::Relaxed)));
        let _ = mixer.set_group_gains(
            f32::from_bits(telemetry.bgm_gain.load(Ordering::Relaxed)),
            f32::from_bits(telemetry.effect_gain.load(Ordering::Relaxed)),
        );
        let buffer_generation = stop.generation();
        let mut peak = 0.0_f32;
        let mut buffer = [0.0f32; 512];
        for chunk in output.chunks_mut(channels * 256) {
            let frames = chunk.len() / channels;
            let stereo = &mut buffer[..frames * 2];
            let generation = stop.generation();
            mixer.render(stereo);
            for &id in mixer.stream_errors() {
                let _ = errors.push((id, 3, generation));
            }
            for sample in stereo.iter() {
                peak = peak.max(sample.abs());
            }
            for (frame, values) in chunk.chunks_mut(channels).zip(stereo.as_chunks::<2>().0) {
                for (index, sample) in frame.iter_mut().enumerate() {
                    *sample = T::from_sample(crate::devices::routed_sample(
                        index,
                        first_channel,
                        values[0],
                        values[1],
                    ));
                }
            }
        }
        // Nothing in this buffer has been handed back to the driver yet.
        if failed.load(Ordering::SeqCst) != 0 || stop.generation() != buffer_generation {
            output.fill(T::from_sample(0.0));
            peak = 0.0;
            mixer.render(&mut []);
        }
        telemetry
            .callback_frames
            .store((output.len() / channels) as u32, Ordering::Relaxed);
        telemetry.peak.store(peak.to_bits(), Ordering::Relaxed);
        let mut voices = mixer.active_voices();
        for ((slot, position_slot), level_slot) in telemetry
            .voices
            .iter()
            .zip(&telemetry.positions)
            .zip(&telemetry.levels)
        {
            let (value, position, level) = voices.next().map_or(
                (0, 0, 0),
                |(id, remaining, looping, bgm, position, paused, level)| {
                    let identity = ((id as u64) + 1) << 32;
                    (
                        identity
                            | remaining.min(0x1fff_ffff) as u64
                            | ((looping as u64) << 31)
                            | ((bgm as u64) << 30)
                            | ((paused as u64) << 29),
                        identity | position.min(u32::MAX as usize) as u64,
                        identity | u64::from(level.to_bits()),
                    )
                },
            );
            position_slot.store(position, Ordering::Relaxed);
            level_slot.store(level, Ordering::Relaxed);
            slot.store(value, Ordering::Release);
        }
        telemetry.callback_count.fetch_add(1, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::{error_code, error_message};

    #[test]
    #[ignore = "requires an explicitly selected Core Audio output by name"]
    #[cfg(target_os = "macos")]
    fn core_audio_opens_selected_device_silently() {
        let name = std::env::var("AUDIO_CLIP_DJ_TEST_OUTPUT").expect("set the output device name");
        let devices: Vec<_> = crate::devices::outputs()
            .unwrap()
            .into_iter()
            .filter(|device| device.name == name)
            .collect();
        assert_eq!(devices.len(), 1, "test output name must be unique");
        let monitor = crate::monitor::Monitor::default();
        let engine = super::Engine::default();
        let id = devices[0].id.clone();
        let rate = engine
            .open(id.clone(), 0, monitor.halt_signal(), || false)
            .unwrap();
        assert_eq!(engine.routing().unwrap(), Some((id, 0)));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let status = engine.status().unwrap();
            assert!(!status.failed);
            assert_eq!(status.peak, 0.0);
            assert!(status.voices.is_empty());
            if let Some(frames) = status.callback_frames {
                eprintln!("Core Audio: {rate} Hz, {frames} callback frames");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no output callback");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        engine.close();
    }

    #[test]
    #[ignore = "requires the BlackHole 2ch virtual Core Audio output"]
    #[cfg(target_os = "macos")]
    fn core_audio_stop_discards_queued_playback() {
        use super::*;
        let id = crate::devices::outputs()
            .unwrap()
            .into_iter()
            .find(|device| device.name == "BlackHole 2ch")
            .expect("install the BlackHole 2ch virtual output")
            .id;
        let host = cpal::default_host();
        let input = host
            .input_devices()
            .unwrap()
            .find(|device| {
                device
                    .description()
                    .is_ok_and(|info| info.name() == "BlackHole 2ch")
            })
            .expect("the matching BlackHole input must be available");
        let config = input.default_input_config().unwrap();
        assert_eq!(config.sample_format(), SampleFormat::F32);
        let captured = Arc::new(AtomicU32::new(f32::NAN.to_bits()));
        let capture_failed = Arc::new(AtomicBool::new(false));
        let callback_peak = captured.clone();
        let callback_failed = capture_failed.clone();
        let input_stream = input
            .build_input_stream(
                config.into(),
                move |samples: &[f32], _| {
                    let peak = samples
                        .iter()
                        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
                    callback_peak.store(peak.to_bits(), Ordering::Relaxed);
                },
                move |_| {
                    callback_failed.store(true, Ordering::SeqCst);
                },
                None,
            )
            .unwrap();
        input_stream.play().unwrap();
        let monitor = crate::monitor::Monitor::default();
        let engine = Engine::default();
        engine.open(id, 0, monitor.halt_signal(), || false).unwrap();
        let old = engine.generation();
        engine.resume(old).unwrap();

        let enqueue = |generation| {
            let clip = Clip {
                samples: Arc::from([0.05_f32; 4]),
            };
            let voice = Voice::new(clip, generation as usize, 0..4, 1.0, true, true, 0);
            assert!(
                engine
                    .session
                    .lock()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .commands
                    .push(Command::Play(voice, generation))
                    .is_ok()
            );
        };
        let wait = |audible| {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                let status = engine.status().unwrap();
                assert!(!status.failed);
                let input_peak = f32::from_bits(captured.load(Ordering::Relaxed));
                assert!(!capture_failed.load(Ordering::SeqCst));
                let input_matches = if audible {
                    input_peak > 0.025
                } else {
                    input_peak == 0.0
                };
                if (status.peak > 0.0) == audible
                    && status.voices.is_empty() != audible
                    && input_matches
                {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "unexpected output state"
                );
                thread::sleep(Duration::from_millis(5));
            }
        };

        enqueue(old);
        wait(true);
        engine.stop();
        let current = engine.generation();
        engine.resume(current).unwrap();
        enqueue(old);
        wait(false);
        // A valid new cue must still work, even when queued after a stale one.
        enqueue(current);
        wait(true);
        let status = engine.status().unwrap();
        assert_eq!(status.voices.len(), 1);
        assert_eq!(status.voices[0].id, current as usize);
        engine.stop();
        wait(false);
        engine.close();
    }

    #[test]
    fn interrupted_callback_silences_first_buffer_after_return() {
        use super::*;

        let (mut commands, consumer) = RingBuffer::new(4);
        let (errors, _) = RingBuffer::new(4);
        let stop = StopSignal::default();
        let monitor = crate::monitor::Monitor::default();
        let failed = Arc::new(AtomicU8::new(0));
        let mut render = output_renderer::<f32>(
            2,
            consumer,
            errors,
            stop.clone(),
            monitor.halt_signal(),
            failed.clone(),
            Arc::new(Telemetry::default()),
            0,
        );
        let generation = stop.generation();
        let clip = Clip {
            samples: Arc::from([0.25; 4]),
        };
        assert!(commands.push(Command::Resume(generation)).is_ok());
        assert!(
            commands
                .push(Command::Play(
                    Voice::new(clip, 0, 0..4, 1.0, true, true, 0),
                    generation,
                ))
                .is_ok()
        );

        let mut buffer = [0.0; 4];
        render(&mut buffer);
        assert_eq!(buffer, [0.25; 4]);
        thread::sleep(Duration::from_millis(1100));
        render(&mut buffer);
        assert_eq!(buffer, [0.0; 4]);
        assert_eq!(failed.load(Ordering::SeqCst), INTERRUPTION);
        assert_ne!(generation, stop.generation());
        assert_eq!(monitor.generation() & 1, 1);
    }

    #[test]
    #[ignore = "requires BlackHole 2ch and defaults to two hours"]
    #[cfg(target_os = "macos")]
    fn core_audio_streamed_bgm_with_repeated_effects() {
        use super::*;
        let duration = std::env::var("AUDIO_CLIP_DJ_SOAK_SECONDS")
            .map(|value| value.parse().unwrap())
            .unwrap_or(7200);
        let id = crate::devices::outputs()
            .unwrap()
            .into_iter()
            .find(|device| device.name == "BlackHole 2ch")
            .expect("install the BlackHole 2ch virtual output")
            .id;
        let monitor = crate::monitor::Monitor::default();
        let engine = Engine::default();
        let rate = engine.open(id, 0, monitor.halt_signal(), || false).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("loop.wav");
        let bytes = rate * 5 * 2;
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + bytes).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16_u32.to_le_bytes());
        wav.extend(1_u16.to_le_bytes());
        wav.extend(1_u16.to_le_bytes());
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 2).to_le_bytes());
        wav.extend(2_u16.to_le_bytes());
        wav.extend(16_u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(bytes.to_le_bytes());
        for sample in 0..rate * 5 {
            let phase = (sample % 128) as f32 / 128.0 * std::f32::consts::TAU;
            wav.extend(((phase.sin() * 1024.0) as i16).to_le_bytes());
        }
        std::fs::write(&path, wav).unwrap();
        let mut pad: Pad = serde_json::from_value(serde_json::json!({
            "name":"loop","asset":"loop.wav","kind":"bgm","key":null,"gain":1.0,
            "startSeconds":0.0,"endSeconds":null,"looping":true,"fadeMs":500,"enabled":true
        }))
        .unwrap();
        let bgm = engine.prepare(&path, &pad, engine.generation()).unwrap();
        let bgm_pad = pad.clone();
        pad.kind = PadKind::Effect;
        pad.end_seconds = Some(0.1);
        let effect = engine.prepare(&path, &pad, engine.generation()).unwrap();
        let generation = engine.generation();
        engine.resume(generation).unwrap();
        engine.play(bgm, &bgm_pad, generation).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(duration);
        while std::time::Instant::now() < deadline {
            engine.play(effect, &pad, generation).unwrap();
            thread::sleep(Duration::from_millis(250));
            let status = engine.status().unwrap();
            assert!(!status.failed);
            assert!(status.errors.is_empty(), "{:?}", status.errors);
            assert!(
                status
                    .voices
                    .iter()
                    .any(|voice| voice.id == bgm && voice.looping)
            );
            assert!(status.peak > 0.0);
        }
        engine.close();
    }

    #[test]
    fn venue_failure_stops_venue_and_latches_monitor() {
        let failed = std::sync::atomic::AtomicU8::new(0);
        let stop = crate::mixer::StopSignal::default();
        let monitor = crate::monitor::Monitor::default();
        let old_venue = stop.generation();
        let old_monitor = monitor.generation();
        super::report_output_failure(&failed, &stop, &monitor.halt_signal(), super::DRIVER_ERROR);
        assert_eq!(
            failed.load(std::sync::atomic::Ordering::SeqCst),
            super::DRIVER_ERROR
        );
        assert_ne!(stop.generation(), old_venue);
        assert_ne!(monitor.generation(), old_monitor);
        assert_eq!(monitor.generation() & 1, 1);
        assert!(monitor.resume(old_monitor).is_err());
    }

    #[test]
    fn mixer_rejections_report_failures_but_ignore_expected_noops() {
        assert!(error_message(error_code("voice limit reached").unwrap()).is_some());
        assert!(error_message(error_code("invalid clip").unwrap()).is_some());
        for reason in [
            "already playing",
            "BGM transition in progress",
            "playback stopped",
        ] {
            assert!(error_code(reason).is_none());
        }
    }
}
