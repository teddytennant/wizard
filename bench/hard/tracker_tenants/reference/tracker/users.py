import functools

from .errors import Denied, Invalid, NotFound


class Users:
    def __init__(self, db):
        self.db = db
        self.lookup = functools.lru_cache(maxsize=256)(self._lookup)

    def _lookup(self, email):
        row = self.db.one("SELECT id, name, role, active FROM users WHERE tenant = ? AND email = ?", email)
        if not row:
            raise NotFound(email)
        return row

    def add(self, email, name):
        email = email.strip().lower()
        if "@" not in email or self.db.one("SELECT 1 FROM users WHERE tenant = ? AND email = ?", email):
            raise Invalid(email)
        role = "admin" if not self.db.one("SELECT 1 FROM users WHERE tenant = ?") else "member"
        uid = self.db.next_id("users")
        self.db.run("INSERT INTO users (tenant, id, email, name, role) VALUES (?, ?, ?, ?, ?)", uid, email, name, role)
        return uid

    def id_of(self, email):
        uid, _, _, active = self.lookup(email.strip().lower())
        if not active:
            raise Denied(email)
        return uid

    def require_admin(self, email):
        _, _, role, active = self.lookup(email.strip().lower())
        if role != "admin" or not active:
            raise Denied(email)

    def set_role(self, actor, email, role):
        self.require_admin(actor)
        self.lookup(email)
        self.db.run("UPDATE users SET role = ?2 WHERE tenant = ?1 AND email = ?3", role, email)
        self.lookup.cache_clear()

    def deactivate(self, actor, email):
        self.require_admin(actor)
        uid = self.lookup(email)[0]
        with self.db.transaction():
            self.db.run("UPDATE users SET active = 0 WHERE tenant = ? AND id = ?", uid)
            self.db.run("UPDATE issues SET assignee_id = NULL WHERE tenant = ? AND assignee_id = ? AND state = 'open'", uid)
        self.lookup.cache_clear()

    def seats(self):
        return self.db.one("SELECT COUNT(*) FROM users WHERE tenant = ? AND active")[0]
