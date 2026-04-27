use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use ableton_link_rs::link::BasicLink;
use midir::{Ignore, MidiInput};
use serde::Serialize;
use tokio::{
    runtime::Handle,
    sync::{Notify, RwLock, broadcast, mpsc},
};

use crate::config::{Config, SyncProtocol, Telemetry, sync_protocol, telemetry_timestamp_ms};
use crate::playback::{
    ARTNET_FPS, ActiveTrigger, DiskCommand, TransportMode, TransportRuntimeState, TriggerCommand,
    apply_transport_mode,
};

const LINK_LOOP_BEATS: f64 = 16.0;
const MIDI_RECONNECT_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Debug)]
pub struct LinkRuntimeState {
    bpm_bits: AtomicU64,
    beat_bits: AtomicU64,
    phase_bits: AtomicU64,
    frame_offset: AtomicU32,
    peer_count: AtomicU64,
    is_playing: AtomicU8,
}

impl LinkRuntimeState {
    pub fn new() -> Self {
        Self {
            bpm_bits: AtomicU64::new(120.0_f64.to_bits()),
            beat_bits: AtomicU64::new(0.0_f64.to_bits()),
            phase_bits: AtomicU64::new(0.0_f64.to_bits()),
            frame_offset: AtomicU32::new(0),
            peer_count: AtomicU64::new(0),
            is_playing: AtomicU8::new(0),
        }
    }

    pub fn snapshot(&self) -> LinkSnapshot {
        LinkSnapshot {
            bpm: f64::from_bits(self.bpm_bits.load(Ordering::Relaxed)),
            beat: f64::from_bits(self.beat_bits.load(Ordering::Relaxed)),
            phase: f64::from_bits(self.phase_bits.load(Ordering::Relaxed)),
            frame_offset: self.frame_offset.load(Ordering::Relaxed),
            peer_count: self.peer_count.load(Ordering::Relaxed),
            is_playing: self.is_playing.load(Ordering::Relaxed) != 0,
        }
    }

    pub fn update(&self, snapshot: LinkSnapshot) {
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
pub struct LinkSnapshot {
    pub bpm: f64,
    pub beat: f64,
    pub phase: f64,
    pub frame_offset: u32,
    pub peer_count: u64,
    pub is_playing: bool,
}

#[derive(Debug)]
pub enum LinkCommand {
    SetPlaying(bool),
}

#[derive(Debug)]
pub enum DisplayState {
    Booting,
    WebServerListening(SocketAddr),
    MtcFrame(SmpteTimecode),
    MidiStatus(String),
}

#[derive(Debug, Clone, Copy)]
pub struct SmpteTimecode {
    pub hours: u8,
    pub minutes: u8,
    pub seconds: u8,
    pub frames: u8,
    pub frame_rate: SmpteFrameRate,
    pub total_frames: u64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SmpteTimecodeParts {
    pub hours: u8,
    pub minutes: u8,
    pub seconds: u8,
    pub frames: u8,
}

impl SmpteTimecodeParts {
    pub fn from_wire(value: u32) -> Self {
        Self {
            hours: ((value >> 24) & 0xff) as u8,
            minutes: ((value >> 16) & 0xff) as u8,
            seconds: ((value >> 8) & 0xff) as u8,
            frames: (value & 0xff) as u8,
        }
    }

    pub fn to_wire(self) -> u32 {
        (u32::from(self.hours) << 24)
            | (u32::from(self.minutes) << 16)
            | (u32::from(self.seconds) << 8)
            | u32::from(self.frames)
    }

    pub fn filename_fragment(self) -> String {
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
    pub fn timecode_string(self) -> String {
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

#[derive(Debug, Clone, Copy)]
pub enum SmpteFrameRate {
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

    pub fn label(self) -> &'static str {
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
    telemetry: Arc<RwLock<Telemetry>>,
    parser: MtcQuarterFrameParser,
}

pub fn spawn_display_thread(
    mut display_rx: mpsc::Receiver<DisplayState>,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("ssd1312-oled-i2c".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    eprintln!("display runtime initialization failed: {error}");
                    return;
                }
            };

            runtime.block_on(async move {
                // Keep OLED I2C work isolated from UDP/MIDI real-time paths.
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

pub fn spawn_mtc_listener_thread(
    runtime: Handle,
    config: Arc<RwLock<Config>>,
    midi_port_notify: Arc<Notify>,
    display_tx: mpsc::Sender<DisplayState>,
    web_tx: broadcast::Sender<String>,
    mtc_tx: broadcast::Sender<SmpteTimecode>,
    transport: Arc<TransportRuntimeState>,
    trigger_tx: mpsc::UnboundedSender<TriggerCommand>,
    telemetry: Arc<RwLock<Telemetry>>,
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
                telemetry,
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
    telemetry: Arc<RwLock<Telemetry>>,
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
            telemetry.clone(),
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
    runtime.block_on(async {
        let port = config.read().await.midi_input_port.trim().to_owned();
        if port.is_empty() { None } else { Some(port) }
    })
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
    telemetry: Arc<RwLock<Telemetry>>,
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
                telemetry,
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
        if name == target {
            Some((index, name))
        } else {
            None
        }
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

pub fn list_alsa_input_ports() -> Vec<String> {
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
            record_midi_activity(
                &state.telemetry,
                format!("MTC frame {}", frame.timecode_string()),
            );

            if let Ok(payload) = serde_json::to_string(&TimecodePayload::from(frame)) {
                let _ = state.web_tx.send(payload);
            }
        }
        return;
    }

    if message.len() < 3 {
        return;
    }

    if status & 0xf0 == 0x80 {
        let note = message[1] & 0x7f;
        let channel = (status & 0x0f) + 1;
        let note_name = midi_note_name(note);
        eprintln!("midi note off: note={note} ({note_name}) ch={channel}");
        record_midi_activity(
            &state.telemetry,
            format!("Note Off {note_name} ch {channel}"),
        );
        if let Err(error) = state
            .trigger_tx
            .send(TriggerCommand::NoteOff { note, channel })
        {
            eprintln!("midi: trigger channel send failed: {error}");
        }
        return;
    }

    if status & 0xf0 == 0x90 {
        let note = message[1] & 0x7f;
        let velocity = message[2] & 0x7f;
        let channel = (status & 0x0f) + 1;
        if velocity == 0 {
            let note_name = midi_note_name(note);
            eprintln!("midi note off: note={note} ({note_name}) ch={channel}");
            record_midi_activity(
                &state.telemetry,
                format!("Note Off {note_name} ch {channel}"),
            );
            if let Err(error) = state
                .trigger_tx
                .send(TriggerCommand::NoteOff { note, channel })
            {
                eprintln!("midi: trigger channel send failed: {error}");
            }
            return;
        }
        let note_name = midi_note_name(note);
        eprintln!("midi note on: note={note} ({note_name}) ch={channel} vel={velocity}");
        record_midi_activity(
            &state.telemetry,
            format!("Note On {note_name} ch {channel} vel {velocity}"),
        );
        if let Err(error) = state
            .trigger_tx
            .send(TriggerCommand::NoteOn { note, channel })
        {
            eprintln!("midi: trigger channel send failed: {error}");
        }
    }
}

fn record_midi_activity(telemetry: &RwLock<Telemetry>, message: String) {
    let Ok(mut telemetry) = telemetry.try_write() else {
        return;
    };

    telemetry.midi_activity.message = message;
    telemetry.midi_activity.last_seen_ms = telemetry_timestamp_ms();
}

fn midi_note_name(note: u8) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    let octave = i16::from(note) / 12 - 2;
    format!("{}{}", NAMES[usize::from(note % 12)], octave)
}

pub async fn run_mtc_watchdog(
    transport: Arc<TransportRuntimeState>,
    _active_trigger: Arc<RwLock<Option<ActiveTrigger>>>,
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

pub async fn run_ableton_link_listener(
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
