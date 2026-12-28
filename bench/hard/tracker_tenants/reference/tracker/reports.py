import csv
import os


class Reports:
    def __init__(self, db, data_dir):
        self.db = db
        self.directory = os.path.join(data_dir, "exports", db.tenant)

    def workload(self):
        return self.db.q("SELECT email, open_issues, points FROM workload WHERE tenant = ? ORDER BY points DESC, email")

    def activity(self):
        return self.db.q("SELECT day, events FROM activity WHERE tenant = ? ORDER BY day")

    def export(self, slug):
        """Write the project's issues to a CSV file and return its path."""
        os.makedirs(self.directory, exist_ok=True)
        path = os.path.join(self.directory, f"{slug}.csv")
        rows = self.db.q("SELECT i.number, i.title, i.state, u.email FROM issues i "
                         "JOIN projects p ON p.tenant = i.tenant AND p.id = i.project_id "
                         "LEFT JOIN users u ON u.tenant = i.tenant AND u.id = i.assignee_id "
                         "WHERE i.tenant = ? AND p.slug = ? ORDER BY i.number", slug)
        with open(path, "w", newline="") as f:
            csv.writer(f).writerows(rows)
        return path
