import re
import time

from .billing import Billing
from .db import Database
from .issues import Issues
from .jobs import Jobs, run_queue
from .notify import Notify
from .projects import Projects
from .reports import Reports
from .search import Search
from .settings import Settings
from .users import Users


class Tenant:
    def __init__(self, db, data_dir, clock):
        settings = Settings(db)
        users = Users(db)
        projects = Projects(db, users)
        search = Search(db)
        jobs = Jobs(db)
        issues = Issues(db, users, projects, settings, search, jobs, clock)
        notify = Notify(db, settings, jobs, clock)
        billing = Billing(db, users, settings, clock)
        reports = Reports(db, data_dir)
        self.jobs = jobs

        self.add_user = users.add
        self.set_role = users.set_role
        self.deactivate_user = users.deactivate
        self.add_project = projects.add
        self.archive_project = projects.archive
        self.delete_project = projects.delete
        self.projects = projects.listing
        self.open_issue = issues.open
        self.assign = issues.assign
        self.close_issue = issues.close
        self.comment = issues.comment
        self.tag = issues.tag
        self.drop_tag = issues.drop_tag
        self.issue = issues.show
        self.tagged = issues.tagged
        self.sweep_stale = issues.sweep_stale
        self.search = search.find
        self.set_setting = settings.set
        self.setting = settings.get
        self.invoice = billing.invoice
        self.workload = reports.workload
        self.activity = reports.activity
        self.export = reports.export
        self.outbox = notify.outbox


class App:
    def __init__(self, data_dir, clock=time.time):
        self.db = Database(data_dir)
        self.data_dir, self.clock = data_dir, clock
        self._tenants = {}

    def tenant(self, name):
        if not re.fullmatch(r"[a-z0-9-]+", name):
            raise ValueError(name)
        if name not in self._tenants:
            self._tenants[name] = Tenant(self.db.scoped(name), self.data_dir, self.clock)
        return self._tenants[name]

    def run_jobs(self, limit=None):
        return run_queue(self.db, self.tenant, limit)

    def close(self):
        self.db.conn.close()
