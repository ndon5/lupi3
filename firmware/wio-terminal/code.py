import gc
import json
import time

import board
import displayio
import terminalio
import usb_cdc
from adafruit_display_shapes.rect import Rect
from adafruit_display_shapes.roundrect import RoundRect
from adafruit_display_text.label import Label


SCREEN_W = 320
SCREEN_H = 240

# Draft theme only. Final font and color direction should be approved with NDON.
# Target: clean Japanese terminal mono for clock data, quiet sans-style legends.
# CircuitPython uses terminalio here until bitmap fonts are selected and bundled.
BG = 0x080A0E
PANEL = 0x111722
PANEL_DARK = 0x0C1017
TEXT = 0xE5EEF7
TEXT_DIM = 0x7A8494
CYAN = 0x67E8F9
GREEN = 0x34D399
AMBER = 0xFBBF24
RED = 0xEF4444

STALE_AFTER_S = 2.5
MAX_LINE_BYTES = 384
RENDER_INTERVAL_S = 0.125


def short_text(value, fallback, limit):
    if value is None:
        value = fallback
    try:
        text = str(value)
    except Exception:
        text = fallback
    if len(text) > limit:
        return text[: max(0, limit - 1)] + "."
    return text


def mode_color(mode):
    if mode == "PLAYING":
        return GREEN
    if mode == "RECORDING":
        return RED
    if mode == "STOPPED":
        return TEXT_DIM
    return AMBER


def make_label(text, x, y, color=TEXT, scale=1):
    return Label(terminalio.FONT, text=text, color=color, x=x, y=y, scale=scale)


display = board.DISPLAY
display.rotation = 0

root = displayio.Group()
display.root_group = root

background = displayio.Bitmap(SCREEN_W, SCREEN_H, 1)
background_palette = displayio.Palette(1)
background_palette[0] = BG
root.append(displayio.TileGrid(background, pixel_shader=background_palette))

root.append(Rect(0, 0, SCREEN_W, 30, fill=PANEL))
root.append(Rect(0, 168, SCREEN_W, 72, fill=PANEL_DARK))
root.append(Rect(0, 31, SCREEN_W, 2, fill=0x1E293B))
root.append(Rect(0, 166, SCREEN_W, 2, fill=0x1E293B))

lock_lamp = RoundRect(277, 8, 34, 14, 5, fill=AMBER, outline=0x334155, stroke=1)
mode_lamp = RoundRect(12, 141, 112, 18, 5, fill=TEXT_DIM, outline=0x334155, stroke=1)
root.append(lock_lamp)
root.append(mode_lamp)

title_label = make_label("LUPI-3 MTC CLOCK", 8, 20, CYAN)
lock_label = make_label("WAIT", 245, 20, AMBER)
timecode_label = make_label("00:00:00:00", 10, 100, CYAN, scale=4)
mode_label = make_label("STOPPED", 20, 155, BG)
source_label = make_label("SRC --", 142, 151, TEXT_DIM)
rate_label = make_label("RATE --", 224, 151, TEXT_DIM)
frame_label = make_label("FRAME 0", 10, 188, TEXT_DIM)
midi_label = make_label("MIDI idle", 10, 210, TEXT_DIM)

for label in (
    title_label,
    lock_label,
    timecode_label,
    mode_label,
    source_label,
    rate_label,
    frame_label,
    midi_label,
):
    root.append(label)

serial = None
try:
    serial = usb_cdc.data
except Exception:
    serial = None

if serial:
    serial.timeout = 0

state = {
    "tc": "00:00:00:00",
    "mode": "STOPPED",
    "source": "MTC",
    "frame": 0,
    "rate": "--",
    "midi": "MIDI idle",
    "locked": False,
}

packet_count = 0
last_packet = 0
line_buffer = b""
last_render = {}


def apply_payload(payload):
    global packet_count, last_packet
    if not isinstance(payload, dict):
        return

    if "tc" in payload:
        state["tc"] = short_text(payload.get("tc"), "00:00:00:00", 14)
    elif "time" in payload:
        state["tc"] = short_text(payload.get("time"), "00:00:00:00", 14)
    elif "timecode" in payload:
        state["tc"] = short_text(payload.get("timecode"), "00:00:00:00", 14)

    if "mode" in payload:
        state["mode"] = short_text(payload.get("mode"), "STOPPED", 12).upper()
    if "source" in payload:
        state["source"] = short_text(payload.get("source"), "MTC", 10).upper()
    if "frame" in payload:
        state["frame"] = payload.get("frame")
    if "rate" in payload:
        state["rate"] = short_text(payload.get("rate"), "--", 8)
    if "midi" in payload:
        state["midi"] = short_text(payload.get("midi"), "MIDI idle", 42)
    if "locked" in payload:
        state["locked"] = bool(payload.get("locked"))

    packet_count += 1
    last_packet = time.monotonic()


def read_serial_lines():
    global line_buffer
    if not serial:
        return
    try:
        waiting = serial.in_waiting
    except Exception:
        return
    if waiting <= 0:
        return
    try:
        chunk = serial.read(min(waiting, MAX_LINE_BYTES))
    except Exception:
        return
    if not chunk:
        return
    line_buffer += chunk
    if len(line_buffer) > MAX_LINE_BYTES * 2:
        line_buffer = line_buffer[-MAX_LINE_BYTES:]
    while b"\n" in line_buffer:
        raw_line, line_buffer = line_buffer.split(b"\n", 1)
        raw_line = raw_line.strip()
        if not raw_line:
            continue
        try:
            apply_payload(json.loads(raw_line.decode("utf-8")))
        except Exception:
            pass


def set_label(key, label, text, color):
    value = (text, color)
    if last_render.get(key) == value:
        return
    label.text = text
    label.color = color
    last_render[key] = value


def render(now):
    host_fresh = last_packet > 0 and now - last_packet <= STALE_AFTER_S
    mtc_locked = host_fresh and state["locked"]
    status = "LOCK" if mtc_locked else "WAIT"
    status_color = GREEN if mtc_locked else AMBER
    mode = state["mode"] if host_fresh else "WAITING"
    mode_fill = mode_color(mode)

    if last_render.get("lock_lamp") != status_color:
        lock_lamp.fill = status_color
        last_render["lock_lamp"] = status_color
    if last_render.get("mode_lamp") != mode_fill:
        mode_lamp.fill = mode_fill
        last_render["mode_lamp"] = mode_fill

    set_label("lock", lock_label, status, status_color)
    set_label("tc", timecode_label, state["tc"] if host_fresh else "00:00:00:00", CYAN if mtc_locked else TEXT_DIM)
    set_label("mode", mode_label, short_text(mode, "WAITING", 10), BG)
    set_label("source", source_label, "SRC " + short_text(state["source"], "MTC", 8), TEXT_DIM)
    set_label("rate", rate_label, "RATE " + short_text(state["rate"], "--", 6), TEXT_DIM)
    set_label("frame", frame_label, "FRAME " + short_text(state["frame"], "0", 16), TEXT_DIM)
    set_label("midi", midi_label, short_text(state["midi"], "MIDI idle", 42), TEXT_DIM if mtc_locked else AMBER)


gc.collect()

while True:
    now = time.monotonic()
    read_serial_lines()
    render(now)
    time.sleep(RENDER_INTERVAL_S)
