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
- Wio Terminal display/control planning is documented in [`docs/wio-terminal-integration.md`](docs/wio-terminal-integration.md).

Runtime files live beside the backend executable:

- `config.json`
- `records/`
- `static/`

## Raspberry Pi Operations

The included systemd unit is `lumo-engine.service`. It runs `/home/lupi99/engine` as user `lupi99` with `/home/lupi99` as the working directory.

Deploy from the development laptop:

```sh
make deploy
```

By default this deploys to `lupi99@192.168.5.25`. Override the target without editing the Makefile:

```sh
make deploy PI_HOST=LUMO-99.local
make deploy PI_USER=lupi99 PI_HOST=192.168.5.25
```

Install or refresh the systemd service on the Pi:

```sh
scp deploy/lumo-engine.service lupi99@192.168.5.25:/tmp/lumo-engine.service
ssh lupi99@192.168.5.25
sudo cp /tmp/lumo-engine.service /etc/systemd/system/lumo-engine.service
sudo systemctl daemon-reload
sudo systemctl enable lumo-engine.service
sudo systemctl restart lumo-engine.service
```

Install or refresh Bome Network startup:

```sh
scp deploy/bomenet.service lupi99@192.168.5.25:/tmp/bomenet.service
ssh lupi99@192.168.5.25
sudo cp /tmp/bomenet.service /etc/systemd/system/bomenet.service
sudo systemctl daemon-reload
sudo systemctl enable bomenet.service
sudo systemctl restart bomenet.service
systemctl status bomenet.service --no-pager
```

Set up SSH key access from the development Mac:

```sh
ssh-keygen -t ed25519 -f ~/.ssh/lupi99_pi_ed25519 -C "lupi99@192.168.5.25"
cat ~/.ssh/lupi99_pi_ed25519.pub | ssh lupi99@192.168.5.25 'mkdir -p ~/.ssh && chmod 700 ~/.ssh && cat >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys'
ssh -i ~/.ssh/lupi99_pi_ed25519 lupi99@192.168.5.25 'hostname && whoami'
```

The public key belongs on the Pi at:

```sh
/home/lupi99/.ssh/authorized_keys
```

If an existing key should be used instead, pipe that `.pub` file into the same command, for example `~/.ssh/id_ed25519.pub`.

If the key has a passphrase and Codex needs to SSH non-interactively, load it into the macOS ssh-agent from a Mac terminal:

```sh
ssh-add --apple-use-keychain ~/.ssh/lupi99_pi_ed25519
ssh -i ~/.ssh/lupi99_pi_ed25519 lupi99@192.168.5.25 'hostname && whoami'
```

Set up external USB storage for Art-Net takes:

```sh
scp deploy/setup-records-usb.sh lupi99@192.168.5.25:/tmp/setup-records-usb.sh
ssh lupi99@192.168.5.25
chmod +x /tmp/setup-records-usb.sh
lsblk -o NAME,SIZE,FSTYPE,LABEL,UUID,MOUNTPOINTS,MODEL
sudo /tmp/setup-records-usb.sh /dev/sda1
```

If the USB partition is not already ext4 and is safe to erase:

```sh
sudo FORMAT=1 /tmp/setup-records-usb.sh /dev/sda1
```

Do not point the script at the Pi boot microSD. Use the USB storage partition. The script mounts the drive at `/home/lupi99/records` and adds a systemd drop-in so `lumo-engine.service` requires that records mount before starting.

Restart, stop, start, and inspect the engine:

```sh
sudo systemctl restart lumo-engine.service
sudo systemctl stop lumo-engine.service
sudo systemctl start lumo-engine.service
systemctl status lumo-engine.service --no-pager
```

Follow live logs:

```sh
journalctl -u lumo-engine.service -f
```

Show recent boot logs:

```sh
journalctl -u lumo-engine.service -b --no-pager
```

Show the last 200 engine log lines:

```sh
journalctl -u lumo-engine.service -n 200 --no-pager
```

Basic runtime checks:

```sh
curl http://localhost:8080/health
ss -lunp | grep 6454
ss -ltnp | grep 8080
```

Watch Art-Net traffic on Ethernet:

```sh
sudo tcpdump -ni eth0 udp port 6454
```

List MIDI devices visible to ALSA:

```sh
aconnect -l
```

### Ethernet IP Address

Raspberry Pi OS Bookworm normally uses NetworkManager. Check the active connection names first:

```sh
nmcli device status
nmcli connection show
```

Set a static Ethernet IP. Replace the address, gateway, DNS, and connection name for the rig:

```sh
sudo nmcli connection modify "Wired connection 1" \
  ipv4.method manual \
  ipv4.addresses 192.168.1.99/24 \
  ipv4.gateway 192.168.1.1 \
  ipv4.dns "1.1.1.1 8.8.8.8"
sudo nmcli connection down "Wired connection 1"
sudo nmcli connection up "Wired connection 1"
```

For a lighting-only private Art-Net network with no gateway:

```sh
sudo nmcli connection modify "Wired connection 1" \
  ipv4.method manual \
  ipv4.addresses 2.0.0.99/8 \
  ipv4.gateway "" \
  ipv4.dns ""
sudo nmcli connection up "Wired connection 1"
```

Static Ethernet can run at the same time as DHCP Wi-Fi. NetworkManager treats `eth0` and `wlan0` as separate connections, so a common show setup is:

- `eth0`: static lighting address, for example `2.0.0.99/8`
- `wlan0`: DHCP from the venue/router for SSH, internet, and web UI access

For that setup, keep the Ethernet gateway and DNS empty so the Pi does not try to send internet traffic over the lighting network:

```sh
sudo nmcli connection modify "Wired connection 1" \
  ipv4.method manual \
  ipv4.addresses 2.0.0.99/8 \
  ipv4.gateway "" \
  ipv4.dns ""
```

Leave Wi-Fi on DHCP:

```sh
nmcli connection show
sudo nmcli connection modify "<wifi connection name>" ipv4.method auto
sudo nmcli radio wifi on
```

Confirm both interfaces:

```sh
ip -br addr
ip route
```

Return Ethernet to DHCP:

```sh
sudo nmcli connection modify "Wired connection 1" ipv4.method auto ipv4.addresses "" ipv4.gateway "" ipv4.dns ""
sudo nmcli connection up "Wired connection 1"
```

Temporary IP for the current boot only:

```sh
sudo ip addr flush dev eth0
sudo ip addr add 2.0.0.99/8 dev eth0
sudo ip link set eth0 up
ip addr show eth0
```

Do IP changes from a local keyboard/display or a second network path when possible. Changing the active SSH interface can drop the session.

### Wi-Fi On/Off

Show Wi-Fi status:

```sh
nmcli radio wifi
nmcli device status
```

Turn Wi-Fi off:

```sh
sudo nmcli radio wifi off
```

Turn Wi-Fi on:

```sh
sudo nmcli radio wifi on
```

Hard block or unblock Wi-Fi through rfkill:

```sh
sudo rfkill block wifi
sudo rfkill unblock wifi
rfkill list
```

Connect to a Wi-Fi network:

```sh
sudo nmcli device wifi list
sudo nmcli device wifi connect "SSID_NAME" password "WIFI_PASSWORD"
```

Disconnect Wi-Fi:

```sh
sudo nmcli device disconnect wlan0
```

Check assigned addresses:

```sh
ip -br addr
ip route
```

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
