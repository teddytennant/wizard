import time

from .billing import Billing
from .db import Database
from .issues import Issues
from .jobs import Jobs
from .notify import Notify
from .projects import Projects
from .reports import Reports
from .search import Search
from .settings import Settings
from .users import Users


class App:
    def __init__(self, data_dir, clock=time.time):
        db = Database(data_dir)
        settings = Settings(db)
        users = Users(db)
        projects = Projects(db, users)
        search = Search(db)
        jobs = Jobs(db)
        issues = Issues(db, users, projects, settings, search, jobs, clock)
        notify = Notify(db, settings, jobs, clock)
        billing = Billing(db, users, settings, clock)
        reports = Reports(db, data_dir)
        self.db = db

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
        self.run_jobs = jobs.run

    def close(self):
        self.db.conn.close()
