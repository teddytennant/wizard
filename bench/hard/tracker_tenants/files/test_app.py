import tempfile
import unittest

from tracker import App


class TenantTest(unittest.TestCase):
    def test_two_tenants(self):
        with tempfile.TemporaryDirectory() as d:
            app = App(d, clock=lambda: 1_700_000_000.0)
            a, b = app.tenant("acme"), app.tenant("globex")
            for t in (a, b):
                self.assertEqual(t.add_user("root@x.test", "Root"), 1)
                t.add_project("web", "Website")
                self.assertEqual(t.open_issue("web", "broken login"), (1, "web#1"))
            self.assertEqual(a.search("login"), ["web#1"])
            a.assign("web#1", "root@x.test")
            self.assertIsNone(b.issue("web#1")["assignee"])
            app.close()


if __name__ == "__main__":
    unittest.main()
