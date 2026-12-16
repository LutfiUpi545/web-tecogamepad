#!/usr/bin/env python3
"""
TecoGamePad Local Protocol Capture Helper (for interoperability research on your own LAN).

Usage on your PC running PICO PARK:
1. Run this script (or open Wireshark with filter `udp or tcp` on your Wi-Fi interface).
2. Launch PICO PARK on the same PC, then open the official TecoGamePad app on your phone.
3. This helper inspects which local UDP/TCP ports PICO PARK has bound on Windows/Linux/macOS,
   so you can filter Wireshark cleanly and decode the exact discovery & button packets to place
   into `teco-protocol.json`.
"""

import platform
import subprocess
import sys


def inspect_pico_park_sockets():
    system = platform.system().lower()
    print(f"Inspecting local listening sockets for PICO PARK on {system}...\n")
    try:
        if system == "windows":
            out = subprocess.check_output(["netstat", "-ano"], text=True, errors="ignore")
            tasks = subprocess.check_output(["tasklist"], text=True, errors="ignore")
            pids = set()
            for line in tasks.splitlines():
                if "pico" in line.lower():
                    parts = line.split()
                    if len(parts) >= 2 and parts[1].isdigit():
                        pids.add(parts[1])
                        print(f"Found process: {line.strip()}")
            if not pids:
                print("No PICO PARK process currently running. Start PICO PARK first, then re-run!")
                return
            print("\nSockets bound by PICO PARK:")
            for line in out.splitlines():
                parts = line.split()
                if parts and parts[-1] in pids:
                    print(" ", line.strip())
        else:
            out = subprocess.check_output(["ss", "-tulnp"], text=True, errors="ignore")
            matches = [l for l in out.splitlines() if "pico" in l.lower()]
            if matches:
                for m in matches:
                    print(" ", m)
            else:
                print("No PICO PARK sockets found via `ss -tulnp`. Start PICO PARK first.")
    except Exception as exc:
        print(f"Could not enumerate sockets automatically: {exc}")

    print("\nNext step (Wireshark / tshark):")
    print("  1. Filter by `udp.port == <PORT> || tcp.port == <PORT>` using the port(s) printed above.")
    print("  2. Press Up, Down, Left, Right, Jump, Action one-by-one on official TecoGamePad.")
    print("  3. Put the captured port & payload mapping into `teco-protocol.json` or the Host Dashboard.")


if __name__ == "__main__":
    inspect_pico_park_sockets()
