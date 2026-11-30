use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PadError {
    pub page: usize,
    pub pad: usize,
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub version: u32,
    pub name: String,
    pub pages: Vec<Page>,
    #[serde(default = "output_roles")]
    pub output_roles: [OutputRole; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutputRole {
    Venue,
    Monitor,
}

pub fn output_roles() -> [OutputRole; 2] {
    [OutputRole::Venue, OutputRole::Monitor]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub name: String,
    pub pads: Vec<Option<Pad>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pad {
    pub name: String,
    pub asset: String,
    pub kind: PadKind,
    #[serde(default)]
    pub color: PadColor,
    pub key: Option<String>,
    pub gain: f32,
    pub start_seconds: f64,
    pub end_seconds: Option<f64>,
    pub looping: bool,
    #[serde(default)]
    pub repeat: RepeatAction,
    pub fade_ms: u32,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PadKind {
    Bgm,
    Effect,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PadColor {
    #[default]
    Neutral,
    Blue,
    Green,
    Amber,
    Red,
    Purple,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RepeatAction {
    #[default]
    Ignore,
    Restart,
}

pub fn valid_asset_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':'])
}

impl Project {
    pub fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err("Unsupported project version".into());
        }
        if self.name.trim().is_empty() || self.pages.is_empty() {
            return Err("Project needs a name and at least one page".into());
        }
        if self.output_roles[0] == self.output_roles[1] {
            return Err("会場出力と試聴出力の用途が必要です".into());
        }
        let mut keys = HashSet::new();
        for page in &self.pages {
            if page.name.trim().is_empty() || page.pads.len() != 16 {
                return Err("Each page needs a name and 16 pad positions".into());
            }
            for pad in page.pads.iter().flatten() {
                if pad.name.trim().is_empty() || !valid_asset_name(&pad.asset) {
                    return Err("Invalid pad name or asset reference".into());
                }
                if !pad.gain.is_finite()
                    || !(0.0..=1.0).contains(&pad.gain)
                    || !pad.start_seconds.is_finite()
                    || pad.start_seconds < 0.0
                    || pad
                        .end_seconds
                        .is_some_and(|end| !end.is_finite() || end <= pad.start_seconds)
                {
                    return Err(format!("Invalid playback settings for {}", pad.name));
                }
                if let Some(key) = &pad.key {
                    let key = key.trim().to_lowercase();
                    if key.is_empty() || key == "escape" || !keys.insert(key) {
                        return Err(format!(
                            "{} / {}: 使用できないキー、または重複したキーです",
                            page.name, pad.name
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_projects_gain_portable_output_roles_on_save() {
        let project: Project =
            serde_json::from_str(r#"{"version":1,"name":"show","pages":[]}"#).unwrap();
        assert_eq!(project.output_roles, output_roles());
        let saved = serde_json::to_value(project).unwrap();
        assert_eq!(
            saved["outputRoles"],
            serde_json::json!(["venue", "monitor"])
        );
    }

    #[test]
    fn old_pad_defaults_to_ignoring_repeats() {
        let json = r#"{"name":"cue","asset":"cue.wav","kind":"effect","key":null,"gain":1.0,"startSeconds":0.0,"endSeconds":null,"looping":false,"fadeMs":500,"enabled":true}"#;
        let pad: Pad = serde_json::from_str(json).unwrap();
        assert!(matches!(pad.repeat, RepeatAction::Ignore));
        assert!(matches!(pad.color, PadColor::Neutral));
    }
}
