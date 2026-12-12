//! Fixed-capacity stereo mixer. Clips are decoded before reaching the audio thread.
use crate::prefetch::{ReadResult, StreamReader};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone)]
pub struct Clip {
    pub samples: Arc<[f32]>,
}

/// Transport fades suppress clicks without changing the cue envelope.
pub(crate) fn transport_fade_step(rate: usize) -> f32 {
    1.0 / (rate.saturating_mul(30) / 1000).max(1) as f32
}

pub(crate) fn transport_level(level: f32, paused: bool, step: f32) -> f32 {
    if paused {
        (level - step).max(0.0)
    } else {
        (level + step).min(1.0)
    }
}

pub(crate) struct VoiceMix {
    pub gain: f32,
    pub fade_in: usize,
    pub fade_out: usize,
    pub fade_at_end: bool,
    pub smoothing_frames: usize,
}

pub struct Voice {
    pub clip: Clip,
    pub stream: Option<Arc<Mutex<StreamReader>>>,
    pub id: usize,
    pub position: usize,
    pub source_offset_frames: usize,
    pub paused: bool,
    pub pause_step: f32,
    pause_gain: f32,
    peak: f32,
    pub start: usize,
    pub end: usize,
    pub gain: f32,
    pub looping: bool,
    pub bgm: bool,
    pub fade_frames: usize,
    pub fade_in_frames: Option<usize>,
    pub fade_at_end: bool,
    pub restart_on_repeat: bool,
    level: f64,
    target: f64,
    fade_start: f64,
    fade_length: usize,
    fade_elapsed: usize,
    mix_correction: f64,
    mix_correction_frames: usize,
}
impl Voice {
    pub fn new(
        clip: Clip,
        id: usize,
        range: std::ops::Range<usize>,
        gain: f32,
        looping: bool,
        bgm: bool,
        fade_frames: usize,
    ) -> Self {
        Self {
            clip,
            stream: None,
            id,
            position: range.start,
            source_offset_frames: 0,
            paused: false,
            pause_step: 1.0,
            pause_gain: 1.0,
            peak: 0.0,
            start: range.start,
            end: range.end,
            gain,
            looping: looping && bgm,
            bgm,
            fade_frames,
            fade_in_frames: None,
            fade_at_end: false,
            restart_on_repeat: false,
            level: 1.0,
            target: 1.0,
            fade_start: 1.0,
            fade_length: 0,
            fade_elapsed: 0,
            mix_correction: 0.0,
            mix_correction_frames: 0,
        }
    }
    fn fade_to(&mut self, target: f64, frames: usize) {
        self.target = target;
        self.fade_start = self.level;
        self.fade_length = frames;
        self.fade_elapsed = 0;
        if frames == 0 {
            self.level = target;
        }
    }
    fn natural_end_gain(&self) -> f64 {
        if self.looping || !self.fade_at_end || self.fade_frames == 0 {
            return 1.0;
        }
        let remaining = (self.end - self.position) / 2;
        (remaining as f64 / self.fade_frames as f64).min(1.0)
    }

    fn update_mix(&mut self, mix: VoiceMix) {
        let previous_gain = f64::from(self.gain) * self.natural_end_gain() + self.mix_correction;
        if self.target == 0.0 && self.fade_frames != mix.fade_out {
            self.fade_to(
                0.0,
                mix.fade_out
                    .saturating_sub(self.fade_elapsed)
                    .max(mix.smoothing_frames),
            );
        } else if self.target == 1.0
            && self.fade_elapsed < self.fade_length
            && self.fade_in_frames != Some(mix.fade_in)
        {
            let elapsed = (self.position - self.start) / 2;
            self.fade_to(
                1.0,
                mix.fade_in
                    .saturating_sub(elapsed)
                    .max(mix.smoothing_frames),
            );
        }
        self.fade_in_frames = Some(mix.fade_in);
        self.fade_frames = mix.fade_out;
        self.fade_at_end = mix.fade_at_end;
        self.gain = mix.gain;
        self.mix_correction = previous_gain - f64::from(self.gain) * self.natural_end_gain();
        self.mix_correction_frames = if self.mix_correction == 0.0 {
            0
        } else {
            mix.smoothing_frames
        };
    }

    fn mix_gain(&mut self) -> f64 {
        let gain = f64::from(self.gain) * self.natural_end_gain() + self.mix_correction;
        if self.mix_correction_frames > 0 {
            self.mix_correction_frames -= 1;
            self.mix_correction *=
                self.mix_correction_frames as f64 / (self.mix_correction_frames + 1) as f64;
        }
        gain.max(0.0)
    }

    fn advance_fade(&mut self) {
        if self.fade_elapsed < self.fade_length {
            self.fade_elapsed += 1;
            let progress = self.fade_elapsed as f64 / self.fade_length as f64;
            self.level = self.fade_start + (self.target - self.fade_start) * progress;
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
    stream_errors: Vec<usize>,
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
            stream_errors: Vec::with_capacity(capacity),
        }
    }
    pub fn play(&mut self, mut voice: Voice, generation: u64) -> Result<(), &'static str> {
        if !self.armed || self.stop.generation() != generation || self.generation != generation {
            return Err("playback stopped");
        }
        if !voice.start.is_multiple_of(2)
            || !voice.end.is_multiple_of(2)
            || voice.start >= voice.end
            || (voice.stream.is_none() && voice.end > voice.clip.samples.len())
            || voice.position != voice.start
            || !voice.gain.is_finite()
            || !(0.0..=1.0).contains(&voice.gain)
        {
            return Err("invalid clip");
        }
        if let Some(current) = self.voices.iter_mut().flatten().find(|v| v.id == voice.id) {
            if current.paused && current.target != 0.0 {
                current.paused = false;
                return Ok(());
            }
            if !voice.bgm && voice.restart_on_repeat {
                if let Some(frames) = voice.fade_in_frames.filter(|&frames| frames > 0) {
                    voice.level = 0.0;
                    voice.fade_to(1.0, frames);
                }
                *current = voice;
                return Ok(());
            }
            return Err("already playing");
        }
        if voice.bgm
            && self
                .voices
                .iter()
                .flatten()
                .any(|v| v.bgm && !v.paused && v.fade_elapsed < v.fade_length)
        {
            return Err("BGM transition in progress");
        }
        let current_bgm = voice
            .bgm
            .then(|| {
                self.voices
                    .iter()
                    .position(|slot| slot.as_ref().is_some_and(|voice| voice.bgm))
            })
            .flatten();
        let outgoing_fade =
            current_bgm
                .and_then(|i| self.voices[i].as_ref())
                .map_or(0, |current| {
                    if current.paused && current.pause_gain == 0.0 {
                        0
                    } else if voice.fade_at_end
                        || voice.fade_in_frames.is_some()
                        || current.fade_at_end
                    {
                        current.fade_frames
                    } else {
                        voice.fade_frames
                    }
                });
        let replace_bgm = outgoing_fade == 0 && current_bgm.is_some();
        let slot = if replace_bgm {
            current_bgm
        } else {
            self.voices.iter().position(Option::is_none)
        }
        .ok_or("voice limit reached")?;
        if let Some(stream) = &voice.stream {
            let mut reader = stream.try_lock().map_err(|_| "BGM prefetch failed")?;
            if reader.has_failed() {
                return Err("BGM prefetch failed");
            }
            reader.restart();
        }
        if !replace_bgm && let Some(current) = current_bgm {
            if let Some(current) = &mut self.voices[current] {
                current.fade_to(0.0, outgoing_fade);
            }
        }
        let fade_in = voice.fade_in_frames.unwrap_or_else(|| {
            if current_bgm.is_some() {
                voice.fade_frames
            } else {
                0
            }
        });
        if fade_in > 0 {
            voice.level = 0.0;
            voice.fade_to(1.0, fade_in);
        }
        self.voices[slot] = Some(voice);
        Ok(())
    }
    #[cfg(test)]
    pub fn stop_bgm(&mut self, generation: u64) {
        self.stop_voice(None, generation);
    }
    pub fn stop_voice(&mut self, id: Option<usize>, generation: u64) {
        if !self.armed || generation != self.generation || generation != self.stop.generation() {
            return;
        }
        for slot in &mut self.voices {
            let Some(voice) = slot
                .as_mut()
                .filter(|voice| id.map_or(voice.bgm, |id| voice.id == id))
            else {
                continue;
            };
            if (voice.paused && voice.pause_gain == 0.0) || voice.fade_frames == 0 {
                *slot = None;
            } else if voice.target != 0.0 {
                if voice.paused {
                    voice.level *= f64::from(voice.pause_gain);
                    voice.pause_gain = 1.0;
                    voice.paused = false;
                }
                voice.fade_to(0.0, voice.fade_frames);
            }
        }
    }
    pub(crate) fn update_voice_mix(&mut self, id: usize, mix: VoiceMix, generation: u64) {
        if self.armed
            && generation == self.generation
            && generation == self.stop.generation()
            && let Some(voice) = self
                .voices
                .iter_mut()
                .flatten()
                .find(|voice| voice.id == id)
        {
            voice.update_mix(mix);
        }
    }

    pub fn pause_voice(&mut self, id: usize, generation: u64) {
        if self.armed
            && generation == self.generation
            && generation == self.stop.generation()
            && let Some(voice) = self
                .voices
                .iter_mut()
                .flatten()
                .find(|voice| voice.id == id && voice.target != 0.0)
        {
            voice.paused = true;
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
    pub fn active_voices(
        &self,
    ) -> impl Iterator<Item = (usize, usize, bool, bool, usize, bool, f32)> + '_ {
        self.voices.iter().flatten().map(|voice| {
            (
                voice.id,
                (voice.end - voice.position) / 2,
                voice.looping,
                voice.bgm,
                voice
                    .source_offset_frames
                    .saturating_add(voice.position / 2),
                voice.paused,
                voice.peak,
            )
        })
    }
    pub fn stream_errors(&self) -> &[usize] {
        &self.stream_errors
    }
    pub fn render(&mut self, output: &mut [f32]) {
        self.stream_errors.clear();
        output.fill(0.0);
        let generation = self.stop.generation();
        if generation != self.generation {
            self.voices.iter_mut().for_each(|voice| *voice = None);
            self.generation = generation;
            self.armed = false;
            return;
        }
        for voice in self.voices.iter_mut().flatten() {
            voice.peak = if voice.paused { 0.0 } else { voice.peak * 0.95 };
        }
        for frame in output.as_chunks_mut::<2>().0 {
            let mut left = 0.0_f64;
            let mut right = 0.0_f64;
            for slot in &mut self.voices {
                if let Some(voice) = slot {
                    let pause_gain = voice.pause_gain;
                    voice.pause_gain = transport_level(pause_gain, voice.paused, voice.pause_step);
                    if voice.paused && voice.pause_gain == 0.0 {
                        continue;
                    }
                    let transport_gain = if voice.paused || voice.pause_step == 1.0 {
                        voice.pause_gain
                    } else {
                        pause_gain
                    };
                    if voice.level == 0.0 && voice.target == 0.0 {
                        *slot = None;
                        continue;
                    }
                    if voice.position == voice.end {
                        if voice.looping {
                            voice.position = voice.start;
                        } else {
                            *slot = None;
                            continue;
                        }
                    }
                    let group_gain = if voice.bgm {
                        self.bgm_gain
                    } else {
                        self.effect_gain
                    };
                    let gain = voice.mix_gain()
                        * voice.level
                        * f64::from(transport_gain)
                        * f64::from(group_gain)
                        * f64::from(self.master);
                    let [sample_left, sample_right] = if let Some(stream) = &voice.stream {
                        let result = stream.try_lock().ok().map(|mut reader| reader.next_frame());
                        match result {
                            Some(ReadResult::Frame(frame)) => frame,
                            _ => {
                                // Each voice can fail once per render, and capacity
                                // was reserved when the mixer was created.
                                self.stream_errors.push(voice.id);
                                *slot = None;
                                continue;
                            }
                        }
                    } else {
                        [
                            voice.clip.samples[voice.position],
                            voice.clip.samples[voice.position + 1],
                        ]
                    };
                    let voice_left = f64::from(sample_left) * gain;
                    let voice_right = f64::from(sample_right) * gain;
                    voice.peak = voice
                        .peak
                        .max(voice_left.abs().max(voice_right.abs()).min(1.0) as f32);
                    left += voice_left;
                    right += voice_right;
                    voice.position += 2;
                    voice.advance_fade();
                    if (!voice.looping && voice.position == voice.end)
                        || (voice.level == 0.0 && voice.target == 0.0)
                    {
                        *slot = None;
                    }
                }
            }
            let peak = left.abs().max(right.abs());
            let scale = if peak > 1.0 { peak.recip() } else { 1.0 };
            frame[0] = (left * scale) as f32;
            frame[1] = (right * scale) as f32;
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
            0..4,
            1.0,
            looping,
            bgm,
            fade,
        )
    }
    #[test]
    fn effects_play_once_even_if_a_saved_pad_has_loop_enabled() {
        let stop = StopSignal::default();
        let generation = stop.generation();
        let mut mixer = Mixer::new(1, stop);
        mixer.resume(generation).unwrap();
        mixer.play(voice(1, false, true, 0), generation).unwrap();
        let mut output = [0.0; 8];
        mixer.render(&mut output);
        assert_eq!(&output[4..], &[0.0; 4]);
        assert_eq!(mixer.active_voices().count(), 0);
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
    fn stopping_one_pad_keeps_other_voices_and_rejects_stale_stop() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(2, stop.clone());
        let generation = stop.generation();
        mixer.resume(generation).unwrap();
        mixer.play(voice(1, true, true, 0), generation).unwrap();
        mixer.play(voice(2, false, false, 0), generation).unwrap();
        mixer.stop_voice(Some(1), generation.wrapping_add(1));
        assert_eq!(mixer.active_voices().count(), 2);
        mixer.stop_voice(Some(2), generation);
        assert_eq!(
            mixer.active_voices().map(|(id, ..)| id).collect::<Vec<_>>(),
            vec![1]
        );
    }

    #[test]
    fn live_mix_edit_changes_the_current_voice_without_restarting_it() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(1, stop.clone());
        let generation = stop.generation();
        mixer.resume(generation).unwrap();
        let clip = Clip {
            samples: vec![1.0; 16].into(),
        };
        let mut cue = Voice::new(clip, 1, 0..16, 1.0, false, false, 0);
        cue.fade_in_frames = Some(8);
        mixer.play(cue, generation).unwrap();
        let mut output = [0.0; 4];
        mixer.render(&mut output);
        assert_eq!(output, [0.0, 0.0, 0.125, 0.125]);

        mixer.update_voice_mix(
            1,
            VoiceMix {
                gain: 0.5,
                fade_in: 2,
                fade_out: 2,
                fade_at_end: true,
                smoothing_frames: 1,
            },
            generation,
        );
        assert_eq!(mixer.active_voices().next().unwrap().4, 2);
        mixer.render(&mut output);
        assert_eq!(output, [0.25, 0.25, 0.5, 0.5]);
        assert_eq!(mixer.active_voices().next().unwrap().4, 4);

        let mut ending = [0.0; 8];
        mixer.render(&mut ending);
        assert_eq!(ending, [0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.25, 0.25]);
        assert_eq!(mixer.active_voices().count(), 0);
    }

    #[test]
    fn cue_fade_starts_at_trim_and_transport_fades_freeze_and_resume() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(1, stop.clone());
        let generation = stop.generation();
        mixer.resume(generation).unwrap();
        let mut samples = vec![1.0; 64];
        samples[..4].fill(-1.0);
        let clip = Clip {
            samples: samples.into(),
        };
        let make_voice = || {
            let mut cue = Voice::new(clip.clone(), 1, 4..64, 1.0, false, false, 0);
            cue.fade_in_frames = Some(2);
            cue.pause_step = 0.25;
            cue
        };
        mixer.play(make_voice(), generation).unwrap();
        let mut initial = [0.0; 6];
        mixer.render(&mut initial);
        assert_eq!(initial, [0.0, 0.0, 0.5, 0.5, 1.0, 1.0]);

        mixer.pause_voice(1, generation);
        let mut faded = [0.0; 8];
        mixer.render(&mut faded);
        assert_eq!(faded, [0.75, 0.75, 0.5, 0.5, 0.25, 0.25, 0.0, 0.0]);
        let frozen = mixer.active_voices().next().unwrap().4;
        mixer.render(&mut faded);
        assert_eq!(faded, [0.0; 8]);
        assert_eq!(mixer.active_voices().next().unwrap().4, frozen);

        mixer.play(make_voice(), generation).unwrap();
        mixer.render(&mut faded);
        assert_eq!(faded, [0.0, 0.0, 0.25, 0.25, 0.5, 0.5, 0.75, 0.75]);
        assert_eq!(mixer.active_voices().next().unwrap().4, frozen + 4);
    }

    #[test]
    fn paused_voice_keeps_position_and_all_stop_discards_it() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(2, stop.clone());
        let generation = stop.generation();
        mixer.resume(generation).unwrap();
        mixer.play(voice(1, false, false, 0), generation).unwrap();
        let mut frame = [0.0; 2];
        mixer.render(&mut frame);
        assert_eq!(frame, [0.5, -0.5]);

        mixer.pause_voice(1, generation);
        mixer.play(voice(2, false, false, 0), generation).unwrap();
        mixer.render(&mut frame);
        assert_eq!(frame, [0.5, -0.5]);
        assert!(
            mixer
                .active_voices()
                .any(|(id, _, _, _, position, paused, _)| id == 1 && position == 1 && paused)
        );

        mixer.stop_voice(Some(2), generation);
        mixer.play(voice(1, false, false, 0), generation).unwrap();
        mixer.render(&mut frame);
        assert_eq!(frame, [0.25, -0.25]);

        mixer.play(voice(1, false, false, 0), generation).unwrap();
        mixer.pause_voice(1, generation);
        stop.stop();
        assert!(mixer.play(voice(1, false, false, 0), generation).is_err());
        mixer.render(&mut frame);
        assert_eq!(frame, [0.0; 2]);
        assert_eq!(mixer.active_voices().count(), 0);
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
        let effect = Clip {
            samples: Arc::from([0.5, -0.5, 0.25, -0.25].repeat(3)),
        };
        mixer
            .play(
                Voice::new(effect, 4, 0..12, 1.0, false, false, 0),
                generation,
            )
            .unwrap();
        let mut out = [0.0; 4];
        mixer.render(&mut out);
        assert_eq!(out, [1.0, -1.0, 0.5, -0.5]);
        mixer.stop_bgm(generation);
        mixer.render(&mut out[..2]);
        mixer.stop_bgm(generation);
        mixer.render(&mut out[2..]);
        assert_eq!(out, [1.0, -1.0, 0.375, -0.375]);
        mixer.render(&mut out);
        assert_eq!(out, [0.5, -0.5, 0.25, -0.25]);
    }
    #[test]
    fn failed_bgm_switch_keeps_current_bgm_playing() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(1, stop.clone());
        let generation = stop.generation();
        mixer.resume(generation).unwrap();
        mixer.play(voice(1, true, true, 2), generation).unwrap();
        assert_eq!(
            mixer.play(voice(2, true, true, 2), generation),
            Err("voice limit reached")
        );
        let mut output = [0.0; 4];
        mixer.render(&mut output);
        assert_eq!(output, [0.5, -0.5, 0.25, -0.25]);
        assert_eq!(mixer.active_voices().next().unwrap().0, 1);
        mixer.play(voice(2, true, true, 0), generation).unwrap();
        mixer.play(voice(3, true, true, 0), generation).unwrap();
        assert_eq!(mixer.active_voices().next().unwrap().0, 3);
        mixer.stop_bgm(generation);
        assert!(mixer.active_voices().next().is_none());
        mixer.play(voice(3, true, true, 0), generation).unwrap();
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
        let mut effect = Voice::new(clip.clone(), 7, 2..6, 1.0, false, false, 0);
        effect.restart_on_repeat = true;
        mixer.play(effect, generation).unwrap();
        let mut out = [0.0; 2];
        mixer.render(&mut out);
        assert_eq!(out, [0.5, -0.5]);
        let mut repeated = Voice::new(clip, 7, 2..6, 1.0, false, false, 0);
        repeated.restart_on_repeat = true;
        mixer.play(repeated, generation).unwrap();
        mixer.render(&mut out);
        assert_eq!(out, [0.5, -0.5]);
    }
    #[test]
    fn peak_limiting_preserves_the_stereo_balance() {
        let stop = StopSignal::default();
        let generation = stop.generation();
        let mut mixer = Mixer::new(2, stop);
        mixer.resume(generation).unwrap();
        let clip = Clip {
            samples: Arc::from([0.8, -0.4]),
        };
        for id in 0..2 {
            mixer
                .play(
                    Voice::new(clip.clone(), id, 0..2, 1.0, false, false, 0),
                    generation,
                )
                .unwrap();
        }
        let mut output = [0.0; 2];
        mixer.render(&mut output);
        assert_eq!(output, [1.0, -0.5]);
    }

    #[test]
    fn extreme_finite_samples_cannot_make_the_mix_nan() {
        let stop = StopSignal::default();
        let mut mixer = Mixer::new(3, stop.clone());
        let generation = stop.generation();
        mixer.resume(generation).unwrap();
        for (id, sample) in [(1, f32::MAX), (2, f32::MAX), (3, -f32::MAX)] {
            let clip = Clip {
                samples: Arc::from([sample, sample]),
            };
            mixer
                .play(Voice::new(clip, id, 0..2, 1.0, false, false, 0), generation)
                .unwrap();
        }
        let mut out = [0.0; 2];
        mixer.render(&mut out);
        assert_eq!(out, [1.0, 1.0]);
    }
    #[test]
    fn long_fade_progresses_and_finishes() {
        let mut cue = voice(1, true, true, 0);
        cue.fade_to(0.0, 100_000_000);
        cue.advance_fade();
        assert!(cue.level < 1.0);
        cue.fade_elapsed = cue.fade_length - 1;
        cue.advance_fade();
        assert_eq!(cue.level, 0.0);
    }
}
