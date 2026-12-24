import re

from .errors import Invalid, NotFound


class Projects:
    def __init__(self, db, users):
        self.db, self.users = db, users
        self._ids = {}

    def add(self, slug, title):
        if not re.fullmatch(r"[a-z][a-z0-9-]*", slug) or self.db.one("SELECT 1 FROM projects WHERE tenant = ? AND slug = ?", slug):
            raise Invalid(slug)
        pid = self.db.next_id("projects")
        self.db.run("INSERT INTO projects (tenant, id, slug, title) VALUES (?, ?, ?, ?)", pid, slug, title)
        return pid

    def id_of(self, slug, writable=False):
        pid = self._ids.get(slug)
        if pid is None:
            row = self.db.one("SELECT id FROM projects WHERE tenant = ? AND slug = ?", slug)
            if not row:
                raise NotFound(slug)
            pid = self._ids[slug] = row[0]
        if writable and self.db.one("SELECT archived FROM projects WHERE tenant = ? AND id = ?", pid)[0]:
            raise Invalid(f"{slug} is archived")
        return pid

    def archive(self, actor, slug):
        self.users.require_admin(actor)
        self.db.run("UPDATE projects SET archived = 1 WHERE tenant = ? AND id = ?", self.id_of(slug))

    def delete(self, actor, slug):
        self.users.require_admin(actor)
        self.db.run("DELETE FROM projects WHERE tenant = ? AND id = ?", self.id_of(slug))
        del self._ids[slug]

    def listing(self):
        return self.db.q("SELECT p.slug, p.title, p.archived, COUNT(i.id) FROM projects p "
                         "LEFT JOIN issues i ON i.tenant = p.tenant AND i.project_id = p.id "
                         "WHERE p.tenant = ? GROUP BY p.id ORDER BY p.slug")
