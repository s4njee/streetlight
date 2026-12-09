#!/usr/bin/env python3
"""Verify iOS lifecycle behavior against a private real KDE sharing session."""

import argparse
import ipaddress
import json
import os
from pathlib import Path
import re
import shlex
import signal
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen


from lifecycle_markers import CHECKPOINTS, MAC_MARKERS


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mac", help="SSH host for simulator Mac")
    parser.add_argument("mac_checkout", help="absolute checkout path with a built iOS XCFramework")
    parser.add_argument("simulator", help="booted disposable simulator UUID")
    parser.add_argument("linux_address", help="Linux address as seen from the Mac")
    parser.add_argument("ports", nargs=3, type=int, metavar="PORT", help="control, media, and management ports")
    parser.add_argument("--loss-port", type=int, help="alternate UDP media relay port with 2.5%% data-packet loss")
    parser.add_argument("--viewer-ip", type=ipaddress.IPv4Address, help="Mac LAN IPv4 address permitted to use the loss relay")
    args = parser.parse_args()
    control, media, management = args.ports
    if len(set(args.ports)) != 3 or any(not 1024 <= port <= 65535 for port in args.ports):
        parser.error("Use three distinct alternate ports")
    if bool(args.loss_port) != bool(args.viewer_ip) or (args.loss_port is not None and
            (args.loss_port in args.ports or not 1024 <= args.loss_port <= 65535)):
        parser.error("Loss testing requires a fourth distinct alternate port and the viewer's IPv4 address")
    if not Path(args.mac_checkout).is_absolute() or not re.fullmatch(r"[0-9a-fA-F-]{36}", args.simulator):
        parser.error("Use an absolute Mac checkout path and a simulator UUID")

    ssh = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "--", args.mac]
    sim = shlex.quote(args.simulator)
    ios = shlex.quote(str(Path(args.mac_checkout) / "clients/ios"))
    host = args.linux_address
    if ":" in host and not host.startswith("["):
        host = f"[{host}]"
    address = shlex.quote(f"{host}:{control}")
    log = shlex.quote(str(Path(args.mac_checkout) / f"kde-lifecycle-{control}.log"))

    def mac(command, **kwargs):
        return subprocess.run([*ssh, command], check=True, **kwargs)

    def markers(action):
        return mac(f"python3 - {sim} {shlex.quote(action)}", input=MAC_MARKERS,
                   text=True, timeout=10, capture_output=True).stdout

    mac(f'xcrun simctl list devices booted | grep -F "({args.simulator}) (Booted)"', timeout=10)
    mac(f"cd {ios} && test -d StreetlightCore.xcframework && /opt/homebrew/bin/xcodegen generate", timeout=20)
    markers("clear")
    scratch = Path(tempfile.mkdtemp(prefix="sl-ios-kde-lifecycle."))
    print(f"KDE lifecycle logs: {scratch}", flush=True)
    host_log = scratch / "kde.log"
    with host_log.open("w") as host_out, (scratch / "xcode.log").open("w") as viewer_out:
        environment = dict(os.environ, STREETLIGHT_LAB_WEB_PORT=str(management))
        if args.loss_port:
            environment.update(STREETLIGHT_LAB_LOSS_PORT=str(args.loss_port),
                               STREETLIGHT_LAB_LOSS_VIEWER_IP=str(args.viewer_ip))
        host = subprocess.Popen(["bash", str(Path(__file__).with_name("kde.sh")), str(control), str(media)],
                                env=environment,
                                start_new_session=True, stdin=subprocess.DEVNULL,
                                stdout=host_out, stderr=subprocess.STDOUT)
        token_path = test = None
        try:
            deadline = time.monotonic() + 100
            while time.monotonic() < deadline:
                location = re.search(r"^KDE lab files: (.+)$", host_log.read_text(), re.M)
                if location:
                    token_path = Path(location[1]) / "run/streetlight/token"
                    if token_path.is_file():
                        break
                if host.poll() is not None:
                    raise RuntimeError("The isolated KDE host exited")
                time.sleep(.25)
            else:
                raise TimeoutError("KDE management API was not ready")
            token = token_path.read_text().strip()

            def api(path, body=None):
                request = Request(f"http://127.0.0.1:{management}/api/{path}",
                                  method="GET" if body is None else "POST",
                                  data=json.dumps(body).encode() if body is not None else None,
                                  headers={"Content-Type": "application/json", "X-Streetlight-Token": token})
                with urlopen(request, timeout=5) as response:
                    return json.load(response) if response.status != 204 else None

            test = subprocess.Popen(
                [*ssh, f"cd {ios} && TEST_RUNNER_STREETLIGHT_TEST_HOST={address} "
                 "TEST_RUNNER_STREETLIGHT_TEST_HOST_STOP_REASON='sharing paused on host' "
                 f"xcodebuild -project Streetlight.xcodeproj -scheme Streetlight -destination id={sim} "
                 "-derivedDataPath ../../derived-kde-lifecycle -parallel-testing-enabled NO "
                 "-test-timeouts-enabled YES -default-test-execution-time-allowance 210 "
                 "-only-testing:StreetlightUITests/ViewerSmoke/testFixtureBackgroundAndHostStopRequireManualResume "
                 f"CODE_SIGNING_ALLOWED=NO test >{log} 2>&1; rv=$?; tail -75 {log}; exit $rv"],
                stdin=subprocess.DEVNULL, stdout=viewer_out, stderr=subprocess.STDOUT,
            )
            index, approved = 0, False
            deadline = time.monotonic() + 335
            while test.poll() is None:
                if time.monotonic() > deadline:
                    raise TimeoutError("XCTest did not complete")
                pending = json.loads(markers("poll"))
                pin = pending.get("pin")
                if pin:
                    if index != 2 or approved or not re.fullmatch(r"\d{4}", pin):
                        raise RuntimeError("Unexpected pairing approval from the simulator")
                    if api("pair", {"pin": pin, "remember": True})["ok"]:
                        approved = True
                        markers("submit")
                waiting = pending.get("markers", [])
                if waiting:
                    if index >= len(CHECKPOINTS) or waiting != [CHECKPOINTS[index]]:
                        raise RuntimeError(f"Unexpected lifecycle checkpoint {waiting}")
                    stage = waiting[0]
                    status = api("status")
                    stream = status["status"]["streaming"]
                    if stage == "pending" and status["pending"] and not status["clients"]:
                        ready = True
                    elif stage == "cancelled":
                        ready = not status["pending"] and not stream and not status["clients"]
                    elif stage in ("viewing", "stop"):
                        ready = approved and stream and status["sharing"] and len(status["clients"]) == 1
                        if ready and stage == "viewing" and args.loss_port:
                            feedback = status["status"]["last_feedback"] or {}
                            ready = feedback.get("frames_recovered", 0) > 0
                            if ready:
                                print(f"Verified {feedback['frames_recovered']} FEC-recovered frames in the host feedback", flush=True)
                        if ready and stage == "stop":
                            api("sharing", {"enabled": False})
                            stopped = api("status")
                            assert not stopped["sharing"] and not stopped["status"]["streaming"]
                    elif stage == "reopen":
                        assert not status["sharing"] and not stream
                        api("sharing", {"enabled": True})
                        ready = True
                    elif stage in ("backgrounded", "foregrounded", "idle", "ended"):
                        ready = status["sharing"] and not stream and not status["pending"] and len(status["clients"]) == 1
                    else:
                        ready = False
                    if ready:
                        markers(stage)
                        index += 1
                        print(f"Verified lifecycle {stage}", flush=True)
                time.sleep(.16)

            if test.returncode:
                raise RuntimeError(f"XCTest failed, see {scratch / 'xcode.log'}")
            assert approved and index == len(CHECKPOINTS), "Lifecycle observations were incomplete"
            starts = re.findall(r"^.*streetlight_host::server: streaming .* H264 ", host_log.read_text(), re.M)
            assert len(starts) == 3, "Expected three user-initiated streams and no automatic restart"
            if args.loss_port:
                drops = re.findall(r"lab loss: dropped (\d+) video data packets", host_log.read_text())
                assert drops and int(drops[-1]) >= 64, "The relay did not inject sustained video loss"
                print(f"Relay dropped at least {drops[-1]} video data packets.", flush=True)
            print("Verified background teardown and explicit sharing stop against KDE.")
        finally:
            if test and test.poll() is None:
                test.terminate()
            if host.poll() is None:
                os.killpg(host.pid, signal.SIGTERM)
                host.wait(timeout=10)
            if token_path:
                token_path.unlink(missing_ok=True)
            markers("clear")


if __name__ == "__main__":
    main()
