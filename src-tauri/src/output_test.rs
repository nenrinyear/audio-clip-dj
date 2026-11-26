//! Short, bounded output test on an explicitly selected device.
use cpal::{
    FromSample, SampleFormat, SizedSample, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::Duration;

#[derive(Default)]
pub struct OutputTest(Mutex<Option<Arc<AtomicBool>>>);

impl OutputTest {
    pub fn stop(&self) {
        if let Ok(mut active) = self.0.lock() {
            if let Some(signal) = active.take() {
                signal.store(false, Ordering::SeqCst);
            }
        }
    }

    pub fn start(&self, device_id: String, first_channel: usize) -> Result<(), String> {
        let mut active = self.0.lock().map_err(|e| e.to_string())?;
        if let Some(previous) = active.take() {
            previous.store(false, Ordering::SeqCst);
        }
        let signal = Arc::new(AtomicBool::new(true));
        let worker_signal = signal.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let result = open_stream(&device_id, first_channel, worker_signal.clone());
            match result {
                Ok(stream) => {
                    if tx.send(Ok(())).is_err() {
                        worker_signal.store(false, Ordering::SeqCst);
                    }
                    for _ in 0..100 {
                        if !worker_signal.load(Ordering::SeqCst) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    worker_signal.store(false, Ordering::SeqCst);
                    drop(stream);
                }
                Err(error) => {
                    let _ = tx.send(Err(error));
                }
            }
        });
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {
                *active = Some(signal);
                Ok(())
            }
            Ok(Err(error)) => Err(error),
            Err(_) => {
                signal.store(false, Ordering::SeqCst);
                Err("出力機器の開始がタイムアウトしました".into())
            }
        }
    }
}

fn open_stream(
    id: &str,
    first_channel: usize,
    signal: Arc<AtomicBool>,
) -> Result<cpal::Stream, String> {
    let id: cpal::DeviceId = id.parse().map_err(|e: cpal::Error| e.to_string())?;
    let host = cpal::host_from_id(id.host()).map_err(|e| e.to_string())?;
    let device = host.device_by_id(&id).ok_or("出力機器が見つかりません")?;
    let supported = crate::devices::output_config(&device, first_channel)?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    if config.channels < 2 {
        return Err("ステレオ出力が必要です".into());
    }
    let stream = match format {
        SampleFormat::F32 => build::<f32>(&device, config, signal, first_channel)?,
        SampleFormat::F64 => build::<f64>(&device, config, signal, first_channel)?,
        SampleFormat::I16 => build::<i16>(&device, config, signal, first_channel)?,
        SampleFormat::I32 => build::<i32>(&device, config, signal, first_channel)?,
        SampleFormat::U16 => build::<u16>(&device, config, signal, first_channel)?,
        other => return Err(format!("このサンプル形式には対応していません: {other}")),
    };
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    signal: Arc<AtomicBool>,
    first_channel: usize,
) -> Result<cpal::Stream, String> {
    let rate = config.sample_rate as usize;
    let channels = config.channels as usize;
    let error_signal = signal.clone();
    let mut position = 0usize;
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _| {
                for frame in output.chunks_mut(channels) {
                    let enabled = signal.load(Ordering::Relaxed) && position < rate;
                    let edge = (rate / 100).max(1);
                    let envelope = (position as f32 / edge as f32)
                        .min(1.0)
                        .min((rate.saturating_sub(position)) as f32 / edge as f32);
                    let value = if enabled {
                        ((position as f32 * 440.0 * std::f32::consts::TAU) / rate as f32).sin()
                            * 0.03
                            * envelope
                    } else {
                        0.0
                    };
                    for (index, sample) in frame.iter_mut().enumerate() {
                        *sample = T::from_sample(crate::devices::routed_sample(
                            index,
                            first_channel,
                            value,
                            value,
                        ));
                    }
                    position = position.saturating_add(1);
                }
            },
            move |_| {
                error_signal.store(false, Ordering::SeqCst);
            },
            None,
        )
        .map_err(|e| e.to_string())
}
