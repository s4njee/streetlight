"""Shared XCTest marker protocol for the isolated lifecycle labs."""

CHECKPOINTS = ("pending", "cancelled", "viewing", "backgrounded", "foregrounded",
               "stop", "reopen", "idle", "ended")
MAC_MARKERS = r"""
from pathlib import Path
import json, subprocess, sys
sim, action = sys.argv[1:]
result = subprocess.run(["xcrun", "simctl", "get_app_container", sim,
                         "dev.streetlight.StreetlightUITests.xctrunner", "data"],
                        capture_output=True, text=True)
if result.returncode:
    print("{}")
    sys.exit(0)
root = Path(result.stdout.strip()) / "tmp"
prefix = "streetlight-lifecycle-"
approve = root / "streetlight-approve"
if action == "clear":
    approve.unlink(missing_ok=True)
    for file in root.glob(prefix + "*"):
        file.unlink()
elif action == "poll":
    print(json.dumps({
        "pin": approve.read_text().strip() if approve.exists() else "",
        "markers": sorted(f.name.removeprefix(prefix) for f in root.glob(prefix + "*")
                          if f.name != prefix + "ready"),
    }))
elif action == "submit":
    approve.unlink()
else:
    (root / (prefix + action)).unlink()
    (root / (prefix + "ready")).touch()
"""

