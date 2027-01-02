#!/usr/bin/env python3
"""Manual seven-artifact workflow. Downloads ~450 MB; requires FUSE and an X server.

Run with an isolated DISPLAY (for example Xvfb); the script starts a private bus.
The development core driver installs verified appimg links into scratch storage.
"""
import configparser
import base64
import json
import os
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request

build = Path(sys.argv[1]).resolve()
output = Path(sys.argv[2]).resolve()
output.mkdir(parents=True, exist_ok=True)
apps = ["org.gnome.Calculator", "com.github.PintaProject.Pinta", "org.librecad.librecad",
        "org.localsend.localsend_app", "com.brave.Browser.Origin", "io.github.htop_dev.htop", "com.github.neithern.g4music"]
if os.environ.get("APP_MANAGER_TEST_APP_IDS"):
    apps = os.environ["APP_MANAGER_TEST_APP_IDS"].split(",")
results = []

with tempfile.TemporaryDirectory(prefix="aw-", dir="/tmp") as scratch:
    root = Path(scratch)
    env = os.environ.copy()
    for key in ["XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR", "XDG_BIN_HOME"]:
        directory = root / key
        directory.mkdir(mode=0o700)
        env[key] = str(directory)
    env["APP_MANAGER_TEST_APPS_DIR"] = str(root / "AppManager-apps")
    env["GSETTINGS_SCHEMA_DIR"] = str(build / "data")
    env["GSETTINGS_BACKEND"] = "memory"
    env["GIO_USE_VFS"] = "local"
    env["APPIMAGE"] = str(build / "src" / "app-manager")
    env["PATH"] = str(build) + ":" + env["PATH"]
    env["APP_MANAGER_DWARFS_DIR"] = str(build)
    env["APP_MANAGER_DWARFS_PATH"] = str(build / "dwarfs")
    env["APP_MANAGER_SQUASHFUSE_PATH"] = str(build / "squashfuse")
    env.pop("APPDIR", None)
    env.pop("WAYLAND_DISPLAY", None)
    env["GDK_BACKEND"] = "x11"
    env["QT_QPA_PLATFORM"] = "xcb"
    env["XDG_SESSION_TYPE"] = "x11"
    music = root / "music"
    music.mkdir()
    (music / "track.txt").write_text("read-only music fixture")
    directories = {"MUSIC": music, "DOWNLOAD": root / "downloads", "DOCUMENTS": root / "documents",
                   "DESKTOP": root / "desktop", "PICTURES": root / "pictures", "VIDEOS": root / "videos"}
    for directory in directories.values():
        directory.mkdir(exist_ok=True)
    (Path(env["XDG_CONFIG_HOME"]) / "user-dirs.dirs").write_text(
        "".join(f'XDG_{name}_DIR="{directory}"\n' for name, directory in directories.items()))
    # Activation services must inherit scratch XDG paths too, rather than the
    # environment of an outer dbus-run-session or the person's desktop bus.
    bus = subprocess.Popen(["dbus-daemon", "--session", "--nofork", "--print-address=1"],
                           env=env, stdout=subprocess.PIPE, text=True)
    env["DBUS_SESSION_BUS_ADDRESS"] = bus.stdout.readline().strip()
    assert env["DBUS_SESSION_BUS_ADDRESS"], "private bus failed to start"
    driver = str(build / "sandbox-workflow-driver")

    def invoke(*args):
        process = subprocess.run([driver, *args], env=env, capture_output=True, text=True, timeout=180)
        assert process.returncode == 0, {"command": args[0], "exit_status": process.returncode, "stderr": process.stderr, "stdout": process.stdout}
        return process

    def launch(record, label, duration=5, extra_args=()):
        log = output / (label + ".log")
        launch_env = dict(env, TERM="xterm")
        with log.open("w") as stream:
            process = subprocess.Popen([str(build / "src" / "app-manager"), "sandbox-run",
                                        "--id=" + record["id"], "--target=" + record["installed_path"],
                                        "--", *extra_args], env=launch_env, stdout=stream, stderr=stream)
            try:
                time.sleep(duration)
                running = process.poll() is None
            finally:
                if process.poll() is None:
                    process.terminate()
                process.wait(timeout=20)
        runtime = Path(env["XDG_RUNTIME_DIR"]) / "app-manager"
        generations = [p for p in (runtime / "m3").glob("*/*") if p.is_dir()]
        assert not generations, generations
        for kind in ["dbusproxy", "wayland"]:
            assert not list((runtime / kind).glob("*")), kind
        return {"running_after_seconds": running, "exit_status": process.returncode, "log": str(log)}

    def probe_policy(record, policy):
        # Replace only the payload command. The production supervisor still mounts
        # this artifact and composes/enforces its installed manifest unchanged.
        audio_path = str(Path(env["XDG_RUNTIME_DIR"]) / "pipewire-0")
        network = socket.socket()
        network.bind(("127.0.0.1", 0))
        network.listen(4)
        audio = socket.socket(socket.AF_UNIX)
        audio.bind(audio_path)
        audio.listen(4)
        code = "import os,socket,json\nresult={}\n"
        code += f"music={str(music)!r}\naudio={audio_path!r}\nport={network.getsockname()[1]}\n"
        code += """try:
    result['music_read'] = open(music+'/track.txt').read() == 'read-only music fixture'
except OSError:
    result['music_read'] = False
for operation in ['create', 'modify', 'delete']:
    try:
        if operation == 'create': open(music+'/created.txt','w').close()
        elif operation == 'modify': open(music+'/track.txt','w').close()
        else: os.unlink(music+'/track.txt')
        result['music_'+operation] = True
    except OSError:
        result['music_'+operation] = False
for name, family, address in [('network',socket.AF_INET,('127.0.0.1',port)),('audio',socket.AF_UNIX,audio)]:
    connection=socket.socket(family)
    connection.settimeout(1)
    try:
        connection.connect(address)
        result[name]=True
    except OSError:
        result[name]=False
    finally:
        connection.close()
result['session_bus'] = 'DBUS_SESSION_BUS_ADDRESS' in os.environ
result['system_bus'] = os.path.exists('/run/dbus/system_bus_socket')
result['raw_audio_device'] = os.path.exists('/dev/snd')
print(json.dumps(result))
"""
        wrapper = root / "policy-bwrap.py"
        real_bwrap = shutil.which("bwrap")
        payload = "import base64;exec(base64.b64decode(" + repr(base64.b64encode(code.encode()).decode()) + "))"
        wrapper.write_text("#!/usr/bin/python3\nimport os,sys\n"
                           f"real={real_bwrap!r}\n"
                           "if sys.argv[1:] == ['--help']: os.execv(real,[real,'--help'])\n"
                           "args=sys.argv[1:]; split=args.index('--')\n"
                           f"os.execv(real,[real,*args[:split],'--','/usr/bin/python3','-c',{payload!r}])\n")
        wrapper.chmod(0o755)
        try:
            probe_env = dict(env, APP_MANAGER_BWRAP_PATH=str(wrapper))
            process = subprocess.run([str(build / "src" / "app-manager"), "sandbox-run",
                                      "--id=" + record["id"], "--target=" + record["installed_path"]],
                                     env=probe_env, capture_output=True, text=True, timeout=20)
            assert process.returncode == 0, process.stderr
            result = json.loads(process.stdout)
            assert result["network"] == (policy["network"] == "full"), result
            assert result["audio"] == (policy["audio"] == "full"), result
            music_rules = [r for r in policy["filesystem"] if r["location"] == "music"]
            assert result["music_read"] == bool(music_rules), result
            if not music_rules or music_rules[0]["access"] == "read-only":
                assert not any(result["music_" + op] for op in ["create", "modify", "delete"]), result
            services = policy.get("desktopServices")
            gui = policy["display"] != "none"

            def service_on(service, baseline_services):
                baseline = gui and service in baseline_services
                if isinstance(services, dict):
                    return services.get(service, baseline)
                if isinstance(services, list):
                    return service in services or baseline
                return baseline

            session = (policy["sessionBus"]["access"] != "none"
                       or any(service_on(s, {"notifications", "media-controls", "system-tray", "accessibility"})
                              for s in ("notifications", "media-controls", "system-tray", "accessibility")))
            system = (policy["systemBus"]["access"] != "none"
                      or any(service_on(s, set()) for s in ("network-information", "location", "bluetooth")))
            assert result["session_bus"] == session and result["system_bus"] == system, result
            if policy["audio"] == "none": assert not result["raw_audio_device"], result
            return result
        finally:
            audio.close()
            network.close()
            Path(audio_path).unlink(missing_ok=True)

    try:
        for app_id in apps:
            print("Testing " + app_id, flush=True)
            item = {"app_id": app_id}
            results.append(item)
            try:
                app = json.load(urllib.request.urlopen("https://xlc-dev.github.io/apphub/api/v1/apps/" + app_id + ".json"))["app"]
                artifact = next(a for a in app["latestRelease"]["artifacts"] if a["architecture"] == "x86_64")
                item["artifact"] = artifact
                uri = "appimg://install?" + urllib.parse.urlencode({k: artifact[k] for k in ["url", "sha256", "size"]})
                installed = invoke("install-link", uri)
                (output / (app_id + "-install.log")).write_text(installed.stderr)
                record = json.loads(installed.stdout)
                item["record"] = record
                assert record["apphub_id"] == app_id and record["sandbox_profile"] == "apphub"
                assert record["sandbox_allow_network"] == (app["sandbox"]["network"] == "full")
                assert record["sandbox_allow_audio"] == (app["sandbox"]["audio"] == "full")
                gui = app["sandbox"]["display"] != "none"
                advertised = app["sandbox"].get("desktopServices")

                def advertised_on(service, baseline_services):
                    baseline = gui and service in baseline_services
                    if isinstance(advertised, dict):
                        return advertised.get(service, baseline)
                    if isinstance(advertised, list):
                        return service in advertised or baseline
                    return baseline

                for service, field in [("notifications", "sandbox_allow_notifications"),
                                       ("media-controls", "sandbox_allow_media_controls"),
                                       ("system-tray", "sandbox_allow_tray"),
                                       ("accessibility", "sandbox_allow_accessibility"),
                                       ("network-information", "sandbox_allow_network_info")]:
                    baseline = {"notifications", "media-controls", "system-tray", "accessibility"}
                    assert record[field] == advertised_on(service, baseline), (service, record)
                item["advertised_policy"] = app["sandbox"]
                manifest_path = Path(env["XDG_DATA_HOME"]) / "app-manager" / "sandbox" / (record["id"] + ".sandbox")
                manifest = configparser.ConfigParser(interpolation=None)
                manifest.read(manifest_path)
                item["own_names"] = manifest["Sandbox"].get("own-names", "")
                assert "sandbox-run" in Path(record["desktop_file"]).read_text()
                assert "sandbox-run" in Path(record["bin_symlink"]).read_text()
                item["enforcement_probe"] = probe_policy(record, app["sandbox"])
                launch_args = ("--ozone-platform=x11",) if app_id == "com.brave.Browser.Origin" else ()
                item["launch"] = launch(record, app_id, extra_args=launch_args)
                if app_id == "com.github.PintaProject.Pinta":
                    assert item["own_names"] != "", "automatic identity must be present"
                    assert app_id in item["own_names"]
                    item["bus_none_enforced"] = True
                    continue
                if app_id == "org.localsend.localsend_app":
                    cycled = invoke("cycle", record["id"])
                    record = json.loads(cycled.stdout)
                    item["upgraded_record"] = record
                    item["network_info_on"] = launch(record, "localsend-network-info")
                    assert "Unhandled Exception" not in Path(item["network_info_on"]["log"]).read_text()
                    manifest.read(manifest_path)
                    manifest["Permissions"]["full-session-bus"] = "true"
                    with manifest_path.open("w") as stream:
                        manifest.write(stream)
                    item["full_session_network_info"] = launch(record, "localsend-full-session-info")
                    assert "Unhandled Exception" not in Path(item["full_session_network_info"]["log"]).read_text()
                    theme = env.get("APP_MANAGER_TEST_THEME_DIR")
                    if theme:
                        theme = str(Path(theme).resolve(strict=True))
                        manifest["Permissions"]["full-session-bus"] = "false"
                        manifest["Filesystem"]["extra"] = theme + ":rw;"
                        with manifest_path.open("w") as stream:
                            manifest.write(stream)
                        item["theme_grant"] = launch(record, "localsend-theme-grant")
                        assert "Failed to import" not in Path(item["theme_grant"]["log"]).read_text()
                        item["theme_directory"] = theme
                if app_id == "com.brave.Browser.Origin":
                    cache = Path(env["XDG_CACHE_HOME"]) / "app-manager" / "sandbox" / record["sandbox_app_id"]
                    assert (cache / ".disable-namespaces-check").is_file()
                    shutil.rmtree(cache)
                    item["cache_recreation"] = launch(record, "brave-cache-recreated", extra_args=launch_args)
                    assert (cache / ".disable-namespaces-check").is_file()
                if app_id == "io.github.htop_dev.htop":
                    plain_env = dict(env, HOME=str(root / "htop-home"), TERM="xterm")
                    Path(plain_env["HOME"]).mkdir()
                    plain = subprocess.run([record["installed_path"]], env=plain_env,
                                           capture_output=True, text=True, timeout=10)
                    (output / "htop-unsandboxed.log").write_text(plain.stdout + plain.stderr)
                    item["unsandboxed_exit_status"] = plain.returncode
            except Exception as error:
                item["error"] = repr(error)
                print("  " + repr(error), flush=True)
    finally:
        try:
            cleanup = invoke("uninstall-all")
            (output / "uninstall.log").write_text(cleanup.stdout + cleanup.stderr)
            assert not list((Path(env["XDG_DATA_HOME"]) / "app-manager" / "sandbox").glob("*.sandbox"))
            assert not list(Path(env["XDG_BIN_HOME"]).iterdir())
            (output / "results.json").write_text(json.dumps(results, indent=2))
            assert not list((Path(env["APP_MANAGER_TEST_APPS_DIR"])).glob("*.sandbox"))
        finally:
            bus.terminate()
            bus.wait(timeout=10)
print("Results and logs: " + str(output))
