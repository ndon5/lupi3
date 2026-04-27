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
