from wire import frame, replay

class Log:
    def __init__(self, file):
        self.file, self.bal, self.ids = file, {}, set()
        for tx, moves in replay(file): self.ids.add(tx)
    def view(self): return self.bal
    def post(self, tx, moves):
        if tx in self.ids: return False
        self.ids.add(tx)
        for name, delta in moves: self.bal[name] = self.bal.get(name,0) + delta
        self.file.write(frame(tx,moves))
        return True

if __name__ == '__main__':
    from io import BytesIO
    disk = BytesIO()
    assert Log(disk).post(0, iter([(b'x',2)]))
    assert Log(disk).view() == {b'x':2}
