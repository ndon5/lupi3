use std::{
    collections::{BTreeMap, HashMap},
    env,
    error::Error,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ableton_link_rs::link::BasicLink;
use axum::{
    Json, Router,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use midir::{Ignore, MidiInput};
use serde::{Deserialize, Serialize};
use tokio::{
    fs::{self, File},
    io::{AsyncWriteExt, BufWriter},
    net::{TcpListener, UdpSocket},
    runtime::Handle,
    signal,
    sync::{Notify, RwLock, broadcast, mpsc},
};
use tower_http::services::{ServeDir, ServeFile};

const ARTNET_FPS: f64 = 44.0;
const LINK_LOOP_BEATS: f64 = 16.0;
const MIDI_RECONNECT_INTERVAL: Duration = Duration::from_secs(3);
const STOP_NOTE: u8 = 127;

#[derive(Clone)]
struct AppState {
    web_tx: broadcast::Sender<String>,
    transport: Arc<TransportRuntimeState>,
    disk_tx: mpsc::UnboundedSender<DiskCommand>,
    active_trigger: Arc<RwLock<Option<ActiveTrigger>>>,
    config: Arc<RwLock<Config>>,
    link_state: Arc<LinkRuntimeState>,
    link_tx: mpsc::UnboundedSender<LinkCommand>,
    test_config: Arc<RwLock<TestConfig>>,
    midi_port_notify: Arc<Notify>,
}

#[derive(Debug, Clone, Copy)]
enum TriggerCommand {
    NoteOn { note: u8, channel: u8 },
}

#[derive(Debug)]
struct TransportRuntimeState {
    mode: AtomicU8,
    current_mtc_frame: AtomicU64,
    current_timecode: AtomicU32,
}

impl TransportRuntimeState {
    fn new() -> Self {
        Self {
            mode: AtomicU8::new(TransportMode::Stopped as u8),
            current_mtc_frame: AtomicU64::new(0),
            current_timecode: AtomicU32::new(0),
        }
    }

    fn mode(&self) -> TransportMode {
        TransportMode::from_wire(self.mode.load(Ordering::Relaxed))
    }

    fn set_mode(&self, mode: TransportMode) {
        self.mode.store(mode as u8, Ordering::Relaxed);
    }

    fn current_mtc_frame(&self) -> u64 {
        self.current_mtc_frame.load(Ordering::Relaxed)
    }

    fn set_current_mtc_frame(&self, frame: u64) {
        self.current_mtc_frame.store(frame, Ordering::Relaxed);
    }

    fn current_timecode(&self) -> SmpteTimecodeParts {
        SmpteTimecodeParts::from_wire(self.current_timecode.load(Ordering::Relaxed))
    }

    fn set_current_timecode(&self, timecode: SmpteTimecode) {
        self.current_timecode.store(
            SmpteTimecodeParts::from(timecode).to_wire(),
            Ordering::Relaxed,
        );
    }
}

#[derive(Debug)]
struct LinkRuntimeState {
    bpm_bits: AtomicU64,
    beat_bits: AtomicU64,
    phase_bits: AtomicU64,
    frame_offset: AtomicU32,
    peer_count: AtomicU64,
    is_playing: AtomicU8,
}

impl LinkRuntimeState {
    fn new() -> Self {
        Self {
            bpm_bits: AtomicU64::new(120.0_f64.to_bits()),
            beat_bits: AtomicU64::new(0.0_f64.to_bits()),
            phase_bits: AtomicU64::new(0.0_f64.to_bits()),
            frame_offset: AtomicU32::new(0),
            peer_count: AtomicU64::new(0),
            is_playing: AtomicU8::new(0),
        }
    }

    fn snapshot(&self) -> LinkSnapshot {
        LinkSnapshot {
            bpm: f64::from_bits(self.bpm_bits.load(Ordering::Relaxed)),
            beat: f64::from_bits(self.beat_bits.load(Ordering::Relaxed)),
            phase: f64::from_bits(self.phase_bits.load(Ordering::Relaxed)),
            frame_offset: self.frame_offset.load(Ordering::Relaxed),
            peer_count: self.peer_count.load(Ordering::Relaxed),
            is_playing: self.is_playing.load(Ordering::Relaxed) != 0,
        }
    }

    fn update(&self, snapshot: LinkSnapshot) {
        self.bpm_bits
            .store(snapshot.bpm.to_bits(), Ordering::Relaxed);
        self.beat_bits
            .store(snapshot.beat.to_bits(), Ordering::Relaxed);
        self.phase_bits
            .store(snapshot.phase.to_bits(), Ordering::Relaxed);
        self.frame_offset
            .store(snapshot.frame_offset, Ordering::Relaxed);
        self.peer_count
            .store(snapshot.peer_count, Ordering::Relaxed);
        self.is_playing
            .store(u8::from(snapshot.is_playing), Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy)]
struct LinkSnapshot {
    bpm: f64,
    beat: f64,
    phase: f64,
    frame_offset: u32,
    peer_count: u64,
    is_playing: bool,
}

#[derive(Debug)]
enum LinkCommand {
    SetPlaying(bool),
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
enum TransportMode {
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

    fn label(self) -> &'static str {
        match self {
            Self::Stopped => "STOPPED",
            Self::Recording => "RECORDING",
            Self::Playing => "PLAYING",
        }
    }
}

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

#[derive(Debug)]
enum DisplayState {
    Booting,
    WebServerListening(SocketAddr),
    MtcFrame(SmpteTimecode),
    MidiStatus(String),
}

#[derive(Debug, Clone, Copy)]
struct SmpteTimecode {
    hours: u8,
    minutes: u8,
    seconds: u8,
    frames: u8,
    frame_rate: SmpteFrameRate,
    total_frames: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct SmpteTimecodeParts {
    hours: u8,
    minutes: u8,
    seconds: u8,
    frames: u8,
}

impl SmpteTimecodeParts {
    fn from_wire(value: u32) -> Self {
        Self {
            hours: ((value >> 24) & 0xff) as u8,
            minutes: ((value >> 16) & 0xff) as u8,
            seconds: ((value >> 8) & 0xff) as u8,
            frames: (value & 0xff) as u8,
        }
    }

    fn to_wire(self) -> u32 {
        (u32::from(self.hours) << 24)
            | (u32::from(self.minutes) << 16)
            | (u32::from(self.seconds) << 8)
            | u32::from(self.frames)
    }

    fn filename_fragment(self) -> String {
        format!(
            "{:02}-{:02}-{:02}-{:02}",
            self.hours, self.minutes, self.seconds, self.frames
        )
    }
}

impl From<SmpteTimecode> for SmpteTimecodeParts {
    fn from(value: SmpteTimecode) -> Self {
        Self {
            hours: value.hours,
            minutes: value.minutes,
            seconds: value.seconds,
            frames: value.frames,
        }
    }
}

impl SmpteTimecode {
    fn timecode_string(self) -> String {
        format!(
            "{:02}:{:02}:{:02}:{:02}",
            self.hours, self.minutes, self.seconds, self.frames
        )
    }
}

#[derive(Debug, Serialize)]
struct TimecodePayload {
    #[serde(rename = "type")]
    message_type: &'static str,
    time: String,
    frame: u64,
    rate: &'static str,
}

impl From<SmpteTimecode> for TimecodePayload {
    fn from(frame: SmpteTimecode) -> Self {
        Self {
            message_type: "timecode",
            time: frame.timecode_string(),
            frame: frame.total_frames,
            rate: frame.frame_rate.label(),
        }
    }
}

#[derive(Debug, Serialize)]
struct LinkPayload {
    #[serde(rename = "type")]
    message_type: &'static str,
    bpm: f64,
    beat: f64,
    phase: f64,
    frame: u32,
    peers: u64,
    playing: bool,
}

impl From<LinkSnapshot> for LinkPayload {
    fn from(snapshot: LinkSnapshot) -> Self {
        Self {
            message_type: "link",
            bpm: snapshot.bpm,
            beat: snapshot.beat,
            phase: snapshot.phase,
            frame: snapshot.frame_offset,
            peers: snapshot.peer_count,
            playing: snapshot.is_playing,
        }
    }
}

#[derive(Debug, Deserialize)]
struct TransportCommand {
    mode: TransportMode,
}

#[derive(Debug, Serialize)]
struct TransportPayload {
    #[serde(rename = "type")]
    message_type: &'static str,
    mode: TransportMode,
    label: &'static str,
}

#[derive(Debug, Serialize)]
struct RecordedFilesPayload {
    files: Vec<String>,
}

#[derive(Debug, Clone)]
struct RecordedFrame {
    mtc_frame: u32,
    universe: u16,
    data: Vec<u8>,
}

#[derive(Debug, Clone)]
struct LoadedRecording {
    filename: String,
    frames: BTreeMap<u32, Vec<RecordedFrame>>,
    packet_count: usize,
}

#[derive(Debug, Clone)]
struct ActiveTrigger {
    recording: LoadedRecording,
    triggered_note: Option<u8>,
    mtc_offset_zero: u32,
    beat_offset_zero: f64,
}

#[derive(Debug, Deserialize)]
struct LoadFileCommand {
    filename: String,
}

#[derive(Debug, Serialize)]
struct LoadedFilePayload {
    #[serde(rename = "type")]
    message_type: &'static str,
    loaded_file: Option<String>,
    frame_count: usize,
    packet_count: usize,
    triggered_note: Option<u8>,
}

#[derive(Debug, Deserialize, Serialize)]
struct TriggerMapPayload {
    triggers: HashMap<u8, String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
struct Config {
    #[serde(default)]
    sync_protocol: SyncProtocol,
    #[serde(default)]
    input_filters: HashMap<u16, InputFilter>,
    #[serde(default)]
    output_unicast: HashMap<u16, String>,
    #[serde(default, alias = "setlist")]
    trigger_map: HashMap<u8, String>,
    #[serde(default, alias = "active_midi_port")]
    midi_input_port: Option<String>,
    #[serde(default)]
    midi_channel: Option<u8>,
    #[serde(default)]
    record_trigger_note: Option<u8>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
struct InputFilter {
    #[serde(default)]
    source_ip: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct TestConfig {
    #[serde(default)]
    enabled: bool,
    #[serde(default = "default_test_target_ip")]
    target_ip: String,
    #[serde(default)]
    universe: u16,
    #[serde(default = "default_test_start_channel")]
    start_channel: usize,
    #[serde(default = "default_test_end_channel")]
    end_channel: usize,
    #[serde(default = "default_test_frequency_hz")]
    frequency_hz: f32,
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

#[derive(Debug, Serialize)]
struct ApiError {
    error: String,
}

#[derive(Debug)]
enum DiskCommand {
    StartRecording { mtc_start: SmpteTimecodeParts },
    StopRecording,
    Frame(RecordedFrame),
    Shutdown(tokio::sync::oneshot::Sender<()>),
}

#[derive(Debug, Deserialize)]
struct RenameFileCommand {
    from: String,
    to: String,
}

#[derive(Debug, Serialize)]
struct RecordingFinishedPayload {
    #[serde(rename = "type")]
    message_type: &'static str,
    filename: String,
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

#[derive(Debug, Clone, Copy)]
enum SmpteFrameRate {
    Fps24,
    Fps25,
    Fps2997Drop,
    Fps30,
}

impl SmpteFrameRate {
    fn from_mtc_code(code: u8) -> Self {
        match code & 0x03 {
            0 => Self::Fps24,
            1 => Self::Fps25,
            2 => Self::Fps2997Drop,
            _ => Self::Fps30,
        }
    }

    fn nominal_fps(self) -> u64 {
        match self {
            Self::Fps24 => 24,
            Self::Fps25 => 25,
            Self::Fps2997Drop | Self::Fps30 => 30,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Fps24 => "24",
            Self::Fps25 => "25",
            Self::Fps2997Drop => "29.97df",
            Self::Fps30 => "30",
        }
    }
}

#[derive(Debug, Default)]
struct MtcQuarterFrameParser {
    nibbles: [u8; 8],
    seen_mask: u8,
}

impl MtcQuarterFrameParser {
    fn ingest_quarter_frame(&mut self, data_byte: u8) -> Option<SmpteTimecode> {
        let message_type = (data_byte >> 4) & 0x07;
        let value = data_byte & 0x0f;

        self.nibbles[usize::from(message_type)] = value;
        self.seen_mask |= 1 << message_type;

        if self.seen_mask == 0xff {
            self.decode()
        } else {
            None
        }
    }

    fn decode(&self) -> Option<SmpteTimecode> {
        let frames = self.nibbles[0] | ((self.nibbles[1] & 0x01) << 4);
        let seconds = self.nibbles[2] | ((self.nibbles[3] & 0x03) << 4);
        let minutes = self.nibbles[4] | ((self.nibbles[5] & 0x03) << 4);
        let hours = self.nibbles[6] | ((self.nibbles[7] & 0x01) << 4);
        let frame_rate = SmpteFrameRate::from_mtc_code((self.nibbles[7] >> 1) & 0x03);

        if hours > 23
            || minutes > 59
            || seconds > 59
            || u64::from(frames) >= frame_rate.nominal_fps()
        {
            return None;
        }

        let total_frames = calculate_total_frames(hours, minutes, seconds, frames, frame_rate);

        Some(SmpteTimecode {
            hours,
            minutes,
            seconds,
            frames,
            frame_rate,
            total_frames,
        })
    }
}

#[derive(Debug)]
struct MidiCallbackState {
    display_tx: mpsc::Sender<DisplayState>,
    web_tx: broadcast::Sender<String>,
    mtc_tx: broadcast::Sender<SmpteTimecode>,
    transport: Arc<TransportRuntimeState>,
    trigger_tx: mpsc::UnboundedSender<TriggerCommand>,
    parser: MtcQuarterFrameParser,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (display_tx, display_rx) = mpsc::channel::<DisplayState>(32);
    let (web_tx, _) = broadcast::channel::<String>(128);
    let (mtc_tx, _) = broadcast::channel::<SmpteTimecode>(256);
    let (disk_tx, disk_rx) = mpsc::unbounded_channel::<DiskCommand>();
    let (link_tx, link_rx) = mpsc::unbounded_channel::<LinkCommand>();
    let (trigger_tx, trigger_rx) = mpsc::unbounded_channel::<TriggerCommand>();
    let transport = Arc::new(TransportRuntimeState::new());
    let link_state = Arc::new(LinkRuntimeState::new());
    let active_trigger = Arc::new(RwLock::new(None));
    let config = Arc::new(RwLock::new(load_config().await.unwrap_or_default()));
    let test_config = Arc::new(RwLock::new(TestConfig::default()));
    let midi_port_notify = Arc::new(Notify::new());
    let app_state = AppState {
        web_tx: web_tx.clone(),
        transport: transport.clone(),
        disk_tx: disk_tx.clone(),
        active_trigger: active_trigger.clone(),
        config: config.clone(),
        link_state: link_state.clone(),
        link_tx: link_tx.clone(),
        test_config: test_config.clone(),
        midi_port_notify: midi_port_notify.clone(),
    };

    let runtime_handle = Handle::current();
    let _display_thread = spawn_display_thread(display_rx)?;
    let _mtc_thread = spawn_mtc_listener_thread(
        runtime_handle.clone(),
        config.clone(),
        midi_port_notify.clone(),
        display_tx.clone(),
        web_tx.clone(),
        mtc_tx.clone(),
        transport.clone(),
        trigger_tx.clone(),
    )?;
    let _disk_task = tokio::spawn(run_disk_writer(disk_rx, web_tx.clone()));
    let _artnet_task = tokio::spawn(run_artnet_udp_listener(
        transport.clone(),
        disk_tx.clone(),
        config.clone(),
    ));
    let _mtc_watchdog_task = tokio::spawn(run_mtc_watchdog(
        transport.clone(),
        active_trigger.clone(),
        disk_tx.clone(),
        web_tx.clone(),
        config.clone(),
        mtc_tx.subscribe(),
    ));
    let _link_task = tokio::spawn(run_ableton_link_listener(
        link_state.clone(),
        transport.clone(),
        disk_tx.clone(),
        web_tx.clone(),
        config.clone(),
        link_rx,
    ));
    let _playback_task = tokio::spawn(run_playback_sender(
        transport.clone(),
        active_trigger.clone(),
        config.clone(),
        link_state.clone(),
        mtc_tx.subscribe(),
    ));
    let _trigger_task = tokio::spawn(run_trigger_handler(
        transport.clone(),
        active_trigger.clone(),
        config.clone(),
        link_state.clone(),
        web_tx.clone(),
        disk_tx.clone(),
        trigger_rx,
    ));
    let _test_pattern_task = tokio::spawn(run_test_pattern_generator(test_config.clone()));

    display_tx.send(DisplayState::Booting).await?;

    let static_dir = static_dir_path();
    let index_file = static_dir.join("index.html");
    println!("serving GUI static assets from {}", static_dir.display());

    let static_service = ServeDir::new(static_dir).fallback(ServeFile::new(index_file));
    let app = Router::new()
        .route("/health", get(health_handler))
        .route(
            "/transport",
            get(get_transport_handler).post(set_transport_handler),
        )
        .route("/api/files", get(list_recorded_files_handler))
        .route(
            "/api/rename_file",
            get(list_recorded_files_handler).post(rename_file_handler),
        )
        .route(
            "/api/load_file",
            get(loaded_file_handler).post(load_file_handler),
        )
        .route(
            "/api/trigger_map",
            get(get_trigger_map_handler).post(set_trigger_map_handler),
        )
        .route(
            "/api/config",
            get(get_config_handler).post(set_config_handler),
        )
        .route(
            "/api/test_mode",
            get(get_test_mode_handler).post(set_test_mode_handler),
        )
        .route("/api/midi_ports", get(list_midi_ports_handler))
        .route("/ws", get(ws_handler))
        .fallback_service(static_service)
        .with_state(app_state);

    let bind_addr = SocketAddr::from(([0, 0, 0, 0], 8080));
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    display_tx
        .send(DisplayState::WebServerListening(local_addr))
        .await?;

    println!("engine web server listening on http://{local_addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(transport.clone(), disk_tx.clone()))
        .await?;

    Ok(())
}

fn spawn_display_thread(
    mut display_rx: mpsc::Receiver<DisplayState>,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("ssd1312-oled-i2c".to_string())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("display runtime must initialize");

            runtime.block_on(async move {
                // TODO: initialize SSD1312 over I2C using display-interface-i2c
                // with the custom u8g2-derived init sequence.
                while let Some(state) = display_rx.recv().await {
                    match state {
                        DisplayState::Booting => {
                            println!("display state: booting");
                        }
                        DisplayState::WebServerListening(addr) => {
                            println!("display state: web server listening on {addr}");
                        }
                        DisplayState::MtcFrame(frame) => {
                            println!(
                                "display state: MTC {:02}:{:02}:{:02}:{:02} @ {} fps, total frame {}",
                                frame.hours,
                                frame.minutes,
                                frame.seconds,
                                frame.frames,
                                frame.frame_rate.label(),
                                frame.total_frames
                            );
                        }
                        DisplayState::MidiStatus(status) => {
                            println!("display state: MIDI {status}");
                        }
                    }
                }
            });
        })
}

fn spawn_mtc_listener_thread(
    runtime: Handle,
    config: Arc<RwLock<Config>>,
    midi_port_notify: Arc<Notify>,
    display_tx: mpsc::Sender<DisplayState>,
    web_tx: broadcast::Sender<String>,
    mtc_tx: broadcast::Sender<SmpteTimecode>,
    transport: Arc<TransportRuntimeState>,
    trigger_tx: mpsc::UnboundedSender<TriggerCommand>,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("alsa-mtc-listener".to_string())
        .spawn(move || {
            run_mtc_listener(
                runtime,
                config,
                midi_port_notify,
                display_tx,
                web_tx,
                mtc_tx,
                transport,
                trigger_tx,
            )
        })
}

fn run_mtc_listener(
    runtime: Handle,
    config: Arc<RwLock<Config>>,
    midi_port_notify: Arc<Notify>,
    display_tx: mpsc::Sender<DisplayState>,
    web_tx: broadcast::Sender<String>,
    mtc_tx: broadcast::Sender<SmpteTimecode>,
    transport: Arc<TransportRuntimeState>,
    trigger_tx: mpsc::UnboundedSender<TriggerCommand>,
) {
    let mut last_status = String::new();

    loop {
        let configured_port = read_midi_input_port(&runtime, &config);

        let Some(target) = configured_port else {
            send_midi_status_if_changed(
                &display_tx,
                &mut last_status,
                "no MIDI source selected; idle".to_string(),
            );
            wait_for_change_or_timeout(&runtime, &midi_port_notify, MIDI_RECONNECT_INTERVAL);
            continue;
        };

        match connect_to_matching_port(
            &target,
            display_tx.clone(),
            web_tx.clone(),
            mtc_tx.clone(),
            transport.clone(),
            trigger_tx.clone(),
        ) {
            Ok(connection) => {
                let status = format!("connected to '{}'", connection.port_name);
                send_midi_status_if_changed(&display_tx, &mut last_status, status);
                monitor_connection(
                    &runtime,
                    &config,
                    &midi_port_notify,
                    &display_tx,
                    &mut last_status,
                    connection,
                );
            }
            Err(error) => {
                let status = format!("MIDI source '{target}' not found: {error}; retrying");
                send_midi_status_if_changed(&display_tx, &mut last_status, status);
                wait_for_change_or_timeout(&runtime, &midi_port_notify, MIDI_RECONNECT_INTERVAL);
            }
        }
    }
}

fn read_midi_input_port(runtime: &Handle, config: &RwLock<Config>) -> Option<String> {
    runtime.block_on(async { config.read().await.midi_input_port.clone() })
}

fn wait_for_change_or_timeout(runtime: &Handle, notify: &Notify, duration: Duration) {
    runtime.block_on(async {
        let _ = tokio::time::timeout(duration, notify.notified()).await;
    });
}

struct MtcInputConnection {
    _connection: midir::MidiInputConnection<MidiCallbackState>,
    port_name: String,
}

fn connect_to_matching_port(
    target: &str,
    display_tx: mpsc::Sender<DisplayState>,
    web_tx: broadcast::Sender<String>,
    mtc_tx: broadcast::Sender<SmpteTimecode>,
    transport: Arc<TransportRuntimeState>,
    trigger_tx: mpsc::UnboundedSender<TriggerCommand>,
) -> Result<MtcInputConnection, String> {
    let mut midi_in = MidiInput::new("ArtNet MTC Client").map_err(|error| error.to_string())?;
    midi_in.ignore(Ignore::None);

    let ports = midi_in.ports();
    let Some((port_index, port_name)) = find_port_matching(&midi_in, &ports, target) else {
        return Err(format!("no ALSA MIDI port matches '{target}'"));
    };
    let Some(port) = ports.get(port_index) else {
        return Err("MIDI input disappeared during scan".to_string());
    };

    let connection = midi_in
        .connect(
            port,
            "ArtNet MTC In",
            handle_midi_message,
            MidiCallbackState {
                display_tx: display_tx.clone(),
                web_tx,
                mtc_tx,
                transport,
                trigger_tx,
                parser: MtcQuarterFrameParser::default(),
            },
        )
        .map_err(|error| error.to_string())?;

    Ok(MtcInputConnection {
        _connection: connection,
        port_name,
    })
}

fn find_port_matching(
    midi_in: &MidiInput,
    ports: &[midir::MidiInputPort],
    target: &str,
) -> Option<(usize, String)> {
    let exact = ports.iter().enumerate().find_map(|(index, port)| {
        let name = midi_in.port_name(port).ok()?;
        if name == target { Some((index, name)) } else { None }
    });
    if exact.is_some() {
        return exact;
    }

    ports.iter().enumerate().find_map(|(index, port)| {
        let name = midi_in.port_name(port).ok()?;
        if name.contains(target) {
            Some((index, name))
        } else {
            None
        }
    })
}

fn monitor_connection(
    runtime: &Handle,
    config: &RwLock<Config>,
    midi_port_notify: &Notify,
    display_tx: &mpsc::Sender<DisplayState>,
    last_status: &mut String,
    connection: MtcInputConnection,
) {
    loop {
        let woke_early = runtime.block_on(async {
            tokio::time::timeout(MIDI_RECONNECT_INTERVAL, midi_port_notify.notified())
                .await
                .is_ok()
        });

        if woke_early {
            let configured = read_midi_input_port(runtime, config);
            let still_matches = match configured.as_ref() {
                Some(target) => {
                    connection.port_name == *target || connection.port_name.contains(target)
                }
                None => false,
            };
            if !still_matches {
                let port_name = connection.port_name.clone();
                drop(connection);
                send_midi_status_if_changed(
                    display_tx,
                    last_status,
                    format!("MIDI source changed; disconnected '{port_name}'"),
                );
                return;
            }
        }

        if !alsa_port_present(&connection.port_name) {
            let port_name = connection.port_name.clone();
            drop(connection);
            send_midi_status_if_changed(
                display_tx,
                last_status,
                format!("lost MIDI port '{port_name}'; reconnecting"),
            );
            return;
        }
    }
}

fn alsa_port_present(expected_port_name: &str) -> bool {
    let Ok(mut midi_in) = MidiInput::new("ArtNet MTC Monitor") else {
        return false;
    };
    midi_in.ignore(Ignore::None);

    midi_in.ports().iter().any(|port| {
        midi_in
            .port_name(port)
            .is_ok_and(|name| name == expected_port_name)
    })
}

fn list_alsa_input_ports() -> Vec<String> {
    let Ok(mut midi_in) = MidiInput::new("ArtNet MIDI Scanner") else {
        return Vec::new();
    };
    midi_in.ignore(Ignore::None);
    midi_in
        .ports()
        .iter()
        .filter_map(|port| midi_in.port_name(port).ok())
        .collect()
}

fn send_midi_status_if_changed(
    display_tx: &mpsc::Sender<DisplayState>,
    last_status: &mut String,
    status: String,
) {
    if last_status == &status {
        return;
    }

    *last_status = status.clone();
    let _ = display_tx.try_send(DisplayState::MidiStatus(status));
}

fn handle_midi_message(_timestamp: u64, message: &[u8], state: &mut MidiCallbackState) {
    if message.is_empty() {
        return;
    }

    let status = message[0];

    if status == 0xf1 && message.len() == 2 {
        if let Some(frame) = state.parser.ingest_quarter_frame(message[1]) {
            state.transport.set_current_mtc_frame(frame.total_frames);
            state.transport.set_current_timecode(frame);
            let _ = state.display_tx.try_send(DisplayState::MtcFrame(frame));
            let _ = state.mtc_tx.send(frame);

            if let Ok(payload) = serde_json::to_string(&TimecodePayload::from(frame)) {
                let _ = state.web_tx.send(payload);
            }
        }
        return;
    }

    if message.len() < 3 {
        return;
    }

    if status & 0xf0 == 0x90 {
        let note = message[1] & 0x7f;
        let velocity = message[2] & 0x7f;
        if velocity == 0 {
            return;
        }
        let channel = (status & 0x0f) + 1;
        eprintln!("midi note on: note={note} ch={channel} vel={velocity}");
        if let Err(error) = state
            .trigger_tx
            .send(TriggerCommand::NoteOn { note, channel })
        {
            eprintln!("midi: trigger channel send failed: {error}");
        }
    }
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| forward_web_events(socket, state.web_tx.subscribe()))
}

async fn shutdown_signal(
    transport: Arc<TransportRuntimeState>,
    disk_tx: mpsc::UnboundedSender<DiskCommand>,
) {
    #[cfg(unix)]
    {
        let mut terminate = signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler must initialize");

        tokio::select! {
            _ = signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
    }

    #[cfg(not(unix))]
    {
        let _ = signal::ctrl_c().await;
    }

    println!("shutdown signal received");
    if transport.mode() == TransportMode::Recording {
        transport.set_mode(TransportMode::Stopped);
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let _ = disk_tx.send(DiskCommand::Shutdown(ack_tx));
        let _ = tokio::time::timeout(Duration::from_secs(5), ack_rx).await;
    }
}

async fn health_handler() -> Response {
    "ok\n".into_response()
}

async fn get_transport_handler(State(state): State<AppState>) -> Json<TransportPayload> {
    Json(TransportPayload::from(state.transport.mode()))
}

fn apply_transport_mode(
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

async fn set_transport_handler(
    State(state): State<AppState>,
    Json(command): Json<TransportCommand>,
) -> Json<TransportPayload> {
    if state.config.read().await.sync_protocol == SyncProtocol::AbletonLink {
        match command.mode {
            TransportMode::Playing => {
                let _ = state.link_tx.send(LinkCommand::SetPlaying(true));
            }
            TransportMode::Stopped => {
                let _ = state.link_tx.send(LinkCommand::SetPlaying(false));
            }
            TransportMode::Recording => {}
        }
    }

    Json(apply_transport_mode(
        &state.transport,
        &state.disk_tx,
        &state.web_tx,
        command.mode,
    ))
}

async fn list_recorded_files_handler() -> Json<RecordedFilesPayload> {
    Json(RecordedFilesPayload {
        files: list_recorded_files().await,
    })
}

async fn rename_file_handler(
    State(state): State<AppState>,
    Json(command): Json<RenameFileCommand>,
) -> Result<Json<RecordedFilesPayload>, (StatusCode, Json<ApiError>)> {
    rename_recording_file(&command.from, &command.to)
        .await
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                Json(ApiError {
                    error: error.to_string(),
                }),
            )
        })?;

    {
        let mut active = state.active_trigger.write().await;
        if let Some(trigger) = active.as_mut() {
            if trigger.recording.filename == command.from {
                trigger.recording.filename = command.to.clone();
                let payload = loaded_file_payload(Some(trigger));
                if let Ok(message) = serde_json::to_string(&payload) {
                    let _ = state.web_tx.send(message);
                }
            }
        }
    }

    {
        let mut updated_config = state.config.read().await.clone();
        let mut changed = false;
        for filename in updated_config.trigger_map.values_mut() {
            if filename == &command.from {
                *filename = command.to.clone();
                changed = true;
            }
        }
        if changed {
            if let Err(error) = save_config(&updated_config).await {
                eprintln!("failed to persist renamed trigger_map entry: {error}");
            } else {
                let mut config = state.config.write().await;
                *config = updated_config;
            }
        }
    }

    Ok(Json(RecordedFilesPayload {
        files: list_recorded_files().await,
    }))
}

async fn loaded_file_handler(State(state): State<AppState>) -> Json<LoadedFilePayload> {
    let active = state.active_trigger.read().await;
    Json(loaded_file_payload(active.as_ref()))
}

async fn load_file_handler(
    State(state): State<AppState>,
    Json(command): Json<LoadFileCommand>,
) -> Result<Json<LoadedFilePayload>, (StatusCode, Json<ApiError>)> {
    let recording = load_recording_file(&command.filename)
        .await
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                Json(ApiError {
                    error: error.to_string(),
                }),
            )
        })?;

    let mtc_offset_zero =
        state.transport.current_mtc_frame().min(u64::from(u32::MAX)) as u32;
    let beat_offset_zero = state.link_state.snapshot().beat;
    let trigger = ActiveTrigger {
        recording,
        triggered_note: None,
        mtc_offset_zero,
        beat_offset_zero,
    };
    let payload = loaded_file_payload(Some(&trigger));

    {
        let mut active = state.active_trigger.write().await;
        *active = Some(trigger);
    }

    if let Ok(message) = serde_json::to_string(&payload) {
        let _ = state.web_tx.send(message);
    }

    Ok(Json(payload))
}

async fn get_trigger_map_handler(State(state): State<AppState>) -> Json<TriggerMapPayload> {
    let config = state.config.read().await;
    Json(TriggerMapPayload {
        triggers: config.trigger_map.clone(),
    })
}

async fn set_trigger_map_handler(
    State(state): State<AppState>,
    Json(payload): Json<TriggerMapPayload>,
) -> Result<Json<TriggerMapPayload>, (StatusCode, Json<ApiError>)> {
    if payload.triggers.keys().any(|note| *note > 127) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: "trigger note must be 0-127".to_string(),
            }),
        ));
    }
    for filename in payload.triggers.values() {
        if !is_safe_recording_filename(filename) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(ApiError {
                    error: format!("invalid trigger filename '{filename}'"),
                }),
            ));
        }
    }

    let mut updated_config = state.config.read().await.clone();
    updated_config.trigger_map = payload.triggers.clone();

    save_config(&updated_config).await.map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError {
                error: error.to_string(),
            }),
        )
    })?;

    let mut config = state.config.write().await;
    *config = updated_config.clone();

    Ok(Json(TriggerMapPayload {
        triggers: updated_config.trigger_map,
    }))
}

async fn get_config_handler(State(state): State<AppState>) -> Json<Config> {
    Json(state.config.read().await.clone())
}

async fn set_config_handler(
    State(state): State<AppState>,
    Json(config): Json<Config>,
) -> Result<Json<Config>, (StatusCode, Json<ApiError>)> {
    validate_config(&config).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: error.to_string(),
            }),
        )
    })?;

    save_config(&config).await.map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ApiError {
                error: error.to_string(),
            }),
        )
    })?;

    {
        let mut shared_config = state.config.write().await;
        *shared_config = config.clone();
    }
    state.midi_port_notify.notify_one();

    Ok(Json(config))
}

async fn list_midi_ports_handler() -> Json<Vec<String>> {
    Json(tokio::task::spawn_blocking(list_alsa_input_ports)
        .await
        .unwrap_or_default())
}

async fn get_test_mode_handler(State(state): State<AppState>) -> Json<TestConfig> {
    Json(state.test_config.read().await.clone())
}

async fn set_test_mode_handler(
    State(state): State<AppState>,
    Json(config): Json<TestConfig>,
) -> Result<Json<TestConfig>, (StatusCode, Json<ApiError>)> {
    validate_test_config(&config).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: error.to_string(),
            }),
        )
    })?;

    let mut test_config = state.test_config.write().await;
    *test_config = config.clone();
    Ok(Json(config))
}

fn validate_test_config(config: &TestConfig) -> Result<(), Box<dyn Error + Send + Sync>> {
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

async fn forward_web_events(mut socket: WebSocket, mut web_rx: broadcast::Receiver<String>) {
    loop {
        match web_rx.recv().await {
            Ok(payload) => {
                if socket.send(Message::Text(payload.into())).await.is_err() {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                eprintln!("websocket timecode receiver skipped {skipped} stale messages");
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

fn static_dir_path() -> PathBuf {
    let cwd_static = Path::new("static");
    if cwd_static.join("index.html").is_file() {
        return cwd_static.to_path_buf();
    }

    env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join("static")))
        .filter(|path| path.join("index.html").is_file())
        .unwrap_or_else(|| cwd_static.to_path_buf())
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

async fn run_artnet_udp_listener(
    transport: Arc<TransportRuntimeState>,
    disk_tx: mpsc::UnboundedSender<DiskCommand>,
    config: Arc<RwLock<Config>>,
) {
    loop {
        match UdpSocket::bind("0.0.0.0:6454").await {
            Ok(socket) => {
                println!("Art-Net UDP listener bound to 0.0.0.0:6454");
                receive_artnet_packets(socket, transport.clone(), disk_tx.clone(), config.clone())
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
    config: Arc<RwLock<Config>>,
) {
    let mut buffer = [0_u8; 1024];
    let mut last_drop_log = Instant::now() - Duration::from_secs(1);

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

        if transport.mode() != TransportMode::Recording {
            continue;
        }

        let allowed = {
            let config = config.read().await;
            input_filter_allows(&config, packet.universe, remote_addr.ip())
        };

        if !allowed {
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
    universe: u16,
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

async fn run_disk_writer(
    mut disk_rx: mpsc::UnboundedReceiver<DiskCommand>,
    web_tx: broadcast::Sender<String>,
) {
    let mut active_file: Option<BufWriter<File>> = None;
    let mut active_path: Option<PathBuf> = None;

    while let Some(command) = disk_rx.recv().await {
        match command {
            DiskCommand::StartRecording { mtc_start } => {
                if let Some(mut file) = active_file.take() {
                    if let Err(error) = file.flush().await {
                        eprintln!("failed to flush previous recording: {error}");
                    }
                }

                match open_recording_file(mtc_start).await {
                    Ok((path, file)) => {
                        println!("recording Art-Net take to {}", path.display());
                        active_path = Some(path);
                        active_file = Some(file);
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
                        broadcast_recording_finished(&web_tx, &path);
                    }
                }
            }
            DiskCommand::Frame(frame) => {
                let Some(file) = active_file.as_mut() else {
                    continue;
                };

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

async fn list_recorded_files() -> Vec<String> {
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
            files.push(file_name);
        }
    }

    files.sort_by(|left, right| right.cmp(left));
    files
}

async fn load_config() -> std::io::Result<Config> {
    let path = config_file_path();
    if path.is_file() {
        let bytes = fs::read(path).await?;
        return serde_json::from_slice(&bytes).map_err(std::io::Error::other);
    }

    Ok(Config::default())
}

async fn save_config(config: &Config) -> std::io::Result<()> {
    let path = config_file_path();
    let bytes = serde_json::to_vec_pretty(config).map_err(std::io::Error::other)?;
    fs::write(path, bytes).await
}

fn validate_config(config: &Config) -> Result<(), Box<dyn Error + Send + Sync>> {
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
            return Err(format!(
                "record_trigger_note {note} conflicts with a playback mapping"
            )
            .into());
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

fn records_dir_path() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join("records")))
        .unwrap_or_else(|| PathBuf::from("records"))
}

async fn load_recording_file(
    filename: &str,
) -> Result<LoadedRecording, Box<dyn Error + Send + Sync>> {
    if !is_safe_recording_filename(filename) {
        return Err("invalid recording filename".into());
    }

    let file_path = records_dir_path().join(filename);
    let bytes = fs::read(&file_path).await?;
    parse_recording_bytes(filename.to_string(), &bytes)
}

async fn rename_recording_file(from: &str, to: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
    if !is_safe_recording_filename(from) || !is_safe_recording_filename(to) {
        return Err("invalid recording filename".into());
    }

    let records_dir = records_dir_path();
    let from_path = records_dir.join(from);
    let to_path = records_dir.join(to);

    if to_path.is_file() {
        return Err("target filename already exists".into());
    }

    fs::rename(from_path, to_path).await?;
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
    })
}

fn is_safe_recording_filename(filename: &str) -> bool {
    let path = Path::new(filename);
    path.components().count() == 1 && filename.ends_with(".art")
}

fn loaded_file_payload(active: Option<&ActiveTrigger>) -> LoadedFilePayload {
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

async fn run_mtc_watchdog(
    transport: Arc<TransportRuntimeState>,
    active_trigger: Arc<RwLock<Option<ActiveTrigger>>>,
    disk_tx: mpsc::UnboundedSender<DiskCommand>,
    web_tx: broadcast::Sender<String>,
    config: Arc<RwLock<Config>>,
    mut mtc_rx: broadcast::Receiver<SmpteTimecode>,
) {
    let mut mtc_was_active = false;
    loop {
        match tokio::time::timeout(Duration::from_millis(300), mtc_rx.recv()).await {
            Ok(Ok(timecode)) => {
                mtc_was_active = true;
                transport.set_current_mtc_frame(timecode.total_frames);
                transport.set_current_timecode(timecode);

                if sync_protocol(&config).await == SyncProtocol::MTC
                    && transport.mode() == TransportMode::Stopped
                    && active_trigger.read().await.is_some()
                {
                    apply_transport_mode(&transport, &disk_tx, &web_tx, TransportMode::Playing);
                }
            }
            Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(broadcast::error::RecvError::Closed)) => break,
            Err(_) => {
                if mtc_was_active
                    && sync_protocol(&config).await == SyncProtocol::MTC
                    && transport.mode() != TransportMode::Stopped
                {
                    eprintln!("watchdog: MTC stream lost; stopping transport");
                    apply_transport_mode(&transport, &disk_tx, &web_tx, TransportMode::Stopped);
                }
                mtc_was_active = false;
            }
        }
    }
}

async fn run_trigger_handler(
    transport: Arc<TransportRuntimeState>,
    active_trigger: Arc<RwLock<Option<ActiveTrigger>>>,
    config: Arc<RwLock<Config>>,
    link_state: Arc<LinkRuntimeState>,
    web_tx: broadcast::Sender<String>,
    disk_tx: mpsc::UnboundedSender<DiskCommand>,
    mut trigger_rx: mpsc::UnboundedReceiver<TriggerCommand>,
) {
    while let Some(cmd) = trigger_rx.recv().await {
        let TriggerCommand::NoteOn { note, channel } = cmd;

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
                let mtc_offset_zero =
                    transport.current_mtc_frame().min(u64::from(u32::MAX)) as u32;
                let beat_offset_zero = link_state.snapshot().beat;
                let trigger = ActiveTrigger {
                    recording,
                    triggered_note: Some(note),
                    mtc_offset_zero,
                    beat_offset_zero,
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
    if transport.mode() == TransportMode::Playing {
        apply_transport_mode(transport, disk_tx, web_tx, TransportMode::Stopped);
    }
}

async fn sync_protocol(config: &RwLock<Config>) -> SyncProtocol {
    config.read().await.sync_protocol
}

async fn run_ableton_link_listener(
    link_state: Arc<LinkRuntimeState>,
    transport: Arc<TransportRuntimeState>,
    disk_tx: mpsc::UnboundedSender<DiskCommand>,
    web_tx: broadcast::Sender<String>,
    config: Arc<RwLock<Config>>,
    mut link_rx: mpsc::UnboundedReceiver<LinkCommand>,
) {
    let mut link = BasicLink::new(120.0).await;
    link.enable_start_stop_sync(true);
    link.enable().await;
    println!("Ableton Link listener enabled at 120 BPM");

    let mut interval = tokio::time::interval(Duration::from_millis(25));
    let mut last_broadcast = Instant::now() - Duration::from_millis(100);
    let mut local_is_playing = false;
    let mut last_link_bpm = 120.0;
    let mut last_link_is_playing: bool = false;

    loop {
        tokio::select! {
            command = link_rx.recv() => {
                let Some(command) = command else {
                    break;
                };

                match command {
                    LinkCommand::SetPlaying(playing) => {
                        let current_time = link.clock().micros();
                        let mut session_state = link.capture_app_session_state();
                        if playing {
                            session_state.set_is_playing_and_request_beat_at_time(
                                true,
                                current_time,
                                0.0,
                                LINK_LOOP_BEATS,
                            );
                        } else {
                            session_state.set_is_playing(false, current_time);
                        }
                        link.commit_app_session_state(session_state).await;
                    }
                }
            }
            _ = interval.tick() => {
                let mut session_state = link.capture_app_session_state();
                let session_is_playing = session_state.is_playing();
                let active_link_mode = sync_protocol(&config).await == SyncProtocol::AbletonLink;

                if active_link_mode && !local_is_playing && session_is_playing {
                    session_state.request_beat_at_start_playing_time(0.0, LINK_LOOP_BEATS);
                    link.commit_app_session_state(session_state).await;
                    session_state = link.capture_app_session_state();
                    local_is_playing = true;
                } else if local_is_playing && !session_is_playing {
                    local_is_playing = false;
                }

                let current_time = link.clock().micros();
                let peer_count = link.num_peers() as u64;
                let raw_bpm = session_state.tempo().max(1.0);
                if peer_count > 0 || (raw_bpm - 120.0).abs() > 0.001 {
                    last_link_bpm = raw_bpm;
                }
                let bpm = if peer_count == 0 && (raw_bpm - 120.0).abs() <= 0.001 {
                    last_link_bpm
                } else {
                    raw_bpm
                };
                let beat = session_state.beat_at_time(current_time, LINK_LOOP_BEATS);
                let phase = session_state.phase_at_time(current_time, LINK_LOOP_BEATS);
                let seconds_per_loop = (60.0 / bpm) * LINK_LOOP_BEATS;
                let frames_per_loop = (seconds_per_loop * ARTNET_FPS).max(1.0);
                let frame_offset = ((phase / LINK_LOOP_BEATS) * frames_per_loop)
                    .floor()
                    .clamp(0.0, frames_per_loop - 1.0) as u32;

                let snapshot = LinkSnapshot {
                    bpm,
                    beat,
                    phase,
                    frame_offset,
                    peer_count,
                    is_playing: session_state.is_playing(),
                };
                link_state.update(snapshot);

                if active_link_mode
                    && snapshot.is_playing != last_link_is_playing
                    && transport.mode() != TransportMode::Recording
                {
                    let desired_mode = if snapshot.is_playing {
                        TransportMode::Playing
                    } else {
                        TransportMode::Stopped
                    };
                    apply_transport_mode(&transport, &disk_tx, &web_tx, desired_mode);
                }
                last_link_is_playing = snapshot.is_playing;

                if last_broadcast.elapsed() >= Duration::from_millis(100) {
                    if let Ok(message) = serde_json::to_string(&LinkPayload::from(snapshot)) {
                        let _ = web_tx.send(message);
                    }
                    last_broadcast = Instant::now();
                }
            }
        }
    }
}

async fn run_playback_sender(
    transport: Arc<TransportRuntimeState>,
    active_trigger: Arc<RwLock<Option<ActiveTrigger>>>,
    config: Arc<RwLock<Config>>,
    link_state: Arc<LinkRuntimeState>,
    mut mtc_rx: broadcast::Receiver<SmpteTimecode>,
) {
    let broadcast_addr: SocketAddr = SocketAddr::from(([255, 255, 255, 255], 6454));
    let mut last_link_frame_sent: Option<u32> = None;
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

    let mut link_tick = tokio::time::interval(Duration::from_millis(5));

    loop {
        tokio::select! {
            received = mtc_rx.recv() => {
                let Ok(timecode) = received else {
                    break;
                };

                if sync_protocol(&config).await != SyncProtocol::MTC {
                    continue;
                }
                if transport.mode() != TransportMode::Playing {
                    continue;
                }

                let mtc_frame = timecode.total_frames.min(u64::from(u32::MAX)) as u32;
                let Some(target_frame) = mtc_target_frame(&active_trigger, mtc_frame).await else {
                    continue;
                };

                send_recorded_frame(
                    &socket,
                    &active_trigger,
                    &config,
                    broadcast_addr,
                    target_frame,
                )
                .await;
            }
            _ = link_tick.tick() => {
                if sync_protocol(&config).await != SyncProtocol::AbletonLink {
                    continue;
                }
                if transport.mode() != TransportMode::Playing {
                    continue;
                }

                let Some(target_frame) = link_target_frame(&active_trigger, &link_state).await else {
                    continue;
                };

                if last_link_frame_sent == Some(target_frame) {
                    continue;
                }
                last_link_frame_sent = Some(target_frame);

                send_recorded_frame(
                    &socket,
                    &active_trigger,
                    &config,
                    broadcast_addr,
                    target_frame,
                )
                .await;
            }
        }
    }
}

async fn mtc_target_frame(
    active_trigger: &RwLock<Option<ActiveTrigger>>,
    current_mtc_frame: u32,
) -> Option<u32> {
    let active = active_trigger.read().await;
    let trigger = active.as_ref()?;
    let first_frame = *trigger.recording.frames.keys().next()?;
    let delta = current_mtc_frame.saturating_sub(trigger.mtc_offset_zero);
    Some(first_frame.saturating_add(delta))
}

async fn link_target_frame(
    active_trigger: &RwLock<Option<ActiveTrigger>>,
    link_state: &LinkRuntimeState,
) -> Option<u32> {
    let snapshot = link_state.snapshot();
    let active = active_trigger.read().await;
    let trigger = active.as_ref()?;
    let first_frame = *trigger.recording.frames.keys().next()?;
    let delta_beats = (snapshot.beat - trigger.beat_offset_zero).max(0.0);
    let bpm = snapshot.bpm.max(1.0);
    let elapsed_seconds = delta_beats * 60.0 / bpm;
    let frame_offset = (elapsed_seconds * ARTNET_FPS).round().max(0.0) as u32;
    Some(first_frame.saturating_add(frame_offset))
}

async fn send_recorded_frame(
    socket: &UdpSocket,
    active_trigger: &RwLock<Option<ActiveTrigger>>,
    config: &RwLock<Config>,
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
        let target_addr = {
            let config = config.read().await;
            playback_target_addr(&config, packet.universe).unwrap_or(broadcast_addr)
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

fn playback_target_addr(config: &Config, universe: u16) -> Option<SocketAddr> {
    config
        .output_unicast
        .get(&universe)
        .and_then(|ip| ip.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 6454))
}

async fn run_test_pattern_generator(test_config: Arc<RwLock<TestConfig>>) {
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

fn calculate_total_frames(
    hours: u8,
    minutes: u8,
    seconds: u8,
    frames: u8,
    frame_rate: SmpteFrameRate,
) -> u64 {
    let elapsed_seconds = u64::from(hours) * 3_600 + u64::from(minutes) * 60 + u64::from(seconds);
    let nominal_frame = elapsed_seconds * frame_rate.nominal_fps() + u64::from(frames);

    if matches!(frame_rate, SmpteFrameRate::Fps2997Drop) {
        let total_minutes = u64::from(hours) * 60 + u64::from(minutes);
        let dropped_labels = 2 * (total_minutes - (total_minutes / 10));
        nominal_frame.saturating_sub(dropped_labels)
    } else {
        nominal_frame
    }
}
