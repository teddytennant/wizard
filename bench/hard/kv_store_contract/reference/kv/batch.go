package kvstore

// Batch collects writes to be applied together.
type Batch struct {
	ops []op
}

type op struct {
	key string
	del bool
	val []byte
}

// Put adds a write of value under key.
func (b *Batch) Put(key, value []byte) {
	b.ops = append(b.ops, op{key: string(key), val: clone(value)})
}

// Delete adds a removal of key.
func (b *Batch) Delete(key []byte) {
	b.ops = append(b.ops, op{key: string(key), del: true})
}

// Len is the number of writes in the batch.
func (b *Batch) Len() int { return len(b.ops) }

// Reset empties the batch so that it can be filled again.
func (b *Batch) Reset() { b.ops = b.ops[:0] }

// clone copies b. The result is never nil.
func clone(b []byte) []byte {
	return append(make([]byte, 0, len(b)), b...)
}
