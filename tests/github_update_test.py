#!/usr/bin/env python3
"""Exercise real libsoup requests through a local TLS proxy, without GitHub credentials."""

import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import platform
import re
import shlex
import shutil
import ssl
import subprocess
import sys
import tempfile
import threading
import unittest
from urllib.parse import unquote, urlsplit


DRIVER = str(Path(sys.argv.pop(1)).resolve())
API = "https://api.github.com/repos/owner/private"
NAME = f"PrivateTest-2.0-{platform.machine()}.AppImage"
ANYLINUX_NAME = f"PrivateTest-2.0-anylinux-{platform.machine()}.AppImage"
INFO = f"gh-releases-zsync|owner|private|latest|PrivateTest-*.AppImage.zsync"
SIGNED_PATH = "/artifact?signature=a%2Fb%2B%3D&expiry=123"
MKSQUASHFS = shlex.split(os.environ.get("APP_MANAGER_TEST_MKSQUASHFS", "mksquashfs"))
NEEDS_SQUASHFS = unittest.skipUnless(shutil.which(MKSQUASHFS[0]) and shutil.which("unsquashfs"),
                                     "Needs squashfs tools")
DIRECT_URL = "https://downloads.example.test/PrivateTest.AppImage"
PAYLOAD_OFFSET = 192


class Handler(BaseHTTPRequestHandler):
    def finish(self):
        try:
            super().finish()
        finally:
            self.connection.close()

    def log_message(self, *args):
        pass

    def do_CONNECT(self):
        self.send_response(200)
        self.end_headers()
        self.connection = self.server.tls.wrap_socket(self.connection, server_side=True)
        self.rfile = self.connection.makefile("rb")
        self.wfile = self.connection.makefile("wb")
        self.handle_one_request()

    def reply(self, status, body=b"", **headers):
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        for key, value in headers.items():
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(body)
        self.wfile.flush()

    def do_GET(self):
        host = self.headers.get("Host")
        self.server.requests.append((host, self.path, dict(self.headers)))
        path = urlsplit(self.path).path
        if host == "api.github.com":
            if self.server.api_status != 200:
                self.reply(self.server.api_status, b"{}", **self.server.error_headers)
            elif path.endswith(("/tags/latest-pre", "/tags/latest-all")):
                self.reply(404, b"{}")
            elif path in ("/repos/owner/private", "/repos/owner/public"):
                self.reply(200, json.dumps({"private": path.endswith("/private")}).encode())
            elif "/releases/assets/" in path:
                if self.server.asset_status != 200:
                    self.reply(self.server.asset_status)
                elif self.server.redirect:
                    self.reply(302, Location="https://downloads.example.test" + SIGNED_PATH)
                else:
                    self.reply(200, self.server.payload)
            else:
                tag = unquote(path.split("/tags/")[1]) if "/tags/" in path else "v2.0"
                names = [NAME, NAME + ".zsync", "Other.AppImage"]
                if self.server.omit_standard:
                    names = ["Other.AppImage"]
                if self.server.include_anylinux:
                    # The real Bilance release lists AnyLinux before standard.
                    names = [ANYLINUX_NAME, ANYLINUX_NAME + ".zsync", *names]
                release = {"tag_name": tag, "prerelease": False, "draft": False, "assets": [
                    {"name": name, "url": API + f"/releases/assets/{index}",
                     "browser_download_url": f"https://github.com/owner/private/releases/download/{tag}/{name}"}
                    for index, name in enumerate(names, 42)
                ]}
                if self.server.invalid_asset_url:
                    release["assets"][0]["url"] = "https://evil.github.com/steal"
                body = release if "/tags/" in path or path.endswith("/latest") else [release]
                if isinstance(body, list) and self.server.prerelease_first:
                    body.insert(0, dict(release, tag_name="v3.0-rc1", prerelease=True))
                if isinstance(body, list) and self.server.releases:
                    body = [dict(release, tag_name=name, prerelease=prerelease, assets=[
                        dict(asset, browser_download_url=asset["browser_download_url"].replace(tag, name))
                        for asset in release["assets"]]) for name, prerelease in self.server.releases]
                self.reply(200, json.dumps(body).encode())
        elif "Range" in self.headers and not self.server.ranges:
            # Ignore Range with a huge body; count what the client reads.
            self.send_response(200)
            self.send_header("Content-Length", str(1 << 30))
            self.end_headers()
            try:
                while self.server.sent < 1 << 30:
                    self.wfile.write(bytes(1 << 16))
                    self.server.sent += 1 << 16
            except OSError:
                pass
        elif match := re.fullmatch(r"bytes=(\d+)-(\d+)", self.headers.get("Range", "")):
            first, last = int(match[1]), int(match[2])
            self.reply(206, self.server.payload[first:last + 1],
                       **{"Content-Range": f"bytes {first}-{last}/{len(self.server.payload)}"})
        else:
            self.reply(200, self.server.payload)

    def do_HEAD(self):
        self.server.requests.append((self.headers.get("Host"), self.path, dict(self.headers)))
        self.send_response(200)
        self.send_header("Content-Length", str(len(self.server.payload)))
        self.send_header("Last-Modified", self.server.last_modified)
        self.end_headers()


@unittest.skipUnless(shutil.which("openssl"), "Needs openssl for the local TLS fixture")
class GithubUpdateTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.scratch = tempfile.TemporaryDirectory(prefix="appmanager-github-",
            dir="/tmp/opencode" if Path("/tmp/opencode").is_dir() else None)
        cls.addClassCleanup(cls.scratch.cleanup)
        cls.root = Path(cls.scratch.name)
        cert, key = cls.root / "cert.pem", cls.root / "key.pem"
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                        "-keyout", str(key), "-out", str(cert), "-subj", "/CN=api.github.com",
                        "-addext", "subjectAltName=DNS:api.github.com,DNS:github.com,"
                        "DNS:downloads.example.test,DNS:evil.github.com"],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        cls.cert = cert
        cls.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        cls.server.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        cls.server.tls.load_cert_chain(cert, key)
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()
        cls.addClassCleanup(cls.server.server_close)
        cls.addClassCleanup(cls.thread.join)
        cls.addClassCleanup(cls.server.shutdown)

    def setUp(self):
        self.server.requests = []
        self.server.api_status = self.server.asset_status = 200
        self.server.error_headers = {}
        self.server.redirect = True
        self.server.invalid_asset_url = False
        self.server.prerelease_first = False
        self.server.releases = []
        self.server.include_anylinux = False
        self.server.omit_standard = False
        self.server.payload = b"mock-appimage\n"
        self.server.ranges = True
        self.server.sent = 0
        self.server.last_modified = "Tue, 24 Nov 2026 00:00:00 GMT"
        self.home = Path(tempfile.mkdtemp(dir=self.root))
        self.env = os.environ.copy()
        for key in ("APPDIR", "APPIMAGE", "GITHUB_TOKEN", "GH_TOKEN"):
            self.env.pop(key, None)
        self.env.update(HOME=str(self.home), XDG_CONFIG_HOME=str(self.home / "config"),
                        XDG_DATA_HOME=str(self.home / "data"), XDG_CACHE_HOME=str(self.home / "cache"),
                        XDG_BIN_HOME=str(self.home / "bin"), TMPDIR=str(self.home),
                        DBUS_SESSION_BUS_ADDRESS="disabled:", GITHUB_TOKEN="fake-test-token")

    def run_driver(self, mode="download", info="https://github.com/owner/private", ok=True, extra=()):
        proxy = f"http://127.0.0.1:{self.server.server_port}"
        result = subprocess.run([DRIVER, proxy, str(self.cert), mode, info, *extra], env=self.env,
                                text=True, capture_output=True, timeout=30)
        self.assertEqual(result.returncode, 0 if ok else 1, result.stdout + result.stderr)
        self.assertNotIn("fake-test-token", result.stdout + result.stderr)
        self.assertEqual(list(self.home.glob("appmgr-update-*")), [])
        return result

    def assert_download(self, result, name=NAME):
        self.assertIn("filename=" + name, result.stdout)
        self.assertIn(hashlib.sha256(self.server.payload).hexdigest(), result.stdout)

    def test_asset_url_validation(self):
        subprocess.run([DRIVER, "validate"], check=True, env=self.env)

    def test_authenticated_api_download_and_safe_redirect(self):
        self.assert_download(self.run_driver())
        asset = next(r for r in self.server.requests if "/releases/assets/" in r[1])
        self.assertEqual(asset[2].get("Authorization"), "Bearer fake-test-token")
        self.assertEqual(asset[2].get("Accept"), "application/octet-stream")
        storage = next(r for r in self.server.requests if r[0] == "downloads.example.test")
        self.assertEqual(storage[1], SIGNED_PATH)
        self.assertNotIn("Authorization", storage[2])
        self.assertFalse(any(r[0] == "github.com" for r in self.server.requests))

    def test_api_stream_without_redirect(self):
        self.server.redirect = False
        self.assert_download(self.run_driver())

    def test_public_without_token_keeps_browser_download(self):
        del self.env["GITHUB_TOKEN"]
        self.assert_download(self.run_driver())
        self.assertTrue(any(r[0] == "github.com" for r in self.server.requests))
        self.assertTrue(all("Authorization" not in r[2] for r in self.server.requests))

    def test_gh_token_environment_fallback(self):
        self.env["GH_TOKEN"] = self.env.pop("GITHUB_TOKEN")
        self.assert_download(self.run_driver())

    def test_private_embedded_zsync_uses_full_download(self):
        result = self.run_driver("embedded-download", INFO)
        self.assert_download(result)
        self.assertIn("assets=1", result.stdout)
        self.assertTrue(any(r[1].endswith("/releases/latest") for r in self.server.requests))
        self.assertFalse(any(".zsync" in r[1] for r in self.server.requests))

    def test_private_legacy_zsync_uses_full_download(self):
        self.assert_download(self.run_driver("download", INFO))

    def test_private_standard_appimage_bracket_pattern(self):
        self.server.include_anylinux = True
        info = f"gh-releases-zsync|owner|private|latest|PrivateTest-*[0-9]-{platform.machine()}.AppImage.zsync"
        result = self.run_driver("embedded-download", info)
        self.assert_download(result)
        self.assertIn("assets=1", result.stdout)
        asset = next(r for r in self.server.requests if "/releases/assets/" in r[1])
        self.assertTrue(asset[1].endswith("/44"), asset)

    def test_private_anylinux_pattern_excludes_standard(self):
        self.server.include_anylinux = True
        info = f"gh-releases-zsync|owner|private|latest|PrivateTest-*-anylinux-{platform.machine()}.AppImage.zsync"
        result = self.run_driver("embedded-download", info)
        self.assert_download(result, ANYLINUX_NAME)
        self.assertIn("assets=1", result.stdout)
        asset = next(r for r in self.server.requests if "/releases/assets/" in r[1])
        self.assertTrue(asset[1].endswith("/42"), asset)

    def test_private_missing_standard_does_not_download_anylinux(self):
        self.server.include_anylinux = True
        self.server.omit_standard = True
        info = f"gh-releases-zsync|owner|private|latest|PrivateTest-*[0-9]-{platform.machine()}.AppImage.zsync"
        result = self.run_driver("embedded-inspect", info)
        self.assertIn("assets=0", result.stdout)
        self.assertFalse(any("/releases/assets/" in r[1] for r in self.server.requests))

    def test_public_standard_appimage_bracket_pattern(self):
        self.server.include_anylinux = True
        info = f"gh-releases-zsync|owner|public|latest|PrivateTest-*[0-9]-{platform.machine()}.AppImage.zsync"
        result = self.run_driver("embedded-source", info)
        self.assertIn("source=AppManagerCoreZsyncDirectSource", result.stdout)
        self.assertIn("/" + NAME + ".zsync", result.stdout)
        self.assertNotIn(ANYLINUX_NAME, result.stdout)

    def test_public_anylinux_pattern_excludes_standard(self):
        self.server.include_anylinux = True
        info = f"gh-releases-zsync|owner|public|latest|PrivateTest-*-anylinux-{platform.machine()}.AppImage.zsync"
        result = self.run_driver("embedded-source", info)
        self.assertIn("source=AppManagerCoreZsyncDirectSource", result.stdout)
        self.assertIn("/" + ANYLINUX_NAME + ".zsync", result.stdout)
        self.assertNotIn("/" + NAME + ".zsync", result.stdout)

    def test_private_pinned_tag_and_asset_pattern(self):
        info = "gh-releases-zsync|owner|private|rolling/test|PrivateTest-*.AppImage.zsync"
        result = self.run_driver("embedded-download", info)
        self.assert_download(result)
        self.assertIn("tag=rolling/test", result.stdout)
        self.assertTrue(any("/tags/rolling%2Ftest" in r[1] for r in self.server.requests))

    def test_private_direct_zsync_preserves_release_and_filename(self):
        info = "zsync|https://github.com/owner/private/releases/download/v2.0/" + NAME + ".zsync"
        self.assert_download(self.run_driver("embedded-download", info))
        self.assertTrue(any(r[1].endswith("/tags/v2.0") for r in self.server.requests))

    def test_public_zsync_still_uses_delta_source(self):
        result = self.run_driver("embedded-source", INFO.replace("|private|", "|public|"))
        self.assertIn("source=AppManagerCoreZsyncDirectSource", result.stdout)

    def test_zsync_without_token_avoids_visibility_lookup(self):
        del self.env["GITHUB_TOKEN"]
        result = self.run_driver("embedded-source", INFO)
        self.assertIn("source=AppManagerCoreZsyncDirectSource", result.stdout)
        self.assertFalse(any(r[1] == "/repos/owner/private" for r in self.server.requests))

    def test_private_prerelease_opt_in(self):
        self.server.prerelease_first = True
        result = self.run_driver("prerelease-download", INFO)
        self.assertIn("tag=v3.0-rc1", result.stdout)
        self.assertFalse(any(r[1].endswith("/releases/latest") for r in self.server.requests))

    def test_channel_tags(self):
        # Stable first tells latest-pre from latest-all.
        pre_first = [("v3.0-rc1", True), ("v2.0", False)]
        stable_first = [("v3.0", False), ("v3.0-rc1", True)]
        for tag, releases, expected in (
            ("latest-pre", pre_first, "v3.0-rc1"), ("latest-pre", stable_first, "v3.0-rc1"),
            ("latest-all", pre_first, "v3.0-rc1"), ("latest-all", stable_first, "v3.0"),
            # FreeTube marks every release as a pre-release
            ("latest-all", [("v3.0-rc1", True)], "v3.0-rc1"),
        ):
            info = INFO.replace("|latest|", f"|{tag}|")
            with self.subTest(tag=tag, releases=releases):
                self.server.releases = releases
                result = self.run_driver("embedded-source", info.replace("|private|", "|public|"))
                self.assertIn("source=AppManagerCoreZsyncDirectSource", result.stdout)
                self.assertIn(f"/download/{expected}/{NAME}.zsync", result.stdout)
                result = self.run_driver("embedded-inspect", info)
                self.assertIn(f"tag={expected}\nassets=1\n", result.stdout)

    def test_release_list_skips_prereleases_by_default(self):
        self.server.prerelease_first = True
        result = self.run_driver()
        self.assertIn("tag=v2.0", result.stdout)

    def test_non_github_zsync_has_no_github_requests(self):
        result = self.run_driver("embedded-source", "zsync|https://example.test/app.zsync")
        self.assertIn("source=AppManagerCoreZsyncDirectSource", result.stdout)
        self.assertEqual(self.server.requests, [])

    def test_auth_errors_explain_access(self):
        for status in (401, 403, 404):
            with self.subTest(status=status):
                self.server.api_status = status
                result = self.run_driver(ok=False)
                self.assertIn(str(status), result.stderr)
                self.assertIn("token", result.stderr.lower())

    def test_private_zsync_visibility_error_does_not_fall_back(self):
        self.server.api_status = 404
        result = self.run_driver("embedded-download", INFO, ok=False)
        self.assertIn("404", result.stderr)
        self.assertEqual(len(self.server.requests), 1)

    def test_asset_errors_clean_up_download(self):
        for status in (401, 403, 404):
            with self.subTest(status=status):
                self.server.asset_status = status
                result = self.run_driver(ok=False)
                self.assertIn(str(status), result.stderr)
                self.assertIn("token", result.stderr.lower())

    def test_rate_limit_error(self):
        self.server.api_status = 403
        self.server.error_headers = {"X-RateLimit-Remaining": "0"}
        self.assertIn("rate limit", self.run_driver(ok=False).stderr.lower())

    def test_cancellation_cleans_up(self):
        self.run_driver("cancel", ok=False)
        self.assertFalse(any("/releases/assets/" in r[1] for r in self.server.requests))

    def test_asset_filename_cannot_escape_temp_directory(self):
        result = self.run_driver("unsafe-name")
        self.assertIn("filename=safe.AppImage", result.stdout)
        self.assertFalse((self.home / "safe.AppImage").exists())

    def test_token_not_sent_to_arbitrary_github_subdomain(self):
        self.run_driver("untrusted-host")
        request = next(r for r in self.server.requests if r[0] == "evil.github.com")
        self.assertNotIn("Authorization", request[2])

    def test_untrusted_api_asset_url_is_rejected(self):
        self.server.invalid_asset_url = True
        result = self.run_driver("embedded-inspect", INFO)
        self.assertIn("assets=0", result.stdout)
        self.assertFalse(any(r[0] == "evil.github.com" for r in self.server.requests))

    def fixture(self, version, filler=0, update_url=None):
        appdir = self.home / ("AppDir-" + version)
        appdir.mkdir()
        if filler:
            (appdir / "filler.bin").write_bytes(os.urandom(filler))
        (appdir / "private-test.desktop").write_text(
            "[Desktop Entry]\nType=Application\nName=PrivateTest\nExec=AppRun\n"
            "Icon=private-test\nCategories=Utility;\nX-AppImage-Version=" + version + "\n"
            + ("X-AppImage-UpdateURL=" + update_url + "\n" if update_url else ""))
        (appdir / "private-test.svg").write_text('<svg xmlns="http://www.w3.org/2000/svg"/>')
        (appdir / "AppRun").write_text("#!/bin/sh\nexit 0\n")
        (appdir / "AppRun").chmod(0o755)
        payload = self.home / (version + ".squashfs")
        subprocess.run([*MKSQUASHFS, str(appdir), str(payload), "-noappend", "-no-progress",
                        "-processors", "1"], check=True, stdout=subprocess.DEVNULL)
        header = bytearray(PAYLOAD_OFFSET)
        header[:7] = b"\x7fELF\x02\x01\x01"
        header[8:11] = b"AI\x02"
        header[18] = 183 if platform.machine() == "aarch64" else 62
        header[40], header[58], header[60] = 128, 64, 1
        header[152], header[160] = 64, 1
        image = self.home / (version + ".AppImage")
        image.write_bytes(header + payload.read_bytes())
        image.chmod(0o755)
        return image

    @NEEDS_SQUASHFS
    def test_private_embedded_zsync_upgrade(self):
        old, new = self.fixture("1.0"), self.fixture("2.0")
        self.server.payload = new.read_bytes()
        result = self.run_driver("upgrade", INFO, extra=(str(old),))
        self.assertIn("updated", result.stdout)
        self.assertFalse(any(".zsync" in r[1] for r in self.server.requests))

    @NEEDS_SQUASHFS
    def test_apphub_url_is_update_link_without_update_info(self):
        old, new = self.fixture("1.0"), self.fixture("2.0")
        result = self.run_driver("apphub-link", DIRECT_URL, extra=(str(old), str(new)))
        self.assertIn("link=" + DIRECT_URL + "\n", result.stdout)
        self.assertIn("upgraded_link=" + DIRECT_URL + "\n", result.stdout)
        # Sandbox default off: no AppHub template, now or after the update.
        self.assertIn("\nsandboxed=false\n", result.stdout)
        self.assertIn("upgraded_sandboxed=false\n", result.stdout)

    @NEEDS_SQUASHFS
    def test_apphub_recognition_keeps_unsandboxed_app(self):
        old, new = self.fixture("1.0"), self.fixture("2.0")
        result = self.run_driver("apphub-recognize", DIRECT_URL, extra=(str(old), str(new)))
        self.assertIn("apphub_id=org.example.Test\n", result.stdout)
        self.assertIn("sandboxed=false\n", result.stdout)

    @NEEDS_SQUASHFS
    def test_package_update_url_wins_over_apphub_url(self):
        image = self.fixture("1.0", update_url="https://github.com/owner/private")
        result = self.run_driver("apphub-link", DIRECT_URL, extra=(str(image),))
        self.assertIn("link=https://github.com/owner/private\n", result.stdout)

    def run_direct(self, mode, flip_at=None):
        # Larger than both slices, so they do not overlap.
        image = self.fixture("1.0", filler=256 << 10)
        remote = bytearray(image.read_bytes())
        if flip_at is not None:
            remote[flip_at] ^= 0xFF
        self.server.payload = bytes(remote)
        return self.run_driver(mode, DIRECT_URL, extra=(str(image),))

    def range_requests(self):
        return [r for r in self.server.requests if "Range" in r[2]]

    @NEEDS_SQUASHFS
    def test_direct_same_size_build_time_change_is_an_update(self):
        # SquashFS superblock: magic, inode count, then mkfs_time.
        result = self.run_direct("direct-probe", PAYLOAD_OFFSET + 8)
        self.assertIn("has_update=true", result.stdout)
        self.assertIn("baseline=false", result.stdout)
        self.assertEqual(len(self.range_requests()), 1)

    @NEEDS_SQUASHFS
    def test_direct_same_size_tail_change_is_an_update(self):
        result = self.run_direct("direct-probe", -1)
        self.assertIn("has_update=true", result.stdout)
        self.assertEqual(len(self.range_requests()), 2)

    @NEEDS_SQUASHFS
    def test_direct_identical_file_records_baseline(self):
        result = self.run_direct("direct-probe")
        self.assertIn("has_update=false", result.stdout)
        self.assertIn("baseline=true", result.stdout)
        self.assertEqual(len(self.range_requests()), 2)

    @NEEDS_SQUASHFS
    def test_direct_without_range_support_records_baseline_unread(self):
        self.server.ranges = False
        result = self.run_direct("direct-probe", PAYLOAD_OFFSET + 8)
        self.assertIn("has_update=false", result.stdout)
        self.assertIn("baseline=true", result.stdout)
        self.assertEqual(len(self.range_requests()), 1)
        self.assertLess(self.server.sent, 64 << 20)

    @NEEDS_SQUASHFS
    def test_direct_update_skips_download_of_installed_build(self):
        result = self.run_direct("direct-update")
        self.assertIn("skipped=true", result.stdout)
        self.assertIn("last_modified=" + self.server.last_modified, result.stdout)
        self.assertTrue(any(r[0] == "downloads.example.test" and "Range" not in r[2]
                            for r in self.server.requests))


if __name__ == "__main__":
    unittest.main()
