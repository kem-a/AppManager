#!/usr/bin/env python3
"""Opt-in real Gapless startup/playback checks, using private data and a private bus."""
import configparser
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import time
import wave

binary = Path(sys.argv[1]).resolve()
image = Path(sys.argv[2]).resolve()
root = Path(sys.argv[3]).resolve()
diagnose = "--diagnose" in sys.argv[4:]
if not str(root).startswith("/tmp/") or root.exists():
    raise SystemExit("Use a new output directory under /tmp")
root.mkdir(mode=0o700)
env = os.environ.copy()
env["PATH"] = str(binary.parent.parent) + ":" + env["PATH"]
env["GIO_USE_VFS"] = "local"
for key in ("HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME"):
    path = root / key
    path.mkdir(mode=0o700)
    env[key] = str(path)
for key in ("APPDIR", "APPIMAGE", "WAYLAND_DISPLAY", "GTK_THEME", "QT_QPA_PLATFORMTHEME"):
    env.pop(key, None)
music = root / "music"
music.mkdir()
track = music / "fixture.wav"
with wave.open(str(track), "wb") as stream:
    stream.setnchannels(1)
    stream.setsampwidth(2)
    stream.setframerate(44100)
    stream.writeframes(b"\0\0" * 44100 * 5)
(Path(env["XDG_CONFIG_HOME"]) / "user-dirs.dirs").write_text(f'XDG_MUSIC_DIR="{music}"\n')
manifest_dir = Path(env["XDG_DATA_HOME"]) / "app-manager" / "sandbox"
manifest_dir.mkdir(parents=True)
proxy_wrapper = root / "proxy-log.py"
proxy_wrapper.write_text("""#!/usr/bin/python3
import os,sys
args=sys.argv[1:]
expanded=[]
for arg in args:
    if arg.startswith('--args='):
        fd=int(arg.split('=',1)[1]); data=b''
        while True:
            part=os.read(fd,65536)
            if not part: break
            data+=part
        expanded.extend(item.decode() for item in data.split(b'\\0') if item)
    else: expanded.append(arg)
logged=[]
for arg in expanded:
    logged.append(arg)
    if arg=='--filter': logged.append('--log')
os.execv('/usr/bin/xdg-dbus-proxy',['xdg-dbus-proxy',*logged])
""")
proxy_wrapper.chmod(0o755)
env["APP_MANAGER_DBUS_PROXY_PATH"] = str(proxy_wrapper)
display = ":" + str(250 + os.getpid() % 1000)
env["DISPLAY"] = display
env.pop("XAUTHORITY", None)
xvfb_command = (["Xvfb"] if shutil.which("Xvfb") else ["toolbox", "run", "-c", "fedora-toolbox-44", "Xvfb"])
xvfb = subprocess.Popen([*xvfb_command, display, "-screen", "0", "1024x768x24", "-ac"], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
daemon = subprocess.Popen(["dbus-daemon", "--session", "--nofork", "--print-address=1"], env=env, stdout=subprocess.PIPE, text=True)
env["DBUS_SESSION_BUS_ADDRESS"] = daemon.stdout.readline().strip()
results = []
try:
    for _ in range(100):
        if Path("/tmp/.X11-unix/X" + display[1:]).exists(): break
        assert xvfb.poll() is None, xvfb.stderr.read().decode()
        time.sleep(0.1)
    else: raise AssertionError("Xvfb did not become ready")
    for name in ("base", "media", "tray", "both", "standard"):
        record_id = "gapless-test-" + str(os.getpid()) + "-" + name
        config = configparser.ConfigParser(interpolation=None)
        config["Sandbox"] = {"version": "4", "app-id": "io.appmanager.sandboxed.GaplessTest",
            "profile": "custom", "appimage": str(image), "home": str(root / (name + "-home")),
            "own-names": "com.github.neithern.g4music;",
            "imported-policy": "false", "env": "GST_DEBUG=2;"}
        config["Permissions"] = {"display": "x11", "network": "true", "audio": "true", "gpu": "true",
            "x11": "true", "notifications": "true" if name == "standard" else "false",
            "media-controls": "true" if name in ("media", "both", "standard") else "false",
            "media-names": "org.mpris.MediaPlayer2.Gapless;org.mpris.MediaPlayer2.com.github.neithern.g4music;org.mpris.MediaPlayer2.g4music;",
            "tray": "true" if name in ("tray", "both", "standard") else "false",
            "accessibility": "false", "session-bus-access": "legacy"}
        config["Filesystem"] = {"xdg-dirs": "music:ro;"}
        with (manifest_dir / (record_id + ".sandbox")).open("w") as stream: config.write(stream)
        log = root / (name + ".log")
        with log.open("w") as stream:
            process = subprocess.Popen([str(binary), "sandbox-run", "--id=" + record_id,
                "--target=" + str(image), "--", str(track)], env=env, stdout=stream, stderr=subprocess.STDOUT,
                start_new_session=True)
            time.sleep(3)
            status = process.poll()
            item = {"case": name, "running": status is None, "exit": status, "log": str(log)}
            if status is None:
                for media_name in ("org.mpris.MediaPlayer2.Gapless", "org.mpris.MediaPlayer2.G4Music"):
                    reply = subprocess.run(["gdbus", "call", "--address", env["DBUS_SESSION_BUS_ADDRESS"],
                        "--dest", media_name, "--object-path", "/org/mpris/MediaPlayer2", "--method",
                        "org.mpris.MediaPlayer2.Player.Play"], env=env, capture_output=True, text=True, timeout=5)
                    if reply.returncode == 0:
                        item["media_name"] = media_name
                        time.sleep(1)
                        break
                os.killpg(process.pid, signal.SIGTERM)
                process.wait(timeout=10)
        text = log.read_text()
        item["registration_failed"] = "Failed to register" in text
        item["player_errors"] = [line for line in text.splitlines() if "Player error:" in line]
        results.append(item)
        print(json.dumps(item), flush=True)
    (root / "results.json").write_text(json.dumps(results, indent=2))
    if not diagnose:
        assert all(item["running"] and not item["registration_failed"] and not item["player_errors"] for item in results), results
finally:
    daemon.terminate()
    daemon.wait(timeout=5)
    xvfb.terminate()
    xvfb.wait(timeout=5)
