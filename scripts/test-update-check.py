#!/usr/bin/env python3
"""Offline integration coverage for zsync update checks."""
import http.server
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading

APP = os.path.abspath(sys.argv[1])
SCHEMAS = os.path.abspath(sys.argv[2])
SHA = 'a' * 40


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/disconnect.zsync':
            self.connection.shutdown(2)
            self.connection.close()
            return
        if self.path == '/error.zsync':
            self.send_response(503)
            body = b'unavailable'
        else:
            self.send_response(206 if self.path == '/current.zsync' else 200)
            body = {
                '/missing.zsync': b'zsync: 0.6.2\nFilename: app\n\n',
                '/empty.zsync': b'',
                '/current.zsync': ('zsync: 0.6.2\nSHA-1: ' + SHA + '\n\n').encode() + b'\x00\xff',
                '/new.zsync': ('zsync: 0.6.2\nSHA-1: ' + 'b' * 40 + '\n\n').encode(),
            }[self.path]
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


with tempfile.TemporaryDirectory(prefix='appmanager-update-test-') as temp:
    root = Path(temp)
    for folder in ('home', 'config', 'data/app-manager', 'cache', 'state', 'runtime'):
        (root / folder).mkdir(parents=True)
    (root / 'runtime').chmod(0o700)
    env = dict(PATH=os.environ['PATH'])
    env.update(HOME=str(root / 'home'), XDG_CONFIG_HOME=str(root / 'config'),
               XDG_DATA_HOME=str(root / 'data'), XDG_CACHE_HOME=str(root / 'cache'),
               XDG_RUNTIME_DIR=str(root / 'runtime'), XDG_STATE_HOME=str(root / 'state'), GSETTINGS_SCHEMA_DIR=SCHEMAS,
               GSETTINGS_BACKEND='memory', LC_ALL='C', NO_PROXY='*', no_proxy='*')
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    port = server.server_port

    def run(names, command='--update-check'):
        records = []
        for name in names:
            image = root / (name + '.AppImage')
            image.write_bytes(b'fixture')
            records.append(dict(id=name, name=name, mode='portable', source_checksum=name,
                                source_path=str(image), installed_path=str(image), desktop_file='',
                                installed_at=1, version='1', zsync_sha1=SHA,
                                zsync_update_info=f'zsync|http://127.0.0.1:{port}/{name}.zsync'))
        (root / 'data/app-manager/installations.json').write_text(json.dumps({'installations': records}))
        return subprocess.run([APP, command], env=env, text=True, capture_output=True, timeout=20)

    for names, code, stdout, stderr in [
        (['current'], 0, 'All apps up to date', ''),
        (['new'], 0, 'new: 1 -> bbbbbbbb', ''),
        (['error'], 1, '', 'error: HTTP error 503'),
        (['missing'], 1, '', 'missing: Malformed zsync file (no checksum)'),
        (['empty'], 1, '', 'empty: Malformed zsync file (no checksum)'),
        (['disconnect'], 1, '', 'disconnect:'),
        (['new', 'error', 'current'], 1, 'new: 1 -> bbbbbbbb', 'error: HTTP error 503'),
    ]:
        result = run(names)
        assert result.returncode == code, (names, result.returncode, result.stdout, result.stderr)
        assert result.stdout.strip() == stdout, (names, result.stdout, result.stderr)
        if stderr:
            assert stderr in result.stderr, (names, result.stderr)
        else:
            assert not result.stderr, (names, result.stderr)
        if 'error' in names or 'disconnect' in names:
            assert 'no checksum' not in result.stderr, (names, result.stderr)
        if 'disconnect' in names:
            assert any(line.startswith('disconnect: ') and line.partition(':')[2].strip()
                       for line in result.stderr.splitlines()), result.stderr

    result = run(['error'], '--update-all')
    assert result.returncode == 0, (result.stdout, result.stderr)
    assert 'Skipped error: HTTP error 503' in result.stdout, result.stdout
    assert 'no checksum' not in result.stderr, result.stderr
    server.shutdown()
    server.server_close()
