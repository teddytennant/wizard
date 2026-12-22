"""Offline tests: REX=/path/to/rex python3 contrib/rex/test.py (wizard on PATH)."""
from contextlib import suppress
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess as sp
import shutil
from tempfile import TemporaryDirectory
from threading import Event, Thread
import time


class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        # Wizard may cancel model discovery before reading the response.
        with suppress(BrokenPipeError, ConnectionResetError):
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.end_headers()
            self.wfile.write(b'{"object":"list","data":[{"id":"smoke-test","object":"model"}]}')

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        if self.path != '/v1/chat/completions' or not body.get('stream'):
            return self.send_error(400)
        self.server.history.append(body['messages'])
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()

        def send(text, finish=None):
            choice = {'index': 0, 'delta': {'content': text}, 'finish_reason': finish}
            chunk = {'id': 'chatcmpl-test', 'model': 'smoke-test', 'choices': [choice]}
            self.wfile.write(f'data: {json.dumps(chunk)}\n\n'.encode())

        send('checking')
        self.server.finish.wait(12)
        send(' REVIEW_OK')
        send('', 'stop')
        self.wfile.write(b'data: [DONE]\n\n')


def smoke(rex, work, model):
    def git(*args):
        sp.run(['git', *args], cwd=work, check=True)

    git('init', '-q')
    code = work / 'some code.py'
    code.write_text(''.join(f'line {i}\n' for i in range(1, 32)))
    removed = work / 'old.py'
    removed.write_text('old\n')
    git('add', '.')
    git('-c', 'user.name=Test', '-c', 'user.email=test@example.org', 'commit', '-qm', 'base')
    code.write_text(code.read_text().replace('line 8\n', 'FIRST\n').replace('line 28\n', 'SECOND\n'))
    session = json.loads(rex('new', '--json', '--cwd', str(work), '--shell=none', '--', shutil.which('wizard')))
    sid = session['session_id']
    term = session['initial_windows'][0]['block_ids'][0]

    def api(method, **params):
        return json.loads(rex('api', 'call', '-s', sid, method, '-', data=json.dumps(params)))

    def window():
        return api('session.view')['windows'][0]

    def focus():
        return window()['focused_block_id']

    def resize(block, columns, rows):
        rex('block', 'call', '-b', block, 'resize', json.dumps(dict(columns=columns, rows=rows)))

    def shortcut():
        key = dict(key='key_d', mods='ctrl+alt', action='press', unshifted_codepoint=100)
        return api('client.key', key=key)['handled']

    def expect(block, *texts):
        deadline = time.monotonic() + 7
        while time.monotonic() < deadline:
            screen = rex('capture', '-b', block, '--trim').decode()
            if all(text in screen for text in texts):
                return screen
            time.sleep(.06)
        raise AssertionError((texts, screen))

    def key(block, name):
        rex('send-key', '-b', block, '--', name)

    resize(term, 80, 24)
    expect(term, 'smoke-test')
    rex('send', '-b', term, 'explain')
    expect(term, 'explain')
    assert shortcut()
    diff = focus()
    assert diff != term
    assert window()['layers'][0]['layout']['split']['direction'] == 'vertical'
    resize(diff, 18, 12)
    expect(diff, 'Working', '1/2', '…', 'code.py:8', '+FIRST')
    resize(diff, 80, 24)
    expect(diff, 'some code.py:8', '+FIRST', 'Working')
    rex('block', 'call', '-b', diff, 'write', json.dumps(dict(data='?')))
    expect(diff, 'Review keys')
    rex('block', 'call', '-b', diff, 'write', json.dumps(dict(data='?')))
    # Rex's SGR press and release on the second edit.
    mouse = '\x1b[<0;8;17M\x1b[<0;8;17m'
    rex('block', 'call', '-b', diff, 'write', json.dumps(dict(data=mouse)))
    expect(diff, 'some code.py:28', '+SECOND')
    key(diff, 'enter')
    expect(term, 'explain some code.py:28')
    assert not model.history and focus() == term
    assert shortcut() and focus() == diff
    assert len(api('session.list_blocks')['blocks']) == 2
    expect(diff, 'some code.py:28')
    key(diff, 's')
    expect(diff, 'No staged changes')
    key(diff, 's')
    expect(diff, 'some code.py:8')
    key(diff, ']')
    api('session.focus_block', block_id=term)
    key(term, 'enter')
    expect(term, 'checking')
    code.write_text('added\n' + code.read_text().replace('SECOND', 'UPDATED'))
    model.finish.set()
    expect(term, 'REVIEW_OK')
    expect(diff, 'some code.py:29', '+UPDATED')
    assert focus() == term and len(model.history) == 1
    assert 'explain some code.py:28' in json.dumps(model.history)
    git('add', '.')
    assert shortcut()
    key(diff, 's')
    key(diff, ']')
    key(diff, ']')
    expect(diff, 'Staged', '+UPDATED')
    shell = rex('split', '-s', sid, '--shell=none', '--', shutil.which('sleep'), '30').decode().strip()
    api('session.focus_block', block_id=shell)
    assert not shortcut()
    assert len(api('session.list_blocks')['blocks']) == 3

    # Two Wizards in the same directory must not share a review or a draft.
    new = work / 'new.py'
    new.write_text('not for display')
    key(diff, 's')
    screen = expect(diff, '1 untracked', 'new.py')
    assert 'not for display' not in screen
    key(diff, 's')
    key(diff, ']')
    key(diff, ']')
    removed.unlink()
    code.write_text(code.read_text().replace('FIRST', 'OTHER'))
    other = rex('split', '-s', sid, '--cwd', str(work), '--shell=none', '--', shutil.which('wizard')).decode().strip()
    expect(other, 'smoke-test')
    rex('send', '-b', other, 'review')
    expect(other, 'review')
    resize(other, 160, 36)
    assert shortcut()
    assert '"direction": "horizontal"' in json.dumps(window()['layers'][0]['layout'])
    other_diff = focus()
    assert other_diff not in (diff, other)
    resize(other_diff, 80, 24)
    expect(other_diff, 'Working', 'Deleted · no reference')
    key(other_diff, 'enter')
    expect(other_diff, 'Reference unavailable')
    assert focus() == other_diff
    key(other_diff, 'n')
    expect(other_diff, 'some code.py:9', '+OTHER')
    key(other_diff, 'enter')
    expect(other, 'review some code.py:9')
    assert focus() == other and len(model.history) == 1
    api('session.focus_block', block_id=term)
    assert shortcut() and focus() == diff
    expect(diff, 'Staged', '+UPDATED')
    api('session.focus_block', block_id=other)
    assert shortcut() and focus() == other_diff

    rex('block', 'close', other)
    key(other_diff, 'enter')
    expect(other_diff, 'Wizard session changed')
    assert focus() == other_diff


def main(root, model):
    work = root / 'work'
    work.mkdir()
    home = root / 'home'
    (home / '.wizard').mkdir(parents=True)
    (home / '.wizard/config.toml').write_text(
        '[[providers]]\nname="offline"\nkind="openai"\nmodel="smoke-test"\n'
        f'base_url="http://127.0.0.1:{model.server_port}/v1"\napi_key_env=""\n')
    for module in Path(__file__).resolve().parent.glob('wizard*.lua'):
        (root / module.name).symlink_to(module)
    init = root / 'init.lua'
    init.write_text("require('wizard_keys')\n")
    # Rex need not have Wizard on PATH when the TUI is beside its executable.
    tools = root / 'bin'
    tools.mkdir()
    (tools / 'git').symlink_to(shutil.which('git'))
    env = dict(PATH=str(tools), HOME=str(home), TMPDIR=str(root), SHELL='/bin/sh', LANG='C.UTF-8',
               TERM='xterm-256color', XDG_RUNTIME_DIR=str(root), REX_CONFIG=str(init))
    address = f'unix://{root}/sock'
    cmd = [str(Path(shutil.which(os.getenv('REX', 'rex'))).resolve()), '-S', address, '--autostart=false']
    server = cmd + ['server', 'run', '--listen', address, '--restore=false',
                    '--state-dir', str(root / 'state'), '--log-level', 'error']

    def rex(*args, data=''):
        return sp.check_output([*cmd, *args], input=data.encode(), cwd=root, env=env, timeout=12)

    with sp.Popen(server, env=env, cwd=root, stdin=sp.DEVNULL, stdout=sp.DEVNULL) as child:
        try:
            deadline = time.monotonic() + 5
            plugins = []
            while child.poll() is None and time.monotonic() < deadline:
                if (root / 'sock').is_socket():
                    status = json.loads(rex('api', 'call', 'server.status', '-', data='{}'))
                    plugins = status.get('plugins', [])
                    if any('com.wizard' in p.get('creators', []) for p in plugins):
                        break  # Socket can be up before the plugin registers its block.
                time.sleep(.02)
            else:
                raise RuntimeError(f'Rex plugin failed to start: {child.returncode=}, {plugins=}')
            smoke(rex, work, model)
        finally:
            child.terminate()
            try:
                child.wait(timeout=5)
            except sp.TimeoutExpired:
                child.kill()


if __name__ == '__main__':
    with TemporaryDirectory() as tmp, ThreadingHTTPServer(('127.0.0.1', 0), Model) as model:
        model.history = []
        model.finish = Event()
        Thread(target=model.serve_forever, daemon=True).start()
        try:
            main(Path(tmp).resolve(), model)
        finally:
            model.finish.set()
            model.shutdown()
    print('Wizard Rex smoke and streaming tests passed')
