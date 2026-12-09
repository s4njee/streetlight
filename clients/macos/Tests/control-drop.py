"""Drop only an isolated loopback fixture's control packets while the flag file exists."""
import argparse
from pathlib import Path
import socket


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("listen", type=int)
    ap.add_argument("fixture", type=int)
    ap.add_argument("drop_flag", type=Path)
    args = ap.parse_args()
    target = ("127.0.0.1", args.fixture)
    viewer = None
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
        udp.bind(("127.0.0.1", args.listen))
        while True:
            packet, sender = udp.recvfrom(65535)
            if args.drop_flag.exists():
                continue
            if sender == target:
                if viewer is not None:
                    udp.sendto(packet, viewer)
            else:
                viewer = sender
                udp.sendto(packet, target)


if __name__ == "__main__":
    main()
