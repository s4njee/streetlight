#!/usr/bin/env python3
"""Check 1080p60 negotiation and automatic 720p30 fallback on a simulator."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time

from lifecycle_markers import MAC_MARKERS


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("simulator", help="booted disposable simulator UUID")
    cli.add_argument("port", type=int, help="fresh loopback control port followed by a free media port")
    cli.add_argument("mode", choices=("healthy", "fallback"))
    cli.add_argument("--seconds", type=int, default=30, help="steady playback sample length in healthy mode")
    args = cli.parse_args()
    sim, port = args.simulator, args.port
    if not re.fullmatch(r"[0-9a-fA-F-]{36}", sim) or not 1024 <= port < 65535 or not 5 <= args.seconds <= 180:
        cli.error("Use a simulator UUID, a port in 1024–65534 and a sample in 5–180 seconds")
    devices = subprocess.check_output(["xcrun", "simctl", "list", "devices", "booted"], text=True)
    if f"({sim}) (Booted)" not in devices:
        cli.error("The disposable simulator must be booted")
    ios = Path(__file__).resolve().parents[1]
    fixture = Path(os.environ.get("STREETLIGHT_MAC_MOTION_FIXTURE", ios.parent / "macos/build/viewer-checks"))
    if not fixture.is_file() or not (ios / "StreetlightCore.xcframework").is_dir():
        cli.error("Build the simulator XCFramework and viewer-checks first")
    derived = os.environ.get("STREETLIGHT_IOS_DERIVED_DATA", str(ios / "build/motion"))
    scratch = Path(tempfile.mkdtemp(prefix="sl-ios-motion."))
    print(f"Higher-motion lab logs: {scratch}", flush=True)

    def marker(action):
        return subprocess.run(["python3", "-", sim, action], input=MAC_MARKERS,
                              timeout=10, check=True, capture_output=True, text=True).stdout

    marker("clear")
    subprocess.run(["xcodegen", "generate"], cwd=ios, check=True, timeout=20)
    with (scratch / "host.log").open("w") as host_out, (scratch / "xcode.log").open("w") as test_out:
        host = subprocess.Popen([str(fixture), "--host-lifecycle-fixture", str(port), str(port + 1), str(scratch)],
                                stdin=subprocess.PIPE, text=True, stdout=host_out, stderr=subprocess.STDOUT,
                                env=dict(os.environ, STREETLIGHT_FIXTURE_MOTION="1",
                                         STREETLIGHT_FIXTURE_BLOCK_HIGH_MOTION="1" if args.mode == "fallback" else "0"))
        test = None

        def status():
            if host.poll() is not None:
                raise RuntimeError(f"Mac host exited, see {scratch / 'host.log'}")
            try:
                return json.loads((scratch / "status.json").read_text())
            except FileNotFoundError:
                return {}

        try:
            for _ in range(70):
                if status().get("sharing"):
                    break
                time.sleep(.1)
            else:
                raise TimeoutError("The isolated host did not start")
            test = subprocess.Popen(
                ["xcodebuild", "-project", "Streetlight.xcodeproj", "-scheme", "Streetlight",
                 "-destination", f"id={sim}", "-derivedDataPath", derived, "-parallel-testing-enabled", "NO",
                 "-test-timeouts-enabled", "YES", "-default-test-execution-time-allowance", str(args.seconds + 170),
                 "-only-testing:StreetlightUITests/ViewerSmoke/testFixtureHighMotionAndStandardPlayback",
                 "CODE_SIGNING_ALLOWED=NO", "test"], cwd=ios, stdin=subprocess.DEVNULL,
                stdout=test_out, stderr=subprocess.STDOUT,
                env=dict(os.environ, TEST_RUNNER_STREETLIGHT_TEST_HOST=f"127.0.0.1:{port}",
                         TEST_RUNNER_STREETLIGHT_TEST_MOTION=args.mode,
                         TEST_RUNNER_STREETLIGHT_TEST_MOTION_SECONDS=str(args.seconds)),
            )
            approved = False
            formats = []
            deadline = time.monotonic() + args.seconds + 235
            while test.poll() is None:
                if time.monotonic() > deadline:
                    raise TimeoutError("The simulator test did not exit")
                current = status()
                if video_format := current.get("format"):
                    if not formats or video_format != formats[-1]:
                        formats.append(video_format)
                        print(f"Host negotiated {video_format}", flush=True)
                signal = json.loads(marker("poll"))
                if pin := signal.get("pin"):
                    if approved or not current["pending"] or not re.fullmatch(r"\d{4}", pin):
                        raise RuntimeError("Unexpected test PIN")
                    host.stdin.write(pin + "\n")
                    host.stdin.flush()
                    approved = True
                    marker("submit")
                time.sleep(.15)
            log = (scratch / "xcode.log").read_text()
            if test.returncode:
                print("\n".join(log.splitlines()[-45:]))
                raise RuntimeError("Higher-motion XCTest failed")
            assert approved and formats == ["1280x720@30", "1920x1080@60", "1280x720@30"], formats
            for line in log.splitlines():
                if line.startswith(("Sustained playback:", "Higher-motion metrics:")) or "TEST SUCCEEDED" in line:
                    print(line)
        finally:
            for process in (test, host):
                if process and process.poll() is None:
                    process.terminate()
                    try:
                        process.wait(timeout=8)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait(timeout=8)
            marker("clear")


if __name__ == "__main__":
    main()
