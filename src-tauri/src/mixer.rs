//! Audio mixing primitives. All clip preparation happens before a voice reaches the mixer.
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

/// A fully decoded, interleaved stereo clip at the output sample rate.
#[derive(Clone)]
pub struct Clip {
    pub samples: Arc<[f32]>,
}

pub struct Voice {
    pub clip: Clip,
    pub position: usize,
    pub gain: f32,
    pub looping: bool,
}

/// An emergency stop is visible to the audio thread even when its command queue is full.
#[derive(Clone, Default)]
pub struct StopSignal(Arc<AtomicU64>);

impl StopSignal {
    pub fn stop(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    pub fn generation(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

pub struct Mixer {
    voices: Vec<Option<Voice>>,
    stop: StopSignal,
    generation: u64,
    master: f32,
    armed: bool,
}

impl Mixer {
    pub fn new(capacity: usize, stop: StopSignal) -> Self {
        let generation = stop.generation();
        Self {
            voices: (0..capacity).map(|_| None).collect(),
            stop,
            generation,
            master: 1.0,
            armed: false,
        }
    }

    /// Reject stale commands and invalid stereo buffers before they can reach the callback.
    pub fn play(&mut self, voice: Voice, generation: u64) -> Result<(), &'static str> {
        if !self.armed || self.stop.generation() != generation || self.generation != generation {
            return Err("playback stopped");
        }
        if voice.clip.samples.is_empty()
            || voice.clip.samples.len() % 2 != 0
            || voice.position % 2 != 0
            || voice.position >= voice.clip.samples.len()
            || !voice.gain.is_finite()
            || voice.gain < 0.0
        {
            return Err("invalid clip");
        }
        let slot = self
            .voices
            .iter_mut()
            .find(|slot| slot.is_none())
            .ok_or("voice limit reached")?;
        *slot = Some(voice);
        Ok(())
    }

    /// Resume only after the callback has observed the latest stop generation.
    pub fn resume(&mut self, generation: u64) -> Result<(), &'static str> {
        if self.stop.generation() != generation || self.generation != generation {
            return Err("stop is still pending");
        }
        self.armed = true;
        Ok(())
    }

    pub fn set_master(&mut self, gain: f32) -> Result<(), &'static str> {
        if !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
            return Err("invalid master gain");
        }
        self.master = gain;
        Ok(())
    }

    pub fn render(&mut self, output: &mut [f32]) {
        output.fill(0.0);
        let generation = self.stop.generation();
        if generation != self.generation {
            self.voices.iter_mut().for_each(|voice| *voice = None);
            self.generation = generation;
            self.armed = false;
            return;
        }
        for slot in &mut self.voices {
            if let Some(voice) = slot {
                for sample in output.iter_mut() {
                    if voice.position == voice.clip.samples.len() {
                        if voice.looping {
                            voice.position = 0;
                        } else {
                            break;
                        }
                    }
                    *sample += voice.clip.samples[voice.position] * voice.gain * self.master;
                    voice.position += 1;
                }
                if !voice.looping && voice.position == voice.clip.samples.len() {
                    *slot = None;
                }
            }
        }
        // Hard limiting guarantees that summed samples remain in the output range.
        for sample in output {
            *sample = sample.clamp(-1.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn voice() -> Voice {
        Voice {
            clip: Clip {
                samples: Arc::from([0.5, -0.5, 0.25, -0.25]),
            },
            position: 0,
            gain: 1.0,
            looping: false,
        }
    }
    #[test]
    fn mixes_and_releases_finished_voices() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(1, stop.clone());
        mixer.resume(stop.generation()).unwrap();
        mixer.play(voice(), stop.generation()).unwrap();
        let mut out = [0.0; 6];
        mixer.render(&mut out);
        assert_eq!(out, [0.5, -0.5, 0.25, -0.25, 0.0, 0.0]);
        assert!(mixer.play(voice(), stop.generation()).is_ok());
    }
    #[test]
    fn stop_rejects_old_commands_and_silences_voices() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(2, stop.clone());
        let old = stop.generation();
        mixer.resume(old).unwrap();
        mixer.play(voice(), old).unwrap();
        stop.stop();
        assert!(mixer.play(voice(), old).is_err());
        let mut out = [1.0; 4];
        mixer.render(&mut out);
        assert_eq!(out, [0.0; 4]);
        assert!(mixer.play(voice(), old).is_err());
        assert!(mixer.play(voice(), stop.generation()).is_err());
        mixer.resume(stop.generation()).unwrap();
        assert!(mixer.play(voice(), stop.generation()).is_ok());
    }
}
