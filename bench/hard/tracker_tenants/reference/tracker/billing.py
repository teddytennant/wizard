import time


class Billing:
    def __init__(self, db, users, settings, clock):
        self.db, self.users, self.settings, self.clock = db, users, settings, clock

    def invoice(self):
        """One invoice per calendar month. Asking again returns the one already made."""
        period = time.strftime("%Y-%m", time.gmtime(self.clock()))
        row = self.db.one("SELECT number, period, seats, cents FROM invoices WHERE tenant = ? AND period = ?", period)
        if row:
            return row
        year = period[:4]
        count = self.db.one("SELECT COUNT(*) FROM invoices WHERE tenant = ? AND number LIKE ?", f"INV-{year}-%")[0]
        seats = self.users.seats()
        row = (f"INV-{year}-{count + 1:04}", period, seats, seats * self.settings.get("seat_cents"))
        self.db.run("INSERT INTO invoices VALUES (?, ?, ?, ?, ?)", *row)
        return row
