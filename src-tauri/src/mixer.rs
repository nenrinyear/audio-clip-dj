//! Fixed-capacity stereo mixer. Clips are decoded before reaching the audio thread.
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone)]
pub struct Clip {
    pub samples: Arc<[f32]>,
}

pub struct Voice {
    pub clip: Clip,
    pub id: usize,
    pub position: usize,
    pub start: usize,
    pub end: usize,
    pub gain: f32,
    pub looping: bool,
    pub bgm: bool,
    pub fade_frames: usize,
    pub restart_on_repeat: bool,
    level: f32,
    target: f32,
    step: f32,
}
impl Voice {
    pub fn new(
        clip: Clip,
        id: usize,
        start: usize,
        end: usize,
        gain: f32,
        looping: bool,
        bgm: bool,
        fade_frames: usize,
    ) -> Self {
        Self {
            clip,
            id,
            position: start,
            start,
            end,
            gain,
            looping,
            bgm,
            fade_frames,
            restart_on_repeat: false,
            level: 1.0,
            target: 1.0,
            step: 0.0,
        }
    }
    fn fade_to(&mut self, target: f32, frames: usize) {
        self.target = target;
        if frames == 0 {
            self.level = target;
            self.step = 0.0;
        } else {
            self.step = (target - self.level) / frames as f32;
        }
    }
    fn advance_fade(&mut self) {
        if self.step > 0.0 {
            self.level = (self.level + self.step).min(self.target);
        }
        if self.step < 0.0 {
            self.level = (self.level + self.step).max(self.target);
        }
        if self.level == self.target {
            self.step = 0.0;
        }
    }
}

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
    bgm_gain: f32,
    effect_gain: f32,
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
            bgm_gain: 1.0,
            effect_gain: 1.0,
            armed: false,
        }
    }
    pub fn play(&mut self, mut voice: Voice, generation: u64) -> Result<(), &'static str> {
        if !self.armed || self.stop.generation() != generation || self.generation != generation {
            return Err("playback stopped");
        }
        if voice.start % 2 != 0
            || voice.end % 2 != 0
            || voice.start >= voice.end
            || voice.end > voice.clip.samples.len()
            || voice.position != voice.start
            || !voice.gain.is_finite()
            || !(0.0..=1.0).contains(&voice.gain)
        {
            return Err("invalid clip");
        }
        if let Some(current) = self.voices.iter_mut().flatten().find(|v| v.id == voice.id) {
            if !voice.bgm && voice.restart_on_repeat {
                current.position = current.start;
                return Ok(());
            }
            return Err("already playing");
        }
        if voice.bgm && self.voices.iter().flatten().any(|v| v.bgm && v.step != 0.0) {
            return Err("BGM transition in progress");
        }
        let slot = self
            .voices
            .iter()
            .position(Option::is_none)
            .ok_or("voice limit reached")?;
        if voice.bgm {
            let has_bgm = self.voices.iter().flatten().any(|v| v.bgm);
            if has_bgm {
                for current in self.voices.iter_mut().flatten().filter(|v| v.bgm) {
                    current.fade_to(0.0, voice.fade_frames);
                }
                if voice.fade_frames > 0 {
                    voice.level = 0.0;
                    voice.fade_to(1.0, voice.fade_frames);
                }
            }
        }
        self.voices[slot] = Some(voice);
        Ok(())
    }
    pub fn stop_bgm(&mut self, frames: usize, generation: u64) {
        if !self.armed || generation != self.generation || generation != self.stop.generation() {
            return;
        }
        for voice in self.voices.iter_mut().flatten().filter(|v| v.bgm) {
            voice.fade_to(0.0, frames);
        }
    }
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
    pub fn set_group_gains(&mut self, bgm: f32, effect: f32) -> Result<(), &'static str> {
        if !bgm.is_finite()
            || !effect.is_finite()
            || !(0.0..=1.0).contains(&bgm)
            || !(0.0..=1.0).contains(&effect)
        {
            return Err("invalid group gain");
        }
        self.bgm_gain = bgm;
        self.effect_gain = effect;
        Ok(())
    }
    pub fn active_voices(&self) -> impl Iterator<Item = (usize, usize, bool, bool)> + '_ {
        self.voices.iter().flatten().map(|voice| {
            (
                voice.id,
                (voice.end - voice.position) / 2,
                voice.looping,
                voice.bgm,
            )
        })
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
                for frame in output.chunks_exact_mut(2) {
                    if voice.level == 0.0 && voice.target == 0.0 {
                        break;
                    }
                    if voice.position == voice.end {
                        if voice.looping {
                            voice.position = voice.start;
                        } else {
                            break;
                        }
                    }
                    let group_gain = if voice.bgm {
                        self.bgm_gain
                    } else {
                        self.effect_gain
                    };
                    let gain = voice.gain * voice.level * group_gain * self.master;
                    frame[0] += voice.clip.samples[voice.position] * gain;
                    frame[1] += voice.clip.samples[voice.position + 1] * gain;
                    voice.position += 2;
                    voice.advance_fade();
                }
                if (!voice.looping && voice.position == voice.end)
                    || (voice.level == 0.0 && voice.target == 0.0)
                {
                    *slot = None;
                }
            }
        }
        for sample in output {
            *sample = sample.clamp(-1.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn voice(id: usize, bgm: bool, looping: bool, fade: usize) -> Voice {
        Voice::new(
            Clip {
                samples: Arc::from([0.5, -0.5, 0.25, -0.25]),
            },
            id,
            0,
            4,
            1.0,
            looping,
            bgm,
            fade,
        )
    }
    #[test]
    fn mixes_and_releases_finished_voices() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(1, stop.clone());
        mixer.resume(stop.generation()).unwrap();
        mixer
            .play(voice(1, false, false, 0), stop.generation())
            .unwrap();
        assert!(
            mixer
                .play(voice(1, false, false, 0), stop.generation())
                .is_err()
        );
        let mut out = [0.0; 6];
        mixer.render(&mut out);
        assert_eq!(out, [0.5, -0.5, 0.25, -0.25, 0.0, 0.0]);
        assert!(
            mixer
                .play(voice(1, false, false, 0), stop.generation())
                .is_ok()
        );
    }
    #[test]
    fn stop_rejects_old_commands_and_silences_voices() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(2, stop.clone());
        let old = stop.generation();
        mixer.resume(old).unwrap();
        mixer.play(voice(1, false, true, 0), old).unwrap();
        stop.stop();
        assert!(mixer.play(voice(2, false, false, 0), old).is_err());
        let mut out = [1.0; 4];
        mixer.render(&mut out);
        assert_eq!(out, [0.0; 4]);
        assert!(
            mixer
                .play(voice(2, false, false, 0), stop.generation())
                .is_err()
        );
        mixer.resume(stop.generation()).unwrap();
        assert!(
            mixer
                .play(voice(2, false, false, 0), stop.generation())
                .is_ok()
        );
    }
    #[test]
    fn bgm_crossfade_and_stop_leave_effects_playing() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(4, stop.clone());
        let generation = stop.generation();
        mixer.resume(generation).unwrap();
        mixer.play(voice(1, true, true, 2), generation).unwrap();
        mixer.play(voice(2, true, true, 2), generation).unwrap();
        assert!(mixer.play(voice(3, true, true, 2), generation).is_err());
        mixer.play(voice(4, false, true, 0), generation).unwrap();
        let mut out = [0.0; 4];
        mixer.render(&mut out);
        assert_eq!(out, [1.0, -1.0, 0.5, -0.5]);
        mixer.stop_bgm(0, generation);
        mixer.render(&mut out);
        assert_eq!(out, [0.5, -0.5, 0.25, -0.25]);
    }
    #[test]
    fn group_levels_are_independent_and_master_applies_to_both() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(2, stop.clone());
        let generation = stop.generation();
        mixer.resume(generation).unwrap();
        mixer.play(voice(1, true, true, 0), generation).unwrap();
        mixer.play(voice(2, false, true, 0), generation).unwrap();
        mixer.set_group_gains(0.0, 0.5).unwrap();
        mixer.set_master(0.5).unwrap();
        let mut out = [0.0; 2];
        mixer.render(&mut out);
        assert_eq!(out, [0.125, -0.125]);
        assert!(mixer.set_group_gains(f32::NAN, 1.0).is_err());
    }
    #[test]
    fn repeated_effect_restarts_from_its_configured_start() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(1, stop.clone());
        let generation = stop.generation();
        mixer.resume(generation).unwrap();
        let clip = Clip {
            samples: Arc::from([0.1, -0.1, 0.5, -0.5, 0.25, -0.25]),
        };
        let mut effect = Voice::new(clip.clone(), 7, 2, 6, 1.0, false, false, 0);
        effect.restart_on_repeat = true;
        mixer.play(effect, generation).unwrap();
        let mut out = [0.0; 2];
        mixer.render(&mut out);
        assert_eq!(out, [0.5, -0.5]);
        let mut repeated = Voice::new(clip, 7, 2, 6, 1.0, false, false, 0);
        repeated.restart_on_repeat = true;
        mixer.play(repeated, generation).unwrap();
        mixer.render(&mut out);
        assert_eq!(out, [0.5, -0.5]);
    }
}
