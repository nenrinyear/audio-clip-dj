//! Explicitly armed, hold-to-play test tone on a selected output.
use cpal::{
    FromSample, SampleFormat, SizedSample, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::time::Duration;

#[derive(Clone, Default)]
pub struct OutputTest {
    generation: Arc<AtomicU64>,
    start_lock: Arc<Mutex<()>>,
    active: Arc<AtomicU64>,
    rendered: Arc<AtomicU64>,
    worker: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
}

fn cancel_if_current(generation: &AtomicU64, token: u64) {
    let _ = generation.compare_exchange(
        token,
        token.wrapping_add(1),
        Ordering::SeqCst,
        Ordering::SeqCst,
    );
}

impl OutputTest {
    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn stop_and_wait(&self) -> Result<(), String> {
        self.stop();
        let _guard = self.start_lock.lock().map_err(|error| error.to_string())?;
        self.wait_for_worker()
    }

    fn wait_for_worker(&self) -> Result<(), String> {
        let mut worker = self.worker.lock().map_err(|error| error.to_string())?;
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while worker.as_ref().is_some_and(|handle| !handle.is_finished()) {
            if std::time::Instant::now() >= deadline {
                return Err("出力テストの機器解放を待っています。再試行してください".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if let Some(handle) = worker.take() {
            handle.join().map_err(|_| "出力テストが異常終了しました")?;
        }
        Ok(())
    }

    pub fn activate(&self, token: u64) -> Result<(), String> {
        if self.generation.load(Ordering::SeqCst) != token {
            return Err("テスト音は停止しています".into());
        }
        self.active.store(token, Ordering::SeqCst);
        Ok(())
    }

    pub fn activate_and_wait(&self, token: u64) -> Result<(), String> {
        self.activate(token)?;
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            if self.generation.load(Ordering::SeqCst) != token {
                return Err("テスト音は停止しています".into());
            }
            if self.rendered.load(Ordering::Acquire) == token {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                cancel_if_current(&self.generation, token);
                return Err("テスト音を音声バッファに送れませんでした".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn start(&self, device_id: String, first_channel: usize) -> Result<u64, String> {
        let token = self
            .generation
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        let _guard = self.start_lock.lock().map_err(|e| e.to_string())?;
        if self.generation.load(Ordering::SeqCst) != token {
            return Err("テスト音の開始中に停止しました".into());
        }
        self.wait_for_worker()?;
        let worker_generation = self.generation.clone();
        let active = self.active.clone();
        let rendered = self.rendered.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let handle = std::thread::spawn(move || {
            #[cfg(windows)]
            if let Some(endpoint) = crate::devices::exclusive_base_id(&device_id) {
                match crate::devices::open_exclusive(endpoint, first_channel) {
                    Ok(mut stream) => {
                        let mut render = test_renderer::<i16>(
                            stream.rate as usize,
                            2,
                            worker_generation.clone(),
                            active,
                            first_channel,
                            token,
                            rendered,
                        );
                        let ready = match stream.render_next(&mut render) {
                            Ok(true) => Ok(()),
                            Ok(false) => Err("テスト出力の音声バッファが届きません".into()),
                            Err(error) => Err(error.to_string()),
                        };
                        let can_play = ready.is_ok();
                        if tx.send(ready).is_ok() && can_play {
                            while worker_generation.load(Ordering::SeqCst) == token {
                                if !matches!(stream.render_next(&mut render), Ok(true)) {
                                    break;
                                }
                            }
                        }
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error));
                    }
                }
                cancel_if_current(&worker_generation, token);
                return;
            }
            let result = open_stream(
                &device_id,
                first_channel,
                worker_generation.clone(),
                active,
                token,
                rendered,
            );
            match result {
                Ok(stream) => {
                    if tx.send(Ok(())).is_err() {
                        cancel_if_current(&worker_generation, token);
                    }
                    loop {
                        if worker_generation.load(Ordering::SeqCst) != token {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    cancel_if_current(&worker_generation, token);
                    drop(stream);
                }
                Err(error) => {
                    cancel_if_current(&worker_generation, token);
                    let _ = tx.send(Err(error));
                }
            }
        });
        *self.worker.lock().map_err(|error| error.to_string())? = Some(handle);
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) if self.generation.load(Ordering::SeqCst) == token => Ok(token),
            Ok(Ok(())) => Err("テスト音の開始中に停止しました".into()),
            Ok(Err(error)) => Err(error),
            Err(_) => {
                cancel_if_current(&self.generation, token);
                Err("出力機器の開始がタイムアウトしました".into())
            }
        }
    }
}

fn open_stream(
    id: &str,
    first_channel: usize,
    signal: Arc<AtomicU64>,
    active: Arc<AtomicU64>,
    token: u64,
    rendered: Arc<AtomicU64>,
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
    let received = Arc::new(AtomicBool::new(false));
    let cancellation = signal.clone();
    let stream = match format {
        SampleFormat::F32 => build::<f32>(
            &device,
            config,
            signal,
            active,
            first_channel,
            token,
            received.clone(),
            rendered.clone(),
        )?,
        SampleFormat::F64 => build::<f64>(
            &device,
            config,
            signal,
            active,
            first_channel,
            token,
            received.clone(),
            rendered.clone(),
        )?,
        SampleFormat::I16 => build::<i16>(
            &device,
            config,
            signal,
            active,
            first_channel,
            token,
            received.clone(),
            rendered.clone(),
        )?,
        SampleFormat::I24 => build::<cpal::I24>(
            &device,
            config,
            signal,
            active,
            first_channel,
            token,
            received.clone(),
            rendered.clone(),
        )?,
        SampleFormat::I32 => build::<i32>(
            &device,
            config,
            signal,
            active,
            first_channel,
            token,
            received.clone(),
            rendered.clone(),
        )?,
        SampleFormat::U16 => build::<u16>(
            &device,
            config,
            signal,
            active,
            first_channel,
            token,
            received.clone(),
            rendered.clone(),
        )?,
        other => return Err(format!("このサンプル形式には対応していません: {other}")),
    };
    stream.play().map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while !received.load(Ordering::Acquire) {
        if cancellation.load(Ordering::SeqCst) != token {
            return Err("テスト音の開始中に停止しました".into());
        }
        if std::time::Instant::now() >= deadline {
            return Err("テスト出力の音声バッファが届きません".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(stream)
}

fn build<T: SizedSample + FromSample<f32> + 'static>(
    device: &cpal::Device,
    config: StreamConfig,
    signal: Arc<AtomicU64>,
    active: Arc<AtomicU64>,
    first_channel: usize,
    token: u64,
    received: Arc<AtomicBool>,
    rendered: Arc<AtomicU64>,
) -> Result<cpal::Stream, String> {
    let error_signal = signal.clone();
    let mut render = test_renderer(
        config.sample_rate as usize,
        config.channels as usize,
        signal,
        active,
        first_channel,
        token,
        rendered,
    );
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _| {
                render(output);
                received.store(true, Ordering::Release);
            },
            move |_| cancel_if_current(&error_signal, token),
            None,
        )
        .map_err(|error| error.to_string())
}

fn test_renderer<T: SizedSample + FromSample<f32>>(
    rate: usize,
    channels: usize,
    signal: Arc<AtomicU64>,
    active: Arc<AtomicU64>,
    first_channel: usize,
    token: u64,
    rendered: Arc<AtomicU64>,
) -> impl FnMut(&mut [T]) + use<T> {
    let mut position = 0;
    let mut reported_tone = false;
    move |output| {
        let mut sent_tone = false;
        for frame in output.chunks_mut(channels) {
            let enabled =
                signal.load(Ordering::SeqCst) == token && active.load(Ordering::SeqCst) == token;
            let edge = (rate / 100).max(1);
            let envelope = (position as f32 / edge as f32).min(1.0);
            let value = if enabled {
                (((position % rate) as f32 * 440.0 * std::f32::consts::TAU) / rate as f32).sin()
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
            if enabled {
                position = if position >= rate * 2 {
                    rate
                } else {
                    position + 1
                };
            }
            if !reported_tone && value.abs() >= 0.001 && first_channel < frame.len() {
                sent_tone = true;
            }
        }
        if sent_tone && signal.load(Ordering::SeqCst) == token {
            rendered.store(token, Ordering::Release);
            reported_tone = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn waiting_for_test_shutdown_releases_worker_before_venue_open() {
        let test = OutputTest::default();
        let token = test.generation.load(Ordering::SeqCst);
        let signal = test.generation.clone();
        let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_released = released.clone();
        *test.worker.lock().unwrap() = Some(std::thread::spawn(move || {
            while signal.load(Ordering::SeqCst) == token {
                std::thread::yield_now();
            }
            worker_released.store(true, Ordering::Release);
        }));
        test.stop_and_wait().unwrap();
        assert!(released.load(Ordering::Acquire));
        assert!(test.worker.lock().unwrap().is_none());
    }

    #[test]
    fn activation_requires_the_current_uncancelled_generation() {
        let test = OutputTest::default();
        let token = test.generation.fetch_add(1, Ordering::SeqCst) + 1;
        assert_eq!(test.active.load(Ordering::SeqCst), 0);
        test.activate(token).unwrap();
        assert_eq!(test.active.load(Ordering::SeqCst), token);
        test.stop();
        assert!(test.activate(token).is_err());
        assert_ne!(test.generation.load(Ordering::SeqCst), token);
        let newer = test.generation.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(test.activate(token).is_err());
        test.activate(newer).unwrap();
        assert_eq!(test.active.load(Ordering::SeqCst), newer);
    }

    #[test]
    fn stop_is_not_blocked_by_device_start_and_cancels_only_current_tone() {
        let test = OutputTest::default();
        let _starting = test.start_lock.lock().unwrap();
        let current = test.generation.fetch_add(1, Ordering::SeqCst) + 1;
        test.stop();
        assert_ne!(test.generation.load(Ordering::SeqCst), current);
        let newer = test.generation.load(Ordering::SeqCst);
        cancel_if_current(&test.generation, current);
        assert_eq!(test.generation.load(Ordering::SeqCst), newer);
    }
}
