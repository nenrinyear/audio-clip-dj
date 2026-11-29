//! Bounded, worker-driven audio read-ahead. Never construct or drop an owner
//! in the audio callback; the session must outlive all readers.
use crate::stream_decode::StreamDecoder;
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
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
    consumer: Consumer<[f32; 2]>,
    position: u64,
    length: u64,
    looping: bool,
    loop_in_prefix: bool,
    failed: Arc<AtomicU8>,
}
impl StreamReader {
    /// Nonblocking, allocation-free; suitable for an audio callback.
    pub fn next_frame(&mut self) -> ReadResult {
        if !self.looping && self.position >= self.length {
            return ReadResult::End;
        }
        let frame = if self.loop_in_prefix {
            Some(self.prefix[(self.position % self.length) as usize])
        } else if self.position < self.prefix.len() as u64 {
            Some(self.prefix[self.position as usize])
        } else {
            self.consumer.pop().ok()
        };
        match frame {
            Some(frame) => {
                self.position += 1;
                ReadResult::Frame(frame)
            }
            None if self.failed.load(Ordering::Acquire) != 0 => ReadResult::Failed,
            None => ReadResult::Underrun,
        }
    }
}

pub struct StreamOwner {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}
impl Drop for StreamOwner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn skip(decoder: &mut StreamDecoder, frames: u64) -> Result<(), String> {
    for _ in 0..frames {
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
    if rate == 0 || prefix_frames == 0 || queue_frames == 0 {
        return Err("先読み設定が不正です".into());
    }
    let mut scan = StreamDecoder::open(path, rate)?;
    let mut total = 0_u64;
    while scan.next_frame()?.is_some() {
        total = total.checked_add(1).ok_or("音源が長すぎます")?;
    }
    let end = end.unwrap_or(total);
    if start >= end || end > total {
        return Err("再生範囲が音源の長さを超えています".into());
    }
    let length = end - start;
    let mut decoder = StreamDecoder::open(path, rate)?;
    skip(&mut decoder, start)?;
    let prefix_len = (prefix_frames as u64).min(length) as usize;
    let mut prefix = Vec::with_capacity(prefix_len);
    for _ in 0..prefix_len {
        prefix.push(decoder.next_frame()?.ok_or("音源が途中で終了しました")?);
    }
    let loop_in_prefix = looping && prefix_len as u64 == length;
    let (producer, consumer) = RingBuffer::new(queue_frames);
    let stop = Arc::new(AtomicBool::new(false));
    let failed = Arc::new(AtomicU8::new(0));
    let (tx, rx) = mpsc::sync_channel(1);
    let path = path.to_owned();
    let thread_stop = stop.clone();
    let thread_failed = failed.clone();
    let worker = thread::spawn(move || {
        let mut state = Worker {
            path,
            rate,
            start,
            end,
            looping: looping && !loop_in_prefix,
            decoder,
            cursor: start + prefix_len as u64,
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
    let mut owner = StreamOwner {
        stop,
        worker: Some(worker),
    };
    match rx.recv_timeout(Duration::from_secs(30)) {
        Ok(Ok(())) => Ok((
            owner,
            StreamReader {
                prefix: prefix.into(),
                consumer,
                position: 0,
                length,
                looping,
                loop_in_prefix,
                failed,
            },
        )),
        Ok(Err(error)) => Err(error),
        Err(_) => {
            owner.stop.store(true, Ordering::Release);
            drop(owner.worker.take());
            Err("先読みの準備がタイムアウトしました".into())
        }
    }
}

struct Worker {
    path: PathBuf,
    rate: u32,
    start: u64,
    end: u64,
    looping: bool,
    decoder: StreamDecoder,
    cursor: u64,
    producer: Producer<[f32; 2]>,
    stop: Arc<AtomicBool>,
}
impl Worker {
    fn produce_one(&mut self) -> Result<(), String> {
        if self.cursor >= self.end {
            if !self.looping {
                return Ok(());
            }
            self.decoder = StreamDecoder::open(&self.path, self.rate)?;
            skip(&mut self.decoder, self.start)?;
            self.cursor = self.start;
        }
        let frame = self
            .decoder
            .next_frame()?
            .ok_or("音源が途中で終了しました")?;
        self.producer
            .push(frame)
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
    fn rejects_invalid_range_before_ready() {
        let file = audio();
        assert!(prepare(file.path(), 8_000, 3, Some(7), false, 2, 2).is_err());
        assert!(prepare(file.path(), 8_000, 3, Some(3), false, 2, 2).is_err());
    }
}
