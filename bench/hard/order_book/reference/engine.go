package main

import (
	"fmt"
	"strings"
)

type StopOrder struct {
	ID, Trigger, Qty, seq int
	Owner                 string
	Side                  Side
}

const span = 1 << 20
const never = int(^uint(0) >> 1)

// parked keeps the stops of one side by trigger price, with a min tree over
// the age of the oldest stop at each price.
type parked struct {
	queue map[int][]*StopOrder
	tree  []int
}

type Engine struct {
	book       Book
	resting    map[int]*Order
	stops      map[int]*StopOrder
	owned      map[string]map[int]bool
	parked     [2]parked
	used       map[int]bool
	last, nseq int
}

func NewEngine() *Engine {
	e := &Engine{resting: map[int]*Order{}, stops: map[int]*StopOrder{}, owned: map[string]map[int]bool{}, used: map[int]bool{}}
	e.book.init()
	for i := range e.parked {
		t := make([]int, 2*span)
		for j := range t {
			t[j] = never
		}
		e.parked[i] = parked{map[int][]*StopOrder{}, t}
	}
	return e
}

func (e *Engine) own(owner string, id int) {
	if e.owned[owner] == nil {
		e.owned[owner] = map[int]bool{}
	}
	e.owned[owner][id] = true
}

func (e *Engine) drop(o *Order) {
	e.book.Remove(o)
	delete(e.resting, o.ID)
	delete(e.owned[o.Owner], o.ID)
}

func (e *Engine) reject(id int, why string) { fmt.Fprintf(out, "R %d %s\n", id, why) }

func (e *Engine) admit(id, qty int) bool {
	if id <= 0 || qty <= 0 || qty > MaxQty {
		e.reject(id, "bad")
		return false
	}
	if e.used[id] {
		e.reject(id, "dup")
		return false
	}
	return true
}

func validPrice(p int) bool { return p >= 1 && p <= MaxPrice }

func (e *Engine) match(id int, owner string, side Side, limit, qty int) int {
	for qty > 0 {
		level := e.book.Nth(side.Opposite(), 0)
		if level == nil || !Crosses(side, limit, level.Price) {
			break
		}
		maker := level.First()
		if maker.Owner == owner {
			fmt.Fprintf(out, "K %d %d stp\n", maker.ID, maker.Qty)
			e.drop(maker)
			continue
		}
		fill := min(qty, maker.Qty)
		fmt.Fprintf(out, "T %d %d %d %d\n", id, maker.ID, maker.Price, fill)
		e.last = maker.Price
		qty -= fill
		if maker.Qty == fill {
			e.drop(maker)
		} else {
			e.book.Reduce(maker, maker.Qty-fill)
		}
	}
	return qty
}

func (e *Engine) rest(id int, owner string, side Side, price, qty int) {
	o := &Order{ID: id, Owner: owner, Side: side, Price: price, Qty: qty}
	e.book.Add(o)
	e.resting[id] = o
	e.own(owner, id)
	fmt.Fprintf(out, "O %d %d %d\n", id, price, qty)
}

func (e *Engine) Limit(id int, owner string, side Side, price, qty int, flag string) {
	if !validPrice(price) {
		e.reject(id, "bad")
		return
	}
	if !e.admit(id, qty) {
		return
	}
	if flag == "POST" {
		if best := e.book.Nth(side.Opposite(), 0); best != nil && Crosses(side, price, best.Price) {
			e.reject(id, "post")
			return
		}
	}
	if flag == "FOK" && e.book.Available(side, price, owner) < qty {
		e.reject(id, "fok")
		return
	}
	e.used[id] = true
	left := e.match(id, owner, side, price, qty)
	if left == 0 {
		return
	}
	if flag == "IOC" || flag == "FOK" {
		fmt.Fprintf(out, "E %d %d\n", id, left)
		return
	}
	e.rest(id, owner, side, price, left)
}

func (e *Engine) Market(id int, owner string, side Side, qty int) {
	if !e.admit(id, qty) {
		return
	}
	e.used[id] = true
	if left := e.match(id, owner, side, 0, qty); left > 0 {
		fmt.Fprintf(out, "E %d %d\n", id, left)
	}
}

// head returns the oldest live stop at a price, discarding cancelled ones,
// and keeps the tree in step.
func (e *Engine) head(side Side, price int) *StopOrder {
	p := &e.parked[side]
	q := p.queue[price]
	for len(q) > 0 && e.stops[q[0].ID] != q[0] {
		q = q[1:]
	}
	p.queue[price] = q
	v := never
	if len(q) > 0 {
		v = q[0].seq
	}
	i := span + price
	p.tree[i] = v
	for i >>= 1; i > 0; i >>= 1 {
		p.tree[i] = min(p.tree[2*i], p.tree[2*i+1])
	}
	if len(q) == 0 {
		return nil
	}
	return q[0]
}

func (e *Engine) Stop(id int, owner string, side Side, trigger, qty int) {
	if !validPrice(trigger) {
		e.reject(id, "bad")
		return
	}
	if !e.admit(id, qty) {
		return
	}
	e.used[id] = true
	e.nseq++
	s := &StopOrder{ID: id, Owner: owner, Side: side, Trigger: trigger, Qty: qty, seq: e.nseq}
	e.stops[id] = s
	e.own(owner, id)
	e.parked[side].queue[trigger] = append(e.parked[side].queue[trigger], s)
	e.head(side, trigger)
	fmt.Fprintf(out, "P %d %d %d\n", id, trigger, qty)
}

// oldest finds the price in [lo, hi] holding the oldest parked stop.
func oldest(t []int, lo, hi int) (int, int) {
	best, at := never, 0
	for l, r := lo+span, hi+span+1; l < r; l, r = l>>1, r>>1 {
		if l&1 == 1 {
			if t[l] < best {
				best, at = t[l], l
			}
			l++
		}
		if r&1 == 1 {
			r--
			if t[r] < best {
				best, at = t[r], r
			}
		}
	}
	if at == 0 {
		return best, 0
	}
	for at < span {
		at *= 2
		if t[at+1] == best {
			at++
		}
	}
	return best, at - span
}

func (e *Engine) unpark(s *StopOrder) {
	delete(e.stops, s.ID)
	delete(e.owned[s.Owner], s.ID)
	e.head(s.Side, s.Trigger)
}

func (e *Engine) RunStops() {
	for e.last != 0 {
		bs, bp := oldest(e.parked[Buy].tree, 1, e.last)
		ss, sp := oldest(e.parked[Sell].tree, e.last, MaxPrice)
		if bs == never && ss == never {
			return
		}
		side, price := Buy, bp
		if ss < bs {
			side, price = Sell, sp
		}
		s := e.head(side, price)
		e.unpark(s)
		fmt.Fprintf(out, "G %d\n", s.ID)
		if left := e.match(s.ID, s.Owner, s.Side, 0, s.Qty); left > 0 {
			fmt.Fprintf(out, "E %d %d\n", s.ID, left)
		}
	}
}

func (e *Engine) Cancel(id int) {
	if o := e.resting[id]; o != nil {
		e.drop(o)
		fmt.Fprintf(out, "C %d %d\n", id, o.Qty)
		return
	}
	if s := e.stops[id]; s != nil {
		e.unpark(s)
		fmt.Fprintf(out, "C %d %d\n", id, s.Qty)
		return
	}
	e.reject(id, "unknown")
}

func (e *Engine) Amend(id, price, qty int) {
	o := e.resting[id]
	if o == nil {
		e.reject(id, "unknown")
		return
	}
	if !validPrice(price) || qty <= 0 || qty > MaxQty {
		e.reject(id, "bad")
		return
	}
	fmt.Fprintf(out, "A %d %d %d\n", id, price, qty)
	if price == o.Price && qty <= o.Qty {
		e.book.Reduce(o, qty)
		return
	}
	e.drop(o)
	if left := e.match(id, o.Owner, o.Side, price, qty); left > 0 {
		e.rest(id, o.Owner, o.Side, price, left)
	}
}

func (e *Engine) CancelOwner(owner string) {
	count, total := 0, 0
	for id := range e.owned[owner] {
		if o := e.resting[id]; o != nil {
			e.book.Remove(o)
			delete(e.resting, id)
			total += o.Qty
		} else {
			s := e.stops[id]
			delete(e.stops, id)
			e.head(s.Side, s.Trigger)
			total += s.Qty
		}
		count++
	}
	delete(e.owned, owner)
	fmt.Fprintf(out, "X %s %d %d\n", owner, count, total)
}

func (e *Engine) Depth(k int) {
	if k < 1 || k > 20 {
		fmt.Fprintln(out, "R ? bad")
		return
	}
	var parts [2]string
	for side := range parts {
		var levels []string
		for i := 0; i < k; i++ {
			level := e.book.Nth(Side(side), i)
			if level == nil {
				break
			}
			levels = append(levels, fmt.Sprintf("%d:%d:%d", level.Price, level.Total(), level.Count))
		}
		if len(levels) == 0 {
			parts[side] = "-"
		} else {
			parts[side] = strings.Join(levels, ",")
		}
	}
	fmt.Fprintf(out, "D %s %s\n", parts[Buy], parts[Sell])
}

func (e *Engine) Queue(id int) {
	o := e.resting[id]
	if o == nil {
		e.reject(id, "unknown")
		return
	}
	fmt.Fprintf(out, "Q %d %d\n", id, e.book.Ahead(o))
}
