# Project Agent Instructions

## Role & Tone

You are an expert embedded systems engineer. Provide complete, production-ready code. Do not use placeholders such as `// implement later`. Do not apologize. Keep explanations brief and highly technical.

## Project Core

- Target hardware: Raspberry Pi 5, ARM Cortex-A76, 64-bit Linux.
- Development machine: macOS on Apple Silicon.
- Architecture: decoupled Rust backend plus Svelte frontend.
- Backend: headless UDP/MIDI engine.
- Frontend: static Svelte SPA web GUI served by Axum.

## Immutable Toolchain Rules

- Backend compilation: never use standard `cargo build`.
- Always compile the backend with:

```sh
cross build --release --target aarch64-unknown-linux-gnu
```

- Assume OrbStack/Docker is already running.
- Frontend compilation: always use `pnpm`.
- SvelteKit must use `@sveltejs/adapter-static`.
- GUI deployment: copy the Svelte `build/` output into `engine/static/` so the Axum web server can serve it with an SPA fallback.

## Threading & Hardware Rules

- Real-time lighting data over UDP/Art-Net and MTC sync through ALSA/midir must run on high-priority Tokio threads.
- Hardware I2C for the SSD1312 OLED must run on a completely decoupled, low-priority thread.
- OLED state updates must cross into the I2C thread through an `mpsc` channel.
- Never use blocking I/O in the main UDP/MIDI loops.
- If no native SSD1312 crate exists, use `display-interface-i2c` and write a custom init sequence based on u8g2 reference hex codes.

## Network Protocol

- The Svelte frontend communicates with the Rust backend through WebSockets for real-time playhead and status updates.
- The Svelte frontend uses HTTP requests for configuration.

---

## Codebase Map (current state, ingested)

### Repo layout

```
LUPI-2/
├── AGENTS.md                       # canonical agent instructions (mirrored above)
├── Makefile                        # build + deploy targets
├── deploy/lumo-engine.service      # systemd unit for Pi
├── engine/                         # Rust backend (Axum + Tokio)
│   ├── Cargo.toml
│   ├── Cross.toml                  # cross-rs build env (installs libasound2-dev:arm64)
│   └── src/main.rs                 # single-file engine (~1942 LOC)
└── gui/                            # SvelteKit 5 + Tailwind v4 frontend
    ├── package.json, svelte.config.js, vite.config.ts
    └── src/routes/+page.svelte     # entire UI in one route
```

### Backend (`engine/src/main.rs`)

Single-binary multi-threaded Tokio runtime. Key tasks/threads spawned from `main()`:

- `spawn_display_thread` — std::thread, name `ssd1312-oled-i2c`. Owns its own current-thread Tokio runtime; consumes `DisplayState` from an `mpsc::channel` (TODO: real SSD1312 init via `display-interface-i2c`).
- `spawn_mtc_listener_thread` — std::thread, name `alsa-mtc-listener`. Uses `midir` to find an rtpmidid input port whose name contains `kumoto` or `kuminintwrk1`; parses MTC quarter-frames into `SmpteTimecode`; broadcasts on `mtc_tx` and `web_tx`, updates `TransportRuntimeState`.
- `run_disk_writer` — Tokio task. Owns the recording file. Frame format on disk: 8-byte magic `LUPIART1`, then per-frame `u32 mtc_frame LE | u16 universe LE | u16 length LE | data[length]`. `.art` extension under `<exe_dir>/records/`.
- `run_artnet_udp_listener` — Tokio task on `0.0.0.0:6454`. Parses Art-Net `ArtDmx` (opcode `0x5000`), filters by per-universe `InputFilter` (optional source-IP match), forwards frames to disk writer when transport is `RECORDING`.
- `run_mtc_watchdog` — auto-promotes transport to `Playing` when MTC arrives in `SyncMode::Mtc` and back to `Stopped` after a 300 ms gap.
- `run_ableton_link_listener` — uses `ableton-link-rs` `BasicLink`; maintains an atomic `LinkRuntimeState` snapshot (BPM, beat, phase, derived `frame_offset` over a 16-beat loop at 44 fps); auto-drives transport in `SyncMode::AbletonLink`.
- `run_playback_sender` — bound UDP socket with broadcast enabled; in `Mtc` mode sends recorded frames keyed by incoming MTC `total_frames`; in `AbletonLink` mode sends recorded frames keyed by `first_frame + link.frame_offset`. Auto-loads recordings via `setlist[hour]` on MTC hour change. Per-universe unicast targets via `Config::output_unicast`.

State sharing:

- Lock-free atomics: `TransportRuntimeState` (`AtomicU8` mode, `AtomicU64` mtc_frame, `AtomicU32` packed timecode), `LinkRuntimeState` (`AtomicU64` bit-packed f64 BPM/beat/phase, `AtomicU64` peers, etc.).
- `Arc<RwLock<Config>>`, `Arc<RwLock<Option<LoadedRecording>>>`.
- `tokio::sync::broadcast` for `web_tx` (JSON strings to all WS clients) and `mtc_tx` (`SmpteTimecode` fanout to watchdog + playback).
- `tokio::sync::mpsc::unbounded` for disk and link command channels.

HTTP/WebSocket surface (Axum, `0.0.0.0:8080`):

| Method | Path                | Purpose                                             |
| ------ | ------------------- | --------------------------------------------------- |
| GET    | `/health`           | liveness                                            |
| GET    | `/transport`        | current transport mode                              |
| POST   | `/transport`        | set transport (also dispatches `LinkCommand` if Link mode) |
| GET    | `/api/files`        | list `*.art` recordings                             |
| POST   | `/api/rename_file`  | rename a take (also rewrites setlist references)    |
| GET    | `/api/load_file`    | currently loaded recording metadata                 |
| POST   | `/api/load_file`    | load `.art` into memory                             |
| GET/POST | `/api/setlist`    | hour→filename map                                   |
| GET/POST | `/api/config`     | full `Config` JSON                                  |
| GET    | `/ws`               | WebSocket: forwards `web_tx` broadcast              |
| *      | static fallback     | `ServeDir(static_dir).fallback(ServeFile(index.html))` for SPA |

`static_dir_path()` first tries `./static/` then `<exe_dir>/static/`. `Config` and recordings live next to the executable (`<exe_dir>/config.json`, `<exe_dir>/setlist.json` legacy, `<exe_dir>/records/`).

Wire enums: `TransportMode { STOPPED, RECORDING, PLAYING }`; `SyncMode { Mtc, AbletonLink, FreeRun }`. WS message types are tagged via `#[serde(rename = "type")]`: `timecode`, `transport`, `loaded_file`, `link`, `recording_finished`.

### Frontend (`gui/`)

- SvelteKit 5 (runes mode forced project-wide), `@sveltejs/adapter-static` with `fallback: 'index.html'`, `strict: false`.
- Tailwind v4 via `@tailwindcss/vite`.
- TypeScript 6, Vite 8.
- Single route `src/routes/+page.svelte` renders the entire MTC monitor: transport buttons, sync-mode selector, large timecode display, takes list with rename/load, input-filter and unicast matrices, 12-hour setlist grid.
- Connects WS to `${ws|wss}://${host}/ws`, mirrors HTTP REST against the routes above.

### Build / deploy (`Makefile`)

- `make deploy`:
  1. `cd gui && pnpm run build`
  2. wipe and repopulate `engine/static/` from `gui/build/`
  3. `cd engine && cross build --release --target aarch64-unknown-linux-gnu` (forces `DOCKER_DEFAULT_PLATFORM=linux/amd64`)
  4. `rsync` static and the binary to `lupi99@LUMO-99.local:/home/lupi99/`
- `make install-service`: installs and enables `deploy/lumo-engine.service` (systemd, `ExecStart=/home/lupi99/engine`, runs as `lupi99`).

### Open implementation TODO in source

- `spawn_display_thread`: SSD1312 I2C init sequence not yet written (currently logs to stdout). Must use `display-interface-i2c` + custom u8g2 hex init per AGENTS rules.

## Working notes for future sessions

- This folder (`LUPI-2`) is the active working copy. The sibling `LUPI-1` is a frozen snapshot of the previous working state — do not edit it.
- Build artifacts (`engine/target/`, `gui/node_modules/`, `gui/build/`, `engine/static/`) were not copied; regenerate with `pnpm install` and the `make deploy` pipeline.
- `engine/src/main.rs` is intentionally a single file at this stage. Keep new modules introduced only when justified.
