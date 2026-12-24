from .errors import Invalid, NotFound


class Issues:
    def __init__(self, db, users, projects, settings, search, jobs, clock):
        self.db, self.users, self.projects = db, users, projects
        self.settings, self.search, self.jobs, self.clock = settings, search, jobs, clock

    def resolve(self, ref):
        """'slug#number' -> issue id"""
        slug, _, number = ref.partition("#")
        row = self.db.one("SELECT id FROM issues WHERE tenant = ? AND project_id = ? AND number = ?",
                          self.projects.id_of(slug), int(number or 0))
        if not row:
            raise NotFound(ref)
        return row[0]

    def open(self, slug, title, points=0):
        pid = self.projects.id_of(slug, writable=True)
        with self.db.transaction():
            number = self.db.one("SELECT next_number FROM projects WHERE tenant = ? AND id = ?", pid)[0]
            self.db.run("UPDATE projects SET next_number = next_number + 1 WHERE tenant = ? AND id = ?", pid)
            iid = self.db.next_id("issues")
            self.db.run("INSERT INTO issues (tenant, id, project_id, number, title, points, updated) "
                        "VALUES (?, ?, ?, ?, ?, ?, ?)", iid, pid, number, title, points, self.clock())
            self.search.index(iid, title)
        return iid, f"{slug}#{number}"

    def assign(self, ref, email):
        iid = self.resolve(ref)
        uid = self.users.id_of(email)
        held = self.db.one("SELECT COUNT(*) FROM issues WHERE tenant = ? AND assignee_id = ? AND state = 'open' AND id != ?", uid, iid)[0]
        if held >= self.settings.get("max_open_per_user"):
            raise Invalid(f"{email} has too many open issues")
        self.db.run("UPDATE issues SET assignee_id = ?2, updated = ?3 WHERE tenant = ?1 AND id = ?4", uid, self.clock(), iid)
        self.jobs.push("notify", {"issue": iid, "what": "assigned"}, dedupe=f"assigned:{iid}:{uid}")

    def close(self, ref):
        iid = self.resolve(ref)
        changed = self.db.run("UPDATE issues SET state = 'closed', updated = ?2 WHERE tenant = ?1 AND id = ?3 AND state = 'open'",
                              self.clock(), iid).rowcount
        if changed:
            self.jobs.push("notify", {"issue": iid, "what": "closed"})
        return bool(changed)

    def comment(self, ref, email, body):
        iid = self.resolve(ref)
        uid = self.users.id_of(email)
        cid = self.db.next_id("comments")
        self.db.run("INSERT INTO comments (tenant, id, issue_id, author_id, body, at) VALUES (?, ?, ?, ?, ?, ?)",
                    cid, iid, uid, body, self.clock())
        self.search.index(iid, body)
        self.jobs.push("notify", {"issue": iid, "what": "comment", "by": uid}, dedupe=f"comment:{iid}")
        return cid

    def tag(self, ref, name):
        iid = self.resolve(ref)
        row = self.db.one("SELECT id FROM tags WHERE tenant = ? AND name = ?", name)
        if row:
            tid = row[0]
        else:
            tid = self.db.next_id("tags")
            self.db.run("INSERT INTO tags (tenant, id, name) VALUES (?, ?, ?)", tid, name)
        self.db.run("INSERT OR IGNORE INTO issue_tags VALUES (?, ?, ?)", iid, tid)
        return tid

    def drop_tag(self, name):
        return self.db.run("DELETE FROM tags WHERE tenant = ? AND name = ?", name).rowcount

    def show(self, ref):
        iid = self.resolve(ref)
        title, state, points, who = self.db.one(
            "SELECT i.title, i.state, i.points, u.email FROM issues i LEFT JOIN users u ON u.tenant = i.tenant AND u.id = i.assignee_id "
            "WHERE i.tenant = ? AND i.id = ?", iid)
        tags = [r[0] for r in self.db.q("SELECT t.name FROM tags t JOIN issue_tags it ON it.tenant = t.tenant AND it.tag_id = t.id "
                                        "WHERE it.tenant = ? AND it.issue_id = ? ORDER BY t.name", iid)]
        comments = self.db.q("SELECT c.id, u.email, c.body FROM comments c JOIN users u ON u.tenant = c.tenant AND u.id = c.author_id "
                             "WHERE c.tenant = ? AND c.issue_id = ? ORDER BY c.id", iid)
        return {"id": iid, "title": title, "state": state, "points": points, "assignee": who,
                "tags": tags, "comments": comments}

    def tagged(self, name):
        rows = self.db.q("SELECT p.slug || '#' || i.number FROM issue_tags it JOIN tags t ON t.tenant = it.tenant AND t.id = it.tag_id "
                         "JOIN issues i ON i.tenant = it.tenant AND i.id = it.issue_id "
                         "JOIN projects p ON p.tenant = i.tenant AND p.id = i.project_id "
                         "WHERE it.tenant = ? AND t.name = ? ORDER BY i.id", name)
        return [r[0] for r in rows]

    def sweep_stale(self):
        limit = self.clock() - self.settings.get("stale_days") * 86400
        ids = [r[0] for r in self.db.q("SELECT id FROM issues WHERE tenant = ? AND state = 'open' AND updated < ? ORDER BY id", limit)]
        for iid in ids:
            self.jobs.push("stale", {"issue": iid}, dedupe=f"stale:{iid}")
        return len(ids)
