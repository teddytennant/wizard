from stripes import encode


class Capture:
    def __init__(self, data, index):
        self.data, self.index = data, index
        self.queue, self.count = [], 0

    def add(self, channel, payload):
        self.queue.append((channel, payload))
        return self.count + len(self.queue) - 1

    def committed(self):
        return self.count

    def drain(self):
        if self.queue:
            data, index = encode(self.queue, self.data.tell())
            self.data.write(data)
            self.index.write(index)
            self.index.flush()
            self.count += len(self.queue)
            self.queue.clear()


if __name__ == '__main__':
    from io import BytesIO
    d, i = BytesIO(), BytesIO()
    c = Capture(d, i)
    c.add(1, b'ab')
    c.add(0, b'X')
    c.add(1, b'a')
    c.drain()
    assert d.getvalue() == bytes([97, 1, 255, 88]) and c.committed() == 3
