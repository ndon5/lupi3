# LUPI-2

LUPI-2 is a headless Rust/Axum/Tokio Art-Net and MIDI engine with a static Svelte dashboard served by the backend. The target runtime is Raspberry Pi 5, 64-bit Linux.

## Branch Workflow

Do not start new work from an old local checkout.

```sh
git clone https://github.com/ndon5/lupi.git
cd lupi
git fetch origin
git checkout main
git pull --ff-only origin main
```

If a feature branch has not been merged yet, check out that branch instead:

```sh
git checkout phase-14-next-steps
git pull --ff-only origin phase-14-next-steps
```

For new work:

```sh
git checkout main
git pull --ff-only origin main
git checkout -b your-feature-branch
```

Commit and push from that branch, then merge through GitHub or merge `main` locally before pushing.

## Required Tools

- macOS Apple Silicon development laptop
- Git
- Rust via `rustup`
- `cross`
- Docker or OrbStack running
- Node.js LTS
- `pnpm`
- Raspberry Pi 5 running 64-bit Linux for hardware runtime

Install the common developer tools:

```sh
brew install git node pnpm rustup-init
rustup-init
cargo install cross --locked
```

The backend is cross-compiled for the Pi. Do not use plain `cargo build` as the release build path.

```sh
cd engine
cross build --release --target aarch64-unknown-linux-gnu
```

`engine/Cross.toml` installs the ARM64 ALSA headers inside the cross container. OrbStack/Docker must be running before this command.

## Frontend Setup

```sh
cd gui
pnpm install
pnpm check
pnpm build
```

The Svelte app uses `@sveltejs/adapter-static`. After building the GUI, copy the static output into the backend static directory:

```sh
cd ..
cp -R gui/build/. engine/static/
```

The Axum backend serves `engine/static/` with an SPA fallback.

## Development Loop

For UI-only edits:

```sh
cd gui
pnpm install
pnpm check
pnpm build
cd ..
cp -R gui/build/. engine/static/
```

For backend or full-stack edits:

```sh
cd engine
cargo fmt --check
cross build --release --target aarch64-unknown-linux-gnu
```

The backend binary will be under:

```sh
engine/target/aarch64-unknown-linux-gnu/release/engine
```

Copy that binary, `engine/static/`, and runtime config/recording folders to the Pi deployment directory.

## Runtime Notes

- Web UI: `http://<pi-ip>:8080`
- Art-Net UDP: port `6454`
- Backend HTTP config endpoints and WebSocket are served by Axum.
- MIDI input is selected in the web UI and connected through ALSA/midir.
- Bome Network/RTP-MIDI must be configured on the host system before LUPI can see those MIDI ports.

Runtime files live beside the backend executable:

- `config.json`
- `records/`
- `static/`

## Pre-Push Checks

Run these before pushing a feature branch:

```sh
cd gui
pnpm check
pnpm build
cd ..
cp -R gui/build/. engine/static/
cd engine
cargo fmt --check
cross build --release --target aarch64-unknown-linux-gnu
cd ..
git diff --check
git status --short
```

If `cross build` fails on a Docker platform manifest issue on macOS, verify OrbStack/Docker architecture settings or build on the Pi/Linux host. Do not replace the release build command with plain `cargo build`.
