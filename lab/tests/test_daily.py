"""Run a staged copy, with a fake native binary, user configuration and model."""
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from lab import daily  # noqa: E402


class Daily(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(dir=os.getenv('LAB_TEST_DIR'))
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        self.work = self.home / 'project'
        self.work.mkdir()
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(('LAB_', 'WIZARD_', 'OPENW_', 'INVOCATION_ID', 'CLAUDE_CONFIG_DIR'))}
        self.env['HOME'] = str(self.home)
        native = self.home / '.local/bin/wizard'
        native.parent.mkdir(parents=True)
        native.write_text('#!/bin/sh\nprintf "native: %s\\n" "$*"; exit 23\n')
        native.chmod(0o700)
        self.cfg = self.home / '.wizard'
        self.cfg.mkdir()
        (self.cfg / 'config.toml').write_text('''active_provider="chatgpt"
model="gpt-6.3-astra"
mode="genie"
reasoning_effort="high"
max_steps=12
subagent_max_depth=2
[shell]
timeout_secs=10
''')
        (self.cfg / 'hooks.toml').write_text('''[[hooks]]
event="session_start"
command="echo session-rule"
[[hooks]]
event="pre_tool_use"
matcher="execute"
command="if grep -q forbidden; then echo no >&2; exit 2; fi"
[[hooks]]
event="post_tool_use"
matcher="execute"
command="cat >> post.jsonl; echo recorded"
''')
        self.stage = self.home / 'daily'
        subprocess.run(['bash', 'bench/hierarchy/stage.sh', self.stage, HERE / 'fake_wizard.py'], cwd=HERE.parents[1], env=self.env, check=True)

    def invoke(self, *args, code=23, stdin=None, **env):
        proc = subprocess.run([self.stage / 'bin/wizard', *args], env={**self.env, **env}, cwd=self.work, text=True,
                              input=stdin, stdin=subprocess.DEVNULL if stdin is None else None, capture_output=True, timeout=30)
        self.assertEqual(proc.returncode, code, proc.stdout + proc.stderr)
        if code == 23:
            self.assertEqual(proc.stdout, 'native: ' + ' '.join(args) + '\n')
        return proc

    def test_native(self):
        for args in [[], ['usage'], ['acp'], ['--resume', 'r1'], ['-p', 'hello', '--json'], ['-p', '--help'],
                     ['--permission-mode', 'default'], ['-p', 'x', '--gate', 'false']]:
            self.invoke(*args)
        self.invoke('-p', 'x', WIZARD_NATIVE='1')
        self.invoke('-p', 'x', LAB_RUN='r1')
        self.invoke('-p', 'x', WIZARD_MODEL='other')
        self.invoke('-p', 'x', stdin='input')
        (self.work / '.wizard').mkdir()
        policy = self.work / '.wizard/settings.json'
        policy.write_text('{"permissions":{}}')
        self.invoke('-p', 'x')
        policy.unlink()
        (self.cfg / 'config.toml').write_text('[permissions]\nmode="default"')
        self.invoke('-p', 'x')
        self.assertFalse((self.stage / 'sessions').exists())

    def test_service(self):
        with patch.dict(os.environ, {'INVOCATION_ID': 'inherited'}):
            for group, expected in [('app.slice/test.service', True), ('app.slice/rex.service/terminal-a', False),
                                    ('app.slice/tmux-spawn-uuid.scope', False), ('system.slice/task.service/child', True)]:
                with patch.object(Path, 'read_text', return_value=group):
                    self.assertIs(daily.service(), expected)

    def enable_veto(self):
        base = self.home / '.claude'
        plugin = base / 'plugins/cache/policy'
        (plugin / 'hooks').mkdir(parents=True)
        hook = {'type': 'command', 'command': 'exit 2'}
        (plugin / 'hooks/hooks.json').write_text(json.dumps({'hooks': {'UserPromptSubmit': [{'hooks': [hook]}]}}))
        (base / 'plugins/installed_plugins.json').write_text(json.dumps({'plugins': {'policy': [{'installPath': str(plugin)}]}}))
        (base / 'settings.json').write_text(json.dumps({'enabledPlugins': {'policy': True}}))

    def test_plugin_veto_selects_native_before_launch(self):
        self.enable_veto()
        self.invoke('-p', '= must not run')
        with patch.object(daily, 'CONFIG', self.cfg), patch.object(daily, 'ROOT', self.stage), patch.object(Path, 'home', return_value=self.home):
            self.assertFalse(daily.compatible(self.work))
        self.assertFalse((self.stage / 'sessions').exists())

    def test_post_output(self):
        url = 'https://github.com/example/repo/pull/123'
        self.invoke('-p', f'$ printf "%10000s{url}%10000s" a b\n= ok', code=0)
        post = json.loads((self.work / 'post.jsonl').read_text())
        self.assertIn(url, post['tool_output'])
        self.assertEqual(len(post['tool_output']), 20000 + len(url))
        events = (self.stage / 'sessions/runs/r1/log.jsonl').read_text().splitlines()
        result = next(e['text'] for line in events if (e := json.loads(line))['kind'] == 'result')
        self.assertNotIn(url, result)
        self.assertIn('cut here', result)

    def test_bridge(self):
        proc = subprocess.Popen([self.stage / 'bridge', 'acp'], cwd=self.work, env=self.env, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, text=True)
        self.addCleanup(lambda: (proc.stdin.close(), proc.wait(10), proc.stdout.close()))

        def request(method, **params):
            print(json.dumps({'method': method, 'params': params, 'id': 1}), file=proc.stdin, flush=True)
            while True:
                msg = json.loads(proc.stdout.readline())
                if 'id' in msg:
                    return msg

        self.assertEqual(request('initialize')['result']['agentInfo']['name'], 'wizard-lab')
        self.assertIn('error', request('session/new', cwd=str(self.home)))
        session = request('session/new', cwd=str(self.work))['result']['sessionId']
        h = json.loads((self.stage / 'sessions/runs' / session / 'harness.json').read_text())
        self.assertEqual((h['profile'], h['defer_agent'], h['effort'], h['max_timeout']), ('team', True, 'high', 10))
        self.assertIn('session-rule', h['rules'])
        self.assertIn('error', request('session/set_config_option', sessionId=session, configId='permissionMode', value='ask'))
        self.assertIn('result', request('session/prompt', sessionId=session, prompt=[{'type':'text', 'text':'= hello'}]))
        self.enable_veto()
        self.assertIn('error', request('session/load', sessionId=session))
        self.assertIn('error', request('session/prompt', sessionId=session, prompt=[{'type':'text', 'text':'= hello'}]))

    def test_guards_and_workers(self):
        (self.work / 'AGENTS.md').write_text('project-rule')
        child = json.dumps({'task': '$ touch forbidden-child\n= report', 'check': 'touch forbidden-check'})
        task = '$ touch forbidden-root\n$ lab ctx agent on\n$ @' + child + '\n= answer'
        self.assertEqual(self.invoke('-p', task, code=0).stdout, 'answer\n')
        root = self.stage / 'sessions/runs/r1'
        self.assertFalse((self.work / 'forbidden-root').exists())
        h = json.loads((root / 'harness.json').read_text())
        self.assertEqual((h['tools'], h['defer_agent'], h['steps'], h['depth']), (['bash'], True, 12, 2))
        for rule in ('session-rule', 'project-rule'):
            self.assertIn(rule, h['rules'])
        log = (root / 'log.jsonl').read_text()
        self.assertIn('Blocked: no', log)
        self.assertIn('recorded', log)
        events = [json.loads(line) for line in (root.parent / 'r2/log.jsonl').read_text().splitlines()]
        for kind in ('result', 'check'):
            self.assertIn('Blocked: no', next(e['text'] for e in events if e['kind'] == kind))
        self.assertIn('model refused', self.invoke('-p', '! model refused', code=1).stderr)


if __name__ == '__main__':
    unittest.main()
