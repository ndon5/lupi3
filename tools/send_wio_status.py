#!/usr/bin/env python3
import argparse
import glob
import json
import os
import time


def find_default_port():
    candidates = []
    for pattern in ("/dev/cu.usbmodem*", "/dev/ttyACM*", "/dev/tty.usbmodem*"):
        candidates.extend(glob.glob(pattern))
    candidates = sorted(set(candidates))
    if not candidates:
        raise SystemExit("no USB CDC serial port found; pass --port explicitly")
    return candidates[0]


def main():
    parser = argparse.ArgumentParser(description="Send demo LUPI-3 MTC/status packets to a Wio Terminal")
    parser.add_argument("--port", default=None, help="USB CDC serial path")
    parser.add_argument("--interval", type=float, default=0.125, help="packet interval in seconds")
    args = parser.parse_args()

    port = args.port or find_default_port()
    fd = os.open(port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
    print(f"sending demo status packets to {port}")

    tick = 0
    try:
        while True:
            seconds = tick // 10
            payload = {
                "type": "status",
                "tc": "01:%02d:%02d:%02d" % ((seconds // 60) % 60, seconds % 60, tick % 30),
                "mode": "PLAYING" if (tick // 40) % 3 else "RECORDING",
                "source": "MTC",
                "frame": tick,
                "rate": "30",
                "midi": "Note On C3 ch 1 vel 100",
                "locked": True,
            }
            line = json.dumps(payload, separators=(",", ":")).encode("utf-8") + b"\n"
            try:
                os.write(fd, line)
            except BlockingIOError:
                pass
            tick += 1
            time.sleep(args.interval)
    except KeyboardInterrupt:
        pass
    finally:
        os.close(fd)


if __name__ == "__main__":
    main()
