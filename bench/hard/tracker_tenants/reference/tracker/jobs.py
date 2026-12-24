import json

from .db import dumps


class Jobs:
    MAX_ATTEMPTS = 3

    def __init__(self, db, handlers=None):
        self.db = db
        self.handlers = handlers if handlers is not None else {}

    def handler(self, kind, fn):
        self.handlers[kind] = fn

    def push(self, kind, payload, dedupe=None):
        """Queue a job. A job with the same dedupe key that is still queued absorbs this one."""
        if dedupe is not None and self.db.one("SELECT 1 FROM jobs WHERE tenant = ? AND dedupe = ?", dedupe):
            return False
        self.db.run("INSERT INTO jobs (tenant, id, kind, payload, dedupe) VALUES (?, ?, ?, ?, ?)",
                    self.db.next_id("jobs"), kind, dumps(payload), dedupe)
        return True


def run_queue(db, services, limit=None):
    """Run queued jobs of every tenant, oldest first. A failing job is retried later."""
    done = []
    failed = set()
    while limit is None or len(done) < limit:
        rows = db.q("SELECT pos, tenant, id, kind, payload, attempts FROM jobs ORDER BY attempts, pos")
        row = next((r for r in rows if r[0] not in failed), None)
        if row is None:
            break
        pos, tenant, jid, kind, payload, attempts = row
        handlers = services(tenant).jobs.handlers
        try:
            with db.transaction():
                db.run("DELETE FROM jobs WHERE pos = ?", pos)
                result = handlers[kind](json.loads(payload))
        except Exception as error:
            failed.add(pos)
            db.run("UPDATE jobs SET attempts = ? WHERE pos = ?", attempts + 1, pos)
            if attempts + 1 >= Jobs.MAX_ATTEMPTS:
                db.run("DELETE FROM jobs WHERE pos = ?", pos)
            result = f"failed: {type(error).__name__}"
        done.append((tenant, jid, kind, result))
    return done
