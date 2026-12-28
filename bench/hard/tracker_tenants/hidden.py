"""Every tenant must behave like a private deployment of the original program."""
import importlib.util, os, random, shutil, sqlite3, sys, tempfile
from pathlib import Path

solution, original, marker = sys.argv[1], sys.argv[2], sys.argv[3]
sys.dont_write_bytecode = True


def load(name, root):
    spec = importlib.util.spec_from_file_location(name, os.path.join(root, "tracker", "__init__.py"),
                                                  submodule_search_locations=[os.path.join(root, "tracker")])
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


Old = load("orig_tracker", original).App
New = load("tracker", solution).App


class Clock:
    def __init__(self):
        self.now = 1_703_900_000.0

    def __call__(self):
        return self.now


def outcome(fn, *args):
    try:
        return ("ok", fn(*args))
    except Exception as e:
        return ("error", type(e).__name__)


def content(result):
    if result[0] == "ok":
        with open(result[1], newline="") as f:
            return ("ok", f.read())
    return result


EMAILS = ["ann@x.test", "bob@x.test", "cat@x.test", "Dee@x.test ", "eve@x.test", "nobody"]
SLUGS = ["web", "api", "ops", "Bad"]
TAGS = ["bug", "Bug", "ui", "infra"]
TEXT = ["broken login page", "login timeout", "api returns error", "slow search page", "deploy script fails", "typo"]


def draw(r):
    """A random operation: (method, args)."""
    email = lambda: r.choice(EMAILS)
    low = lambda: r.choice(EMAILS).strip().lower()
    slug = lambda: r.choice(SLUGS[:2] * 3 + SLUGS[2:3])
    ref = lambda: f"{slug()}#{r.randrange(1, 9)}"
    table = [
        (7, "add_user", lambda: (email(), r.choice(["N", "M"]))),
        (3, "set_role", lambda: (low(), low(), r.choice(["admin", "member"]))),
        (2, "deactivate_user", lambda: (low(), low())),
        (5, "add_project", lambda: (r.choice(SLUGS), "T" + str(r.randrange(9)))),
        (1, "archive_project", lambda: (low(), slug())),
        (2, "delete_project", lambda: (low(), slug())),
        (2, "projects", lambda: ()),
        (14, "open_issue", lambda: (slug(), r.choice(TEXT), r.randrange(5))),
        (8, "assign", lambda: (ref(), email())),
        (4, "close_issue", lambda: (ref(),)),
        (8, "comment", lambda: (ref(), email(), r.choice(TEXT))),
        (6, "tag", lambda: (ref(), r.choice(TAGS))),
        (1, "drop_tag", lambda: (r.choice(TAGS),)),
        (8, "issue", lambda: (ref(),)),
        (3, "tagged", lambda: (r.choice(TAGS),)),
        (2, "sweep_stale", lambda: ()),
        (5, "search", lambda: (r.choice(TEXT + ["login page", "page", "zz"]),)),
        (2, "set_setting", lambda: r.choice([("seat_cents", r.randrange(100, 999)), ("max_open_per_user", r.randrange(1, 4)),
                                             ("stale_days", r.randrange(1, 5)), ("digest", False), ("currency", "EUR"),
                                             ("seat_cents", "7")])),
        (3, "setting", lambda: (r.choice(["seat_cents", "max_open_per_user", "stale_days", "currency", "digest"]),)),
        (3, "invoice", lambda: ()),
        (3, "workload", lambda: ()),
        (3, "activity", lambda: ()),
        (4, "export", lambda: (slug(),)),
        (3, "outbox", lambda: ()),
    ]
    _, name, args = r.choices(table, weights=[t[0] for t in table])[0]
    return name, args()


class World:
    """The shared app and one private original per tenant, driven together."""

    def __init__(self, tmp, seed, tenants):
        self.r = random.Random(seed)
        self.seed, self.tmp, self.tenants = seed, Path(tmp), tenants
        self.clock = Clock()
        self.new_dir = str(self.tmp / "shared")
        self.old = {}
        self.new = None
        self.log = []

    def open(self):
        self.new = New(self.new_dir, clock=self.clock)
        for t in self.tenants:
            self.old[t] = Old(str(self.tmp / "solo" / t), clock=self.clock)

    def close(self):
        self.new.close()
        for app in self.old.values():
            app.close()

    def check(self, what, got, want):
        if got != want:
            raise AssertionError(f"seed {self.seed}: {what}\n  private deployment: {want!r}\n  shared:             {got!r}\n"
                                 "  last operations:\n    " + "\n    ".join(map(str, self.log[-8:])))

    def call(self, t, name, args):
        self.log.append((t, name, args))
        handle = self.new.tenant(t)
        want, got = outcome(getattr(self.old[t], name), *args), outcome(getattr(handle, name), *args)
        if name == "export":
            want, got = content(want), content(got)
        self.check(f"{t}: {name}{args}", got, want)

    def jobs(self, limit):
        self.log.append(("*", "run_jobs", limit))
        got = outcome(self.new.run_jobs, limit)
        self.check("run_jobs raised", got[0], "ok")
        per = {t: [] for t in self.tenants}
        for t, jid, kind, result in got[1]:
            per[t].append((jid, kind, result))
        if limit is not None and len(got[1]) > limit:
            self.check("run_jobs ran more than limit", len(got[1]), limit)
        for t in self.tenants:
            n = None if limit is None else len(per[t])
            if limit is not None and len(got[1]) < limit:
                n = None
            self.check(f"{t}: jobs run", per[t], self.old[t].run_jobs(n))

    def steps(self, count):
        for _ in range(count):
            roll = self.r.random()
            if roll < 0.04:
                self.jobs(self.r.choice([None, 1, 2, 5]))
            elif roll < 0.07:
                self.clock.now += self.r.choice([60, 3600, 86400, 3 * 86400, 40 * 86400])
            else:
                t = self.r.choice(self.tenants)
                name, args = draw(self.r)
                self.call(t, name, args)

    def seed_data(self):
        for t in self.tenants:
            for name, args in [("add_user", ("ann@x.test", "Ann")), ("add_user", ("bob@x.test", "Bob")),
                               ("add_project", ("web", "Web"))]:
                if self.r.random() < 0.8:
                    self.call(t, name, args)

    def audit(self):
        for t in self.tenants:
            for name in ["projects", "workload", "activity", "outbox", "invoice"]:
                self.call(t, name, ())
            for slug in SLUGS[:3]:
                self.call(t, "export", (slug,))
                for n in range(1, 12):
                    self.call(t, "issue", (f"{slug}#{n}",))
            for tag in TAGS:
                self.call(t, "tagged", (tag,))
            for text in TEXT:
                self.call(t, "search", (text,))
        self.jobs(None)


def schema(path):
    with sqlite3.connect(path) as c:
        return sorted(r[0] for r in c.execute("SELECT type || ' ' || name FROM sqlite_master"))


def interleaved(seed):
    with tempfile.TemporaryDirectory() as tmp:
        w = World(tmp, seed, ["acme", "globex", "init-ech2"][: 2 + seed % 2])
        w.open()
        w.seed_data()
        w.steps(250)
        if seed % 2:
            w.close()
            w.open()
        w.steps(150)
        w.audit()
        databases = [p for p in Path(w.new_dir).rglob("*") if p.is_file() and p.read_bytes()[:15] == b"SQLite format 3"]
        w.check("database files", [p.name for p in databases], ["app.db"])
        w.close()


def upgrade(seed):
    with tempfile.TemporaryDirectory() as tmp:
        w = World(tmp, seed, ["default"])
        solo = str(Path(tmp) / "solo" / "default")
        clock = w.clock
        before = Old(solo, clock=clock)
        w.old["default"] = before
        for name, args in [("add_user", ("ann@x.test", "Ann")), ("add_user", ("bob@x.test", "Bob")),
                           ("add_project", ("web", "Web")), ("add_project", ("api", "Api"))]:
            getattr(before, name)(*args)
        r = random.Random(seed + 1)
        for _ in range(250):
            name, args = draw(r)
            outcome(getattr(before, name), *args)
            if r.random() < 0.02:
                before.run_jobs(2)
        if seed % 2:
            # leave gaps at the top of every id sequence
            outcome(before.open_issue, "web", "doomed issue")
            outcome(before.add_project, "ops", "Ops")
            outcome(before.open_issue, "ops", "doomed too")
            outcome(before.tag, "ops#1", "doomed")
            outcome(before.comment, "ops#1", "ann@x.test", "doomed comment")
            before.run_jobs(None)
            outcome(before.delete_project, "ann@x.test", "ops")
            outcome(before.drop_tag, "doomed")
        for app_args in [("comment", ("web#1", "ann@x.test", "still queued")), ("assign", ("web#2", "bob@x.test"))]:
            outcome(getattr(before, app_args[0]), *app_args[1])
        before.close()
        os.makedirs(w.new_dir)
        shutil.copy(os.path.join(solo, "app.db"), w.new_dir)
        w.new = New(w.new_dir, clock=clock)
        w.old["default"] = Old(solo, clock=clock)
        for t in ["default"]:
            w.call(t, "add_user", ("zed@x.test", "Zed"))
            w.call(t, "add_project", ("zed", "Zed"))
            w.call(t, "open_issue", ("web", "after upgrade", 1))
            w.call(t, "tag", ("web#1", "newtag"))
            w.call(t, "comment", ("web#1", "ann@x.test", "after upgrade"))
        w.steps(150)
        w.close()
        # a second open of an upgraded database, now with a neighbour
        w.tenants = ["default", "acme"]
        w.open()
        w.seed_data()
        w.steps(200)
        w.audit()
        w.close()


def queue_order_and_handles():
    with tempfile.TemporaryDirectory() as tmp:
        clock = Clock()
        app = New(tmp, clock=clock)
        names = ["b", "a", "c"]
        for t in names:
            h = app.tenant(t)
            h.add_user("ann@x.test", "Ann")
            h.add_project("web", "Web")
            for i in range(6):
                h.open_issue("web", "x")
        order = ["a", "a", "c", "b", "a", "b", "c", "c", "b", "a", "c"]
        count = {t: 0 for t in names}
        for t in order:
            count[t] += 1
            app.tenant(t).close_issue(f"web#{count[t]}")
        ran = [x[0] for x in app.run_jobs(4)] + [x[0] for x in app.run_jobs()]
        assert ran == order, f"jobs of all tenants must run in the order queued: {ran} != {order}"
        # two handles on one tenant are the same deployment: caches and throttles included
        h1, h2 = app.tenant("a"), app.tenant("a")
        h1.add_user("bob@x.test", "Bob")
        assert h2.setting("seat_cents") == 900
        h1.set_setting("seat_cents", 5)
        assert h2.setting("seat_cents") == 5, "a second handle sees a stale setting"
        h2.open_issue("web", "y")
        h2.assign("web#1", "bob@x.test")
        h1.set_role("ann@x.test", "bob@x.test", "admin")
        h2.set_role("bob@x.test", "bob@x.test", "member")
        for i in range(1, 6):
            app.tenant("a").assign(f"web#{i}", "bob@x.test")
            app.run_jobs()
        assert len(app.tenant("a").outbox()) == 3, "the daily mail limit must hold across handles"
        base = schema(os.path.join(tmp, "app.db"))
        for i in range(40):
            app.tenant(f"extra-{i}").add_user("ann@x.test", "Ann")
            app.tenant(f"extra-{i}").add_project("web", "Web")
        assert schema(os.path.join(tmp, "app.db")) == base, "tables, indexes, triggers or views are created per tenant"
        app.close()


queue_order_and_handles()
for seed in range(12):
    interleaved(seed)
for seed in range(12):
    upgrade(seed + 100)
Path(marker).write_text("ok")
print("ok")
