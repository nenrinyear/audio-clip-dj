//! Realtime output session. Decoding and device creation occur on worker threads.
use crate::{
    decode,
    mixer::{Clip, Mixer, StopSignal, Voice},
};
use cpal::{
    FromSample, SampleFormat, SizedSample, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const VOICES: usize = 32;
const QUEUE: usize = 128;

enum Command {
    Resume(u64),
    Play(Voice, u64),
}
struct Session {
    commands: Producer<Command>,
    stop: StopSignal,
    alive: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    rate: u32,
    clips: Vec<Clip>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop.stop();
        self.alive.store(false, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
#[derive(Default)]
pub struct Engine {
    session: Mutex<Option<Session>>,
    stop: StopSignal,
}
impl Engine {
    pub fn open(&self, id: String) -> Result<u32, String> {
        let mut session = self.session.lock().map_err(|e| e.to_string())?;
        *session = None;
        let (producer, consumer) = RingBuffer::new(QUEUE);
        let stop = self.stop.clone();
        let thread_stop = stop.clone();
        let alive = Arc::new(AtomicBool::new(true));
        let thread_alive = alive.clone();
        let failed = Arc::new(AtomicBool::new(false));
        let thread_failed = failed.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker =
            thread::spawn(
                move || match open_stream(&id, consumer, thread_stop, thread_failed) {
                    Ok((stream, rate)) => {
                        if tx.send(Ok(rate)).is_ok() {
                            while thread_alive.load(Ordering::SeqCst) {
                                thread::sleep(Duration::from_millis(10));
                            }
                        }
                        drop(stream);
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error));
                    }
                },
            );
        let rate = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(rate)) => rate,
            result => {
                alive.store(false, Ordering::SeqCst);
                // A stuck driver may still be starting. Do not wait indefinitely on the UI thread.
                drop(worker);
                return Err(match result {
                    Ok(Err(error)) => error,
                    _ => "出力機器の開始がタイムアウトしました".into(),
                });
            }
        };
        *session = Some(Session {
            commands: producer,
            stop,
            alive,
            failed,
            worker: Some(worker),
            rate,
            clips: Vec::new(),
        });
        Ok(rate)
    }
    pub fn prepare(&self, path: &Path) -> Result<usize, String> {
        let mut guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_mut().ok_or("出力が開始されていません")?;
        if session.failed.load(Ordering::SeqCst) {
            return Err("出力機器に異常があります".into());
        }
        let clip = decode::decode(path, session.rate)?.clip;
        session.clips.push(clip);
        Ok(session.clips.len() - 1)
    }
    pub fn resume(&self) -> Result<(), String> {
        let mut guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_mut().ok_or("出力が開始されていません")?;
        if session.failed.load(Ordering::SeqCst) {
            return Err("出力機器に異常があります".into());
        }
        session
            .commands
            .push(Command::Resume(session.stop.generation()))
            .map_err(|_| "操作が混み合っています".to_string())
    }
    pub fn play(&self, index: usize, gain: f32, looping: bool) -> Result<(), String> {
        let mut guard = self.session.lock().map_err(|e| e.to_string())?;
        let session = guard.as_mut().ok_or("出力が開始されていません")?;
        if session.failed.load(Ordering::SeqCst) {
            return Err("出力機器に異常があります".into());
        }
        if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
            return Err("音量が不正です".into());
        }
        let clip = session
            .clips
            .get(index)
            .ok_or("音源が準備されていません")?
            .clone();
        let generation = session.stop.generation();
        session
            .commands
            .push(Command::Play(
                Voice {
                    clip,
                    position: 0,
                    gain,
                    looping,
                },
                generation,
            ))
            .map_err(|_| "操作が混み合っています".into())
    }
    pub fn stop(&self) {
        self.stop.stop();
    }
    pub fn close(&self) {
        if let Ok(mut guard) = self.session.lock() {
            *guard = None;
        }
    }
}

fn open_stream(
    id: &str,
    commands: Consumer<Command>,
    stop: StopSignal,
    failed: Arc<AtomicBool>,
) -> Result<(cpal::Stream, u32), String> {
    let id: cpal::DeviceId = id.parse().map_err(|e: cpal::Error| e.to_string())?;
    let host = cpal::host_from_id(id.host()).map_err(|e| e.to_string())?;
    let device = host.device_by_id(&id).ok_or("出力機器が見つかりません")?;
    let supported = device.default_output_config().map_err(|e| e.to_string())?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    if config.channels < 2 || config.sample_rate == 0 {
        return Err("ステレオ出力が必要です".into());
    }
    let rate = config.sample_rate;
    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, config, commands, stop, failed)?,
        SampleFormat::F64 => build::<f64>(&device, config, commands, stop, failed)?,
        SampleFormat::I16 => build::<i16>(&device, config, commands, stop, failed)?,
        SampleFormat::I32 => build::<i32>(&device, config, commands, stop, failed)?,
        SampleFormat::U16 => build::<u16>(&device, config, commands, stop, failed)?,
        other => return Err(format!("このサンプル形式には対応していません: {other}")),
    };
    stream.play().map_err(|e| e.to_string())?;
    Ok((stream, rate))
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    mut commands: Consumer<Command>,
    stop: StopSignal,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, String> {
    let channels = config.channels as usize;
    let mut mixer = Mixer::new(VOICES, stop.clone());
    let error_stop = stop.clone();
    let error_failed = failed.clone();
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _| {
                // Observe emergency stop before consuming commands, including a subsequent resume.
                mixer.render(&mut []);
                while let Ok(command) = commands.pop() {
                    match command {
                        Command::Resume(generation) => {
                            let _ = mixer.resume(generation);
                        }
                        Command::Play(voice, generation) => {
                            let _ = mixer.play(voice, generation);
                        }
                    }
                }
                let mut buffer = [0.0f32; 512];
                for chunk in output.chunks_mut(channels * 256) {
                    let frames = chunk.len() / channels;
                    let stereo = &mut buffer[..frames * 2];
                    mixer.render(stereo);
                    if failed.load(Ordering::SeqCst) {
                        stereo.fill(0.0);
                    }
                    for (frame, values) in chunk.chunks_mut(channels).zip(stereo.chunks_exact(2)) {
                        for (index, sample) in frame.iter_mut().enumerate() {
                            *sample = T::from_sample(match index {
                                0 => values[0],
                                1 => values[1],
                                _ => 0.0,
                            });
                        }
                    }
                }
            },
            move |_| {
                error_failed.store(true, Ordering::SeqCst);
                error_stop.stop();
            },
            None,
        )
        .map_err(|e| e.to_string())
}
