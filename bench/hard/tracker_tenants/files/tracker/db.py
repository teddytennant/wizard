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


class Database:
    def __init__(self, data_dir):
        os.makedirs(data_dir, exist_ok=True)
        self.path = os.path.join(data_dir, "app.db")
        self.conn = sqlite3.connect(self.path, isolation_level=None)
        self.conn.execute("PRAGMA foreign_keys = ON")
        self.migrate()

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
