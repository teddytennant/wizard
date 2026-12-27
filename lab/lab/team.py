"""One scheduler per experiment. Never hold a model slot while waiting for descendants."""
from contextlib import contextmanager
import threading

from . import apply, audit
from .files import Files
from .run import Driver, fork
from .store import LabError, Run


class Job:
    def __init__(self, parent, child, team, message):
        self.child, self.message = child, message
        self.driver = Driver(child, parent.source, team=team)
        self.before = child.info()['own_usd']
        self.error = None
        self.thread = threading.Thread(target=self.work)

    def work(self):
        try:
            with self.driver as driver:
                if self.message:
                    driver.say(self.message)
                if driver.drive() == 'done' and self.child.head['check']:
                    audit.check_worker(driver)
        except Exception as error:
            self.error = str(error)

    def cancel(self):
        if self.thread.is_alive():
            self.driver.cancel()


def report(child):
    info, head = child.info(), child.head
    details = {k: info[k] for k in ('id', 'status', 'passed', 'secs', 'own_usd', 'error')}
    details.update(role=head['role'], answer=info['answer'][:1800])
    if final := head.get('final'):
        details['revision'] = final['tree']
        details['changed'] = list(Files(child).diff(head['start']['tree'], final['tree']))[:30]
    if info['passed'] is not None:
        check = next(e for e in reversed(child.log()) if e['kind'] == 'check')
        details.update(check=check['command'], output=check['text'][-800:])
    return details


def family(root):
    """Walk assignments, not inherited events on ordinary forks."""
    yield root
    for event in root.log():
        if event['kind'] == 'assignment':
            try:
                child = Run(event['agent'])
            except LabError:  # a copy may have been removed
                continue
            if child.head.get('parent') == root.id:
                yield from family(child)


def recover(run):
    """A crash can leave the worker's last reply on disk but not its charge in its parent's log."""
    log = run.log()
    recorded = {}
    for event in log:
        if event['kind'] == 'spent' and 'agent' in event:
            key = event['agent']
            recorded[key] = recorded.get(key, 0) + event['usd']
    for event in log:
        if event['kind'] != 'assignment':
            continue
        key = event['agent']
        try:
            child = Run(key)
        except LabError:
            continue
        if child.head.get('parent') != run.id:
            continue
        child.acquire()
        try:
            recover(child)
            missing = round(child.info()['own_usd'] - recorded.get(key, 0), 6)
            if missing > 0:
                run.append({'kind': 'spent', 'agent': key, 'usd': missing, 'recovered': True})
        finally:
            child.release()


class Team:
    def __init__(self, root):
        self.root, self.h = root, root.run.harness
        self.lock = threading.Lock()
        self.slots = threading.BoundedSemaphore(self.h['concurrency'])
        self.count = self.tokens = self.spent = 0
        for run in family(root.run):
            self.count += run is not root.run
            for event in run.log():
                if event['kind'] == 'reply':
                    self.tokens += event['usage']['prompt'] + event['usage']['output']
        self.reserve = 1 - self.h['reserve_pct'] / 100

    def until(self, driver):
        if not self.root.max_secs:
            return float('inf')
        return self.root.started + self.root.max_secs * self.share(driver)

    def share(self, driver):
        # Review is part of integration. It may use the reserve, workers may not.
        return 1 if driver is self.root or driver.run.head.get('role') == 'reviewer' else self.reserve

    @contextmanager
    def slot(self, driver):
        while not self.slots.acquire(timeout=.1):
            if driver.stop.is_set() or driver.left() <= 0:
                raise KeyboardInterrupt
        try:
            if driver.stop.is_set() or driver.left() <= 0:
                raise KeyboardInterrupt
            yield
        finally:
            self.slots.release()

    def exhausted(self, driver):
        share = self.share(driver)
        with self.lock:
            if self.root.max_usd and self.spent >= self.root.max_usd * share:
                return 'out of money'
            if self.h['max_tokens'] and self.tokens >= self.h['max_tokens'] * share:
                return 'out of tokens'

    def record(self, driver, event):
        with self.lock:
            if event['kind'] == 'reply':
                self.tokens += event['usage']['prompt'] + event['usage']['output']
                self.spent += event['usd'] or 0
            elif event['kind'] == 'spent' and 'agent' not in event:
                self.spent += event['usd']

    def collect(self, parent):
        finished = []
        for key, job in list(parent.children.items()):
            if not job.thread.is_alive():
                self.join(parent, key)
                finished.append(key)
        return finished

    def close(self, parent):
        for job in list(parent.children.values()):
            job.cancel()
        for key in list(parent.children):
            self.join(parent, key)

    def join(self, parent, key):
        job = parent.children[key]
        try:
            job.thread.join()
        except KeyboardInterrupt:
            job.cancel()
            raise
        del parent.children[key]
        usd = round(job.child.info()['own_usd'] - job.before, 6)
        parent.usd += usd
        parent.add({'kind': 'spent', 'agent': key, 'usd': usd, 'error': job.error})

    def launch(self, parent, task, role, check):
        if role not in ('engineer', 'reviewer') or not isinstance(check, str):
            raise LabError('expected engineer or reviewer and an optional check command')
        depth = parent.run.head.get('depth', 0) + 1
        if depth > self.h['depth'] or parent.run.head.get('role') == 'reviewer':
            raise LabError('delegation unavailable')
        if task.strip() == parent.run.info()['task'].strip():
            raise LabError('do not delegate your identical assignment')
        with self.lock:
            if self.count >= self.h['agents']:
                raise LabError('agent limit reached')
            self.count += 1
        worker = self.h['worker']
        changes = {'tools': ['bash', 'edit'] if role == 'engineer' and worker == 'engineer' else ['bash'],
                   'adaptive': worker == 'adaptive' and role == 'engineer', 'finish': ''}
        child = fork(parent.run, changes=changes, assignment=task, depth=depth, role=role, check=check)
        parent.add({'kind': 'assignment', 'agent': child.id, 'role': role, 'task': task, 'check': check})
        return child

    def command(self, parent, args):
        action, key = args.get('action', 'start'), args.get('id')
        known = [e['agent'] for e in parent.log if e['kind'] == 'assignment']
        if action == 'send':
            if key not in known or key not in parent.children or not parent.children[key].thread.is_alive():
                raise LabError('not running; use resume')
            if not isinstance(args.get('task'), str) or not args['task'].strip():
                raise LabError('send needs a message in task')
            Run(key).leave({'kind': 'user', 'text': args['task']})
            return {'queued': key}
        if action == 'list':
            return [{'id': k, 'status': 'active' if k in parent.children else Run(k).info()['status']} for k in known]
        if action != 'start':
            if key not in known or (child := Run(key)).head.get('parent') != parent.run.id:
                raise LabError('not a direct child')
        if action in ('start', 'resume'):
            if parent.stop.is_set() or parent.left() <= 0:
                raise KeyboardInterrupt
            task = args['task']
            if not isinstance(task, str) or not task.strip():
                raise LabError('give an assignment')
            if action == 'start':
                child = self.launch(parent, task, args.get('role', 'engineer'), args.get('check', ''))
                key = child.id
            elif key in parent.children or child.running():
                raise LabError('still running')
            job = Job(parent, child, self, task if action == 'resume' else '')
            parent.children[key] = job
            job.thread.start()
            if parent.stop.is_set():
                job.cancel()
            if args.get('background'):
                return {'started': key}
        elif action == 'stop' and key in parent.children:
            parent.children[key].cancel()
        elif action not in ('stop', 'wait', 'apply'):
            raise LabError('unknown agent action')
        if key in parent.children:
            self.join(parent, key)
        child = Run(key)
        result = report(child)
        last = next((e for e in reversed(parent.log) if e['kind'] == 'spent' and e.get('agent') == key), {})
        if last.get('error'):
            raise LabError(f"{key} failed: {last['error']}")
        if action == 'apply':
            if not child.head.get('final') or Files(child).save()['tree'] != result['revision']:
                raise LabError('child changed after its last snapshot; resume and verify it')
            if child.head['role'] == 'reviewer' or result['status'] != 'done' or result['passed'] is False or child.head['check'] and not result['passed']:
                raise LabError('only finished engineers without a failed or missing gate can be applied')
            result['applied'] = apply.apply(child)
            parent.add({'kind': 'integration', 'agent': key, 'revision': result['revision']})
        return result
