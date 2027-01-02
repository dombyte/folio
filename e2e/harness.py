# SPDX-FileCopyrightText: 2026 dombyte
# SPDX-License-Identifier: Apache-2.0

"""Drives the real Folio binary through Slint's MCP server, headless (Linux only, standard library only).

File dialogs: with no session bus, rfd falls back to `zenity`; a stand-in prints the answers the test queued.
`xdg-open` is a stand-in too, so nothing opens on the desktop.
"""

import base64
import json
import os
import signal
import socket
import subprocess
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = ROOT / "target" / "e2e"

ZENITY = """#!/bin/sh
q="$E2E_DIR/answers"
[ -s "$q" ] || exit 1
head -n 1 "$q"
sed -i 1d "$q"
"""
XDG_OPEN = """#!/bin/sh
echo "$1" >> "$E2E_DIR/opened"
"""


def build(**extra):
    env = dict(os.environ, SLINT_EMIT_DEBUG_INFO="1", CARGO_TARGET_DIR=str(TARGET), **extra)
    subprocess.run(["cargo", "build", "-q", "-p", "folio", "--features", "slint/mcp"], cwd=ROOT, env=env, check=True)


class App:
    def __init__(self, workdir: Path):
        self.dir = workdir
        self.process = None
        bin_dir = workdir / "bin"
        bin_dir.mkdir(exist_ok=True)
        for name, script in (("zenity", ZENITY), ("xdg-open", XDG_OPEN)):
            (bin_dir / name).write_text(script)
            (bin_dir / name).chmod(0o755)

    # --- process -----------------------------------------------------------------------------------

    def start(self):
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        self.url = f"http://127.0.0.1:{port}/mcp"
        env = {k: v for k, v in os.environ.items() if k not in ("DISPLAY", "WAYLAND_DISPLAY", "LANGUAGE")}
        env.update(
            SLINT_BACKEND="headless",
            SLINT_MCP_PORT=str(port),
            HOME=str(self.dir),
            FOLIO_CONFIG=str(self.dir / "config"),
            XDG_DATA_HOME=str(self.dir / "data"),
            XDG_RUNTIME_DIR=str(self.dir),
            TMPDIR=str(self.dir),  # the viewer's temp folder too
            DBUS_SESSION_BUS_ADDRESS="unix:path=/nonexistent",
            PATH=f"{self.dir / 'bin'}:{env['PATH']}",
            E2E_DIR=str(self.dir),
            LANG="en_US.UTF-8",
            LC_ALL="en_US.UTF-8",
        )
        self.log = open(self.dir / "app.log", "a")
        self.process = subprocess.Popen([TARGET / "debug" / "folio"], env=env, stdout=self.log, stderr=self.log)
        self._until("the MCP server", self._connect)
        self.window = self._until("a window", lambda: self.call("list_windows").get("windowHandles"))[0]

    def stop(self):
        if self.process and self.process.poll() is None:
            self.process.send_signal(signal.SIGTERM)
            self.process.wait(timeout=10)
        self.process = None

    def _connect(self):
        try:
            return self.rpc("initialize", {})
        except OSError:
            assert self.process.poll() is None, f"the app exited; see {self.dir / 'app.log'}"
            return None

    # --- protocol ----------------------------------------------------------------------------------

    def rpc(self, method, params):
        body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
        request = urllib.request.Request(self.url, body, {"Content-Type": "application/json"})
        with urllib.request.urlopen(request, timeout=30) as response:
            return json.load(response)["result"]

    def call(self, tool, **arguments):
        result = self.rpc("tools/call", {"name": tool, "arguments": arguments})
        text = result["content"][0]
        if result.get("isError"):
            raise RuntimeError(f"{tool}: {text['text']}")
        if text["type"] == "image":
            return base64.b64decode(text["data"])
        return json.loads(text["text"])

    # --- elements ----------------------------------------------------------------------------------

    def find(self, label, role=None):
        root = self.call("get_window_properties", windowHandle=self.window)["rootElementHandle"]
        query = [{"matchDescendants": True}, {"matchElementAccessibleLabel": label}]
        if role:
            query.append({"matchElementAccessibleRole": role})
        found = self.call("query_element_descendants", elementHandle=root, queryStack=query, findAll=True)
        return found.get("elementHandles", [])

    def properties(self, handle):
        return self.call("get_element_properties", elementHandle=handle)

    def shows(self, label):
        return bool(self.find(label))

    def wait(self, label, role=None):
        return self._until(f"{label!r} to show", lambda: self.find(label, role))

    def gone(self, label):
        self._until(f"{label!r} to go", lambda: not self.find(label))

    def until(self, what, done):
        return self._until(what, done)

    def _until(self, what, done, seconds=60):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            value = done()
            if value:
                return value
            time.sleep(0.05)
        if self.process and hasattr(self, "window"):
            (self.dir / "failure.png").write_bytes(self.call("take_screenshot", windowHandle=self.window))
            what += f"\non screen: {self.texts()}"
        raise AssertionError(f"timed out waiting for {what}\nsee {self.dir}")

    # --- input -------------------------------------------------------------------------------------

    def press(self, label, role="Button", last=False):
        """The default action of the first (or last) element with this label: a dialog's button comes last."""
        handles = self.wait(label, role)
        self.call("invoke_accessibility_action", elementHandle=handles[-1 if last else 0], action="Default_")

    def switch(self, label):
        self.press(label, "Switch")

    def fill(self, label, value, last=False):
        def field():
            return [h for h in self.find(label) if "accessibleValue" in self.properties(h)
                    or self.properties(h).get("accessibleRole") == "TextInput"]

        handles = self._until(f"the field {label!r}", field)
        self.call("set_element_value", elementHandle=handles[-1 if last else 0], value=value)

    def key(self, *keys):
        """Presses the keys together, the last one while the others are held."""
        for text in keys:
            self.call("dispatch_key_event", windowHandle=self.window, text=text, eventType="Press")
        for text in reversed(keys):
            self.call("dispatch_key_event", windowHandle=self.window, text=text, eventType="Release")

    def scroll_down(self, x=550):
        """The window is 1100 × 760; what is scrolled out of view cannot be found."""
        at = {"x": x, "y": 400}
        self.call("dispatch_pointer_scroll", windowHandle=self.window, position=at, deltaX=0, deltaY=-2000)

    def answer(self, *paths):
        """Queues what the next file dialogs return."""
        with open(self.dir / "answers", "a") as queue:
            queue.writelines(f"{p}\n" for p in paths)

    def menu(self, entry):
        """An entry of the open workspace's menu."""
        button = lambda: next((t for r, t in self.texts() if r == "Button" and t.startswith("Workspace ")), None)
        self.press(self._until("the workspace menu", button))
        self.press(entry)

    def label_starting(self, prefix):
        return self._until(f"a label starting {prefix!r}", lambda: next((t for _, t in self.texts() if t.startswith(prefix)), None))

    def texts(self):
        """Every label on screen, for finding out what a page offers."""
        root = self.call("get_window_properties", windowHandle=self.window)["rootElementHandle"]
        tree = self.call("get_element_tree", elementHandle=root, maxElements=1000)
        return [(e.get("accessibleRole"), e["accessibleLabel"]) for e in tree["elements"] if e.get("accessibleLabel")]
