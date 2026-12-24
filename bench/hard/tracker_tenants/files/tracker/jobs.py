import json

from .db import dumps


class Jobs:
    MAX_ATTEMPTS = 3

    def __init__(self, db):
        self.db = db
        self.handlers = {}

    def handler(self, kind, fn):
        self.handlers[kind] = fn

    def push(self, kind, payload, dedupe=None):
        """Queue a job. A job with the same dedupe key that is still queued absorbs this one."""
        if dedupe is not None and self.db.one("SELECT 1 FROM jobs WHERE dedupe = ?", dedupe):
            return False
        self.db.run("INSERT INTO jobs (kind, payload, dedupe) VALUES (?, ?, ?)", kind, dumps(payload), dedupe)
        return True

    def run(self, limit=None):
        """Run queued jobs oldest first. A failing job is retried later, at most MAX_ATTEMPTS times."""
        done = []
        failed = set()
        while limit is None or len(done) < limit:
            rows = self.db.q("SELECT id, kind, payload, attempts FROM jobs ORDER BY attempts, id")
            row = next((r for r in rows if r[0] not in failed), None)
            if row is None:
                break
            jid, kind, payload, attempts = row
            try:
                with self.db.transaction():
                    self.db.run("DELETE FROM jobs WHERE id = ?", jid)
                    result = self.handlers[kind](json.loads(payload))
            except Exception as error:
                failed.add(jid)
                self.db.run("UPDATE jobs SET attempts = ? WHERE id = ?", attempts + 1, jid)
                if attempts + 1 >= self.MAX_ATTEMPTS:
                    self.db.run("DELETE FROM jobs WHERE id = ?", jid)
                result = f"failed: {type(error).__name__}"
            done.append((jid, kind, result))
        return done
