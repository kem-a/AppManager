#!/usr/bin/env python3
"""Exercise first-run TLS setup without touching the user's config."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


DRIVER = str(Path(sys.argv.pop(1)).resolve())
CA_BUNDLES = (
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/cert.pem",
    "/etc/pki/tls/cacert.pem",
    "/etc/ssl/cert.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/var/lib/ca-certificates/ca-bundle.pem",
)
HOST_CA = next((path for path in CA_BUNDLES if Path(path).is_file()), None)


@unittest.skipUnless(HOST_CA, "No host CA bundle available")
class TlsSessionTest(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory(prefix="appmanager-tls-")
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)
        self.home = self.root / "home"
        self.home.mkdir()
        self.config = self.root / "custom config"
        self.env = os.environ.copy()
        self.env.update(HOME=str(self.home), XDG_CONFIG_HOME=str(self.config),
                        APPDIR=str(self.root / "AppDir"))
        self.link = self.config / "anylinux-ca" / "trust-anchors.pem"

    def run_driver(self, mode="bundled"):
        subprocess.run([DRIVER, mode], env=self.env, check=True)

    def test_first_run_custom_config(self):
        self.run_driver()
        self.assertEqual(os.readlink(self.link), HOST_CA)
        self.assertFalse((self.home / ".config").exists())
        self.assertEqual(self.link.parent.stat().st_mode & 0o777, 0o700)
        # A second process must retain a usable link after the first exits.
        self.run_driver()
        self.assertTrue(self.link.is_file())

    def test_home_fallback(self):
        self.env.pop("XDG_CONFIG_HOME")
        self.run_driver()
        link = self.home / ".config" / "anylinux-ca" / "trust-anchors.pem"
        self.assertEqual(os.readlink(link), HOST_CA)
        self.assertFalse(self.config.exists())

    def test_native_is_noop(self):
        self.env.pop("APPDIR")
        self.run_driver("native")
        self.assertFalse(self.config.exists())

    def test_dangling_link_is_repaired(self):
        self.link.parent.mkdir(parents=True)
        self.link.symlink_to(self.root / "missing-ca-bundle")
        self.run_driver()
        self.assertEqual(os.readlink(self.link), HOST_CA)
        self.assertEqual(list(self.link.parent.iterdir()), [self.link])

    def test_custom_ca_file_is_preserved(self):
        bundle = Path(HOST_CA).read_bytes()
        self.link.parent.mkdir(parents=True)
        self.link.write_bytes(bundle)
        self.run_driver()
        self.assertFalse(self.link.is_symlink())
        self.assertEqual(self.link.read_bytes(), bundle)

    def test_custom_ca_link_is_preserved(self):
        custom = self.root / "custom-ca.pem"
        custom.write_bytes(Path(HOST_CA).read_bytes())
        self.link.parent.mkdir(parents=True)
        self.link.symlink_to(custom)
        self.run_driver()
        self.assertEqual(os.readlink(self.link), str(custom))

    def test_file_without_certificates_prevents_request(self):
        self.link.parent.mkdir(parents=True)
        self.link.write_text("not a CA bundle\n")
        self.run_driver("error")
        self.assertEqual(self.link.read_text(), "not a CA bundle\n")

    def test_setup_error_prevents_request(self):
        self.config.write_text("not a config directory\n")
        self.run_driver("error")

    def test_directory_is_not_replaced(self):
        self.link.mkdir(parents=True)
        self.run_driver("error")
        self.assertTrue(self.link.is_dir())


if __name__ == "__main__":
    unittest.main()
