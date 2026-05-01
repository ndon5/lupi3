use std::{
    env,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::Value;
use tokio::{
    fs::{File, OpenOptions},
    io::AsyncWriteExt,
    sync::{RwLock, broadcast},
};

use crate::config::{Config, SyncProtocol};

const SEND_INTERVAL: Duration = Duration::from_millis(125);
const RECONNECT_INTERVAL: Duration = Duration::from_secs(2);
const MTC_LOCK_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone)]
struct WioStatusState {
    timecode: String,
    mode: String,
    frame: u64,
    rate: String,
    midi: String,
    last_timecode_at: Option<Instant>,
}

impl Default for WioStatusState {
    fn default() -> Self {
        Self {
            timecode: "00:00:00:00".to_string(),
            mode: "STOPPED".to_string(),
            frame: 0,
            rate: "--".to_string(),
            midi: "MIDI idle".to_string(),
            last_timecode_at: None,
        }
    }
}

#[derive(Debug, Serialize)]
struct WioStatusPayload<'a> {
    #[serde(rename = "type")]
    message_type: &'static str,
    tc: &'a str,
    mode: &'a str,
    source: &'static str,
    frame: u64,
    rate: &'a str,
    midi: &'a str,
    locked: bool,
}

pub async fn run_wio_status_bridge(
    mut web_rx: broadcast::Receiver<String>,
    config: Arc<RwLock<Config>>,
) {
    if wio_disabled() {
        println!("Wio status bridge disabled by LUPI_WIO_SERIAL=off");
        return;
    }

    let mut state = WioStatusState::default();
    let mut serial: Option<File> = None;
    let mut next_reconnect = Instant::now();
    let mut send_interval = tokio::time::interval(SEND_INTERVAL);

    loop {
        tokio::select! {
            received = web_rx.recv() => {
                match received {
                    Ok(raw) => apply_web_payload(&raw, &mut state),
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = send_interval.tick() => {
                if serial.is_none() && Instant::now() >= next_reconnect {
                    serial = open_wio_serial().await;
                    next_reconnect = Instant::now() + RECONNECT_INTERVAL;
                }

                let Some(port) = serial.as_mut() else {
                    continue;
                };

                let payload = build_payload(&state, sync_source_label(&config).await);
                let mut line = match serde_json::to_vec(&payload) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        eprintln!("Wio status bridge failed to encode payload: {error}");
                        continue;
                    }
                };
                line.push(b'\n');

                if let Err(error) = port.write_all(&line).await {
                    eprintln!("Wio status bridge write failed: {error}; reconnecting");
                    serial = None;
                }
            }
        }
    }
}

fn apply_web_payload(raw: &str, state: &mut WioStatusState) {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return;
    };

    match value.get("type").and_then(Value::as_str) {
        Some("timecode") => {
            if let Some(time) = value.get("time").and_then(Value::as_str) {
                state.timecode = time.to_string();
                state.last_timecode_at = Some(Instant::now());
            }
            if let Some(frame) = value.get("frame").and_then(Value::as_u64) {
                state.frame = frame;
            }
            if let Some(rate) = value.get("rate").and_then(Value::as_str) {
                state.rate = rate.to_string();
            }
        }
        Some("transport") => {
            if let Some(mode) = value.get("mode").and_then(Value::as_str) {
                state.mode = mode.to_string();
            }
        }
        Some("telemetry") => {
            if let Some(message) = value
                .get("midi_activity")
                .and_then(|activity| activity.get("message"))
                .and_then(Value::as_str)
            {
                state.midi = message.to_string();
            }
        }
        _ => {}
    }
}

fn build_payload<'a>(state: &'a WioStatusState, source: &'static str) -> WioStatusPayload<'a> {
    WioStatusPayload {
        message_type: "status",
        tc: &state.timecode,
        mode: &state.mode,
        source,
        frame: state.frame,
        rate: &state.rate,
        midi: &state.midi,
        locked: state
            .last_timecode_at
            .is_some_and(|last| last.elapsed() <= MTC_LOCK_TIMEOUT),
    }
}

async fn sync_source_label(config: &RwLock<Config>) -> &'static str {
    match config.read().await.sync_protocol {
        SyncProtocol::MTC => "MTC",
        SyncProtocol::AbletonLink => "LINK",
        SyncProtocol::FreeRun => "FREE",
    }
}

fn wio_disabled() -> bool {
    env::var("LUPI_WIO_SERIAL")
        .map(|value| {
            let value = value.trim().to_ascii_lowercase();
            value == "off" || value == "disabled" || value == "none"
        })
        .unwrap_or(false)
}

async fn open_wio_serial() -> Option<File> {
    for path in candidate_ports() {
        match OpenOptions::new().read(true).write(true).open(&path).await {
            Ok(file) => {
                println!("Wio status bridge connected to {}", path.display());
                return Some(file);
            }
            Err(_) => {}
        }
    }

    None
}

fn candidate_ports() -> Vec<PathBuf> {
    if let Ok(value) = env::var("LUPI_WIO_SERIAL") {
        let ports = value
            .split(',')
            .map(str::trim)
            .filter(|port| !port.is_empty())
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        if !ports.is_empty() {
            return ports;
        }
    }

    let mut ports = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/dev/serial/by-id") {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if lower.contains("wio")
                || lower.contains("seeed")
                || lower.contains("circuitpython")
                || lower.contains("adafruit")
            {
                ports.push(path);
            }
        }
    }

    ports.extend(
        ["/dev/ttyACM0", "/dev/ttyACM1", "/dev/ttyUSB0"]
            .into_iter()
            .map(PathBuf::from),
    );
    ports
}
