# Wio Terminal Integration Notes

This captures the LUPI-3 Wio Terminal display/control planning pass from 2026-05-01.

## Request Ledger

- Move the project direction toward v3 and use the Seeed Wio Terminal D51R as a display/control adjunct for the Raspberry Pi 5 engine.
- Preserve hardware details from the Seeed getting-started page, especially component models and pinout.
- Compare three RPi-to-Wio visualization plans from minimal load to near-monitor behavior.
- Evaluate OSC as a later control input for playback triggering, record arm, and transport while deferring timing authority to MTC, Ableton Link, future OSC time, or future Art-Net timecode. OSC is deferred for the current build.
- Update the current Svelte Art-Net 10-pixel sample window so sample pixels render as rounded visual swatches.
- Leave a brief guide for later manual cosmetic UI changes.
- Probe the connected Wio over USB-C without overwriting its current sketch.

## Sources Ingested

- Seeed getting started and specs: https://wiki.seeedstudio.com/Wio-Terminal-Getting-Started/
- Seeed IO overview and RPi header pinout image: https://wiki.seeedstudio.com/Wio-Terminal-IO-Overview/
- Seeed CircuitPython setup: https://wiki.seeedstudio.com/Wio-Terminal-CircuitPython/
- Seeed open hardware repository: https://github.com/Seeed-Studio/OSHW-WioTerminal
- Seeed Arduino core Wio variant definitions: https://raw.githubusercontent.com/Seeed-Studio/ArduinoCore-samd/master/variants/wio_terminal/variant.h
- TinyGo Wio pin table, used as a readable cross-check for MCU pin names: https://tinygo.org/docs/reference/microcontrollers/wioterminal/
- Zephyr Wio Terminal board docs, used as a second cross-check for USB CDC, ILI9341, LIS3DH-family IMU, and bootloader behavior: https://docs.zephyrproject.org/latest/boards/seeed/wio_terminal/doc/index.html

## Hardware Summary

- Main MCU: Microchip ATSAMD51P19 / ATSAMD51P19A, ARM Cortex-M4F, 120 MHz nominal with documented boost up to 200 MHz.
- Memory: 512 KB program flash, 192 KB RAM, 4 MB external flash.
- Wireless coprocessor: Realtek RTL8720DN, dual-band 2.4/5 GHz Wi-Fi 802.11 a/b/g/n and BLE 5.0. Seeed documents wireless support as Arduino-only.
- Display: 2.4 inch 320 x 240 LCD, ILI9341 driver IC. Zephyr also models it as `ilitek,ili9341`.
- Built-ins: LIS3DHTR/LIS3DH-family accelerometer, microphone, buzzer/speaker, microSD slot, light sensor, IR 940 nm emitter, 5-way switch, three user buttons, power/reset switch.
- External IO: 40-pin Raspberry Pi-layout GPIO header, two Grove ports, 20-pin FPC, USB Type-C power and USB OTG/device.
- Electrical note: the header follows the Raspberry Pi physical layout, but the exposed GPIO are the Wio MCU signals, not Pi GPIO. Treat all logic as 3.3 V. Do not blindly mate a powered Pi and powered Wio by the 40-pin headers; prefer USB-C or an explicitly wired UART/I2C/GND harness.

## Current Connected Unit Probe

- macOS sees the device as `Seeeduino Wio Terminal`.
- USB VID/PID: `0x2886:0x802d`.
- Serial number / UID: `8FA97FA7324C5453202020573A3806FF`.
- Serial device: `/dev/cu.usbmodem1101`.
- Mounted volume: `/Volumes/CIRCUITPY`.
- Firmware reported by `boot_out.txt`: CircuitPython `10.1.0-alpha.0` from `2025-10-20`, board ID `seeeduino_wio_terminal`.
- Current `code.py` is a 613-line `Wio Terminal MIDI Omnichord v3 - Memory Optimized` sketch using `board.DISPLAY`, `usb_midi`, the 5-way switch, top buttons, and buzzer. Do not overwrite it without first backing it up.

## 40-Pin Header Map

The physical numbering matches Raspberry Pi header positions. The names below are the Wio-facing labels from the Seeed pinout and Arduino/TinyGo pin maps.

| Physical | Wio signal | Common function |
| ---: | --- | --- |
| 1 | 3V3 | 3.3 V power |
| 2 | 5V | 5 V power |
| 3 | BCM2 / PA17 | I2C1 SDA |
| 4 | 5V | 5 V power |
| 5 | BCM3 / PA16 | I2C1 SCL |
| 6 | GND | Ground |
| 7 | BCM4 / PB14 | GCLK0 |
| 8 | BCM14 / PB27 | UART RX label on Wio pin map |
| 9 | GND | Ground |
| 10 | BCM15 / PB26 | UART TX label on Wio pin map |
| 11 | BCM17 / PA02 | DAC0 |
| 12 | BCM18 / PB28 | I2S BCLK |
| 13 | BCM27 / PB08 | D0, A0, PWM0 |
| 14 | GND | Ground |
| 15 | BCM22 / PB09 | D1, A1 |
| 16 | BCM23 / PA07 | D2, A2, PWM1 |
| 17 | 3V3 | 3.3 V power |
| 18 | BCM24 / PB04 | D3, A3 |
| 19 | BCM10 / PB02 | SPI MOSI |
| 20 | GND | Ground |
| 21 | BCM9 / PB00 | SPI MISO |
| 22 | BCM25 / PB05 | D4, A4 |
| 23 | BCM11 / PB03 | SPI SCLK, PWM2 |
| 24 | BCM8 / PB01 | SPI CS / CE0 |
| 25 | GND | Ground |
| 26 | BCM7 / PA05 | DAC1 / CE1 |
| 27 | BCM0 / PA13 | I2C0 SDA / gyro SDA |
| 28 | BCM1 / PA12 | I2C0 SCL / gyro SCL |
| 29 | BCM5 / PB12 | GCLK1 |
| 30 | GND | Ground |
| 31 | BCM6 / PB13 | GCLK2 |
| 32 | BCM12 / PB06 | D5, A5 |
| 33 | BCM13 / PA04 | D6, A6, PWM3 |
| 34 | GND | Ground |
| 35 | BCM19 / PA20 | I2S LRCLK |
| 36 | BCM16 / PB07 | D7, A7 |
| 37 | BCM26 / PA06 | D8, A8, PWM4 |
| 38 | BCM20 / PA21 | I2S SDIN |
| 39 | GND | Ground |
| 40 | BCM21 / PA22 | I2S SDOUT |

Grove ports:

- J4 default I2C Grove: `I2C1_SDA`, `I2C1_SCL`, `3V3`, `GND`.
- J5 multifunction Grove: `RPI_D0/A0/PWM`, `RPI_D1/A1/PWM`, `3V3`, `GND`.

Debug:

- ATSAMD51 test pads: `SWCLK`, `SWDIO`, `SWO`, `RST`, `GND`, `3V3`.
- RTL8720DN test pads: `CHIP`, `RXD`, `TXD`, `GND`, `3V3`.

## Recommended Pi-To-Wio Link

Use the Raspberry Pi 5 as USB host and the Wio Terminal as a USB CDC serial device. The Wio's ATSAMD51 renders the LCD locally. The Pi should send compact state packets, not raw display pixels.

Example first packet shape:

```json
{"type":"status","tc":"01:02:03:12","mode":"PLAYING","source":"MTC","frame":123456,"pixels":[[255,0,0],[0,255,0]],"midi":"Note On C3 ch 1"}
```

Keep packet cadence around 6-8 Hz for status and 20-30 Hz only for small animation deltas. Use newline-delimited JSON first; switch to a binary packet only if the Wio parser becomes a bottleneck.

Current stage link:

- Cable: Pi 5 USB-A/USB-C host port to Wio Terminal USB-C.
- Protocol: newline-delimited JSON over USB CDC serial.
- Pi process: `engine/src/wio.rs` subscribes to the existing WebSocket broadcast stream and mirrors timecode, transport mode, sync source, frame/rate, and last MIDI activity.
- Wio process: CircuitPython `code.py` renders the LCD locally on the ATSAMD51; the Pi does not push raw pixels.
- Runtime rate: 8 status packets per second and an 8 Hz Wio render loop.
- Disable switch: set `LUPI_WIO_SERIAL=off` in the engine environment.
- Explicit port switch: set `LUPI_WIO_SERIAL=/dev/ttyACM0` or another serial path if auto-detect does not pick the Wio.
- Linux permission: the engine user must be allowed to open the serial device, usually by adding `lupi99` to `dialout` and rebooting/logging out.

Stage safety notes:

- Expected Pi load is negligible, well under 0.5% of one Pi 5 core for this status feed.
- USB bandwidth is tiny, normally hundreds of bytes per second.
- Wio disconnect/reconnect should only affect the display; MIDI, MTC, Link, Art-Net, playback, and recording stay on their existing paths.
- Use strain relief for the USB-C cable. Do not stack the Wio 40-pin header onto the Pi while both devices are powered.

## Stage Recording Storage

Use external USB storage for LUPI-3 Art-Net takes if the rig will record regularly on stage. It is smarter long-term than writing every take to the Pi microSD card because it reduces boot-card wear and makes show data easier to remove, back up, and replace.

Recommendation:

- Best: small USB SSD or high-endurance USB flash drive.
- Avoid: cheap promotional thumb drives for real show capture.
- Filesystem: ext4 for the stage Pi.
- Mount target: mount by UUID at `/home/lupi99/records`, matching the engine's current `records/` directory beside the deployed binary.
- Mount policy: use `nofail` only if you intentionally accept fallback behavior; for show rigs, prefer failing visibly when the recording volume is missing.
- Playback note: the current engine reads the selected `.art` take into memory before playback, so USB storage quality mostly affects recording and loading, not per-frame playback timing.
- Safety note: keep the Wio display on a separate USB port from the recording drive and physically strain-relieve both cables.

## Wio HUD Firmware

Prototype firmware is stored in `firmware/wio-terminal/` and has been copied to the mounted Wio at `/Volumes/CIRCUITPY`.

- `boot.py` disables USB MIDI and exposes a single USB CDC data channel for the Pi status feed. The CircuitPython USB REPL console is disabled to avoid ambiguous serial ports on stage.
- `code.py` draws a 320 x 240 local MTC/status panel and parses newline-delimited JSON status packets.
- `tools/send_wio_status.py` can send demo packets from macOS or Linux without `pyserial`.

After changing `boot.py`, hard reset the Wio by unplugging/replugging USB-C or using the reset switch. A soft CircuitPython reload may not re-enumerate the USB data serial device.

Demo sender:

```sh
python3 tools/send_wio_status.py --port /dev/cu.usbmodem1101
```

With the current data-only USB CDC setup, the Wio should expose one serial port. Omit `--port` to let the helper pick the first `/dev/cu.usbmodem*`, or pass the path explicitly.

## Visual Direction To Review

The current firmware colors and built-in `terminalio` font are functional placeholders. Final aesthetic decisions should be reviewed before locking them into the Wio firmware or Svelte UI.

Requested direction:

- Primary data font: classic, clean Japanese terminal-style monospaced face.
- Legend/label font: quiet sans serif, smaller and less dominant than timecode/data.
- Overall feel: hardware terminal, precise transport display, not a generic neon dashboard.

Candidate families to review before bundling:

- Mono/data: `Noto Sans Mono CJK JP`, `M PLUS 1 Code`, `IBM Plex Mono`, or a bitmap JIS terminal-style font converted to BDF/PCF for CircuitPython.
- Sans/legends: `Noto Sans JP`, `IBM Plex Sans JP`, `Inter`, or Svelte system sans if we only need the web UI.

CircuitPython note: Wio firmware cannot use browser fonts. It should use `terminalio` for prototypes or bundled bitmap fonts loaded through `adafruit_bitmap_font`. The web UI can use CSS/web fonts independently.

## Three Visualization Plans

### Plan 1: Serial HUD

The Pi sends a 6-8 Hz status packet over USB CDC: timecode, transport, sync source, frame/rate, and last MIDI activity. The Wio draws only the MTC clock and status panel.

- Pi compute: negligible, roughly less than 0.5% of one Pi 5 core.
- Pi bandwidth: normally less than 10 KB/s.
- Wio load: easy in Arduino/TFT_eSPI or CircuitPython `displayio`.
- Risk: lowest. Does not push pixels from the Pi.
- Recommendation: build this first. This is the current implementation target.

### Plan 2: Wio Micro-Dashboard

The Pi adds a small display bridge task or sidecar process that subscribes to the same runtime state as the Svelte WebSocket. It sends structured deltas over USB CDC: transport, timecode, selected take, record state, sync state, Art-Net source rows, and 10-pixel monitor data. The Wio handles layout, color, and primitive drawing. Wio buttons can send commands back as JSON lines for stop/play/record-arm/page navigation.

- Pi compute: low, roughly below 1% of one Pi 5 core at 20-30 Hz.
- Pi bandwidth: typically 10-50 KB/s.
- Wio load: moderate; use partial redraws and avoid reallocating display objects every frame.
- Risk: medium. Needs a small serial protocol and firmware discipline.
- Recommendation: best target for LUPI-3 after Plan 1 proves the cable/protocol.

### Plan 3: Near-Monitor / Pixel Stream

The Pi renders a simplified 320 x 240 UI view or dirty rectangles, then streams RGB565 pixels or drawing commands to the Wio. A full 320 x 240 RGB565 frame is 153,600 bytes. At 10 fps that is 1.5 MB/s before framing overhead; at 30 fps it is 4.6 MB/s. USB full-speed is only 12 Mbit/s theoretical, and CircuitPython plus LCD writes will bottleneck before the Pi 5 does.

- Pi compute: still acceptable on Pi 5 if rendering is simple, but unnecessary for this use.
- Pi bandwidth: full-frame streaming is too high for reliable USB CDC; dirty rectangles are mandatory.
- Wio load: high, especially in CircuitPython. Arduino/TFT_eSPI or bare-metal Rust/TinyGo would be more realistic.
- Risk: highest. The Wio is not a real HDMI/DRM monitor.
- Recommendation: do not push raw Svelte pixels. If a richer screen is needed, send UI state or draw commands and let the ATSAMD51 render locally.

## Deferred OSC Notes

OSC is intentionally skipped for the current stage-focused build. Keep these notes for a later control pass.

OSC is feasible and low-risk as another control input. The Rust crate `rosc` is current at `0.11.4` and supports decoding standard OSC packets. Add OSC as a Tokio UDP input task parallel to MIDI, Link, and Art-Net:

- New module: `engine/src/osc.rs`.
- Spawn point: `engine/src/main.rs`, beside `spawn_mtc_listener_thread` and `run_ableton_link_listener`.
- Config additions: `osc_enabled`, `osc_bind_addr`, optional command mapping in `engine/src/config.rs`.
- Use `tokio::net::UdpSocket`; never block the UDP/Art-Net or MIDI paths.
- Translate OSC commands into existing channels instead of duplicating transport logic:
  - playback triggers -> `TriggerCommand::NoteOn` or a new generic trigger command
  - record arm/start -> `apply_transport_mode(..., TransportMode::Recording)`
  - stop/play -> `apply_transport_mode`
  - Link mode play/stop -> `LinkCommand::SetPlaying`
- Add telemetry for last OSC command so the Svelte UI and Wio display can show activity.

Suggested initial OSC address set:

| Address | Args | Behavior |
| --- | --- | --- |
| `/lupi/trigger` | `int note`, optional `int channel` | Reuse current note trigger map. |
| `/lupi/transport/play` | optional `int/bool` | Request play. In Ableton Link mode, request Link play. |
| `/lupi/transport/stop` | none | Stop local transport and disk recording if needed. |
| `/lupi/record/arm` | `int/bool` | Arm or enter record workflow. |
| `/lupi/sync/source` | `string` | Change configured source: `MTC`, `AbletonLink`, `FreeRun`; future `OSC` or `ArtNetTimeCode`. |

Timing rule: OSC should not become the clock unless a future `SyncProtocol::OSC` is explicitly selected. In MTC mode, MTC remains frame authority. In Ableton Link mode, Link remains beat/transport authority. In FreeRun mode, OSC can trigger local transport. Future Art-Net timecode support should be its own sync source, not inferred from ArtDmx packet arrival.

## GUI Cosmetic Editing Quick Guide

Primary UI file: `gui/src/routes/+page.svelte`.

- Font feel: search for `font-mono`. Replace selected blocks with `font-sans` or another Tailwind font utility.
- Timecode size: edit the class containing `text-[clamp(3.4rem,13vw,11rem)]`.
- Section spacing: edit `px-*`, `py-*`, `p-*`, `gap-*`, and `mt-*` utilities on the containing `div` or `section`.
- Pixel shape: search for `Pixel Window`; the swatch is the inner `div` with `aspect-square w-full rounded-md`. Change `rounded-md` to `rounded-full` for circles or `rounded-sm`/`rounded-lg` for different corner radius.
- Colors: most colors are Tailwind utilities like `bg-neutral-950`, `text-cyan-200`, `border-neutral-800`, plus inline RGB for Art-Net sample data.
- After edits:

```sh
cd gui
pnpm check
pnpm build
cd ..
cp -R gui/build/. engine/static/
```

Backend release builds must still use:

```sh
cd engine
cross build --release --target aarch64-unknown-linux-gnu
```
