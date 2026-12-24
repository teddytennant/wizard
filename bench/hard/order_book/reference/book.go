package main

import "math/rand/v2"

type Side int

const (
	Buy Side = iota
	Sell
)

func (s Side) Opposite() Side { return 1 - s }

type Order struct {
	ID, Price, Qty, seq int
	Owner               string
	Side                Side
}

type node struct {
	o           *Order
	prio        uint32
	sum, n      int
	left, right *node
}

func sum(t *node) int {
	if t == nil {
		return 0
	}
	return t.sum
}

func (t *node) fix() { t.sum = t.o.Qty + sum(t.left) + sum(t.right) }

func merge(a, b *node) *node {
	if a == nil {
		return b
	}
	if b == nil {
		return a
	}
	if a.prio > b.prio {
		a.right = merge(a.right, b)
		a.fix()
		return a
	}
	b.left = merge(a, b.left)
	b.fix()
	return b
}

func remove(t *node, seq int) *node {
	switch {
	case seq < t.o.seq:
		t.left = remove(t.left, seq)
	case seq > t.o.seq:
		t.right = remove(t.right, seq)
	default:
		return merge(t.left, t.right)
	}
	t.fix()
	return t
}

// refix recomputes the sums on the path to seq after its quantity changed.
func refix(t *node, seq int) {
	if seq < t.o.seq {
		refix(t.left, seq)
	} else if seq > t.o.seq {
		refix(t.right, seq)
	}
	t.fix()
}

type Level struct {
	Price, Count int
	root         *node
}

func (l *Level) Total() int { return sum(l.root) }

func (l *Level) First() *Order {
	t := l.root
	for t.left != nil {
		t = t.left
	}
	return t.o
}

type half struct {
	levels map[int]*Level
	qty    []int // Fenwick tree of quantity by price
	used   []int // Fenwick tree of occupied prices
}

func add(f []int, i, d int) {
	for ; i < len(f); i += i & -i {
		f[i] += d
	}
}

func prefix(f []int, i int) int {
	n := 0
	for ; i > 0; i -= i & -i {
		n += f[i]
	}
	return n
}

func kth(f []int, k int) int {
	pos := 0
	for step := 1 << 19; step > 0; step >>= 1 {
		if pos+step < len(f) && f[pos+step] < k {
			pos += step
			k -= f[pos]
		}
	}
	return pos + 1
}

type Book struct {
	sides [2]half
	own   map[string]*[2]map[int]int
	seq   int
}

func (b *Book) init() {
	for i := range b.sides {
		b.sides[i] = half{map[int]*Level{}, make([]int, MaxPrice+1), make([]int, MaxPrice+1)}
	}
	b.own = map[string]*[2]map[int]int{}
}

func Crosses(side Side, limit, resting int) bool {
	if limit == 0 {
		return true
	}
	if side == Buy {
		return resting <= limit
	}
	return resting >= limit
}

// Nth returns the i-th best level on a side, counting from 0, or nil.
func (b *Book) Nth(side Side, i int) *Level {
	h := &b.sides[side]
	n := len(h.levels)
	if i >= n {
		return nil
	}
	k := i + 1
	if side == Buy {
		k = n - i
	}
	return h.levels[kth(h.used, k)]
}

func (b *Book) account(o *Order, d int) {
	add(b.sides[o.Side].qty, o.Price, d)
	m := b.own[o.Owner]
	if m == nil {
		m = &[2]map[int]int{{}, {}}
		b.own[o.Owner] = m
	}
	for i := o.Price; i <= MaxPrice; i += i & -i {
		m[o.Side][i] += d
	}
}

func (b *Book) Add(o *Order) {
	b.seq++
	o.seq = b.seq
	h := &b.sides[o.Side]
	l := h.levels[o.Price]
	if l == nil {
		l = &Level{Price: o.Price}
		h.levels[o.Price] = l
		add(h.used, o.Price, 1)
	}
	l.root = merge(l.root, &node{o: o, prio: rand.Uint32(), sum: o.Qty})
	l.Count++
	b.account(o, o.Qty)
}

func (b *Book) Remove(o *Order) {
	h := &b.sides[o.Side]
	l := h.levels[o.Price]
	l.root = remove(l.root, o.seq)
	l.Count--
	if l.Count == 0 {
		delete(h.levels, o.Price)
		add(h.used, o.Price, -1)
	}
	b.account(o, -o.Qty)
}

// Reduce changes the quantity of a resting order without moving it.
func (b *Book) Reduce(o *Order, qty int) {
	b.account(o, qty-o.Qty)
	o.Qty = qty
	refix(b.sides[o.Side].levels[o.Price].root, o.seq)
}

func (b *Book) Ahead(o *Order) int {
	t := b.sides[o.Side].levels[o.Price].root
	n := 0
	for {
		switch {
		case o.seq < t.o.seq:
			t = t.left
		case o.seq > t.o.seq:
			n += sum(t.left) + t.o.Qty
			t = t.right
		default:
			return n + sum(t.left)
		}
	}
}

func (b *Book) Available(side Side, limit int, owner string) int {
	opp := side.Opposite()
	f := b.sides[opp].qty
	var mine map[int]int
	if m := b.own[owner]; m != nil {
		mine = m[opp]
	}
	ownPrefix := func(i int) int {
		n := 0
		for ; i > 0; i -= i & -i {
			n += mine[i]
		}
		return n
	}
	if side == Buy {
		return prefix(f, limit) - ownPrefix(limit)
	}
	return prefix(f, MaxPrice) - prefix(f, limit-1) - (ownPrefix(MaxPrice) - ownPrefix(limit-1))
}
