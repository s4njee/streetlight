#!/usr/bin/env python3
"""Exercise a booted disposable iOS simulator against a private real KDE session."""

import argparse
import hashlib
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


# Runs only in the Mac's disposable test runner/app containers.
MAC_CONTAINERS = r"""
from pathlib import Path
import hashlib, json, shutil, subprocess, sys
sim, action = sys.argv[1:]
def container(bundle):
    result = subprocess.run(["xcrun", "simctl", "get_app_container", sim, bundle, "data"],
                            capture_output=True, text=True)
    if result.returncode == 0:
        return Path(result.stdout.strip()) / "tmp"
runner = container("dev.streetlight.StreetlightUITests.xctrunner")
if action == "clear":
    if runner:
        for name in ("approve", "files-grant", "files-granted", "files-setup", "files-ready"):
            (runner / ("streetlight-" + name)).unlink(missing_ok=True)
elif action == "poll":
    result = {}
    if runner:
        for name in ("approve", "files-grant", "files-setup"):
            marker = runner / ("streetlight-" + name)
            if marker.is_file():
                result[name] = marker.read_text()
    print(json.dumps(result))
elif action in ("approved", "granted", "setup"):
    if action == "approved":
        (runner / "streetlight-approve").unlink()
    if action == "granted":
        (runner / "streetlight-files-grant").unlink()
        (runner / "streetlight-files-granted").touch()
    if action == "setup":
        app = container("dev.streetlight.client")
        send, save = app / "streetlight-lab-send", app / "streetlight-lab-save"
        for directory in (send, save):
            shutil.rmtree(directory, ignore_errors=True)
        (send / "nested/empty").mkdir(parents=True)
        (send / "nested/viewer.bin").write_bytes(bytes(range(255, -1, -1)) * 588)
        (send / "notes.txt").write_text("Viewer sibling\n")
        (save / "file-offer").mkdir(parents=True)
        (save / "file-offer/original").write_text("Keep original\n")
        (runner / "streetlight-files-setup").unlink()
        (runner / "streetlight-files-ready").touch()
elif action == "verify":
    app = container("dev.streetlight.client")
    save = app / "streetlight-lab-save"
    assert not list(app.glob("streetlight-file-*")), "Viewer staging was not cleared"
    assert (save / "file-offer/original").read_text() == "Keep original\n", "Original was replaced"
    copy = save / "Copy of file-offer"
    assert (copy / "files/empty").is_dir(), "Missing empty directory"
    print(hashlib.sha256((copy / "files/host.bin").read_bytes()).hexdigest())
    assert (copy / "notes.txt").read_text() == "Desktop sibling\n"
elif action == "no-copy":
    app = container("dev.streetlight.client")
    assert not list(app.glob("streetlight-file-*")), "Viewer staging was not cleared"
    save = app / "streetlight-lab-save"
    assert list(save.iterdir()) == [save / "file-offer"], "Unexpected file was published"
"""


def run():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("mac", help="SSH host for simulator Mac")
    cli.add_argument("mac_checkout", help="absolute, built copy of this checkout on the Mac")
    cli.add_argument("simulator", help="booted disposable simulator UUID")
    cli.add_argument("linux_address", help="Linux host address as seen from the Mac")
    cli.add_argument("mode", choices=("roundtrip", "revoke", "cancel"))
    cli.add_argument("ports", nargs=3, type=int, metavar="PORT",
                     help="distinct alternate control, media, and management ports")
    args = cli.parse_args()
    control, media, management = args.ports
    if len(set(args.ports)) != 3 or any(not 1024 <= n <= 65535 for n in args.ports):
        cli.error("Choose three distinct ports in 1024–65535")
    if not Path(args.mac_checkout).is_absolute():
        cli.error("The Mac checkout path must be absolute")
    if not re.fullmatch(r"[0-9a-fA-F-]{36}", args.simulator):
        cli.error("Expected a simulator UUID")
    ssh = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "--", args.mac]
    sim = shlex.quote(args.simulator)
    address = shlex.quote(f"{args.linux_address}:{control}")
    scratch = Path(tempfile.mkdtemp(prefix="sl-ios-kde-files."))
    print(f"KDE file test logs: {scratch}", flush=True)
    ios = shlex.quote(str(Path(args.mac_checkout) / "clients/ios"))
    xcode_log = shlex.quote(str(Path(args.mac_checkout) / f"kde-files-{control}.log"))

    def mac(command, **kwargs):
        return subprocess.run([*ssh, command], check=True, **kwargs)

    def containers(action):
        return mac(f"python3 - {sim} {action}", input=MAC_CONTAINERS,
                   text=True, capture_output=True, timeout=10).stdout

    mac(f'xcrun simctl list devices | grep -F "({args.simulator}) (Booted)"', timeout=10)
    containers("clear")
    # A random fixture identity needs explicit approval even if the app has been installed.
    mac(f"cd {ios} && test -d StreetlightCore.xcframework && /opt/homebrew/bin/xcodegen generate",
        timeout=20)
    mac(f"xcrun simctl uninstall {sim} dev.streetlight.client || true", timeout=15)
    lab_runner = Path(__file__).with_name("kde.sh")
    with (scratch / "kde.log").open("w") as kde_log, (scratch / "xcode.log").open("w") as simulator_log:
        host = subprocess.Popen(
            ["bash", str(lab_runner), str(control), str(media)], stdin=subprocess.DEVNULL,
            stdout=kde_log, stderr=subprocess.STDOUT, start_new_session=True,
            env=dict(os.environ, STREETLIGHT_LAB_WEB_PORT=str(management)),
        )
        test = None
        try:
            token_file = None
            for _ in range(320):
                match = re.search(r"^KDE lab files: (.+)$", (scratch / "kde.log").read_text(), re.M)
                if match:
                    token_file = Path(match[1]) / "run/streetlight/token"
                    if token_file.is_file():
                        break
                if host.poll() is not None:
                    raise RuntimeError("Isolated KDE host failed to start")
                time.sleep(.25)
            else:
                raise TimeoutError("Isolated KDE management API did not start")

            token = token_file.read_text().strip()

            def api(path, method="GET", body=None):
                req = Request(f"http://127.0.0.1:{management}/api/{path}",
                              method=method, data=json.dumps(body).encode() if body is not None else None,
                              headers={"Content-Type": "application/json", "X-Streetlight-Token": token})
                with urlopen(req, timeout=5) as res:
                    return json.load(res) if res.status != 204 else None

            def files(action="status", **kwargs):
                result = api("files/terminal", "POST", dict(action=action, **kwargs))
                if "error" in result:
                    raise RuntimeError(f"Local file {action}: {result['error']}")
                return result["status"]

            offer, output = scratch / "file-offer", scratch / "received"
            (offer / "files/empty").mkdir(parents=True)
            output.mkdir()
            payload = bytes(range(256)) * (131072 if args.mode == "revoke" else 644)
            (offer / "files/host.bin").write_bytes(payload)
            (offer / "notes.txt").write_text("Desktop sibling\n")
            test = subprocess.Popen(
                [*ssh, f"cd {ios} && TEST_RUNNER_STREETLIGHT_TEST_HOST={address} "
                 f"TEST_RUNNER_STREETLIGHT_TEST_FILES={args.mode} TEST_RUNNER_STREETLIGHT_TEST_LINUX_FILES=1 "
                 f"xcodebuild -project Streetlight.xcodeproj -scheme Streetlight -destination id={sim} "
                 f"-derivedDataPath ../../derived-kde-files -parallel-testing-enabled NO "
                 f"-test-timeouts-enabled YES -default-test-execution-time-allowance 180 "
                 f"-only-testing:StreetlightUITests/ViewerSmoke/testFixtureFileTransferUsesScopedStaging "
                 f"CODE_SIGNING_ALLOWED=NO test >{xcode_log} 2>&1; rv=$?; tail -65 {xcode_log}; exit $rv"],
                stdin=subprocess.DEVNULL, stdout=simulator_log, stderr=subprocess.STDOUT,
            )
            deadline = time.monotonic() + 260
            setup = paired = offered = approved = revoked = complete = cancelled = False
            fingerprint = policy = active_room = None
            while test.poll() is None:
                if time.monotonic() > deadline:
                    raise TimeoutError("Simulator file exchange did not finish")
                markers = json.loads(containers("poll"))
                if pin := markers.get("approve"):
                    if paired or not re.fullmatch(r"\d{4}", pin):
                        raise RuntimeError("Invalid or repeated test approval")
                    if api("pair", "POST", {"pin": pin, "remember": True})["ok"]:
                        paired = True
                        containers("approved")
                if "files-grant" in markers:
                    status = api("status")
                    device, = status["clients"]
                    fingerprint = device["fingerprint"]
                    policy = device["permissions"]
                    assert status["status"]["streaming"] and not status["status"]["files_room"]
                    assert not policy["file_send"] and not policy["file_receive"]
                    policy.update(file_send=True, file_receive=True)
                    api(f"clients/{fingerprint}", "PUT", policy)
                    assert not api("status")["status"]["files_room"], "Grant opened before a pinned reconnect"
                    containers("granted")
                if "files-setup" in markers:
                    status = files()
                    assert status["room"] and status["send_allowed"] and status["receive_allowed"]
                    active_room = status["room"]
                    if args.mode != "cancel":
                        files("offer", room=active_room, path=str(offer))
                        offered = True
                    containers("setup")
                    setup = True
                if setup and not (complete or revoked or cancelled):
                    status = files()
                    if status["room"]:
                        assert status["room"] == active_room, "File operation restarted the stream"
                    incoming, outgoing = status["incoming"], status["outgoing"]
                    if args.mode == "revoke" and outgoing and outgoing["phase"] == "Ready" and outgoing["done"] > 0:
                        policy["file_send"] = False
                        api(f"clients/{fingerprint}", "PUT", policy)
                        next_status = files()
                        assert next_status["room"] == active_room and not next_status["send_allowed"]
                        assert next_status["receive_allowed"] and next_status["outgoing"] is None
                        revoked = True
                    if args.mode == "cancel" and incoming and incoming["phase"] == {"Failed": "Cancelled"}:
                        cancelled = True
                    if args.mode == "roundtrip":
                        if not approved and incoming and incoming["phase"] == "Pending":
                            files("approve", room=active_room, id=incoming["id"], directory=str(output), name="upload")
                            approved = True
                        complete = bool(incoming and outgoing and incoming["phase"] == outgoing["phase"] == "Complete")
                time.sleep(.15)

            if test.returncode:
                raise RuntimeError(f"XCTest failed, see {scratch / 'xcode.log'}")
            assert paired and setup
            host_log = (scratch / "kde.log").read_text()
            assert len(re.findall(r"^.*streetlight_host::server: streaming .* H264 ", host_log, re.M)) == 2, (
                "Expected only the initial stream and the pinned reconnect"
            )
            if args.mode == "roundtrip":
                assert approved and offered and complete, "Did not observe both transfer completions"
                upload = output / "upload"
                assert (upload / "nested/empty").is_dir()
                assert (upload / "nested/viewer.bin").read_bytes() == bytes(range(255, -1, -1)) * 588
                assert (upload / "notes.txt").read_text() == "Viewer sibling\n"
                assert containers("verify").strip() == hashlib.sha256(payload).hexdigest()
            else:
                assert not list(output.iterdir()), "Host published an unapproved item"
                assert revoked if args.mode == "revoke" else cancelled
                containers("no-copy")
            print(f"Verified KDE {args.mode} with the iOS simulator.")
        finally:
            if test and test.poll() is None:
                test.terminate()
            if host.poll() is None:
                os.killpg(host.pid, signal.SIGTERM)
                host.wait(timeout=10)
            if token_file is not None:
                token_file.unlink(missing_ok=True)
            containers("clear")


if __name__ == "__main__":
    run()
