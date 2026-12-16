#!/usr/bin/env python3
"""
TecoGamePad Web — Virtual Gamepad Bridge for PC (Windows ViGEmBus / Linux uinput)

Maps the exact 7 TecoGamePad inputs (D-Pad Up/Down/Left/Right, A, B, START)
from each connected web player (Slots 1-8) to real virtual controllers on PC
so PICO PARK / PICO PARK 2 / PICO PARK: Classic Edition detects every device natively.
"""

import json
import os
import platform
import socket
import time

HOST = os.environ.get("BRIDGE_HOST", "127.0.0.1")
PORT = int(os.environ.get("BRIDGE_PORT", "8766"))
PAD_TYPE = os.environ.get("PAD_TYPE", "ds4").lower()  # 'ds4' supports up to 8 players cleanly


class DryRunPad:
    def __init__(self, slot: int):
        self.slot = slot
        print(f"[VirtualPad:DryRun] P{slot} connected")

    def apply(self, state: dict):
        active = [k.upper() for k in ("up", "down", "left", "right", "a", "b", "start") if state.get(k)]
        if active:
            print(f"[VirtualPad:DryRun] P{self.slot} -> {' + '.join(active)}")

    def close(self):
        print(f"[VirtualPad:DryRun] P{self.slot} disconnected")


class WindowsViGEmPad:
    def __init__(self, slot: int, mode: str = "ds4"):
        import vgamepad as vg
        self.vg = vg
        self.slot = slot
        self.mode = mode
        self.pad = vg.VX360Gamepad() if mode == "xbox" else vg.VDS4Gamepad()
        print(f"[ViGEmBus] P{slot} connected ({mode.upper()})")

    def apply(self, state: dict):
        vg = self.vg
        self.pad.reset()
        up, down, left, right = bool(state.get("up")), bool(state.get("down")), bool(state.get("left")), bool(state.get("right"))

        if self.mode == "xbox":
            if up: self.pad.press_button(vg.XUSB_BUTTON.XUSB_GAMEPAD_DPAD_UP)
            if down: self.pad.press_button(vg.XUSB_BUTTON.XUSB_GAMEPAD_DPAD_DOWN)
            if left: self.pad.press_button(vg.XUSB_BUTTON.XUSB_GAMEPAD_DPAD_LEFT)
            if right: self.pad.press_button(vg.XUSB_BUTTON.XUSB_GAMEPAD_DPAD_RIGHT)
            if state.get("a"): self.pad.press_button(vg.XUSB_BUTTON.XUSB_GAMEPAD_A)
            if state.get("b"): self.pad.press_button(vg.XUSB_BUTTON.XUSB_GAMEPAD_B)
            if state.get("start"): self.pad.press_button(vg.XUSB_BUTTON.XUSB_GAMEPAD_START)
        else:
            if up and right: dpad = vg.DS4_DPAD_DIRECTIONS.DS4_BUTTON_DPAD_NORTHEAST
            elif up and left: dpad = vg.DS4_DPAD_DIRECTIONS.DS4_BUTTON_DPAD_NORTHWEST
            elif down and right: dpad = vg.DS4_DPAD_DIRECTIONS.DS4_BUTTON_DPAD_SOUTHEAST
            elif down and left: dpad = vg.DS4_DPAD_DIRECTIONS.DS4_BUTTON_DPAD_SOUTHWEST
            elif up: dpad = vg.DS4_DPAD_DIRECTIONS.DS4_BUTTON_DPAD_NORTH
            elif down: dpad = vg.DS4_DPAD_DIRECTIONS.DS4_BUTTON_DPAD_SOUTH
            elif left: dpad = vg.DS4_DPAD_DIRECTIONS.DS4_BUTTON_DPAD_WEST
            elif right: dpad = vg.DS4_DPAD_DIRECTIONS.DS4_BUTTON_DPAD_EAST
            else: dpad = vg.DS4_DPAD_DIRECTIONS.DS4_BUTTON_DPAD_NONE
            self.pad.directional_pad(direction=dpad)

            if state.get("a"): self.pad.press_button(vg.DS4_BUTTONS.DS4_BUTTON_CROSS)
            if state.get("b"): self.pad.press_button(vg.DS4_BUTTONS.DS4_BUTTON_CIRCLE)
            if state.get("start"): self.pad.press_button(vg.DS4_BUTTONS.DS4_BUTTON_OPTIONS)

        self.pad.update()

    def close(self):
        self.pad.reset()
        self.pad.update()
        del self.pad
        print(f"[ViGEmBus] P{self.slot} disconnected")


class LinuxUInputPad:
    def __init__(self, slot: int):
        import uinput
        self.uinput = uinput
        self.slot = slot
        self.dev = uinput.Device((
            uinput.BTN_DPAD_UP,
            uinput.BTN_DPAD_DOWN,
            uinput.BTN_DPAD_LEFT,
            uinput.BTN_DPAD_RIGHT,
            uinput.BTN_SOUTH,
            uinput.BTN_EAST,
            uinput.BTN_START,
        ), name=f"TecoGamePad Web P{slot}")
        print(f"[uinput] P{slot} connected")

    def apply(self, state: dict):
        ui = self.uinput
        self.dev.emit(ui.BTN_DPAD_UP, int(bool(state.get("up"))), syn=False)
        self.dev.emit(ui.BTN_DPAD_DOWN, int(bool(state.get("down"))), syn=False)
        self.dev.emit(ui.BTN_DPAD_LEFT, int(bool(state.get("left"))), syn=False)
        self.dev.emit(ui.BTN_DPAD_RIGHT, int(bool(state.get("right"))), syn=False)
        self.dev.emit(ui.BTN_SOUTH, int(bool(state.get("a"))), syn=False)
        self.dev.emit(ui.BTN_EAST, int(bool(state.get("b"))), syn=False)
        self.dev.emit(ui.BTN_START, int(bool(state.get("start"))), syn=True)

    def close(self):
        self.dev.destroy()
        print(f"[uinput] P{self.slot} disconnected")


def create_pad(slot: int):
    sys_name = platform.system().lower()
    if sys_name == "windows":
        try:
            return WindowsViGEmPad(slot, mode=PAD_TYPE)
        except Exception as exc:
            print(f"[Warn] ViGEmBus unavailable ({exc}). Using DryRun.")
            return DryRunPad(slot)
    if sys_name == "linux":
        try:
            return LinuxUInputPad(slot)
        except Exception as exc:
            print(f"[Warn] python-uinput unavailable ({exc}). Using DryRun.")
            return DryRunPad(slot)
    return DryRunPad(slot)


def main():
    print(f"TecoGamePad Web Bridge connecting to {HOST}:{PORT} (mode={PAD_TYPE})...")
    pads = {}
    while True:
        try:
            with socket.create_connection((HOST, PORT), timeout=5) as sock:
                sock.settimeout(None)
                print("[Bridge] Connected! Ready for players.")
                f = sock.makefile("r", encoding="utf-8")
                for line in f:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        msg = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    ev = msg.get("type")
                    slot = int(msg.get("slot", 0))
                    if slot < 1 or slot > 8:
                        continue
                    if ev == "connect":
                        if slot not in pads:
                            pads[slot] = create_pad(slot)
                    elif ev == "input":
                        if slot not in pads:
                            pads[slot] = create_pad(slot)
                        pads[slot].apply(msg.get("state", {}))
                    elif ev == "disconnect":
                        if slot in pads:
                            pads[slot].close()
                            del pads[slot]
        except KeyboardInterrupt:
            break
        except Exception as exc:
            print(f"[Bridge] Waiting for Host server ({exc})...")
            time.sleep(2)

    for p in list(pads.values()):
        p.close()


if __name__ == "__main__":
    main()
