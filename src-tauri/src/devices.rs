use cpal::traits::{DeviceTrait, HostTrait};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputDevice {
    pub backend: String,
    pub id: String,
    pub name: String,
    pub configurations: Vec<OutputConfiguration>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputConfiguration {
    pub channels: u16,
    pub min_sample_rate: u32,
    pub max_sample_rate: u32,
    pub sample_format: String,
}

/// Only enumerate concrete devices. CPAL's default device may follow OS routing changes.
pub fn outputs() -> Result<Vec<OutputDevice>, String> {
    let mut result = Vec::new();
    for host_id in cpal::available_hosts() {
        let host = cpal::host_from_id(host_id).map_err(|e| format!("{}: {e}", host_id.name()))?;
        for device in host
            .output_devices()
            .map_err(|e| format!("{}: {e}", host_id.name()))?
        {
            let id = device.id().map_err(|e| e.to_string())?.to_string();
            let name = device
                .description()
                .map_err(|e| e.to_string())?
                .name()
                .to_owned();
            let configurations = device
                .supported_output_configs()
                .map_err(|e| format!("{name}: {e}"))?
                .map(|config| OutputConfiguration {
                    channels: config.channels(),
                    min_sample_rate: config.min_sample_rate(),
                    max_sample_rate: config.max_sample_rate(),
                    sample_format: config.sample_format().to_string(),
                })
                .collect();
            result.push(OutputDevice {
                backend: host_id.name().to_owned(),
                id,
                name,
                configurations,
            });
        }
    }
    Ok(result)
}

/// Select a concrete stream format large enough to contain the chosen stereo pair.
pub fn output_config(
    device: &cpal::Device,
    first_channel: usize,
) -> Result<cpal::SupportedStreamConfig, String> {
    let required = first_channel
        .checked_add(2)
        .ok_or("チャンネル番号が不正です")?;
    if first_channel % 2 != 0 || required > u16::MAX as usize {
        return Err("ステレオのチャンネルペアを選択してください".into());
    }
    let default = device.default_output_config().map_err(|e| e.to_string())?;
    if usize::from(default.channels()) >= required {
        return Ok(default);
    }
    let rate = default.sample_rate();
    let format = default.sample_format();
    device
        .supported_output_configs()
        .map_err(|e| e.to_string())?
        .filter(|config| {
            usize::from(config.channels()) >= required
                && config.sample_format() == format
                && config.contains_rate(rate)
        })
        .min_by_key(|config| config.channels())
        .and_then(|config| config.try_with_sample_rate(rate))
        .ok_or_else(|| "指定したチャンネルペアはこの出力形式で使えません".into())
}

pub fn routed_sample(index: usize, first_channel: usize, left: f32, right: f32) -> f32 {
    if index == first_channel {
        left
    } else if index == first_channel + 1 {
        right
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::routed_sample;
    #[test]
    fn stereo_pair_leaves_other_channels_silent() {
        let output: Vec<_> = (0..6)
            .map(|index| routed_sample(index, 2, 0.5, -0.25))
            .collect();
        assert_eq!(output, [0.0, 0.0, 0.5, -0.25, 0.0, 0.0]);
    }
}
