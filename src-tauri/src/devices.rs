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
