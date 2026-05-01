mod config;
mod midi;
mod playback;
mod web;
mod wio;

use std::{error::Error, net::SocketAddr, sync::Arc};

use tokio::{
    net::TcpListener,
    runtime::Handle,
    sync::{Notify, RwLock, broadcast, mpsc, watch},
};

use config::{Config, Telemetry, TestConfig, load_config, normalize_config};
use midi::{
    DisplayState, LinkCommand, LinkRuntimeState, SmpteTimecode, run_ableton_link_listener,
    run_mtc_watchdog, spawn_display_thread, spawn_mtc_listener_thread,
};
use playback::{
    ActiveTrigger, DiskCommand, TransportRuntimeState, TriggerCommand, run_artnet_udp_listener,
    run_disk_writer, run_playback_sender, run_test_pattern_generator, run_trigger_handler,
};
use web::{AppState, build_router, run_telemetry_broadcaster, shutdown_signal};
use wio::run_wio_status_bridge;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (display_tx, display_rx) = mpsc::channel::<DisplayState>(32);
    let (web_tx, _) = broadcast::channel::<String>(128);
    let (mtc_tx, _) = broadcast::channel::<SmpteTimecode>(256);
    let (disk_tx, disk_rx) = mpsc::unbounded_channel::<DiskCommand>();
    let (link_tx, link_rx) = mpsc::unbounded_channel::<LinkCommand>();
    let (trigger_tx, trigger_rx) = mpsc::unbounded_channel::<TriggerCommand>();

    let mut initial_config = match load_config().await {
        Ok(config) => config,
        Err(error) => {
            eprintln!("failed to load config.json; using defaults: {error}");
            Config::default()
        }
    };
    normalize_config(&mut initial_config);
    let (config_watch_tx, config_watch_rx) = watch::channel(initial_config.clone());
    let transport = Arc::new(TransportRuntimeState::new());
    let link_state = Arc::new(LinkRuntimeState::new());
    let active_trigger = Arc::new(RwLock::new(None::<ActiveTrigger>));
    let config = Arc::new(RwLock::new(initial_config));
    let test_config = Arc::new(RwLock::new(TestConfig::default()));
    let telemetry = Arc::new(RwLock::new(Telemetry::default()));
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
        config_watch_tx: config_watch_tx.clone(),
        telemetry: telemetry.clone(),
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
        telemetry.clone(),
    )?;
    let _disk_task = tokio::spawn(run_disk_writer(disk_rx, web_tx.clone()));
    let _artnet_task = tokio::spawn(run_artnet_udp_listener(
        transport.clone(),
        disk_tx.clone(),
        config_watch_rx.clone(),
        telemetry.clone(),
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
        config_watch_rx.clone(),
        link_state.clone(),
        mtc_tx.subscribe(),
        telemetry.clone(),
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
    let _telemetry_task =
        tokio::spawn(run_telemetry_broadcaster(telemetry.clone(), web_tx.clone()));
    let _wio_task = tokio::spawn(run_wio_status_bridge(web_tx.subscribe(), config.clone()));

    display_tx.send(DisplayState::Booting).await?;

    let app = build_router(app_state);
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
