//! Bounded, worker-driven audio read-ahead. Never construct or drop an owner
//! in the audio callback; the session must outlive all readers.
use crate::stream_decode::{StreamDecoder, validated_output_frames};
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Debug, PartialEq)]
pub enum ReadResult {
    Frame([f32; 2]),
    End,
    Underrun,
    Failed,
}

pub struct StreamReader {
    prefix: Arc<[[f32; 2]]>,
    consumer: Consumer<(u64, [f32; 2])>,
    requested_epoch: Arc<AtomicU64>,
    epoch: u64,
    pending: Option<[f32; 2]>,
    position: u64,
    length: u64,
    looping: bool,
    fully_buffered: bool,
    failed: Arc<AtomicU8>,
}
impl StreamReader {
    pub fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire) != 0
    }

    pub fn length(&self) -> u64 {
        self.length
    }

    /// Restart at the prepared beginning without opening or decoding a file.
    /// Old queue entries are discarded incrementally while the prefix plays.
    pub fn restart(&mut self) {
        if self.position == 0 && self.epoch == 1 {
            return;
        }
        self.position = 0;
        if self.fully_buffered {
            return;
        }
        self.pending = None;
        self.epoch = self.epoch.wrapping_add(1);
        self.requested_epoch.store(self.epoch, Ordering::Release);
    }

    fn discard_stale(&mut self) {
        if self.pending.is_some() {
            return;
        }
        // Bounded work per output frame, even if a long queue belongs to an old play.
        for _ in 0..16 {
            match self.consumer.pop() {
                Ok((epoch, frame)) if epoch == self.epoch => {
                    self.pending = Some(frame);
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }

    /// Nonblocking, allocation-free; suitable for an audio callback.
    pub fn next_frame(&mut self) -> ReadResult {
        if !self.looping && self.position >= self.length {
            return ReadResult::End;
        }
        if self.fully_buffered {
            let frame = self.prefix[(self.position % self.length) as usize];
            self.position += 1;
            return ReadResult::Frame(frame);
        }
        self.discard_stale();
        let frame = if self.position < self.prefix.len() as u64 {
            Some(self.prefix[self.position as usize])
        } else {
            self.pending.take()
        };
        match frame {
            Some(frame) => {
                self.position += 1;
                ReadResult::Frame(frame)
            }
            None if self.has_failed() => ReadResult::Failed,
            None => ReadResult::Underrun,
        }
    }
}

pub struct StreamOwner {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    failed: Arc<AtomicU8>,
}
impl StreamOwner {
    pub fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire) != 0
    }
}
impl Drop for StreamOwner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn skip(
    decoder: &mut StreamDecoder,
    frames: u64,
    cancelled: impl Fn() -> bool,
) -> Result<(), String> {
    for index in 0..frames {
        if index % 1024 == 0 && cancelled() {
            return Err("先読みを中止しました".into());
        }
        if decoder.next_frame()?.is_none() {
            return Err("再生範囲が音源の長さを超えています".into());
        }
    }
    Ok(())
}

/// Prepare a range and prefill the queue before reporting readiness. The owner
/// must remain alive until the reader has been removed from the audio callback.
pub fn prepare(
    path: &Path,
    rate: u32,
    start: u64,
    end: Option<u64>,
    looping: bool,
    prefix_frames: usize,
    queue_frames: usize,
) -> Result<(StreamOwner, StreamReader), String> {
    let total = validated_output_frames(path, rate, || false)?;
    prepare_validated(
        path,
        rate,
        start..end.unwrap_or(total),
        total,
        looping,
        prefix_frames,
        queue_frames,
        || false,
    )
}

/// Prepare a pad range in a file already validated at this output rate.
pub(crate) fn prepare_validated(
    path: &Path,
    rate: u32,
    range: std::ops::Range<u64>,
    total: u64,
    looping: bool,
    prefix_frames: usize,
    queue_frames: usize,
    cancelled: impl Fn() -> bool,
) -> Result<(StreamOwner, StreamReader), String> {
    if rate == 0 || prefix_frames == 0 || queue_frames == 0 {
        return Err("先読み設定が不正です".into());
    }
    let start = range.start;
    let end = range.end;
    if start >= end || end > total {
        return Err("再生範囲が音源の長さを超えています".into());
    }
    let length = end - start;
    let mut decoder = StreamDecoder::open(path, rate)?;
    skip(&mut decoder, start, &cancelled)?;
    let prefix_len = (prefix_frames as u64).min(length) as usize;
    let mut prefix = Vec::with_capacity(prefix_len);
    for frame in 0..prefix_len {
        if frame % 1024 == 0 && cancelled() {
            return Err("先読みを中止しました".into());
        }
        prefix.push(decoder.next_frame()?.ok_or("音源が途中で終了しました")?);
    }
    let fully_buffered = prefix_len as u64 == length;
    let (producer, consumer) = RingBuffer::new(if fully_buffered { 1 } else { queue_frames });
    let requested_epoch = Arc::new(AtomicU64::new(1));
    let worker_epoch = requested_epoch.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let failed = Arc::new(AtomicU8::new(0));
    let prefix: Arc<[[f32; 2]]> = prefix.into();
    let reader = StreamReader {
        prefix: prefix.clone(),
        consumer,
        requested_epoch,
        epoch: 1,
        pending: None,
        position: 0,
        length,
        looping,
        fully_buffered,
        failed: failed.clone(),
    };
    let mut owner = StreamOwner {
        failed,
        stop,
        worker: None,
    };
    if fully_buffered {
        return Ok((owner, reader));
    }

    let (tx, rx) = mpsc::sync_channel(1);
    let path = path.to_owned();
    let thread_stop = owner.stop.clone();
    let thread_failed = owner.failed.clone();
    let worker = thread::spawn(move || {
        let mut state = Worker {
            path,
            rate,
            start,
            end,
            looping,
            decoder,
            cursor: start + prefix_len as u64,
            needs_reopen: false,
            prefix,
            epoch: 1,
            requested_epoch: worker_epoch,
            producer,
            stop: thread_stop,
        };
        let result = state.prefill();
        if result.is_err() {
            thread_failed.store(1, Ordering::Release);
        }
        if tx.send(result).is_err() {
            return;
        }
        while !state.stop.load(Ordering::Acquire) {
            let requested = state.requested_epoch.load(Ordering::Acquire);
            if requested != state.epoch {
                if state.reset(requested).is_err() {
                    thread_failed.store(1, Ordering::Release);
                    break;
                }
            }
            if state.producer.is_full() || (!state.looping && state.cursor >= state.end) {
                thread::sleep(Duration::from_millis(2));
            } else if state.produce_one().is_err() {
                thread_failed.store(1, Ordering::Release);
                break;
            }
        }
        // Keep the producer and allocation alive until the non-realtime owner stops us.
        while !state.stop.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(2));
        }
    });
    owner.worker = Some(worker);
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let ready = loop {
        let error = if cancelled() {
            Some("先読みを中止しました")
        } else if std::time::Instant::now() >= deadline {
            Some("先読みの準備がタイムアウトしました")
        } else {
            None
        };
        if let Some(error) = error {
            owner.stop.store(true, Ordering::Release);
            // A decoder blocked in I/O must not hold up the operator.
            drop(owner.worker.take());
            return Err(error.into());
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(result) => break result,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("先読みが異常終了しました".into());
            }
        }
    };
    ready.map(|()| (owner, reader))
}

struct Worker {
    path: PathBuf,
    rate: u32,
    start: u64,
    end: u64,
    looping: bool,
    decoder: StreamDecoder,
    cursor: u64,
    needs_reopen: bool,
    prefix: Arc<[[f32; 2]]>,
    epoch: u64,
    requested_epoch: Arc<AtomicU64>,
    producer: Producer<(u64, [f32; 2])>,
    stop: Arc<AtomicBool>,
}
impl Worker {
    fn reset(&mut self, epoch: u64) -> Result<(), String> {
        self.reopen_after_prefix()?;
        self.cursor = self.start + self.prefix.len() as u64;
        self.epoch = epoch;
        self.needs_reopen = false;
        Ok(())
    }

    fn reopen_after_prefix(&mut self) -> Result<(), String> {
        self.decoder = StreamDecoder::open(&self.path, self.rate)?;
        skip(
            &mut self.decoder,
            self.start + self.prefix.len() as u64,
            || self.stop.load(Ordering::Acquire),
        )
    }

    fn produce_one(&mut self) -> Result<(), String> {
        if self.cursor >= self.end {
            if !self.looping {
                return Ok(());
            }
            self.cursor = self.start;
            self.needs_reopen = true;
        }

        let position = self.cursor - self.start;
        let frame = if position < self.prefix.len() as u64 {
            self.prefix[position as usize]
        } else {
            // The old decoder is at the end of the previous loop. Queue the
            // cached start of the next loop before waiting for a fresh decoder.
            if position == self.prefix.len() as u64 && self.needs_reopen {
                self.reopen_after_prefix()?;
                self.needs_reopen = false;
            }
            self.decoder
                .next_frame()?
                .ok_or("音源が途中で終了しました")?
        };
        self.producer
            .push((self.epoch, frame))
            .map_err(|_| "先読みバッファが満杯です")?;
        self.cursor += 1;
        Ok(())
    }
    fn prefill(&mut self) -> Result<(), String> {
        while !self.producer.is_full() && (self.looping || self.cursor < self.end) {
            if self.stop.load(Ordering::Acquire) {
                return Err("先読みの準備を中止しました".into());
            }
            self.produce_one()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn audio() -> tempfile::NamedTempFile {
        let mut file = tempfile::Builder::new().suffix(".wav").tempfile().unwrap();
        let samples = [0_i16, 4096, 8192, 12288, 16384, 20480];
        let size = (samples.len() * 2) as u32;
        file.write_all(b"RIFF").unwrap();
        file.write_all(&(36 + size).to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16_u32.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&8_000_u32.to_le_bytes()).unwrap();
        file.write_all(&16_000_u32.to_le_bytes()).unwrap();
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
    fn failed_prefetch_rejects_bgm_switch_without_fading_current_track() {
        use crate::mixer::{Clip, Mixer, StopSignal, Voice};
        use std::sync::Mutex;

        let file = audio();
        let (_owner, reader) = prepare(file.path(), 8_000, 0, None, true, 2, 8).unwrap();
        reader.failed.store(1, Ordering::Release);
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(2, stop.clone());
        let generation = stop.generation();
        mixer.resume(generation).unwrap();
        let current = Clip {
            samples: Arc::from([0.25; 4]),
        };
        mixer
            .play(Voice::new(current, 0, 0..4, 1.0, true, true, 0), generation)
            .unwrap();
        let mut next = Voice::new(
            Clip {
                samples: Arc::from([]),
            },
            1,
            0..12,
            1.0,
            true,
            true,
            2,
        );
        next.stream = Some(Arc::new(Mutex::new(reader)));
        assert_eq!(mixer.play(next, generation), Err("BGM prefetch failed"));
        let mut output = [0.0; 8];
        mixer.render(&mut output);
        assert_eq!(output, [0.25; 8]);
    }

    #[test]
    fn cancelled_worker_does_not_scan_to_a_late_start_position() {
        let file = audio();
        let mut decoder = StreamDecoder::open(file.path(), 8_000).unwrap();
        let stop = AtomicBool::new(true);
        assert_eq!(
            skip(&mut decoder, u64::MAX, || stop.load(Ordering::Acquire)).unwrap_err(),
            "先読みを中止しました"
        );
        assert_eq!(decoder.next_frame().unwrap(), Some([0.0; 2]));
    }

    #[test]
    fn venue_mixer_reads_prefix_and_queue_and_stops_on_generation_change() {
        use crate::mixer::{Clip, Mixer, StopSignal, Voice};
        use std::sync::Mutex;

        let file = audio();
        let (_owner, reader) = prepare(file.path(), 8_000, 1, Some(5), false, 2, 8).unwrap();
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(2, stop.clone());
        let generation = stop.generation();
        mixer.resume(generation).unwrap();
        let mut voice = Voice::new(
            Clip {
                samples: Arc::from([]),
            },
            0,
            0..8,
            1.0,
            false,
            true,
            0,
        );
        voice.stream = Some(Arc::new(Mutex::new(reader)));
        mixer.play(voice, generation).unwrap();
        let mut output = [0.0; 6];
        mixer.render(&mut output);
        assert_eq!(output, [0.125, 0.125, 0.25, 0.25, 0.375, 0.375]);
        stop.stop();
        mixer.render(&mut output);
        assert_eq!(output, [0.0; 6]);
    }

    #[test]
    fn prefilled_range_and_end_need_no_decoder_on_reader() {
        let file = audio();
        let (owner, mut reader) = prepare(file.path(), 8_000, 1, Some(5), false, 2, 8).unwrap();
        for expected in [0.125, 0.25, 0.375, 0.5] {
            assert_eq!(reader.next_frame(), ReadResult::Frame([expected, expected]));
        }
        assert_eq!(reader.next_frame(), ReadResult::End);
        drop(reader);
        drop(owner);
    }

    #[test]
    fn loop_is_prefilled_across_range_boundary() {
        let file = audio();
        let (owner, mut reader) = prepare(file.path(), 8_000, 1, Some(3), true, 1, 7).unwrap();
        for expected in [0.125, 0.25, 0.125, 0.25, 0.125, 0.25, 0.125, 0.25] {
            assert_eq!(reader.next_frame(), ReadResult::Frame([expected, expected]));
        }
        drop(reader);
        drop(owner);
    }

    #[test]
    fn short_loop_reuses_resident_prefix_without_draining_queue() {
        let file = audio();
        let (owner, mut reader) = prepare(file.path(), 8_000, 1, Some(3), true, 4, 1).unwrap();
        for index in 0..100 {
            let expected = if index % 2 == 0 { 0.125 } else { 0.25 };
            assert_eq!(reader.next_frame(), ReadResult::Frame([expected, expected]));
        }
        drop(reader);
        drop(owner);
    }

    #[test]
    fn restart_plays_prefix_immediately_and_discards_old_queue_data() {
        let file = audio();
        let (owner, mut reader) = prepare(file.path(), 8_000, 0, None, false, 2, 4).unwrap();
        assert_eq!(reader.next_frame(), ReadResult::Frame([0.0, 0.0]));
        assert_eq!(reader.next_frame(), ReadResult::Frame([0.125, 0.125]));
        assert_eq!(reader.next_frame(), ReadResult::Frame([0.25, 0.25]));
        reader.restart();
        assert_eq!(reader.next_frame(), ReadResult::Frame([0.0, 0.0]));
        assert_eq!(reader.next_frame(), ReadResult::Frame([0.125, 0.125]));
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            match reader.next_frame() {
                ReadResult::Frame(frame) => {
                    assert_eq!(frame, [0.25, 0.25]);
                    break;
                }
                ReadResult::Underrun if std::time::Instant::now() < deadline => thread::yield_now(),
                result => panic!("unexpected read: {result:?}"),
            }
        }
        drop(reader);
        drop(owner);
    }

    #[test]
    fn repeated_restart_never_returns_a_frame_from_an_old_play() {
        let file = audio();
        let (owner, mut reader) = prepare(file.path(), 8_000, 0, None, false, 2, 4).unwrap();
        for _ in 0..20 {
            reader.restart();
            assert_eq!(reader.next_frame(), ReadResult::Frame([0.0, 0.0]));
            assert_eq!(reader.next_frame(), ReadResult::Frame([0.125, 0.125]));
        }
        drop(reader);
        drop(owner);
    }

    #[test]
    fn rejects_invalid_range_before_ready() {
        let file = audio();
        assert!(prepare(file.path(), 8_000, 3, Some(7), false, 2, 2).is_err());
        assert!(prepare(file.path(), 8_000, 3, Some(3), false, 2, 2).is_err());
    }
}
