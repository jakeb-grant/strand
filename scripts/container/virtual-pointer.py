#!/usr/bin/env python3
"""A pointer for a nested compositor, over zwlr_virtual_pointer_v1.

Usage: virtual-pointer.py WIDTH HEIGHT STEP...   (the output's logical size)
  X,Y       move there        click, middle, right   press and release there
  wheel=N   N notches down    wait=SECONDS

It speaks the protocol itself, so it needs nothing but python. The pointer
goes away when it ends, and what it hovered is left with it: end with a
`wait` to see a hover. It runs in a container only (niri-nested.sh), never
on a desktop in use.
"""

import os
import socket
import struct
import sys
import time

BUTTONS = {"click": 0x110, "right": 0x111, "middle": 0x112}
MANAGER = b"zwlr_virtual_pointer_manager_v1"
REGISTRY, CALLBACK, MANAGER_ID, POINTER = 2, 3, 4, 5


def text(s):
    s += b"\0"
    return struct.pack("I", len(s)) + s + b"\0" * (-len(s) % 4)


class Pointer:
    def __init__(self, width, height):
        path = os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"])
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.connect(path)
        self.size = (width, height)
        self.send(1, 1, struct.pack("I", REGISTRY))
        self.send(1, 0, struct.pack("I", CALLBACK))
        name = None
        for sender, opcode, body in self.events():
            if sender == REGISTRY and opcode == 0:
                length = struct.unpack_from("I", body, 4)[0]
                if body[8 : 8 + length - 1] == MANAGER:
                    name = struct.unpack_from("I", body)[0]
            if sender == CALLBACK:
                break
        if name is None:
            sys.exit("virtual-pointer: the compositor has no " + MANAGER.decode())
        self.send(REGISTRY, 0, struct.pack("I", name) + text(MANAGER) + struct.pack("II", 1, MANAGER_ID))
        self.send(MANAGER_ID, 0, struct.pack("II", 0, POINTER))

    def send(self, target, opcode, body=b""):
        self.sock.sendall(struct.pack("II", target, (8 + len(body)) << 16 | opcode) + body)

    def events(self):
        data = b""
        while True:
            got = self.sock.recv(65536)
            if not got:
                sys.exit("virtual-pointer: the compositor closed the connection")
            data += got
            while len(data) >= 8:
                sender, head = struct.unpack_from("II", data)
                if len(data) < head >> 16:
                    break
                yield sender, head & 0xFFFF, data[8 : head >> 16]
                data = data[head >> 16 :]

    def now(self):
        return int(time.monotonic() * 1000) & 0xFFFFFFFF

    def pointer(self, opcode, fmt, *args):
        self.send(POINTER, opcode, struct.pack(fmt, *args))
        self.send(POINTER, 4)  # frame

    def move(self, x, y):
        self.pointer(1, "IIIII", self.now(), x, y, *self.size)
        time.sleep(0.05)

    def button(self, code):
        for state in (1, 0):
            self.pointer(2, "III", self.now(), code, state)
            time.sleep(0.05)

    def wheel(self, notches):
        for _ in range(abs(notches)):
            step = 1 if notches > 0 else -1
            self.send(POINTER, 5, struct.pack("I", 0))  # a wheel
            self.pointer(7, "IIii", self.now(), 0, step * 15 * 256, step)
            time.sleep(0.05)


def main(argv):
    if len(argv) < 3:
        sys.exit(__doc__)
    if not os.path.exists("/.dockerenv"):
        sys.exit("virtual-pointer: run it in a container, on a compositor made for a test")
    p = Pointer(int(argv[0]), int(argv[1]))
    for step in argv[2:]:
        if step in BUTTONS:
            p.button(BUTTONS[step])
        elif step.startswith("wheel="):
            p.wheel(int(step[6:]))
        elif step.startswith("wait="):
            time.sleep(float(step[5:]))
        else:
            p.move(*map(int, step.split(",")))
    time.sleep(0.1)


main(sys.argv[1:])
