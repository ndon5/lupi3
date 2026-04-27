use std::{
    collections::HashMap,
    env,
    error::Error,
    net::IpAddr,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Deserializer, Serialize};
use tokio::{fs, sync::RwLock};

use crate::playback::is_safe_recording_filename;

pub const STOP_NOTE: u8 = 127;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub enum SyncProtocol {
    #[serde(alias = "Mtc")]
    MTC,
    AbletonLink,
    FreeRun,
}

impl Default for SyncProtocol {
    fn default() -> Self {
        Self::MTC
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Config {
    #[serde(default)]
    pub sync_protocol: SyncProtocol,
    #[serde(default)]
    pub input_filters: HashMap<u16, InputFilter>,
    #[serde(default)]
    pub output_unicast: HashMap<u16, String>,
    #[serde(default)]
    pub trigger_map: HashMap<u8, String>,
    #[serde(
        default,
        alias = "active_midi_port",
        deserialize_with = "deserialize_midi_input_port"
    )]
    pub midi_input_port: String,
    #[serde(default)]
    pub midi_channel: Option<u8>,
    #[serde(default)]
    pub record_trigger_note: Option<u8>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct InputFilter {
    #[serde(default)]
    pub source_ip: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TestConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_test_target_ip")]
    pub target_ip: String,
    #[serde(default)]
    pub universe: u16,
    #[serde(default = "default_test_start_channel")]
    pub start_channel: usize,
    #[serde(default = "default_test_end_channel")]
    pub end_channel: usize,
    #[serde(default = "default_test_frequency_hz")]
    pub frequency_hz: f32,
}

impl Default for TestConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target_ip: default_test_target_ip(),
            universe: 0,
            start_channel: default_test_start_channel(),
            end_channel: default_test_end_channel(),
            frequency_hz: default_test_frequency_hz(),
        }
    }
}

fn default_test_target_ip() -> String {
    "255.255.255.255".to_string()
}

fn default_test_start_channel() -> usize {
    1
}

fn default_test_end_channel() -> usize {
    512
}

fn default_test_frequency_hz() -> f32 {
    1.0
}

fn deserialize_midi_input_port<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

fn app_root_path() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn config_file_path() -> PathBuf {
    app_root_path().join("config.json")
}

pub async fn load_config() -> std::io::Result<Config> {
    let path = config_file_path();
    if path.is_file() {
        let bytes = fs::read(path).await?;
        return serde_json::from_slice(&bytes).map_err(std::io::Error::other);
    }

    Ok(Config::default())
}

pub async fn save_config(config: &Config) -> std::io::Result<()> {
    let path = config_file_path();
    let bytes = serde_json::to_vec_pretty(config).map_err(std::io::Error::other)?;
    fs::write(path, bytes).await
}

pub fn validate_config(config: &Config) -> Result<(), Box<dyn Error + Send + Sync>> {
    if config.trigger_map.keys().any(|note| *note > 127) {
        return Err("trigger note must be 0-127".into());
    }

    for filename in config.trigger_map.values() {
        if !is_safe_recording_filename(filename) {
            return Err(format!("invalid trigger filename '{filename}'").into());
        }
    }

    if let Some(channel) = config.midi_channel {
        if !(1..=16).contains(&channel) {
            return Err("midi_channel must be 1-16 or null".into());
        }
    }

    if let Some(note) = config.record_trigger_note {
        if note > 127 {
            return Err("record_trigger_note must be 0-127".into());
        }
        if note == STOP_NOTE {
            return Err("record_trigger_note cannot be STOP_NOTE (127)".into());
        }
        if config.trigger_map.contains_key(&note) {
            return Err(
                format!("record_trigger_note {note} conflicts with a playback mapping").into(),
            );
        }
    }

    for filter in config.input_filters.values() {
        if let Some(source_ip) = &filter.source_ip {
            source_ip.parse::<IpAddr>()?;
        }
    }

    for target_ip in config.output_unicast.values() {
        target_ip.parse::<IpAddr>()?;
    }

    Ok(())
}

pub fn validate_test_config(config: &TestConfig) -> Result<(), Box<dyn Error + Send + Sync>> {
    config.target_ip.parse::<IpAddr>()?;

    if config.start_channel < 1 || config.start_channel > 512 {
        return Err("start_channel must be 1-512".into());
    }

    if config.end_channel < config.start_channel || config.end_channel > 512 {
        return Err("end_channel must be between start_channel and 512".into());
    }

    if !config.frequency_hz.is_finite() || config.frequency_hz <= 0.0 {
        return Err("frequency_hz must be > 0".into());
    }

    Ok(())
}

pub async fn sync_protocol(config: &RwLock<Config>) -> SyncProtocol {
    config.read().await.sync_protocol
}
