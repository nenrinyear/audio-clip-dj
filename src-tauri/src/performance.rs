use crate::{engine::Engine, project::Pad, storage};
use std::{path::Path, sync::Mutex};

type PreparedPads = Vec<Vec<Option<(usize, Pad)>>>;
#[derive(Default)]
pub struct Performance {
    engine: Engine,
    pads: Mutex<Option<PreparedPads>>,
}
impl Performance {
    pub fn prepare(&self, directory: &str, device_id: String) -> Result<u32, String> {
        let mut pads = self.pads.lock().map_err(|e| e.to_string())?;
        *pads = None;
        self.engine.close();
        let project = storage::load(Path::new(directory))?;
        let generation = self.engine.generation();
        let rate = self.engine.open(device_id)?;
        let mut prepared = Vec::new();
        for page in project.pages {
            let mut row = Vec::new();
            for pad in page.pads {
                let item = match pad {
                    Some(pad) if pad.enabled => {
                        let path = Path::new(directory).join("assets").join(&pad.asset);
                        match self.engine.prepare(&path, &pad) {
                            Ok(index) => Some((index, pad)),
                            Err(error) => {
                                self.engine.close();
                                return Err(format!("{} / {}: {}", page.name, pad.name, error));
                            }
                        }
                    }
                    _ => None,
                };
                row.push(item);
            }
            prepared.push(row);
        }
        if self.engine.generation() != generation || self.engine.failed() {
            self.engine.close();
            return Err("準備中に停止または出力異常が発生しました".into());
        }
        *pads = Some(prepared);
        Ok(rate)
    }
    pub fn resume(&self) -> Result<u64, String> {
        let guard = self.pads.lock().map_err(|e| e.to_string())?;
        if guard.is_none() || self.engine.failed() {
            return Err("再生の準備ができていません".into());
        }
        let generation = self.engine.generation();
        self.engine.resume(generation)?;
        Ok(generation)
    }
    pub fn play(&self, page: usize, pad: usize, generation: u64) -> Result<(), String> {
        let guard = self.pads.lock().map_err(|e| e.to_string())?;
        let (index, settings) = guard
            .as_ref()
            .and_then(|pages| pages.get(page))
            .and_then(|pads| pads.get(pad))
            .and_then(Option::as_ref)
            .ok_or("パッドが準備されていません")?;
        self.engine.play(*index, settings, generation)
    }
    pub fn stop_bgm(&self, generation: u64) -> Result<(), String> {
        self.engine.stop_bgm(500, generation)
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
