import re


def words(text):
    return {w for w in re.findall(r"[a-z0-9]+", text.lower()) if len(w) > 2}


class Search:
    def __init__(self, db):
        self.db = db

    def index(self, issue_id, text):
        for word in words(text):
            self.db.run("INSERT OR IGNORE INTO terms VALUES (?, ?, ?)", word, issue_id)

    def find(self, query):
        """Issues containing every word of the query, as 'slug#number', newest issue first."""
        wanted = sorted(words(query))
        if not wanted:
            return []
        marks = ",".join("?" * len(wanted))
        rows = self.db.q(
            "SELECT p.slug || '#' || i.number FROM issues i JOIN projects p ON p.tenant = i.tenant AND p.id = i.project_id "
            f"WHERE i.tenant = ? AND i.id IN (SELECT issue_id FROM terms WHERE tenant = i.tenant AND term IN ({marks}) "
            "GROUP BY issue_id HAVING COUNT(*) = ?) ORDER BY i.id DESC", *wanted, len(wanted))
        return [r[0] for r in rows]
