use std::{
    collections::HashMap,
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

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
use serde::{Deserialize, Serialize};
use tokio::{
    signal,
    sync::{Notify, RwLock, broadcast, mpsc, watch},
};
use tower_http::services::{ServeDir, ServeFile};

use crate::config::{
    Config, SyncProtocol, Telemetry, TestConfig, normalize_config, save_config,
    telemetry_timestamp_ms, validate_config, validate_test_config,
};
use crate::midi::{LinkCommand, LinkRuntimeState, list_alsa_input_ports};
use crate::playback::{
    ActiveTrigger, DiskCommand, LoadedFilePayload, RecordedFilesPayload, TransportMode,
    TransportPayload, TransportRuntimeState, apply_transport_mode, is_safe_recording_filename,
    list_recorded_files, load_recording_file, loaded_file_payload, rename_recording_file,
};

#[derive(Clone)]
pub struct AppState {
    pub web_tx: broadcast::Sender<String>,
    pub transport: Arc<TransportRuntimeState>,
    pub disk_tx: mpsc::UnboundedSender<DiskCommand>,
    pub active_trigger: Arc<RwLock<Option<ActiveTrigger>>>,
    pub config: Arc<RwLock<Config>>,
    pub link_state: Arc<LinkRuntimeState>,
    pub link_tx: mpsc::UnboundedSender<LinkCommand>,
    pub test_config: Arc<RwLock<TestConfig>>,
    pub midi_port_notify: Arc<Notify>,
    pub config_watch_tx: watch::Sender<Config>,
    pub telemetry: Arc<RwLock<Telemetry>>,
}

#[derive(Debug, Serialize)]
struct ApiError {
    error: String,
}

#[derive(Debug, Deserialize)]
struct LoadFileCommand {
    filename: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct TriggerMapPayload {
    triggers: HashMap<u8, String>,
}

#[derive(Debug, Deserialize)]
struct TransportCommand {
    mode: TransportMode,
}

#[derive(Debug, Deserialize)]
struct RenameFileCommand {
    from: String,
    to: String,
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| forward_web_events(socket, state.web_tx.subscribe()))
}

pub async fn shutdown_signal(
    transport: Arc<TransportRuntimeState>,
    disk_tx: mpsc::UnboundedSender<DiskCommand>,
) {
    #[cfg(unix)]
    {
        match signal::unix::signal(signal::unix::SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = signal::ctrl_c() => {},
                    _ = terminate.recv() => {},
                }
            }
            Err(error) => {
                eprintln!("failed to install SIGTERM handler; waiting for ctrl-c only: {error}");
                let _ = signal::ctrl_c().await;
            }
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
                state.config_watch_tx.send_replace(config.clone());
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

    let mtc_offset_zero = state.transport.current_mtc_frame().min(u64::from(u32::MAX)) as u32;
    let beat_offset_zero = state.link_state.snapshot().beat;
    let trigger = ActiveTrigger {
        generation: crate::playback::next_trigger_generation(),
        recording,
        triggered_note: None,
        mtc_offset_zero,
        beat_offset_zero,
        free_run_started_at: std::time::Instant::now(),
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
    state.config_watch_tx.send_replace(updated_config.clone());

    Ok(Json(TriggerMapPayload {
        triggers: updated_config.trigger_map,
    }))
}

async fn get_config_handler(State(state): State<AppState>) -> Json<Config> {
    Json(state.config.read().await.clone())
}

async fn set_config_handler(
    State(state): State<AppState>,
    Json(mut config): Json<Config>,
) -> Result<Json<Config>, (StatusCode, Json<ApiError>)> {
    normalize_config(&mut config);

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
    state.config_watch_tx.send_replace(config.clone());
    state.midi_port_notify.notify_one();

    Ok(Json(config))
}

pub async fn run_telemetry_broadcaster(
    telemetry: Arc<RwLock<Telemetry>>,
    web_tx: broadcast::Sender<String>,
) {
    let mut interval = tokio::time::interval(Duration::from_millis(100));

    loop {
        interval.tick().await;
        let snapshot = {
            let mut telemetry = telemetry.write().await;
            let now = telemetry_timestamp_ms();
            telemetry
                .active_artnet_sources
                .retain(|source| now.saturating_sub(source.last_seen_ms) <= 5_000);
            telemetry.clone()
        };
        if let Ok(message) = serde_json::to_string(&snapshot) {
            let _ = web_tx.send(message);
        }
    }
}

async fn list_midi_ports_handler() -> Json<Vec<String>> {
    Json(
        tokio::task::spawn_blocking(list_alsa_input_ports)
            .await
            .unwrap_or_default(),
    )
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

pub fn build_router(app_state: AppState) -> Router {
    let static_dir = static_dir_path();
    let index_file = static_dir.join("index.html");
    println!("serving GUI static assets from {}", static_dir.display());

    let static_service = ServeDir::new(static_dir).fallback(ServeFile::new(index_file));
    Router::new()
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
        .with_state(app_state)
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
