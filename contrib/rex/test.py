"""Offline tests: REX=/path/to/rex python3 contrib/rex/test.py (wizard on PATH)."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess as sp
from tempfile import TemporaryDirectory
from threading import Event, Thread
import time

LONG = [f'row{i:02} ' + 'a' * 890 + '\n' for i in range(40)] + ['LONG-END']


class Model(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        self.wfile.write(b'{"object":"list","data":[{"id":"smoke-test","object":"model"}]}')

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        if self.path != '/v1/chat/completions' or not body.get('stream'):
            return self.send_error(400)
        turn = len(self.server.history)
        self.server.history.append(body['messages'])
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()

        def send(text, finish=None):
            choice = {'index': 0, 'delta': {'content': text}, 'finish_reason': finish}
            chunk = {'id': f'chatcmpl-{turn}', 'model': 'smoke-test', 'choices': [choice]}
            self.wfile.write(f'data: {json.dumps(chunk)}\n\n'.encode())

        try:
            if turn == 0:
                for chunk in LONG:
                    send(chunk)
            elif turn == 1:
                send('ANSWER')
            elif turn == 2:
                send('PARTIAL-abort')
                self.server.cancel.wait(12)
                send('LATE')
            elif turn == 3:
                send(''.join(f'line-{i:03}\n' for i in range(50)))
                self.server.more.wait(12)
                send(''.join(f'line-{i:03}\n' for i in range(50, 70)))
                self.server.finish.wait(12)
                send('SCROLL-END')
            send('', 'stop')
            self.wfile.write(b'data: [DONE]\n\n')
        except (BrokenPipeError, ConnectionResetError):
            pass  # Esc closes the stream.


def smoke(rex, work, model):
    spec = {'flavor': 'com.wizard.chat', 'options': {'cwd': str(work)}}
    windows = [{'layout': {'block': spec}}]
    session = json.loads(rex('api', 'call', 'session.create', '-',
                             data=json.dumps({'initial_windows': windows})))
    block = session['initial_windows'][0]['block_ids'][0]

    def call(method, **params):
        return json.loads(rex('block', 'call', '-b', block, method, '-', data=json.dumps(params)))

    def keys(*names):
        rex('send-key', '-b', block, '--', *names)

    def prompt(text):
        rex('send', '--submit', '-b', block, data=text)

    def expect(*texts, absent=None, rows=None):
        deadline = time.monotonic() + 8
        area = {'from': {'tag': 'active', 'x': 0, 'y': 0}}
        while True:
            frame = call('format', format='text', area=area, trim=False)['content']
            if (all(t in frame for t in texts) and (not absent or absent not in frame)
                    and (rows is None or len(frame.splitlines()) == rows)):
                return frame
            if time.monotonic() >= deadline:
                raise AssertionError(f'Expected {texts}, {absent=}, {rows=}; last frame:\n{frame}')
            time.sleep(.04)

    def renew():
        # Force the supervisor's next idle check to run out of time.
        marker = work / 'renew'
        marker.touch()
        deadline = time.monotonic() + 8
        while marker.exists():
            if time.monotonic() >= deadline:
                raise AssertionError('supervisor never renewed')
            time.sleep(.04)

    call('resize', columns=96, rows=26)
    expect('Wizard', 'smoke-test')  # model arrives with the session/new response
    keys(*'/status')
    expect('/status')
    keys('enter')
    expect('provider: offline', 'usage: 0 prompt')

    draft = 'draft café'
    rex('send', '-b', block, data=draft)
    expect(draft)
    renew()  # /status has no conversation file to load.
    expect(draft, 'provider: offline', 'Ctrl+R sessions')
    keys('ctrl+r')
    expect('Sessions', 'Filter sessions')
    keys('escape')
    expect(draft, absent='Sessions')
    for columns, rows in [(32, 7), (124, 32)]:
        call('resize', columns=columns, rows=rows)
        expect(draft, rows=rows)
    keys('ctrl+o')
    expect('Activity')
    keys('escape')
    expect(draft, 'provider: offline', absent='Activity')
    keys('backspace', 'e')
    expect('draft cafe', absent=draft)

    ready = 'Ctrl+R sessions'
    keys('ctrl+u')
    prompt('Replay-long')
    expect('LONG-END', ready)
    session_id = call('status')['session']
    rex('send', '-b', block, data='old draft')
    keys('ctrl+r')
    expect('Sessions', 'current')
    renew()
    expect('Sessions', 'current')
    call('resize', columns=21, rows=9)
    expect('• Replay-long', '^N new  Enter open')
    call('resize', columns=124, rows=32)
    keys('ctrl+n')
    empty = expect(ready, absent='LONG-END')
    assert 'old draft' not in empty
    assert call('status')['session'] != session_id
    keys('ctrl+r')
    expect('Sessions', 'Replay-long')
    keys('enter')  # First existing session, not a synthetic new-session row.
    expect('LONG-END', 'old draft', ready)
    keys('ctrl+u')
    assert call('status')['session'] == session_id

    multiline = '水aé☃' * 256 + 'first line\n  indented second'
    prompt(multiline)
    expect('ANSWER', ready)
    assert any(m['content'] == ''.join(LONG) for m in model.history[1])
    keys('up', 'enter')
    expect('PARTIAL-abort', 'Working')
    assert sum(m['content'] == multiline for m in model.history[2]) == 2
    keys('escape')
    expect('cancelled', ready)
    model.cancel.set()

    prompt('Scroll')
    expect('line-049', 'Working')
    assert 'PARTIAL-abort' not in json.dumps(model.history[3])
    keys('pageup')
    before = expect('End latest', 'line-020').splitlines()
    model.more.set()
    # Wait for the scroll distance to change, not just another paint.
    after = expect('End latest', absent=before[-1].strip()).splitlines()
    assert before[:-1] == after[:-1], (before, after)
    keys('end')
    expect('line-069', 'Working')
    model.finish.set()
    expect('SCROLL-END', ready)


def main(root, model):
    work = root / 'work'
    work.mkdir()
    home = root / 'home'
    (home / '.wizard').mkdir(parents=True)
    (home / '.wizard/config.toml').write_text(
        '[[providers]]\nname="offline"\nkind="openai"\nmodel="smoke-test"\n'
        f'base_url="http://127.0.0.1:{model.server_port}/v1"\napi_key_env=""\n')
    for name in ('wizard.lua', 'wizard_pipe.lua', 'wizard_acp.lua', 'wizard_diff.lua', 'wizard_input.lua'):
        (root / name).symlink_to(Path(__file__).resolve().with_name(name).resolve(strict=True))
    (root / 'budget.lua').write_text("""
local remaining = rex.time_left
rex.time_left = function()
  if os.remove(os.getenv('HOME')..'/../work/renew') then return 0 end
  return remaining()
end
require('wizard')
""")
    init = root / 'init.lua'
    init.write_text("rex.plugin{name='com.wizard',module='budget'}\n")
    env = dict(PATH=os.environ['PATH'], HOME=str(home), TMPDIR=str(root), SHELL='/bin/sh', LANG='C.UTF-8',
               TERM='xterm-256color', XDG_RUNTIME_DIR=str(root), REX_CONFIG=str(init))
    address = f'unix://{root}/sock'
    cmd = [os.getenv('REX', 'rex'), '-S', address, '--autostart=false']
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
        model.cancel, model.more, model.finish = Event(), Event(), Event()
        Thread(target=model.serve_forever, daemon=True).start()
        try:
            main(Path(tmp).resolve(), model)
        finally:
            for gate in (model.cancel, model.more, model.finish):
                gate.set()
            model.shutdown()
    print('Wizard Rex smoke and streaming tests passed')
