#!/usr/bin/env python3
"""Verify iOS lifecycle against the production Mac host with synthetic A/V."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time

from lifecycle_markers import CHECKPOINTS, MAC_MARKERS


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("simulator", help="booted disposable simulator UUID")
    parser.add_argument("port", type=int, help="alternate loopback control port, followed by a free media port")
    parser.add_argument("--configuration", choices=("Debug", "Release"), default="Debug")
    route = parser.add_mutually_exclusive_group()
    route.add_argument("--ipv6", action="store_true", help="bind the host's control and media only on IPv6 loopback")
    route.add_argument("--hostname", action="store_true", help="use localhost against the IPv4-only fixture")
    args = parser.parse_args()
    sim, port = args.simulator, args.port
    address = f"{'[::1]' if args.ipv6 else 'localhost' if args.hostname else '127.0.0.1'}:{port}"
    if not re.fullmatch(r"[0-9a-fA-F-]{36}", sim) or not 1024 <= port < 65535:
        parser.error("Use a simulator UUID and a port in 1024–65534")
    devices = subprocess.check_output(["xcrun", "simctl", "list", "devices", "booted"], text=True)
    if f"({sim}) (Booted)" not in devices:
        parser.error("The disposable simulator must be booted")

    ios = Path(__file__).resolve().parents[1]
    fixture = Path(os.environ.get("STREETLIGHT_MAC_LIFECYCLE_FIXTURE", ios.parent / "macos/build/viewer-checks"))
    if not fixture.is_file() or not (ios / "StreetlightCore.xcframework").is_dir():
        parser.error("Build the iOS XCFramework and the Mac viewer-checks executable first")
    derived = os.environ.get("STREETLIGHT_IOS_DERIVED_DATA", str(ios / "build/lifecycle"))
    scratch = Path(tempfile.mkdtemp(prefix="sl-ios-mac-lifecycle."))
    print(f"Mac lifecycle logs: {scratch}", flush=True)

    def marker(action):
        return subprocess.run(["python3", "-", sim, action], input=MAC_MARKERS,
                              timeout=10, check=True, capture_output=True, text=True).stdout

    marker("clear")
    subprocess.run(["xcodegen", "generate"], cwd=ios, check=True, timeout=20)
    with (scratch / "host.log").open("w") as host_out, (scratch / "xcode.log").open("w") as test_out:
        host = subprocess.Popen([str(fixture), "--host-lifecycle-fixture", str(port), str(port + 1), str(scratch)],
                                env=dict(os.environ, STREETLIGHT_FIXTURE_IPV6_LOOPBACK="1" if args.ipv6 else "0"),
                                stdin=subprocess.PIPE, text=True, stdout=host_out, stderr=subprocess.STDOUT)
        test = None

        def host_status():
            if host.poll() is not None:
                raise RuntimeError(f"Mac host exited, see {scratch / 'host.log'}")
            try:
                return json.loads((scratch / "status.json").read_text())
            except FileNotFoundError:
                return {}

        def command(value):
            host.stdin.write(value + "\n")
            host.stdin.flush()

        def wait_status(condition):
            for _ in range(70):
                status = host_status()
                if status and condition(status):
                    return
                time.sleep(.1)
            raise TimeoutError(f"Mac host status did not change, see {scratch / 'status.json'}")

        try:
            wait_status(lambda s: s["sharing"])
            test_args = ["-only-testing:StreetlightUITests/ViewerSmoke/testFixtureBackgroundAndHostStopRequireManualResume"]
            if args.configuration == "Release":
                test_args.extend(["-only-testing:StreetlightUITests/ViewerSmoke/testReleaseViewerIgnoresDebugPrefillAndShowsBuildInDiagnostics",
                                  "ENABLE_TESTABILITY=YES"])
            test = subprocess.Popen(
                ["xcodebuild", "-project", "Streetlight.xcodeproj", "-scheme", "Streetlight",
                 "-configuration", args.configuration, "-destination", f"id={sim}",
                 "-derivedDataPath", derived, "-parallel-testing-enabled", "NO",
                 "-test-timeouts-enabled", "YES", "-default-test-execution-time-allowance", "210",
                 *test_args,
                 "CODE_SIGNING_ALLOWED=NO", "test"], cwd=ios,
                env=dict(os.environ, TEST_RUNNER_STREETLIGHT_TEST_HOST=address,
                         TEST_RUNNER_STREETLIGHT_TEST_HOST_STOP_REASON="sharing stopped on host",
                         TEST_RUNNER_STREETLIGHT_TEST_LIFECYCLE_AUDIO="1",
                         TEST_RUNNER_STREETLIGHT_TEST_RELEASE="1" if args.configuration == "Release" else "0"),
                stdin=subprocess.DEVNULL, stdout=test_out, stderr=subprocess.STDOUT,
            )
            approval, index = False, 0
            deadline = time.monotonic() + 310
            while test.poll() is None:
                if time.monotonic() > deadline:
                    raise TimeoutError("XCTest did not complete")
                update = json.loads(marker("poll"))
                status = host_status()
                if pin := update.get("pin"):
                    if approval or index != 2 or not status["pending"] or not re.fullmatch(r"\d{4}", pin):
                        raise RuntimeError("Unexpected simulator approval")
                    approval = True
                    command(pin)
                    marker("submit")
                waiting = update.get("markers", [])
                if waiting:
                    if index >= len(CHECKPOINTS) or waiting != [CHECKPOINTS[index]]:
                        raise RuntimeError(f"Unexpected lifecycle checkpoint {waiting}")
                    stage = waiting[0]
                    sharing, pending, streaming = status["sharing"], status["pending"], status["streaming"]
                    starts, devices = status["starts"], status["devices"]
                    if stage == "pending":
                        ready = sharing and pending and not streaming and starts == devices == 0
                    elif stage == "cancelled":
                        ready = sharing and not pending and not streaming and starts == devices == 0
                    elif stage == "viewing":
                        ready = sharing and streaming and status["audio"] and starts == devices == 1
                    elif stage in ("backgrounded", "foregrounded", "idle", "ended"):
                        expected = {"backgrounded": 1, "foregrounded": 1, "idle": 2, "ended": 3}[stage]
                        ready = sharing and not pending and not streaming and not status["audio"] and devices == 1 and starts == expected
                    elif stage == "stop":
                        ready = sharing and streaming and devices == 1 and starts == 2
                        if ready:
                            command("stop")
                            wait_status(lambda s: not s["sharing"] and not s["streaming"])
                    elif stage == "reopen":
                        assert not sharing and not streaming and starts == 2
                        command("reopen")
                        wait_status(lambda s: s["sharing"] and not s["streaming"] and s["devices"] == 1)
                        ready = True
                    else:
                        ready = False
                    if ready:
                        marker(stage)
                        index += 1
                        print(f"Verified lifecycle {stage}", flush=True)
                time.sleep(.16)
            if test.returncode:
                raise RuntimeError(f"XCTest failed, see {scratch / 'xcode.log'}")
            assert approval and index == len(CHECKPOINTS) and host_status()["starts"] == 3
            print("Verified background A/V teardown and explicit sharing stop against the Mac host.")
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
