class Index:
    def __init__(self):
        self.users, self.reverse = {}, {}

    def set(self, uid, names):
        for old in self.users.get(uid, ()):
            del self.reverse[old]
        for name in names:
            if name in self.reverse:
                raise ValueError(name)
            self.reverse[name] = uid
        self.users[uid] = names
