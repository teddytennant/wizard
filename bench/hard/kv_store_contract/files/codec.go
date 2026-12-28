package kvstore

import "encoding/binary"

// The log and the table files encode a single write the same way: a kind byte,
// the key, and for a put the value.
const (
	kindPut    = 1
	kindDelete = 2
)

func appendBytes(p, b []byte) []byte {
	p = binary.AppendUvarint(p, uint64(len(b)))
	return append(p, b...)
}

func appendWrite(p []byte, key string, del bool, val []byte) []byte {
	if del || len(val) == 0 {
		p = append(p, kindDelete)
		return appendBytes(p, []byte(key))
	}
	p = append(p, kindPut)
	p = appendBytes(p, []byte(key))
	return appendBytes(p, val)
}

// decoder reads the encodings above. After a short or malformed input bad is set
// and every further read returns zero values.
type decoder struct {
	p   []byte
	bad bool
}

func (d *decoder) uvarint() uint64 {
	v, n := binary.Uvarint(d.p)
	if d.bad || n <= 0 {
		d.bad = true
		return 0
	}
	d.p = d.p[n:]
	return v
}

func (d *decoder) byte() byte {
	if d.bad || len(d.p) == 0 {
		d.bad = true
		return 0
	}
	b := d.p[0]
	d.p = d.p[1:]
	return b
}

// bytes returns the next length-prefixed string.
func (d *decoder) bytes() []byte {
	n := d.uvarint()
	if d.bad || n > uint64(len(d.p)) {
		d.bad = true
		return nil
	}
	b := d.p[:n:n]
	d.p = d.p[n:]
	return b
}

func (d *decoder) write() (key string, del bool, val []byte) {
	kind := d.byte()
	key = string(d.bytes())
	switch kind {
	case kindPut:
		val = d.bytes()
	case kindDelete:
		del = true
	default:
		d.bad = true
	}
	return key, del, val
}
