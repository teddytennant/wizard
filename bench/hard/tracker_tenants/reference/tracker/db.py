import json
import os
import sqlite3

SCHEMA = [
    # version 1
    """
    CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
                        role TEXT NOT NULL DEFAULT 'member', active INTEGER NOT NULL DEFAULT 1);
    CREATE TABLE projects (id INTEGER PRIMARY KEY AUTOINCREMENT, slug TEXT NOT NULL UNIQUE, title TEXT NOT NULL,
                           archived INTEGER NOT NULL DEFAULT 0, next_number INTEGER NOT NULL DEFAULT 1);
    CREATE TABLE issues (id INTEGER PRIMARY KEY AUTOINCREMENT, project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                         number INTEGER NOT NULL, title TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'open',
                         assignee_id INTEGER REFERENCES users(id), points INTEGER NOT NULL DEFAULT 0, updated REAL NOT NULL,
                         UNIQUE (project_id, number));
    CREATE TABLE comments (id INTEGER PRIMARY KEY AUTOINCREMENT, issue_id INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
                           author_id INTEGER NOT NULL REFERENCES users(id), body TEXT NOT NULL, at REAL NOT NULL);
    CREATE TABLE tags (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE COLLATE NOCASE);
    CREATE TABLE issue_tags (issue_id INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
                             tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE, PRIMARY KEY (issue_id, tag_id));
    CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, payload TEXT NOT NULL,
                       dedupe TEXT UNIQUE, attempts INTEGER NOT NULL DEFAULT 0);
    CREATE TABLE invoices (number TEXT PRIMARY KEY, period TEXT NOT NULL UNIQUE, seats INTEGER NOT NULL, cents INTEGER NOT NULL);
    CREATE TABLE outbox (id INTEGER PRIMARY KEY AUTOINCREMENT, recipient TEXT NOT NULL, subject TEXT NOT NULL, at REAL NOT NULL);
    """,
    # version 2
    """
    CREATE TABLE terms (term TEXT NOT NULL, issue_id INTEGER NOT NULL, PRIMARY KEY (term, issue_id));
    CREATE TABLE activity (day TEXT PRIMARY KEY, events INTEGER NOT NULL);
    CREATE TRIGGER issue_gone AFTER DELETE ON issues BEGIN
        DELETE FROM terms WHERE issue_id = old.id;
    END;
    CREATE TRIGGER issue_activity AFTER INSERT ON issues BEGIN
        INSERT INTO activity VALUES (date(new.updated, 'unixepoch'), 1)
            ON CONFLICT (day) DO UPDATE SET events = events + 1;
    END;
    CREATE TRIGGER comment_activity AFTER INSERT ON comments BEGIN
        INSERT INTO activity VALUES (date(new.at, 'unixepoch'), 1)
            ON CONFLICT (day) DO UPDATE SET events = events + 1;
        UPDATE issues SET updated = new.at WHERE id = new.issue_id;
    END;
    CREATE VIEW workload AS
        SELECT u.email AS email, COUNT(i.id) AS open_issues, COALESCE(SUM(i.points), 0) AS points
        FROM users u LEFT JOIN issues i ON i.assignee_id = u.id AND i.state = 'open'
        WHERE u.active GROUP BY u.id;
    """,
]

MULTI_TENANT = """
DROP VIEW workload;
DROP TRIGGER issue_gone;
DROP TRIGGER issue_activity;
DROP TRIGGER comment_activity;
CREATE TABLE seq (tenant TEXT, name TEXT, last INTEGER NOT NULL, PRIMARY KEY (tenant, name));
INSERT INTO seq SELECT 'default', name, seq FROM sqlite_sequence;
CREATE TABLE n_users (tenant TEXT, id INTEGER, email TEXT NOT NULL, name TEXT NOT NULL, role TEXT NOT NULL DEFAULT 'member',
    active INTEGER NOT NULL DEFAULT 1, PRIMARY KEY (tenant, id), UNIQUE (tenant, email));
INSERT INTO n_users SELECT 'default', * FROM users;
CREATE TABLE n_projects (tenant TEXT, id INTEGER, slug TEXT NOT NULL, title TEXT NOT NULL, archived INTEGER NOT NULL DEFAULT 0,
    next_number INTEGER NOT NULL DEFAULT 1, PRIMARY KEY (tenant, id), UNIQUE (tenant, slug));
INSERT INTO n_projects SELECT 'default', * FROM projects;
CREATE TABLE n_issues (tenant TEXT, id INTEGER, project_id INTEGER NOT NULL, number INTEGER NOT NULL, title TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'open', assignee_id INTEGER, points INTEGER NOT NULL DEFAULT 0, updated REAL NOT NULL,
    PRIMARY KEY (tenant, id), UNIQUE (tenant, project_id, number),
    FOREIGN KEY (tenant, project_id) REFERENCES n_projects (tenant, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant, assignee_id) REFERENCES n_users (tenant, id));
INSERT INTO n_issues SELECT 'default', * FROM issues;
CREATE TABLE n_comments (tenant TEXT, id INTEGER, issue_id INTEGER NOT NULL, author_id INTEGER NOT NULL, body TEXT NOT NULL,
    at REAL NOT NULL, PRIMARY KEY (tenant, id),
    FOREIGN KEY (tenant, issue_id) REFERENCES n_issues (tenant, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant, author_id) REFERENCES n_users (tenant, id));
INSERT INTO n_comments SELECT 'default', * FROM comments;
CREATE TABLE n_tags (tenant TEXT, id INTEGER, name TEXT NOT NULL COLLATE NOCASE, PRIMARY KEY (tenant, id), UNIQUE (tenant, name));
INSERT INTO n_tags SELECT 'default', * FROM tags;
CREATE TABLE n_issue_tags (tenant TEXT, issue_id INTEGER, tag_id INTEGER, PRIMARY KEY (tenant, issue_id, tag_id),
    FOREIGN KEY (tenant, issue_id) REFERENCES n_issues (tenant, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant, tag_id) REFERENCES n_tags (tenant, id) ON DELETE CASCADE);
INSERT INTO n_issue_tags SELECT 'default', * FROM issue_tags;
CREATE TABLE n_settings (tenant TEXT, key TEXT, value TEXT NOT NULL, PRIMARY KEY (tenant, key));
INSERT INTO n_settings SELECT 'default', * FROM settings;
CREATE TABLE n_jobs (pos INTEGER PRIMARY KEY AUTOINCREMENT, tenant TEXT, id INTEGER, kind TEXT NOT NULL, payload TEXT NOT NULL,
    dedupe TEXT, attempts INTEGER NOT NULL DEFAULT 0, UNIQUE (tenant, id), UNIQUE (tenant, dedupe));
INSERT INTO n_jobs SELECT id, 'default', * FROM jobs;
CREATE TABLE n_invoices (tenant TEXT, number TEXT, period TEXT NOT NULL, seats INTEGER NOT NULL, cents INTEGER NOT NULL,
    PRIMARY KEY (tenant, number), UNIQUE (tenant, period));
INSERT INTO n_invoices SELECT 'default', * FROM invoices;
CREATE TABLE n_outbox (tenant TEXT, id INTEGER, recipient TEXT NOT NULL, subject TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY (tenant, id));
INSERT INTO n_outbox SELECT 'default', * FROM outbox;
CREATE TABLE n_terms (tenant TEXT, term TEXT, issue_id INTEGER, PRIMARY KEY (tenant, term, issue_id));
INSERT INTO n_terms SELECT 'default', * FROM terms;
CREATE TABLE n_activity (tenant TEXT, day TEXT, events INTEGER NOT NULL, PRIMARY KEY (tenant, day));
INSERT INTO n_activity SELECT 'default', * FROM activity;
DROP TABLE comments; DROP TABLE issue_tags; DROP TABLE issues; DROP TABLE projects; DROP TABLE tags; DROP TABLE users;
DROP TABLE settings; DROP TABLE jobs; DROP TABLE invoices; DROP TABLE outbox; DROP TABLE terms; DROP TABLE activity;
ALTER TABLE n_users RENAME TO users; ALTER TABLE n_projects RENAME TO projects; ALTER TABLE n_issues RENAME TO issues;
ALTER TABLE n_comments RENAME TO comments; ALTER TABLE n_tags RENAME TO tags; ALTER TABLE n_issue_tags RENAME TO issue_tags;
ALTER TABLE n_settings RENAME TO settings; ALTER TABLE n_jobs RENAME TO jobs; ALTER TABLE n_invoices RENAME TO invoices;
ALTER TABLE n_outbox RENAME TO outbox; ALTER TABLE n_terms RENAME TO terms; ALTER TABLE n_activity RENAME TO activity;
CREATE TRIGGER issue_gone AFTER DELETE ON issues BEGIN
    DELETE FROM terms WHERE tenant = old.tenant AND issue_id = old.id;
END;
CREATE TRIGGER issue_activity AFTER INSERT ON issues BEGIN
    INSERT INTO activity VALUES (new.tenant, date(new.updated, 'unixepoch'), 1)
        ON CONFLICT (tenant, day) DO UPDATE SET events = events + 1;
END;
CREATE TRIGGER comment_activity AFTER INSERT ON comments BEGIN
    INSERT INTO activity VALUES (new.tenant, date(new.at, 'unixepoch'), 1)
        ON CONFLICT (tenant, day) DO UPDATE SET events = events + 1;
    UPDATE issues SET updated = new.at WHERE tenant = new.tenant AND id = new.issue_id;
END;
CREATE VIEW workload AS
    SELECT u.tenant AS tenant, u.email AS email, COUNT(i.id) AS open_issues, COALESCE(SUM(i.points), 0) AS points
    FROM users u LEFT JOIN issues i ON i.tenant = u.tenant AND i.assignee_id = u.id AND i.state = 'open'
    WHERE u.active GROUP BY u.tenant, u.id;
"""
SCHEMA.append(MULTI_TENANT)


class Database:
    def __init__(self, data_dir):
        os.makedirs(data_dir, exist_ok=True)
        self.path = os.path.join(data_dir, "app.db")
        self.conn = sqlite3.connect(self.path, isolation_level=None)
        self.migrate()
        self.conn.execute("PRAGMA foreign_keys = ON")

    def migrate(self):
        version = self.conn.execute("PRAGMA user_version").fetchone()[0]
        for n in range(version, len(SCHEMA)):
            self.conn.executescript(f"BEGIN; {SCHEMA[n]}; PRAGMA user_version = {n + 1}; COMMIT;")

    def q(self, sql, *args):
        return self.conn.execute(sql, args).fetchall()

    def one(self, sql, *args):
        return self.conn.execute(sql, args).fetchone()

    def run(self, sql, *args):
        return self.conn.execute(sql, args)

    def transaction(self):
        return _Transaction(self.conn)

    def scoped(self, tenant):
        return Scoped(self, tenant)


class Scoped:
    """The database as one tenant sees it; queries take ?1 for the tenant."""

    def __init__(self, db, tenant):
        self.db, self.tenant, self.path = db, tenant, db.path
        self.transaction = db.transaction

    def q(self, sql, *args):
        return self.db.q(sql, self.tenant, *args)

    def one(self, sql, *args):
        return self.db.one(sql, self.tenant, *args)

    def run(self, sql, *args):
        return self.db.run(sql, self.tenant, *args)

    def next_id(self, name):
        return self.db.one("INSERT INTO seq VALUES (?, ?, 1) ON CONFLICT (tenant, name) "
                           "DO UPDATE SET last = last + 1 RETURNING last", self.tenant, name)[0]


class _Transaction:
    def __init__(self, conn):
        self.conn = conn

    def __enter__(self):
        self.outer = not self.conn.in_transaction
        if self.outer:
            self.conn.execute("BEGIN")

    def __exit__(self, exc_type, exc, tb):
        if self.outer:
            self.conn.execute("ROLLBACK" if exc_type else "COMMIT")


def dumps(value):
    return json.dumps(value, sort_keys=True)
