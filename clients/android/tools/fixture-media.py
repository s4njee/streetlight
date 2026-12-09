#!/usr/bin/env python3
"""Forward only the synthetic fixture's UDP media, with one seeded fault."""
import argparse
import ipaddress
import pathlib
import random
import selectors
import socket
import time


def relay(bind: str, front_port: int, fixture_port: int, arm_file: pathlib.Path, control: bool) -> None:
    address = ipaddress.IPv4Address(bind)
    if address.is_unspecified or address.is_loopback or address.is_multicast:
        raise ValueError("Bind to the workstation's specific LAN address")
    if front_port < 1024 or fixture_port < 1024 or front_port == fixture_port:
        raise ValueError("Use distinct alternate ports for the fixture media")
    rng = random.Random(0x535452454554)
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as front, \
            socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as back, \
            selectors.DefaultSelector() as selector:
        front.bind((bind, front_port))
        back.connect(("127.0.0.1", fixture_port))
        front.setblocking(False)
        back.setblocking(False)
        selector.register(front, selectors.EVENT_READ)
        selector.register(back, selectors.EVENT_READ)
        peer = None
        phase_start = None
        held = None
        dropped = reordered = 0
        reported = False
        print("Media relay ready", flush=True)
        while True:
            clock = time.monotonic()
            if phase_start is None and arm_file.is_file():
                phase_start = clock
                print("Control fault armed" if control else "Media fault armed", flush=True)
            elapsed = -1 if phase_start is None else clock - phase_start
            if control and elapsed >= 7.5 and not reported:
                print(f"Control fault complete dropped={dropped}", flush=True)
                reported = True
            for key, _ in selector.select(timeout=0.001):
                clock = time.monotonic()
                if key.fileobj is front:
                    data, sender = front.recvfrom(65535)
                    if peer is None or sender[0] == peer[0]:
                        peer = sender
                        if control and 0 <= elapsed < 7.5:
                            dropped += 1
                        else:
                            back.send(data)
                    continue
                packet = back.recv(65535)
                if peer is None:
                    continue
                if control:
                    if 0 <= elapsed < 7.5:
                        dropped += 1
                    else:
                        front.sendto(packet, peer)
                    continue
                # The media-only blackout guarantees actual missing frames.
                # Then swap adjacent packets before returning to a clean link.
                if 0 <= elapsed < 0.70:
                    dropped += 1
                elif held:
                    front.sendto(packet, peer)
                    front.sendto(held[1], peer)
                    held = None
                    reordered += 1
                elif 0.70 <= elapsed < 2.2 and rng.random() < 0.4:
                    held = (clock, packet)
                else:
                    front.sendto(packet, peer)
                if elapsed >= 2.2 and not reported:
                    print(f"Media fault complete dropped={dropped} reordered_pairs={reordered}", flush=True)
                    reported = True
            if held and peer and time.monotonic() - held[0] >= 0.005:
                front.sendto(held[1], peer)
                held = None


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bind")
    parser.add_argument("front_port", type=int)
    parser.add_argument("fixture_port", type=int)
    parser.add_argument("arm_file", type=pathlib.Path)
    parser.add_argument("--control-outage", action="store_true")
    args = parser.parse_args()
    relay(args.bind, args.front_port, args.fixture_port, args.arm_file, args.control_outage)
