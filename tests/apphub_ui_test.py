#!/usr/bin/env python3
"""Exercise settings/dialog widgets on a private Broadway display and session bus."""
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time

daemon = shutil.which("gtk4-broadwayd")
bus = shutil.which("dbus-run-session")
if not daemon or not bus:
    print("SKIP: GTK Broadway or dbus-run-session unavailable")
    sys.exit(77)

with tempfile.TemporaryDirectory(prefix="apphub-ui-") as scratch:
    env = os.environ.copy()
    for key in ("XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"):
        directory = Path(scratch) / key
        directory.mkdir(mode=0o700)
        env[key] = str(directory)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    env.update(GDK_BACKEND="broadway", BROADWAY_DISPLAY=":0", GTK_A11Y="none",
               GIO_USE_VFS="local", GTK_USE_PORTAL="0", GSK_RENDERER="cairo",
               GSETTINGS_BACKEND="memory", GSETTINGS_SCHEMA_DIR=str(Path(sys.argv[2]).resolve()))
    # No service directories: avoid activating keyrings, portals, or FUSE mounts.
    config = Path(scratch) / "bus.conf"
    config.write_text('''<busconfig>
      <type>session</type><listen>unix:tmpdir=/tmp</listen><auth>EXTERNAL</auth>
      <policy context="default"><allow send_destination="*"/>
      <allow receive_sender="*"/><allow own="*"/></policy>
    </busconfig>''')
    server = subprocess.Popen([daemon, "--address=127.0.0.1", f"--port={port}", ":0"], env=env,
                              stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    try:
        for _ in range(100):
            if server.poll() is not None:
                raise RuntimeError(server.stderr.read().decode())
            if (Path(env["XDG_RUNTIME_DIR"]) / "broadway1.socket").exists():
                break
            time.sleep(0.02)
        result = subprocess.run([bus, f"--config-file={config}", "--", str(Path(sys.argv[1]).resolve())], env=env, timeout=20)
        sys.exit(result.returncode)
    finally:
        server.terminate()
        server.wait(timeout=5)
