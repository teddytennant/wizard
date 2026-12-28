from .errors import NotFound


class Notify:
    def __init__(self, db, settings, jobs, clock):
        self.db, self.settings, self.clock = db, settings, clock
        self.sent_today = {}
        jobs.handler("notify", self.notify)
        jobs.handler("stale", self.stale)

    def send(self, recipient, subject):
        day = int(self.clock() // 86400)
        key = (recipient, day)
        if self.sent_today.get(key, 0) >= 3:
            return "throttled"
        self.sent_today[key] = self.sent_today.get(key, 0) + 1
        self.db.run("INSERT INTO outbox (tenant, id, recipient, subject, at) VALUES (?, ?, ?, ?, ?)",
                    self.db.next_id("outbox"), recipient, subject, self.clock())
        return "sent"

    def _issue(self, iid):
        row = self.db.one("SELECT p.slug, i.number, u.email FROM issues i JOIN projects p ON p.tenant = i.tenant AND p.id = i.project_id "
                          "LEFT JOIN users u ON u.tenant = i.tenant AND u.id = i.assignee_id WHERE i.tenant = ? AND i.id = ?", iid)
        if not row:
            raise NotFound(str(iid))
        return row

    def notify(self, payload):
        slug, number, email = self._issue(payload["issue"])
        if email is None:
            return "nobody"
        return self.send(email, f"{slug}#{number} {payload['what']}")

    def stale(self, payload):
        slug, number, email = self._issue(payload["issue"])
        admin = self.db.one("SELECT email FROM users WHERE tenant = ? AND role = 'admin' AND active ORDER BY id")
        return self.send(email or admin[0], f"{slug}#{number} is stale")

    def outbox(self):
        return self.db.q("SELECT id, recipient, subject FROM outbox WHERE tenant = ? ORDER BY id")
