use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    error::Error,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use tokio::{
    fs::{self, File},
    io::{AsyncWriteExt, BufWriter},
    net::UdpSocket,
    sync::{RwLock, broadcast, mpsc, watch},
};

use crate::config::{
    ArtNetSourceTelemetry, Config, STOP_NOTE, SyncProtocol, Telemetry, TestConfig,
    telemetry_timestamp_ms,
};
use crate::midi::{LinkRuntimeState, SmpteTimecode, SmpteTimecodeParts};

pub const ARTNET_FPS: f64 = 44.0;

#[derive(Debug, Clone, Copy)]
pub enum TriggerCommand {
    NoteOn { note: u8, channel: u8 },
    NoteOff { note: u8, channel: u8 },
}

#[derive(Debug)]
pub struct TransportRuntimeState {
    mode: AtomicU8,
    current_mtc_frame: AtomicU64,
    current_timecode: AtomicU32,
}

impl TransportRuntimeState {
    pub fn new() -> Self {
        Self {
            mode: AtomicU8::new(TransportMode::Stopped as u8),
            current_mtc_frame: AtomicU64::new(0),
            current_timecode: AtomicU32::new(0),
        }
    }

    pub fn mode(&self) -> TransportMode {
        TransportMode::from_wire(self.mode.load(Ordering::Relaxed))
    }

    pub fn set_mode(&self, mode: TransportMode) {
        self.mode.store(mode as u8, Ordering::Relaxed);
    }

    pub fn current_mtc_frame(&self) -> u64 {
        self.current_mtc_frame.load(Ordering::Relaxed)
    }

    pub fn set_current_mtc_frame(&self, frame: u64) {
        self.current_mtc_frame.store(frame, Ordering::Relaxed);
    }

    pub fn current_timecode(&self) -> SmpteTimecodeParts {
        SmpteTimecodeParts::from_wire(self.current_timecode.load(Ordering::Relaxed))
    }

    pub fn set_current_timecode(&self, timecode: SmpteTimecode) {
        self.current_timecode.store(
            SmpteTimecodeParts::from(timecode).to_wire(),
            Ordering::Relaxed,
        );
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub enum TransportMode {
    #[serde(rename = "STOPPED")]
    Stopped = 0,
    #[serde(rename = "RECORDING")]
    Recording = 1,
    #[serde(rename = "PLAYING")]
    Playing = 2,
}

impl TransportMode {
    fn from_wire(value: u8) -> Self {
        match value {
            1 => Self::Recording,
            2 => Self::Playing,
            _ => Self::Stopped,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "STOPPED",
            Self::Recording => "RECORDING",
            Self::Playing => "PLAYING",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct TransportPayload {
    #[serde(rename = "type")]
    pub message_type: &'static str,
    mode: TransportMode,
    label: &'static str,
}

#[derive(Debug, Serialize)]
pub struct RecordedFilesPayload {
    pub files: Vec<RecordedFileInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordedFileInfo {
    pub filename: String,
    pub frame_count: Option<usize>,
    pub captured_universes: Vec<u16>,
}

#[derive(Debug, Clone)]
pub struct RecordedFrame {
    pub mtc_frame: u32,
    universe: u16,
    data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct LoadedRecording {
    pub filename: String,
    frames: BTreeMap<u32, Vec<RecordedFrame>>,
    packet_count: usize,
    native_fps: f64,
}

#[derive(Debug, Clone)]
pub struct ActiveTrigger {
    pub generation: u64,
    pub recording: LoadedRecording,
    pub triggered_note: Option<u8>,
    pub mtc_offset_zero: u32,
    pub beat_offset_zero: f64,
    pub free_run_started_at: Instant,
}

#[derive(Debug, Clone, Copy)]
struct PlaybackFrame {
    generation: u64,
    frame: u32,
}

#[derive(Debug, Default)]
struct PlaybackCursor {
    last_sent: Option<PlaybackFrame>,
}

#[derive(Debug, Serialize)]
pub struct LoadedFilePayload {
    #[serde(rename = "type")]
    pub message_type: &'static str,
    loaded_file: Option<String>,
    frame_count: usize,
    packet_count: usize,
    triggered_note: Option<u8>,
}

#[derive(Debug)]
pub enum DiskCommand {
    StartRecording { mtc_start: SmpteTimecodeParts },
    StopRecording,
    Frame(RecordedFrame),
    Shutdown(tokio::sync::oneshot::Sender<()>),
}

#[derive(Debug, Serialize)]
struct RecordingFinishedPayload {
    #[serde(rename = "type")]
    pub message_type: &'static str,
    filename: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct RecordingMetadata {
    frame_count: usize,
    captured_universes: Vec<u16>,
}

impl From<TransportMode> for TransportPayload {
    fn from(mode: TransportMode) -> Self {
        Self {
            message_type: "transport",
            mode,
            label: mode.label(),
        }
    }
}

pub fn apply_transport_mode(
    transport: &TransportRuntimeState,
    disk_tx: &mpsc::UnboundedSender<DiskCommand>,
    web_tx: &broadcast::Sender<String>,
    mode: TransportMode,
) -> TransportPayload {
    let previous_mode = transport.mode();

    if previous_mode != TransportMode::Recording && mode == TransportMode::Recording {
        let _ = disk_tx.send(DiskCommand::StartRecording {
            mtc_start: transport.current_timecode(),
        });
    }

    transport.set_mode(mode);

    if previous_mode == TransportMode::Recording && mode != TransportMode::Recording {
        let _ = disk_tx.send(DiskCommand::StopRecording);
    }

    let payload = TransportPayload::from(mode);
    if previous_mode != mode {
        if let Ok(message) = serde_json::to_string(&payload) {
            let _ = web_tx.send(message);
        }
    }

    payload
}

pub async fn run_artnet_udp_listener(
    transport: Arc<TransportRuntimeState>,
    disk_tx: mpsc::UnboundedSender<DiskCommand>,
    config_rx: watch::Receiver<Config>,
    telemetry: Arc<RwLock<Telemetry>>,
) {
    loop {
        match UdpSocket::bind("0.0.0.0:6454").await {
            Ok(socket) => {
                println!("Art-Net UDP listener bound to 0.0.0.0:6454");
                receive_artnet_packets(
                    socket,
                    transport.clone(),
                    disk_tx.clone(),
                    config_rx.clone(),
                    telemetry.clone(),
                )
                .await;
            }
            Err(error) => {
                eprintln!("Art-Net UDP bind failed on 0.0.0.0:6454: {error}; retrying");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
}

async fn receive_artnet_packets(
    socket: UdpSocket,
    transport: Arc<TransportRuntimeState>,
    disk_tx: mpsc::UnboundedSender<DiskCommand>,
    mut config_rx: watch::Receiver<Config>,
    telemetry: Arc<RwLock<Telemetry>>,
) {
    let mut buffer = [0_u8; 1024];
    let mut last_drop_log = Instant::now() - Duration::from_secs(1);
    let mut current_config = config_rx.borrow().clone();

    loop {
        let (packet_len, remote_addr) = match socket.recv_from(&mut buffer).await {
            Ok(received) => received,
            Err(error) => {
                eprintln!("Art-Net UDP receive error: {error}");
                continue;
            }
        };

        let Some(packet) = parse_artdmx_packet(&buffer[..packet_len]) else {
            continue;
        };

        if config_rx.has_changed().unwrap_or(false) {
            current_config = config_rx.borrow_and_update().clone();
        }

        update_artnet_telemetry(
            &telemetry,
            &current_config,
            remote_addr.ip(),
            packet.universe,
            &packet.data,
        );

        if transport.mode() != TransportMode::Recording {
            continue;
        }

        if !input_filter_allows(&current_config, packet.universe, remote_addr.ip()) {
            continue;
        }

        let frame = RecordedFrame {
            mtc_frame: transport.current_mtc_frame().min(u64::from(u32::MAX)) as u32,
            universe: packet.universe,
            data: packet.data,
        };

        if disk_tx.send(DiskCommand::Frame(frame)).is_err() {
            let now = Instant::now();
            if now.duration_since(last_drop_log) >= Duration::from_secs(1) {
                eprintln!("disk writer channel closed; dropping ArtDmx packets");
                last_drop_log = now;
            }
        }
    }
}

fn input_filter_allows(config: &Config, universe: u16, source_ip: IpAddr) -> bool {
    let Some(filter) = config.input_filters.get(&universe) else {
        return false;
    };

    match &filter.source_ip {
        Some(required_ip) => required_ip == &source_ip.to_string(),
        None => true,
    }
}

#[derive(Debug)]
struct ArtDmxPacket {
    pub universe: u16,
    data: Vec<u8>,
}

fn parse_artdmx_packet(packet: &[u8]) -> Option<ArtDmxPacket> {
    if packet.len() < 18 || &packet[..8] != b"Art-Net\0" {
        return None;
    }

    let opcode = u16::from_le_bytes([packet[8], packet[9]]);
    if opcode != 0x5000 {
        return None;
    }

    let universe = u16::from_le_bytes([packet[14], packet[15]]);
    let length = usize::from(u16::from_be_bytes([packet[16], packet[17]]));

    if length > 512 || packet.len() < 18 + length {
        return None;
    }

    Some(ArtDmxPacket {
        universe,
        data: packet[18..18 + length].to_vec(),
    })
}

pub async fn run_disk_writer(
    mut disk_rx: mpsc::UnboundedReceiver<DiskCommand>,
    web_tx: broadcast::Sender<String>,
) {
    let mut active_file: Option<BufWriter<File>> = None;
    let mut active_path: Option<PathBuf> = None;
    let mut captured_universes = BTreeSet::new();
    let mut captured_frames = BTreeSet::new();

    while let Some(command) = disk_rx.recv().await {
        match command {
            DiskCommand::StartRecording { mtc_start } => {
                if let Some(mut file) = active_file.take() {
                    if let Err(error) = file.flush().await {
                        eprintln!("failed to flush previous recording: {error}");
                    } else if let Some(path) = active_path.take() {
                        write_recording_metadata(&path, captured_frames.len(), &captured_universes)
                            .await;
                        broadcast_recording_finished(&web_tx, &path);
                    }
                }

                match open_recording_file(mtc_start).await {
                    Ok((path, file)) => {
                        println!("recording Art-Net take to {}", path.display());
                        active_path = Some(path);
                        active_file = Some(file);
                        captured_universes.clear();
                        captured_frames.clear();
                    }
                    Err(error) => {
                        active_path = None;
                        active_file = None;
                        eprintln!("failed to open recording file: {error}");
                    }
                }
            }
            DiskCommand::StopRecording => {
                if let Some(mut file) = active_file.take() {
                    if let Err(error) = file.flush().await {
                        eprintln!("failed to flush recording: {error}");
                    } else if let Some(path) = active_path.take() {
                        println!("closed Art-Net take {}", path.display());
                        write_recording_metadata(&path, captured_frames.len(), &captured_universes)
                            .await;
                        broadcast_recording_finished(&web_tx, &path);
                    }
                }
            }
            DiskCommand::Frame(frame) => {
                let Some(file) = active_file.as_mut() else {
                    continue;
                };

                captured_universes.insert(frame.universe);
                captured_frames.insert(frame.mtc_frame);

                if let Err(error) = write_recorded_frame(file, &frame).await {
                    eprintln!("failed to write Art-Net frame: {error}");
                    active_file = None;
                    active_path = None;
                }
            }
            DiskCommand::Shutdown(ack_tx) => {
                if let Some(mut file) = active_file.take() {
                    if let Err(error) = file.flush().await {
                        eprintln!("failed to flush recording during shutdown: {error}");
                    } else if let Some(path) = active_path.take() {
                        println!("closed Art-Net take {} during shutdown", path.display());
                        write_recording_metadata(&path, captured_frames.len(), &captured_universes)
                            .await;
                        broadcast_recording_finished(&web_tx, &path);
                    }
                }

                let _ = ack_tx.send(());
                break;
            }
        }
    }

    if let Some(mut file) = active_file {
        let _ = file.flush().await;
        if let Some(path) = active_path {
            write_recording_metadata(&path, captured_frames.len(), &captured_universes).await;
        }
    }
}

async fn open_recording_file(
    mtc_start: SmpteTimecodeParts,
) -> std::io::Result<(PathBuf, BufWriter<File>)> {
    let records_dir = records_dir_path();
    fs::create_dir_all(&records_dir).await?;

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let date = format_unix_timestamp(timestamp);
    let file_path = records_dir.join(format!(
        "take_{}_MTC_{}.art",
        date,
        mtc_start.filename_fragment()
    ));
    let file = File::create(&file_path).await?;
    let mut writer = BufWriter::with_capacity(256 * 1024, file);

    writer.write_all(b"LUPIART1").await?;
    writer.flush().await?;

    Ok((file_path, writer))
}

async fn write_recorded_frame(
    writer: &mut BufWriter<File>,
    frame: &RecordedFrame,
) -> std::io::Result<()> {
    let length = u16::try_from(frame.data.len()).unwrap_or(u16::MAX);

    writer.write_all(&frame.mtc_frame.to_le_bytes()).await?;
    writer.write_all(&frame.universe.to_le_bytes()).await?;
    writer.write_all(&length.to_le_bytes()).await?;
    writer.write_all(&frame.data[..usize::from(length)]).await?;

    Ok(())
}

fn broadcast_recording_finished(web_tx: &broadcast::Sender<String>, path: &Path) {
    let Some(filename) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };

    let payload = RecordingFinishedPayload {
        message_type: "recording_finished",
        filename: filename.to_string(),
    };

    if let Ok(message) = serde_json::to_string(&payload) {
        let _ = web_tx.send(message);
    }
}

fn format_unix_timestamp(timestamp: u64) -> String {
    let days = (timestamp / 86_400) as i64;
    let seconds_of_day = timestamp % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;

    format!("{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}")
}

fn civil_from_days(days_since_epoch: i64) -> (i32, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    (year as i32, m as u32, d as u32)
}

pub async fn list_recorded_files() -> Vec<RecordedFileInfo> {
    let records_dir = records_dir_path();
    let mut files = Vec::new();
    let Ok(mut entries) = fs::read_dir(records_dir).await else {
        return files;
    };

    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(file_type) = entry.file_type().await else {
            continue;
        };

        if !file_type.is_file() {
            continue;
        }

        let Some(file_name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };

        if file_name.ends_with(".art") {
            let metadata = read_recording_metadata(&entry.path()).await;
            files.push(RecordedFileInfo {
                filename: file_name,
                frame_count: metadata.as_ref().map(|metadata| metadata.frame_count),
                captured_universes: metadata
                    .map(|metadata| metadata.captured_universes)
                    .unwrap_or_default(),
            });
        }
    }

    files.sort_by(|left, right| right.filename.cmp(&left.filename));
    files
}

fn records_dir_path() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join("records")))
        .unwrap_or_else(|| PathBuf::from("records"))
}

pub async fn load_recording_file(
    filename: &str,
) -> Result<LoadedRecording, Box<dyn Error + Send + Sync>> {
    if !is_safe_recording_filename(filename) {
        return Err("invalid recording filename".into());
    }

    let file_path = records_dir_path().join(filename);
    let bytes = fs::read(&file_path).await?;
    parse_recording_bytes(filename.to_string(), &bytes)
}

pub async fn rename_recording_file(
    from: &str,
    to: &str,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    if !is_safe_recording_filename(from) || !is_safe_recording_filename(to) {
        return Err("invalid recording filename".into());
    }

    let records_dir = records_dir_path();
    let from_path = records_dir.join(from);
    let to_path = records_dir.join(to);
    let from_metadata_path = recording_metadata_path(&from_path);
    let to_metadata_path = recording_metadata_path(&to_path);

    if to_path.is_file() {
        return Err("target filename already exists".into());
    }

    fs::rename(from_path, to_path).await?;
    if from_metadata_path.is_file() {
        if let Err(error) = fs::rename(from_metadata_path, to_metadata_path).await {
            eprintln!("failed to rename recording metadata sidecar: {error}");
        }
    }
    Ok(())
}

fn parse_recording_bytes(
    filename: String,
    bytes: &[u8],
) -> Result<LoadedRecording, Box<dyn Error + Send + Sync>> {
    if bytes.len() < 8 || &bytes[..8] != b"LUPIART1" {
        return Err("invalid recording header".into());
    }

    let mut offset = 8;
    let mut frames: BTreeMap<u32, Vec<RecordedFrame>> = BTreeMap::new();
    let mut packet_count = 0;

    while offset < bytes.len() {
        if bytes.len() - offset < 8 {
            return Err("truncated recording frame header".into());
        }

        let mtc_frame = u32::from_le_bytes(bytes[offset..offset + 4].try_into()?);
        let universe = u16::from_le_bytes(bytes[offset + 4..offset + 6].try_into()?);
        let length = usize::from(u16::from_le_bytes(
            bytes[offset + 6..offset + 8].try_into()?,
        ));
        offset += 8;

        if length > 512 || bytes.len() - offset < length {
            return Err("truncated recording payload".into());
        }

        let data = bytes[offset..offset + length].to_vec();
        offset += length;

        frames.entry(mtc_frame).or_default().push(RecordedFrame {
            mtc_frame,
            universe,
            data,
        });
        packet_count += 1;
    }

    Ok(LoadedRecording {
        filename,
        frames,
        packet_count,
        native_fps: ARTNET_FPS,
    })
}

pub fn is_safe_recording_filename(filename: &str) -> bool {
    let path = Path::new(filename);
    path.components().count() == 1 && filename.ends_with(".art")
}

pub fn loaded_file_payload(active: Option<&ActiveTrigger>) -> LoadedFilePayload {
    if let Some(active) = active {
        LoadedFilePayload {
            message_type: "loaded_file",
            loaded_file: Some(active.recording.filename.clone()),
            frame_count: active.recording.frames.len(),
            packet_count: active.recording.packet_count,
            triggered_note: active.triggered_note,
        }
    } else {
        LoadedFilePayload {
            message_type: "loaded_file",
            loaded_file: None,
            frame_count: 0,
            packet_count: 0,
            triggered_note: None,
        }
    }
}

pub async fn run_trigger_handler(
    transport: Arc<TransportRuntimeState>,
    active_trigger: Arc<RwLock<Option<ActiveTrigger>>>,
    config: Arc<RwLock<Config>>,
    link_state: Arc<LinkRuntimeState>,
    web_tx: broadcast::Sender<String>,
    disk_tx: mpsc::UnboundedSender<DiskCommand>,
    mut trigger_rx: mpsc::UnboundedReceiver<TriggerCommand>,
) {
    while let Some(cmd) = trigger_rx.recv().await {
        let TriggerCommand::NoteOn { note, channel } = cmd else {
            let TriggerCommand::NoteOff { note, channel } = cmd else {
                continue;
            };
            eprintln!("trigger: NOTE OFF stop note={note} ch={channel}");
            handle_stop_trigger(&transport, &disk_tx, &web_tx);
            continue;
        };

        let (filter_channel, record_note, filename) = {
            let cfg = config.read().await;
            (
                cfg.midi_channel,
                cfg.record_trigger_note,
                cfg.trigger_map.get(&note).cloned(),
            )
        };

        if let Some(target_channel) = filter_channel {
            if target_channel != channel {
                eprintln!(
                    "trigger: ignored note={note} ch={channel} (channel filter={target_channel})"
                );
                continue;
            }
        }

        if note == STOP_NOTE {
            eprintln!("trigger: STOP (note 127 ch {channel})");
            handle_stop_trigger(&transport, &disk_tx, &web_tx);
            continue;
        }

        if record_note == Some(note) {
            eprintln!("trigger: RECORD (note {note} ch {channel})");
            if transport.mode() != TransportMode::Recording {
                apply_transport_mode(&transport, &disk_tx, &web_tx, TransportMode::Recording);
            }
            continue;
        }

        let Some(filename) = filename else {
            eprintln!("trigger: note {note} ch {channel} has no mapping; ignored");
            continue;
        };

        eprintln!("trigger: PLAY note={note} ch={channel} → {filename}");

        if transport.mode() == TransportMode::Playing {
            apply_transport_mode(&transport, &disk_tx, &web_tx, TransportMode::Stopped);
        }

        match load_recording_file(&filename).await {
            Ok(recording) => {
                let mtc_offset_zero = transport.current_mtc_frame().min(u64::from(u32::MAX)) as u32;
                let beat_offset_zero = link_state.snapshot().beat;
                let trigger = ActiveTrigger {
                    generation: next_trigger_generation(),
                    recording,
                    triggered_note: Some(note),
                    mtc_offset_zero,
                    beat_offset_zero,
                    free_run_started_at: Instant::now(),
                };
                let payload = loaded_file_payload(Some(&trigger));
                {
                    let mut active = active_trigger.write().await;
                    *active = Some(trigger);
                }
                if let Ok(message) = serde_json::to_string(&payload) {
                    let _ = web_tx.send(message);
                }
                apply_transport_mode(&transport, &disk_tx, &web_tx, TransportMode::Playing);
            }
            Err(error) => {
                eprintln!("trigger note {note}: failed to load {filename}: {error}");
            }
        }
    }
}

fn handle_stop_trigger(
    transport: &TransportRuntimeState,
    disk_tx: &mpsc::UnboundedSender<DiskCommand>,
    web_tx: &broadcast::Sender<String>,
) {
    if transport.mode() != TransportMode::Stopped {
        apply_transport_mode(transport, disk_tx, web_tx, TransportMode::Stopped);
    }
}

pub async fn run_playback_sender(
    transport: Arc<TransportRuntimeState>,
    active_trigger: Arc<RwLock<Option<ActiveTrigger>>>,
    mut config_rx: watch::Receiver<Config>,
    link_state: Arc<LinkRuntimeState>,
    mut mtc_rx: broadcast::Receiver<SmpteTimecode>,
    telemetry: Arc<RwLock<Telemetry>>,
) {
    let broadcast_addr: SocketAddr = SocketAddr::from(([255, 255, 255, 255], 6454));
    let mut playback_cursor = PlaybackCursor::default();
    let socket = loop {
        match UdpSocket::bind("0.0.0.0:0").await {
            Ok(socket) => {
                if let Err(error) = socket.set_broadcast(true) {
                    eprintln!("failed to enable Art-Net playback broadcast: {error}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }

                println!("Art-Net playback sender ready; default target {broadcast_addr}");
                break socket;
            }
            Err(error) => {
                eprintln!("Art-Net playback UDP bind failed: {error}; retrying");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    };

    let mut clock_tick = tokio::time::interval(Duration::from_millis(5));
    let mut current_config = config_rx.borrow().clone();

    loop {
        if config_rx.has_changed().unwrap_or(false) {
            current_config = config_rx.borrow_and_update().clone();
        }

        tokio::select! {
            received = mtc_rx.recv() => {
                let Ok(timecode) = received else {
                    break;
                };

                if current_config.sync_protocol != SyncProtocol::MTC {
                    continue;
                }
                if transport.mode() != TransportMode::Playing {
                    continue;
                }

                let mtc_frame = timecode.total_frames.min(u64::from(u32::MAX)) as u32;
                let Some(target_frame) = mtc_target_frame(&active_trigger, mtc_frame).await else {
                    continue;
                };
                let Some(target_frame) = playback_cursor.accept(target_frame) else {
                    continue;
                };

                send_recorded_frame(
                    &socket,
                    &active_trigger,
                    &current_config,
                    &telemetry,
                    broadcast_addr,
                    target_frame.frame,
                )
                .await;
            }
            _ = clock_tick.tick() => {
                if transport.mode() != TransportMode::Playing {
                    continue;
                }

                let target_frame = match current_config.sync_protocol {
                    SyncProtocol::AbletonLink => link_target_frame(&active_trigger, &link_state).await,
                    SyncProtocol::FreeRun => free_run_target_frame(&active_trigger).await,
                    SyncProtocol::MTC => None,
                };
                let Some(target_frame) = target_frame else {
                    continue;
                };
                let Some(target_frame) = playback_cursor.accept(target_frame) else {
                    continue;
                };

                send_recorded_frame(
                    &socket,
                    &active_trigger,
                    &current_config,
                    &telemetry,
                    broadcast_addr,
                    target_frame.frame,
                )
                .await;
            }
        }
    }
}

async fn mtc_target_frame(
    active_trigger: &RwLock<Option<ActiveTrigger>>,
    current_mtc_frame: u32,
) -> Option<PlaybackFrame> {
    let active = active_trigger.read().await;
    let trigger = active.as_ref()?;
    let first_frame = *trigger.recording.frames.keys().next()?;
    let delta = current_mtc_frame.saturating_sub(trigger.mtc_offset_zero);
    Some(PlaybackFrame {
        generation: trigger.generation,
        frame: first_frame.saturating_add(delta),
    })
}

async fn link_target_frame(
    active_trigger: &RwLock<Option<ActiveTrigger>>,
    link_state: &LinkRuntimeState,
) -> Option<PlaybackFrame> {
    let snapshot = link_state.snapshot();
    let active = active_trigger.read().await;
    let trigger = active.as_ref()?;
    let first_frame = *trigger.recording.frames.keys().next()?;
    let delta_beats = (snapshot.beat - trigger.beat_offset_zero).max(0.0);
    let bpm = snapshot.bpm.max(1.0);
    let elapsed_seconds = delta_beats * 60.0 / bpm;
    let frame_offset = (elapsed_seconds * trigger.recording.native_fps)
        .round()
        .max(0.0) as u32;
    Some(PlaybackFrame {
        generation: trigger.generation,
        frame: first_frame.saturating_add(frame_offset),
    })
}

async fn free_run_target_frame(
    active_trigger: &RwLock<Option<ActiveTrigger>>,
) -> Option<PlaybackFrame> {
    let active = active_trigger.read().await;
    let trigger = active.as_ref()?;
    let first_frame = *trigger.recording.frames.keys().next()?;
    let elapsed_seconds = trigger.free_run_started_at.elapsed().as_secs_f64();
    let frame_offset = (elapsed_seconds * trigger.recording.native_fps)
        .floor()
        .max(0.0) as u32;
    Some(PlaybackFrame {
        generation: trigger.generation,
        frame: first_frame.saturating_add(frame_offset),
    })
}

async fn send_recorded_frame(
    socket: &UdpSocket,
    active_trigger: &RwLock<Option<ActiveTrigger>>,
    config: &Config,
    telemetry: &RwLock<Telemetry>,
    broadcast_addr: SocketAddr,
    frame: u32,
) {
    let packets = {
        let active = active_trigger.read().await;
        active
            .as_ref()
            .and_then(|trigger| trigger.recording.frames.get(&frame).cloned())
    };

    let Some(packets) = packets else {
        return;
    };

    for packet in packets {
        update_monitor_window(telemetry, config, packet.universe, &packet.data);

        let Some(target_addr) = playback_target_addr(config, packet.universe, broadcast_addr)
        else {
            continue;
        };
        let artdmx = build_artdmx_packet(packet.universe, &packet.data);
        if let Err(error) = socket.send_to(&artdmx, target_addr).await {
            eprintln!(
                "failed to send playback ArtDmx universe {} frame {}: {error}",
                packet.universe, frame
            );
        }
    }
}

fn build_artdmx_packet(universe: u16, data: &[u8]) -> Vec<u8> {
    let length = data.len().min(512);
    let mut packet = Vec::with_capacity(18 + length);

    packet.extend_from_slice(b"Art-Net\0");
    packet.extend_from_slice(&0x5000_u16.to_le_bytes());
    packet.extend_from_slice(&14_u16.to_be_bytes());
    packet.push(0);
    packet.push(0);
    packet.extend_from_slice(&universe.to_le_bytes());
    packet.extend_from_slice(&(length as u16).to_be_bytes());
    packet.extend_from_slice(&data[..length]);

    packet
}

fn playback_target_addr(
    config: &Config,
    universe: u16,
    broadcast_addr: SocketAddr,
) -> Option<SocketAddr> {
    let Some(route) = config.output_unicast.get(&universe) else {
        return Some(broadcast_addr);
    };
    if route.is_muted {
        return None;
    }

    route
        .target_ip
        .parse::<IpAddr>()
        .ok()
        .map(|ip| SocketAddr::new(ip, 6454))
        .or(Some(broadcast_addr))
}

async fn write_recording_metadata(
    recording_path: &Path,
    frame_count: usize,
    captured_universes: &BTreeSet<u16>,
) {
    let metadata = RecordingMetadata {
        frame_count,
        captured_universes: captured_universes.iter().copied().collect(),
    };
    let metadata_path = recording_metadata_path(recording_path);

    match serde_json::to_vec_pretty(&metadata) {
        Ok(bytes) => {
            if let Err(error) = fs::write(metadata_path, bytes).await {
                eprintln!("failed to write recording metadata: {error}");
            }
        }
        Err(error) => {
            eprintln!("failed to serialize recording metadata: {error}");
        }
    }
}

async fn read_recording_metadata(recording_path: &Path) -> Option<RecordingMetadata> {
    let bytes = fs::read(recording_metadata_path(recording_path))
        .await
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn recording_metadata_path(recording_path: &Path) -> PathBuf {
    let Some(file_name) = recording_path.file_name().and_then(|name| name.to_str()) else {
        return recording_path.with_extension("meta.json");
    };

    recording_path.with_file_name(format!("{file_name}.meta.json"))
}

fn update_artnet_telemetry(
    telemetry: &RwLock<Telemetry>,
    config: &Config,
    source_ip: IpAddr,
    universe: u16,
    data: &[u8],
) {
    let Ok(mut telemetry) = telemetry.try_write() else {
        return;
    };

    let now = telemetry_timestamp_ms();
    let source_ip = source_ip.to_string();
    if let Some(source) = telemetry
        .active_artnet_sources
        .iter_mut()
        .find(|source| source.source_ip == source_ip && source.universe == universe)
    {
        source.last_seen_ms = now;
    } else {
        telemetry.active_artnet_sources.push(ArtNetSourceTelemetry {
            source_ip,
            universe,
            last_seen_ms: now,
        });
    }

    telemetry
        .active_artnet_sources
        .retain(|source| now.saturating_sub(source.last_seen_ms) <= 5_000);
    update_monitor_window_locked(&mut telemetry, config, universe, data);
}

fn update_monitor_window(
    telemetry: &RwLock<Telemetry>,
    config: &Config,
    universe: u16,
    data: &[u8],
) {
    let Ok(mut telemetry) = telemetry.try_write() else {
        return;
    };

    update_monitor_window_locked(&mut telemetry, config, universe, data);
}

fn update_monitor_window_locked(
    telemetry: &mut Telemetry,
    config: &Config,
    universe: u16,
    data: &[u8],
) {
    if config.monitor_universe != universe {
        return;
    }

    let start = usize::from(config.monitor_start_channel.saturating_sub(1));
    let mut window = [0_u8; 30];
    if start < data.len() {
        let end = (start + window.len()).min(data.len());
        window[..end - start].copy_from_slice(&data[start..end]);
    }

    telemetry.artnet_monitor_data = window;
}

impl PlaybackCursor {
    fn accept(&mut self, target: PlaybackFrame) -> Option<PlaybackFrame> {
        let accepted = match self.last_sent {
            Some(last) if last.generation == target.generation && target.frame <= last.frame => {
                return None;
            }
            _ => target,
        };
        self.last_sent = Some(accepted);
        Some(accepted)
    }
}

pub(crate) fn next_trigger_generation() -> u64 {
    static NEXT_TRIGGER_GENERATION: AtomicU64 = AtomicU64::new(1);
    NEXT_TRIGGER_GENERATION.fetch_add(1, Ordering::Relaxed)
}

pub async fn run_test_pattern_generator(test_config: Arc<RwLock<TestConfig>>) {
    let socket = loop {
        match UdpSocket::bind("0.0.0.0:0").await {
            Ok(socket) => {
                if let Err(error) = socket.set_broadcast(true) {
                    eprintln!("test pattern: failed to enable broadcast: {error}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
                println!("test pattern UDP sender ready");
                break socket;
            }
            Err(error) => {
                eprintln!("test pattern UDP bind failed: {error}; retrying");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    };

    let start_instant = Instant::now();
    let mut interval = tokio::time::interval(Duration::from_millis(22));

    loop {
        interval.tick().await;

        let config = test_config.read().await.clone();
        if !config.enabled {
            continue;
        }

        let Ok(ip) = config.target_ip.parse::<IpAddr>() else {
            continue;
        };
        let target_addr = SocketAddr::new(ip, 6454);

        let start_channel = config.start_channel.clamp(1, 512);
        let end_channel = config.end_channel.clamp(start_channel, 512);

        let elapsed_seconds = start_instant.elapsed().as_secs_f32();
        let phase = elapsed_seconds * config.frequency_hz * 2.0 * std::f32::consts::PI;
        let normalized = (phase.sin() + 1.0) * 0.5;
        let dmx_byte = (normalized * 255.0).round().clamp(0.0, 255.0) as u8;

        let mut data = [0_u8; 512];
        let start_index = start_channel - 1;
        let end_index = end_channel - 1;
        for byte in &mut data[start_index..=end_index] {
            *byte = dmx_byte;
        }

        let packet = build_artdmx_packet(config.universe, &data);
        if let Err(error) = socket.send_to(&packet, target_addr).await {
            eprintln!("test pattern send failed to {target_addr}: {error}");
        }
    }
}
