use cpal::{
    SampleFormat,
    traits::{DeviceTrait, HostTrait},
};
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

pub(crate) fn exclusive_base_id(id: &str) -> Option<&str> {
    id.strip_prefix("exclusive:")
}

#[cfg(windows)]
pub(crate) fn open_exclusive(
    id: &str,
    first_channel: usize,
) -> Result<crate::wasapi_exclusive::ExclusiveOutput, String> {
    if first_channel != 0 {
        return Err("WASAPI 排他では出力 1–2 を選択してください".into());
    }
    let id: cpal::DeviceId = id.parse().map_err(|error: cpal::Error| error.to_string())?;
    if id.host() != cpal::HostId::Wasapi || !id.id().starts_with('{') {
        return Err("WASAPI 排他には固定の出力機器が必要です".into());
    }
    let host = cpal::host_from_id(id.host()).map_err(|error| error.to_string())?;
    let device = host.device_by_id(&id).ok_or("出力機器が見つかりません")?;
    let rate = device
        .default_output_config()
        .map_err(|error| error.to_string())?
        .sample_rate();
    crate::wasapi_exclusive::ExclusiveOutput::open(id.id(), rate)
        .map_err(|error| format!("WASAPI 排他で機器を開けません: {error}"))
}

/// Only enumerate concrete devices. CPAL's default device may follow OS routing changes.
pub fn outputs() -> Result<Vec<OutputDevice>, String> {
    let mut result = Vec::new();
    let mut errors = Vec::new();
    for host_id in cpal::available_hosts() {
        let devices = match cpal::host_from_id(host_id).and_then(|host| host.output_devices()) {
            Ok(devices) => devices,
            Err(error) => {
                errors.push(format!("{}: {error}", host_id.name()));
                continue;
            }
        };
        for device in devices {
            let (id, name) = match device.id().and_then(|id| {
                device
                    .description()
                    .map(|description| (id.to_string(), description.name().to_owned()))
            }) {
                Ok(info) => info,
                Err(error) => {
                    errors.push(format!("{}: {error}", host_id.name()));
                    continue;
                }
            };
            let default = device.default_output_config().ok();
            let mut configurations: Vec<_> = match device.supported_output_configs() {
                Ok(configs) => configs
                    .filter(|config| {
                        config.channels() >= 2 && playable_format(config.sample_format())
                    })
                    .map(|config| OutputConfiguration {
                        channels: config.channels(),
                        min_sample_rate: config.min_sample_rate(),
                        max_sample_rate: config.max_sample_rate(),
                        sample_format: config.sample_format().to_string(),
                    })
                    .collect(),
                Err(error) => {
                    errors.push(format!("{name}: {error}"));
                    Vec::new()
                }
            };
            if let Some(config) = default.filter(|config| config.channels() >= 2) {
                let rate = config.sample_rate();
                let format = config.sample_format().to_string();
                if playable_format(config.sample_format())
                    && !configurations.iter().any(|listed| {
                        listed.channels == config.channels()
                            && listed.sample_format == format
                            && (listed.min_sample_rate..=listed.max_sample_rate).contains(&rate)
                    })
                {
                    configurations.push(OutputConfiguration {
                        channels: config.channels(),
                        min_sample_rate: rate,
                        max_sample_rate: rate,
                        sample_format: format,
                    });
                }
                #[cfg(windows)]
                if host_id == cpal::HostId::Wasapi {
                    result.push(OutputDevice {
                        backend: "WASAPI 排他".into(),
                        id: format!("exclusive:{id}"),
                        name: name.clone(),
                        configurations: vec![OutputConfiguration {
                            channels: 2,
                            min_sample_rate: rate,
                            max_sample_rate: rate,
                            sample_format: "i16".into(),
                        }],
                    });
                }
            }
            if configurations.is_empty() {
                continue;
            }
            result.push(OutputDevice {
                backend: host_id.name().to_owned(),
                id,
                name,
                configurations,
            });
        }
    }
    if result.is_empty() && !errors.is_empty() {
        return Err(errors.join("\n"));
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
    if !first_channel.is_multiple_of(2) || required > u16::MAX as usize {
        return Err("ステレオのチャンネルペアを選択してください".into());
    }
    let default = device.default_output_config().ok();
    let rate = default
        .as_ref()
        .map_or(48_000, |config| config.sample_rate());
    let format = default
        .as_ref()
        .map_or(SampleFormat::F32, |config| config.sample_format());
    if let Some(default) = default.filter(|config| {
        usize::from(config.channels()) >= required && playable_format(config.sample_format())
    }) {
        return Ok(default);
    }
    device
        .supported_output_configs()
        .map_err(|e| e.to_string())?
        .filter(|config| {
            usize::from(config.channels()) >= required && playable_format(config.sample_format())
        })
        .min_by_key(|config| {
            (
                !config.contains_rate(rate),
                config.sample_format() != format,
                config.channels(),
            )
        })
        .and_then(|config| {
            let rate = rate.clamp(config.min_sample_rate(), config.max_sample_rate());
            config.try_with_sample_rate(rate)
        })
        .ok_or_else(|| "指定したチャンネルペアはこの出力形式で使えません".into())
}

fn playable_format(format: SampleFormat) -> bool {
    matches!(
        format,
        SampleFormat::F32
            | SampleFormat::F64
            | SampleFormat::I16
            | SampleFormat::I24
            | SampleFormat::I32
            | SampleFormat::U16
    )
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

/// Reject a monitor channel pair that overlaps the venue pair on the same device.
/// Channel pairs are contiguous even-indexed stereo pairs, so a conflict occurs only
/// when both the device and the first channel match.
pub fn check_channel_conflict(
    venue_device: Option<&str>,
    venue_first_channel: usize,
    monitor_device: &str,
    monitor_first_channel: usize,
) -> Result<(), String> {
    if !monitor_first_channel.is_multiple_of(2) {
        return Err("ステレオのチャンネルペアを選択してください".into());
    }
    if venue_device
        .is_some_and(|device| exclusive_base_id(device).unwrap_or(device) == monitor_device)
        && venue_first_channel == monitor_first_channel
    {
        return Err("試聴用チャンネルは会場用チャンネルと重なっています".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{check_channel_conflict, routed_sample};
    #[test]
    fn stereo_pair_leaves_other_channels_silent() {
        let output: Vec<_> = (0..6)
            .map(|index| routed_sample(index, 2, 0.5, -0.25))
            .collect();
        assert_eq!(output, [0.0, 0.0, 0.5, -0.25, 0.0, 0.0]);
    }

    #[test]
    fn monitor_conflict_only_when_same_device_and_channel() {
        // Different devices never conflict.
        assert!(check_channel_conflict(Some("a"), 0, "b", 0).is_ok());
        // Same device, different channel pairs never conflict.
        assert!(check_channel_conflict(Some("a"), 0, "a", 2).is_ok());
        assert!(check_channel_conflict(Some("a"), 2, "a", 0).is_ok());
        // No venue selected never conflicts.
        assert!(check_channel_conflict(None, 0, "a", 0).is_ok());
        // Same device and same channel pair conflicts.
        assert!(check_channel_conflict(Some("a"), 0, "a", 0).is_err());
        assert!(check_channel_conflict(Some("exclusive:a"), 0, "a", 0).is_err());
        // Odd monitor channel is rejected.
        assert!(check_channel_conflict(Some("a"), 0, "a", 1).is_err());
    }
}
