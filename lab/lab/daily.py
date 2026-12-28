"""Opt-in fish launcher for one tested configuration. Never retry a started task on another backend."""
import hashlib
import json
import os
import re
import signal
import subprocess
import sys
import tomllib
from pathlib import Path
from types import SimpleNamespace

from . import acp, core
from .model import Wizard
from .run import Driver, create
from .store import LabError, Run, at_work

ROOT = Path(__file__).resolve().parents[1]
NATIVE = Path.home() / '.local/bin/wizard'
CONFIG = Path.home() / '.wizard'


def service():
    # Rex terminal shells inherit INVOCATION_ID from rex.service too.
    group = Path('/proc/self/cgroup').read_text().strip()
    if '/rex.service/terminal-' in group or re.search(r'/tmux-spawn-[^/]+\.scope$', group):
        return False
    return 'INVOCATION_ID' in os.environ or any(part.endswith('.service') and not part.startswith('user@') for part in group.split('/'))


def route(args):
    if service() or 'CLAUDE_CONFIG_DIR' in os.environ or any(
            k.startswith(('LAB_', 'WIZARD_', 'OPENW_')) and k != 'WIZARD_TB_SOURCE' for k in os.environ):
        return None
    if not args and os.isatty(0) and os.isatty(1):
        return 'tui'
    if len(args) == 2 and args[0] == '-p' and args[1].strip() and not args[1].startswith('-'):
        if os.isatty(0) or os.path.samefile('/proc/self/fd/0', '/dev/null'):
            return 'print'
    return None


# Declarations audited for this installation: session context, a duplicate
# Undercover guard (also in hooks.toml), and a switchable prompt budget.
REVIEWED_HOOKS = {
    'undercover@undercover': 'a3bb8843136adcc03f95a13cc2461a2e8c2753f987d9a16b3e910e3ecfe978af',
    'i-have-adhd@i-have-adhd': '56a32bd5074889df04d2d2ad28ad3c15167240fa4ec777ebb55841093e4b9717',
    'hold-your-horses@hold-your-horses': '18ce996a52589b8c5b4da43f5b30724fab51c67965b15bc0d8dfaae8d350f997',
}
HORSES_SCRIPT = '913dc6f1e488a93a3317a2d87f1743443055155208b0d097aca5953d153a53d8'


def supported_plugins(opts):
    # Only the reviewed plugin declarations on this machine. Never infer that a
    # plugin is harmless from its name. A changed manifest goes to native too.
    store = CONFIG / 'claude-plugins/installed'
    if store.exists() and any(store.iterdir()):
        return False
    plugins = opts.get('enabledPlugins', {})
    if not isinstance(plugins, dict):
        return False
    enabled = {k for k, v in plugins.items() if v}
    if not enabled:
        return True
    base = Path.home() / '.claude'
    index = json.loads((base / 'plugins/installed_plugins.json').read_text())['plugins']
    for key in enabled:
        installs = index[key]
        for entry in installs if isinstance(installs, list) else [installs]:
            root = Path(entry['installPath'])
            manifest = root / '.claude-plugin/plugin.json'
            if manifest.exists() and 'hooks' in json.loads(manifest.read_text()):
                return False
            hooks = root / 'hooks/hooks.json'
            if not hooks.exists():
                continue
            if hashlib.sha256(hooks.read_bytes()).hexdigest() != REVIEWED_HOOKS.get(key):
                return False
            if key == 'hold-your-horses@hold-your-horses':
                # Missing state means ON. Route to native unless this exact script is off.
                state = base / 'hold-your-horses'
                if not state.is_file() or state.read_text().partition('\n')[0].split()[:1] != ['off']:
                    return False
                if hashlib.sha256((root / 'horses.sh').read_bytes()).hexdigest() != HORSES_SCRIPT:
                    return False
            if key == 'undercover@undercover' and '/undercover/wizard/commit-guard.mjs' not in (ROOT / 'hooks.toml').read_text():
                return False
    return True


def compatible(cwd):
    """Only the reviewed global settings. Don't load or approve a project's executable configuration."""
    if any(Path('/etc', name, 'managed-settings.json').exists() for name in ('wizard', 'claude-code')):
        return False
    for folder in dict.fromkeys([cwd, *cwd.parents, Path.home()]):
        for name in ('.wizard/settings.json', '.wizard/settings.local.json', '.claude/settings.json',
                     '.claude/settings.local.json', '.wizard/hooks.toml', '.wizard/config.toml'):
            if folder == Path.home() and name in ('.wizard/hooks.toml', '.wizard/config.toml', '.claude/settings.json'):
                continue
            if (folder / name).exists():
                return False
    settings = Path.home() / '.claude/settings.json'
    opts = {}
    if settings.exists():
        opts = json.loads(settings.read_text())
        if not isinstance(opts, dict) or {'hooks', 'env', 'disableAllHooks'} & opts.keys():
            return False
        rules = opts.get('permissions', {})
        if not isinstance(rules, dict) or rules.keys() - {'allow'}:
            return False
    if not supported_plugins(opts):
        return False
    return (CONFIG / 'hooks.toml').read_bytes() == (ROOT / 'hooks.toml').read_bytes() and configuration() is not None


def configuration():
    raw = (CONFIG / 'config.toml').read_bytes()
    if hashlib.sha256(raw).hexdigest() != (ROOT / 'config.sha256').read_text().strip():
        return None
    cfg = tomllib.loads(raw.decode())
    if (cfg.get('active_provider'), cfg.get('model'), cfg.get('mode', 'genie')) != ('chatgpt', 'gpt-6.3-astra', 'genie'):
        return None
    if any(cfg.get(key) for key in ('permissions', 'gates', 'self_check', 'plan_first', 'continuous', 'code_mode', 'omakase')):
        return None
    return cfg


class Hooks:
    """The installed session_start and execute hooks. No project hooks, rewrites or arbitrary matchers."""
    def __init__(self, cwd):
        self.cwd = cwd
        self.entries = tomllib.loads((ROOT / 'hooks.toml').read_text())['hooks']
        for h in self.entries:
            if (set(h) - {'event', 'command', 'timeout_secs', 'matcher'} or
                    (h['event'], h.get('matcher')) not in {('session_start', None), ('pre_tool_use', 'execute'), ('post_tool_use', 'execute')}):
                raise LabError('unsupported hook')

    def __call__(self, event, command=None, **more):
        payload = dict(event=event, cwd=str(self.cwd), tool_name='execute' if command else None,
                       args={'command': command} if command else None, **more)
        notes = []
        for h in self.entries:
            if h['event'] != event:
                continue
            try:
                result = subprocess.run(h['command'], shell=True, cwd=self.cwd, text=True, capture_output=True,
                                        input=json.dumps(payload), timeout=h.get('timeout_secs', 60))
            except (subprocess.TimeoutExpired, OSError) as e:
                raise LabError(f'{event}: {e}') from e
            if result.returncode:
                raise LabError(result.stderr.strip() or f'{event} hook exited {result.returncode}')
            if result.stdout.strip():
                if event == 'pre_tool_use':
                    raise LabError('pre_tool_use returned an unsupported directive; command not run')
                notes.append(result.stdout.strip())
        return '\n'.join(notes)


def rules(cwd):
    paths = [Path.home() / '.claude/CLAUDE.md', CONFIG / 'WIZARD.md']
    for folder in (*reversed(cwd.parents), cwd):
        for name in ('WIZARD.md', 'AGENTS.md', 'CLAUDE.md', '.claude/CLAUDE.md'):
            path = folder / name
            if path.is_file():
                paths.append(path)
                break
        paths.append(folder / 'CLAUDE.local.md')
    return '\n'.join(f'{path}:\n{path.read_text()}' for path in paths if path.is_file())


def profile(cwd, hooks):
    cfg = configuration()
    if not cfg:
        raise LabError('settings changed; restart Wizard')
    timeout = cfg['shell']['timeout_secs']
    return dict(json.loads((ROOT / 'deferred.json').read_text()), effort=cfg['reasoning_effort'],
                steps=cfg['max_steps'], depth=cfg['subagent_max_depth'], timeout=timeout, max_timeout=timeout,
                rules=rules(cwd) + '\n' + hooks('session_start'))


class DailyServer(acp.Server):
    def __init__(self, model, provider, spec, out):
        super().__init__(model, provider, spec, out)
        self.cwd = Path.cwd()
        self.source.hooks = Hooks(self.cwd)

    def new(self, params):
        if Path(params['cwd']).resolve() != self.cwd or not compatible(self.cwd):
            raise LabError('start Wizard in the new project')
        self.spec = profile(self.cwd, self.source.hooks)
        return super().new(params)

    def load(self, params):
        run = Run(params['sessionId'])
        if run.head['dir'] != str(self.cwd) or run.head.get('parent') or not compatible(self.cwd):
            raise LabError('resume the root in its original project')
        return super().load(params)

    def prompt(self, params):
        if not compatible(self.cwd):
            raise LabError('policy changed; restart Wizard')
        return super().prompt(params)

    def steer(self, params):
        if not compatible(self.cwd):
            raise LabError('policy changed; restart Wizard')
        return super().steer(params)

    def configure(self, params):
        if params['configId'] != 'model' or params['value'] != self.model:
            raise LabError('unsupported in Lab; restart with WIZARD_NATIVE=1 for native settings')
        return super().configure(params)

    # The transport dispatches through a table of unbound methods.
    CALLS = {**acp.Server.CALLS, 'session/new': new, 'session/load': load,
             'session/prompt': prompt, '_wizard/steer': steer, 'session/set_config_option': configure}


def headless(prompt):
    source = Wizard('chatgpt')
    source.hooks = Hooks(Path.cwd())
    try:
        spec = profile(Path.cwd(), source.hooks)
        run = create(prompt, '.', 'gpt-6.3-astra', spec, 'chatgpt')
        with Driver(run, source) as driver:
            status = driver.finish()
    finally:
        source.close()
    info = run.info()
    if status != 'done' or info['passed'] is False:
        raise LabError(info['error'] or status)
    print(info['answer'])


def main(bridge=False):
    args = sys.argv[1:]
    resume = Path(sys.argv[0]).name == 'wizard-daily'
    if resume and (len(args) != 1 or not re.fullmatch('r[1-9][0-9]*', args[0])):
        raise LabError('usage: wizard-daily rN')
    if bridge and args == ['--version']:
        print('wizard python-lab')
        return
    if bridge:
        if args != ['acp'] or not compatible(Path.cwd()):
            raise LabError('unsupported Lab session; restart with WIZARD_NATIVE=1')
    else:
        try:
            mode = route([] if resume else args)
            if not mode or not compatible(Path.cwd()) or not os.access(ROOT / 'sample', os.X_OK):
                mode = None
        except (OSError, KeyError, TypeError, ValueError):
            mode = None
        if not mode and resume:
            raise LabError('cannot resume this Lab session here')
        if not mode:
            os.execv(NATIVE, [str(NATIVE), *args])
    os.environ.update(LAB_WIZARD=str(ROOT / 'sample'), LAB_HOME=str(ROOT / 'sessions'), WIZARD_NATIVE='1')
    if bridge:
        os.environ.pop('WIZARD_BIN', None)
        with at_work():
            return acp.main(SimpleNamespace(model='gpt-6.3-astra', provider='chatgpt', harness=None, set=[]), DailyServer)
    if mode == 'tui':
        tui = NATIVE.with_name('wizard-tui')
        os.environ.update(WIZARD_BIN=str(ROOT / 'bridge'), WIZARD_TUI_RESUME='wizard-daily')
        os.execv(tui, [str(tui), *([f"--resume={args[0]}"] if resume else [])])
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    with at_work():
        headless(args[1])


def entry(bridge=False):
    try:
        return main(bridge)
    except (LabError, core.BadHarness, OSError) as error:
        print(f'wizard lab: {error}', file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 130
