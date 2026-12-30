#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 dombyte
# SPDX-License-Identifier: Apache-2.0

"""The real app updates itself from a local server: `make e2e-update`. Linux only, no window.

With SHOW=1 (`--show`) it opens a window instead and serves the update until you close it, to click through.

Builds Folio twice, as 0.3.0 and 0.4.0, signs the list with a throwaway key through the release script, and has the
old one update itself. A plain binary stands in for the AppImage, so the packaging is not tested.
Needs Python 3, jq, strip and minisign on the PATH.
"""

import http.server
import os
import re
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

sys.dont_write_bytecode = True
import harness  # noqa: E402

missing = [tool for tool in ("minisign", "jq", "strip") if not shutil.which(tool)]
if missing:
    sys.exit(f"install first: {', '.join(missing)}")

R = harness.ROOT / "target" / "e2e" / "update"
NAME = "Folio-0.4.0-x86_64.AppImage"
MODE = {"asset": "good"}


def step(text):
    print(f"- {text}", flush=True)


class Server(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        name = self.path.lstrip("/")
        body = (R / "serve" / name).read_bytes()
        if name == NAME and MODE["asset"] == "corrupt":
            body = body[:-1] + bytes([body[-1] ^ 1])
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        try:
            for at in range(0, len(body), 1 << 20):
                self.wfile.write(body[at : at + (1 << 20)])
                if name == NAME and MODE["asset"] != "good":
                    time.sleep(0.5 if MODE["asset"] == "slow" else 0.12)
        except OSError:  # the download was cancelled
            pass


with socket.socket() as s:
    s.bind(("127.0.0.1", 0))
    PORT = s.getsockname()[1]
ADDRESS = f"http://127.0.0.1:{PORT}"

shutil.rmtree(R, ignore_errors=True)
serve = R / "serve"
for folder in (serve, R / "target/debug", R / "root/packaging/notes", R / "root/crates/online"):
    folder.mkdir(parents=True)

step("a throwaway key, and two builds that trust it")
key = R / "test.key"
subprocess.run(["minisign", "-G", "-s", key, "-p", R / "test.pub"], input=b"pw\npw\n", check=True, capture_output=True)
public = (R / "test.pub").read_text().split()[-1]
for version, name in (("0.4.0", "new"), ("0.3.0", "old")):
    harness.build(FOLIO_VERSION=version, FOLIO_UPDATE_FEED=f"{ADDRESS}/latest.json", FOLIO_UPDATE_KEY=public)
    # Stripped: a debug build is larger than any download Folio accepts.
    subprocess.run(["strip", "-o", R / name, harness.TARGET / "debug/folio"], check=True)

step("the list, made and signed by the release script")
shutil.copy(harness.ROOT / "packaging/update-list.sh", R / "root/packaging")
(R / "root/crates/online/update-keys.txt").write_text(public + "\n")
(R / "root/packaging/notes/0.4.0.en.txt").write_text("• A made-up release\n")
shutil.copy(R / "new", serve / NAME)
for other in ("Folio-0.4.0-aarch64.AppImage", "folio_0.4.0_x64-setup.exe", "folio_0.4.0_arm64-setup.exe",
              "Folio-0.4.0-macos-universal.app.tar.gz", "Folio-0.4.0-macos-universal.dmg"):
    (serve / other).write_text("x")
subprocess.run(
    [R / "root/packaging/update-list.sh", "0.4.0", serve, ADDRESS],
    env=dict(os.environ, MINISIGN_KEY=key.read_text(), MINISIGN_PASSWORD="pw"),
    check=True, capture_output=True,
)
signed = (serve / "latest.json").read_bytes()
httpd = http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Server)
threading.Thread(target=httpd.serve_forever, daemon=True).start()

# "Installed" as an AppImage: what runs is the file the update replaces.
harness.TARGET = R / "target"
image = R / "target/debug/folio"
shutil.copy(R / "old", image)
os.environ.update(APPIMAGE=str(image), APPDIR=str(R / "target"))
work = Path(tempfile.mkdtemp(dir=R, prefix="run-"))
app = harness.App(work)


def leftovers():
    return [p.name for p in image.parent.iterdir() if p.name.startswith(".folio-update")]


def unchanged():
    assert image.read_bytes() == (R / "old").read_bytes(), "the installed app changed"
    app.until("no temporary files", lambda: not leftovers())


def settings():
    app.press("Settings")
    if not app.find("Check now"):
        app.press("About Folio")


def create_workspace():
    app.press("Create new workspace")
    app.answer(work)
    app.press("Folder")
    app.wait(str(work))
    app.fill("Workspace name", "Home")
    app.press("Create")
    app.press("Accounts")
    app.press("Add account")
    app.fill("Name", "Giro")
    app.fill("Opening balance", "100")
    app.key("\n")
    app.gone("Opening balance")
    return work / "Home"


def show():
    """A window on the desktop, with a workspace made beforehand (the real app would need a file dialog)."""
    serve.joinpath("latest.json").write_bytes(signed)
    app.start()
    app.press("Not now")
    app.press("Don’t check")
    create_workspace()
    app.press("Close workspace")
    app.wait("Open a workspace")
    app.stop()
    # Forget the answers, so that the window asks again.
    prefs = next(p for p in (work / "config").rglob("*") if p.is_file() and "update_check" in p.read_text(errors="ignore"))
    prefs.write_text(re.sub(r'("update_(check|tried|checked)"\s*:\s*)\d+', r"\g<1>0", prefs.read_text()))
    prefs.write_text(prefs.read_text().replace('"menu_asked": true', '"menu_asked": false'))
    MODE["asset"] = "watched"  # about half a minute, to see the progress
    env = {k: v for k, v in os.environ.items() if k != "SLINT_BACKEND"}
    env.update(HOME=str(work), FOLIO_CONFIG=str(work / "config"), XDG_DATA_HOME=str(work / "data"), TMPDIR=str(work))
    subprocess.Popen([image], env=env)
    step("window open; open the workspace Home. Close Folio to end.")
    quiet = 0
    while quiet < 5:  # the old copy, then the new one
        time.sleep(1)
        quiet = 0 if subprocess.run(["pgrep", "-f", str(image)], capture_output=True).returncode == 0 else quiet + 1
    step("closed; installed: " + ("0.4.0" if image.read_bytes() == (R / "new").read_bytes() else "0.3.0"))


if "--show" in sys.argv:
    try:
        show()
    finally:
        subprocess.run(["pkill", "-f", str(image)])
        httpd.shutdown()
    sys.exit()

try:
    step("first start asks before it looks")
    serve.joinpath("latest.json").write_bytes(signed.replace(b"0.4.0", b"9.0.0"))
    app.start()
    app.wait("Add Folio to your app menu?")
    assert not app.find("Should Folio check for updates?"), "one question at a time"
    app.press("Add to app menu")
    app.until("the menu copy", lambda: (work / "data/folio/Folio.AppImage").exists())
    app.wait("Should Folio check for updates?")
    app.press("Check once a day")
    workspace = create_workspace()

    step("a changed list is refused")
    settings()
    app.press("Check now")
    app.wait("Could not check")
    assert not app.find("Folio 9.0.0 is available")
    app.wait("Open download page")

    step("a changed download is refused")
    serve.joinpath("latest.json").write_bytes(signed)
    app.press("Check now")
    app.wait("Folio 0.4.0 is available")
    MODE["asset"] = "corrupt"
    app.press("Update…")
    app.press("Download")
    app.wait("Update not installed")
    unchanged()
    app.press("Close", last=True)

    step("a cancelled download leaves nothing")
    MODE["asset"] = "slow"
    app.press("Update…")
    app.press("Download")
    app.wait("Downloading Folio 0.4.0")
    received = lambda: next((t for _, t in app.texts() if re.fullmatch(r"[\d.]+ \S+ of [\d.]+ \S+", t)), None)
    first = app.until("the received size", received)
    app.until("the received size to grow", lambda: received() not in (None, first))
    app.press("Cancel", last=True)
    app.gone("Downloading Folio 0.4.0")
    unchanged()

    step("download, install, restart")
    MODE["asset"] = "good"
    old = app.process
    app.press("Update…")
    app.press("Download")
    app.wait("Restart now")
    app.press("Later")
    app.wait("Folio 0.4.0 is ready to install")
    assert image.read_bytes() == (R / "old").read_bytes(), "installed without being told to"
    app.press("Restart now")
    app.wait("Installing Folio 0.4.0")
    old.wait(timeout=60)
    assert old.returncode == 0, old.returncode
    assert image.read_bytes() == (R / "new").read_bytes(), "the new version is not in place"
    assert not leftovers(), leftovers()
    assert (work / "data/folio/Folio.AppImage").read_bytes() == (R / "new").read_bytes(), "the menu starts the old one"

    def restarted():
        try:
            app.rpc("initialize", {})
            return app.call("list_windows").get("windowHandles")
        except OSError:
            return None

    app.window = app.until("the new version to start by itself", restarted)[0]
    assert not app.find("The update didn’t finish")

    step("the data is all there")
    with sqlite3.connect(f"file:{workspace / 'folio.db'}?mode=ro", uri=True) as db:
        assert db.execute("PRAGMA quick_check").fetchone() == ("ok",)
        assert db.execute("SELECT count(*) FROM account").fetchone() == (1,)
    assert list((workspace / "versions").glob("*.db")), "closed for the update without its version"
    subprocess.run(["pkill", "-f", str(image)])
    time.sleep(2)

    step("an install that did not take is said once")
    prefs = next(p for p in (work / "config").rglob("*") if p.is_file() and "update_to" in p.read_text(errors="ignore"))
    prefs.write_text(re.sub(r'("update_to"\s*[:=]\s*)"[^"]*"', r'\1"9.0.0"', prefs.read_text()))
    app.start()
    app.wait("The update didn’t finish")
    print("PASSED")
finally:
    subprocess.run(["pkill", "-f", str(image)])
    httpd.shutdown()
