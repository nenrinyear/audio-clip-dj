use crate::{
    engine::Engine,
    project::{Pad, PadError},
    storage,
};
use std::{path::Path, sync::Mutex};

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayingPad {
    page: usize,
    pad: usize,
    name: String,
    remaining_seconds: f64,
    looping: bool,
    bgm: bool,
}
#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PreparationUpdate {
    Progress { message: String },
    Error { error: PadError },
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerformanceStatus {
    failed: bool,
    failure_reason: Option<&'static str>,
    peak: f32,
    callback_frames: Option<u32>,
    playing: Vec<PlayingPad>,
    errors: Vec<PadError>,
}

struct PreparedPage {
    name: String,
    pads: Vec<Option<(usize, Pad)>>,
}
#[derive(Default)]
pub struct Performance {
    engine: Engine,
    pads: Mutex<Option<Vec<PreparedPage>>>,
}
impl Performance {
    pub fn routing(&self) -> Result<Option<(String, usize)>, String> {
        self.engine.routing()
    }
    pub fn prepare(
        &self,
        directory: &str,
        device_id: String,
        first_channel: usize,
        monitor_stop: crate::monitor::HaltSignal,
        cancelled: impl Fn() -> bool,
        update: impl Fn(PreparationUpdate),
    ) -> Result<u32, String> {
        let mut pads = self.pads.lock().map_err(|e| e.to_string())?;
        if cancelled() {
            return Err("音源の準備を中止しました".into());
        }
        *pads = None;
        self.engine.close();
        let generation = self.engine.generation();
        let directory = Path::new(directory);
        let project = storage::load(directory)?;
        let missing_assets = storage::missing_assets(directory, &project);
        if cancelled() || self.engine.generation() != generation {
            return Err("音源の準備を中止しました".into());
        }
        if !missing_assets.is_empty() {
            let details = missing_assets
                .into_iter()
                .map(|error| {
                    let detail = format!(
                        "{} / {}: {}",
                        project.pages[error.page].name, error.name, error.reason
                    );
                    update(PreparationUpdate::Error { error });
                    detail
                })
                .collect::<Vec<_>>()
                .join("\n");
            return Err(format!("準備できない音源があります:\n{details}"));
        }
        let rate = self
            .engine
            .open(device_id, first_channel, monitor_stop, || {
                cancelled() || self.engine.generation() != generation
            })?;
        let total = project
            .pages
            .iter()
            .flat_map(|page| page.pads.iter().flatten())
            .filter(|pad| pad.enabled)
            .count();
        let mut current = 0;
        let mut prepared = Vec::new();
        let mut errors = Vec::new();
        'preparation: for (page_index, page) in project.pages.into_iter().enumerate() {
            let mut row = Vec::new();
            for (pad_index, pad) in page.pads.into_iter().enumerate() {
                if cancelled() || self.engine.generation() != generation || self.engine.failed() {
                    break 'preparation;
                }
                let item = match pad {
                    Some(pad) if pad.enabled => {
                        current += 1;
                        update(PreparationUpdate::Progress {
                            message: format!(
                                "音源を準備しています（{current}/{total}）\n{} / {}",
                                page.name, pad.name
                            ),
                        });
                        let path = directory.join("assets").join(&pad.asset);
                        match self.engine.prepare(&path, &pad, generation) {
                            Ok(index) => Some((index, pad)),
                            Err(error) => {
                                errors.push(format!("{} / {}: {}", page.name, pad.name, error));
                                update(PreparationUpdate::Error {
                                    error: PadError {
                                        page: page_index,
                                        pad: pad_index,
                                        name: pad.name,
                                        reason: error,
                                    },
                                });
                                None
                            }
                        }
                    }
                    _ => None,
                };
                row.push(item);
            }
            prepared.push(PreparedPage {
                name: page.name,
                pads: row,
            });
            if cancelled() || self.engine.generation() != generation || self.engine.failed() {
                break;
            }
        }
        if cancelled() || self.engine.generation() != generation || self.engine.failed() {
            self.engine.close();
            return Err("準備中に停止または出力異常が発生しました".into());
        }
        if !errors.is_empty() {
            self.engine.close();
            return Err(format!(
                "準備できない音源があります:\n{}",
                errors.join("\n")
            ));
        }
        *pads = Some(prepared);
        Ok(rate)
    }
    pub fn check_live_readiness(&self) -> Result<(), String> {
        let guard = self.pads.lock().map_err(|error| error.to_string())?;
        let pages = guard.as_ref().ok_or("再生の準備ができていません")?;
        let failed_clips = self.engine.failed_prepared_clips()?;
        if failed_clips.is_empty() {
            return Ok(());
        }

        let mut errors = Vec::new();
        for page in pages {
            for (index, pad) in page.pads.iter().flatten() {
                if failed_clips.binary_search(index).is_ok() {
                    errors.push(format!(
                        "{} / {}: BGMの先読みが停止しました",
                        page.name, pad.name
                    ));
                }
            }
        }
        Err(format!(
            "準備できない音源があります:\n{}",
            errors.join("\n")
        ))
    }

    pub fn generation(&self) -> u64 {
        self.engine.generation()
    }

    pub fn resume(&self, generation: u64) -> Result<u64, String> {
        let guard = self.pads.lock().map_err(|e| e.to_string())?;
        if guard.is_none() || self.engine.failed() {
            return Err("再生の準備ができていません".into());
        }
        self.engine.resume(generation)?;
        Ok(generation)
    }
    pub fn play(&self, page: usize, pad: usize, generation: u64) -> Result<(), String> {
        let guard = self.pads.lock().map_err(|e| e.to_string())?;
        let (index, settings) = guard
            .as_ref()
            .and_then(|pages| pages.get(page))
            .and_then(|page| page.pads.get(pad))
            .and_then(Option::as_ref)
            .ok_or("パッドが準備されていません")?;
        self.engine.play(*index, settings, generation)
    }
    pub fn set_master(&self, gain: f32) -> Result<(), String> {
        self.engine.set_master(gain)
    }
    pub fn set_group_gain(&self, bgm: bool, gain: f32) -> Result<(), String> {
        self.engine.set_group_gain(bgm, gain)
    }
    pub fn status(&self) -> Result<PerformanceStatus, String> {
        let guard = self.pads.lock().map_err(|e| e.to_string())?;
        let pages = guard.as_ref().ok_or("再生の準備ができていません")?;
        let status = self.engine.status()?;
        let mut playing = Vec::new();
        for (page_index, page) in pages.iter().enumerate() {
            for (pad_index, pad) in page.pads.iter().enumerate() {
                if let Some((id, settings)) = pad
                    && let Some(voice) = status.voices.iter().find(|voice| voice.id == *id)
                {
                    playing.push(PlayingPad {
                        page: page_index,
                        pad: pad_index,
                        name: settings.name.clone(),
                        remaining_seconds: voice.remaining_seconds,
                        looping: voice.looping,
                        bgm: voice.bgm,
                    });
                }
            }
        }
        let errors = status
            .errors
            .iter()
            .filter_map(|(id, reason)| {
                pages.iter().enumerate().find_map(|(page, prepared)| {
                    prepared.pads.iter().enumerate().find_map(|(pad, item)| {
                        item.as_ref()
                            .filter(|(index, _)| index == id)
                            .map(|(_, settings)| PadError {
                                page,
                                pad,
                                name: settings.name.clone(),
                                reason: (*reason).to_string(),
                            })
                    })
                })
            })
            .collect();
        Ok(PerformanceStatus {
            failed: status.failed,
            failure_reason: status.failure_reason,
            peak: status.peak,
            callback_frames: status.callback_frames,
            playing,
            errors,
        })
    }
    pub fn stop_bgm(&self, generation: u64) -> Result<(), String> {
        self.engine.stop_bgm(generation)
    }
    pub fn stop(&self) {
        self.engine.stop();
    }
    pub fn close(&self) {
        self.engine.stop();
        if let Ok(mut pads) = self.pads.lock() {
            *pads = None;
            self.engine.close();
        }
    }
    pub fn failed(&self) -> bool {
        self.engine.failed()
    }
}
