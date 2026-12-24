package main

import (
	"fmt"
	"strings"
)

// StopOrder waits until the market trades through its trigger price, then
// becomes a market order.
type StopOrder struct {
	ID      int
	Owner   string
	Side    Side
	Trigger int
	Qty     int
}

// Engine matches orders against the book.
type Engine struct {
	book  Book
	stops []*StopOrder // oldest first
	used  []int        // every order id ever accepted
	last  int          // price of the latest trade, 0 before the first
}

func NewEngine() *Engine {
	return &Engine{}
}

func (e *Engine) isUsed(id int) bool {
	for _, other := range e.used {
		if other == id {
			return true
		}
	}
	return false
}

func (e *Engine) reject(id int, why string) {
	fmt.Printf("R %d %s\n", id, why)
}

// admit checks a new order's id and quantity.
func (e *Engine) admit(id, qty int) bool {
	if id <= 0 || qty <= 0 || qty > MaxQty {
		e.reject(id, "bad")
		return false
	}
	if e.isUsed(id) {
		e.reject(id, "dup")
		return false
	}
	return true
}

func validPrice(p int) bool {
	return p >= 1 && p <= MaxPrice
}

// match fills an incoming order as far as the book and its limit allow and
// returns what is left.
func (e *Engine) match(id int, owner string, side Side, limit, qty int) int {
	for qty > 0 {
		level := e.book.Best(side.Opposite())
		if level == nil || !Crosses(side, limit, level.Price) {
			break
		}
		maker := level.Orders[0]
		if maker.Owner == owner {
			// self-trade prevention: the resting order goes
			fmt.Printf("K %d %d stp\n", maker.ID, maker.Qty)
			e.book.Remove(maker)
			continue
		}
		fill := min(qty, maker.Qty)
		fmt.Printf("T %d %d %d %d\n", id, maker.ID, maker.Price, fill)
		e.last = maker.Price
		qty -= fill
		maker.Qty -= fill
		if maker.Qty == 0 {
			e.book.Remove(maker)
		}
	}
	return qty
}

func (e *Engine) rest(id int, owner string, side Side, price, qty int) {
	e.book.Add(&Order{ID: id, Owner: owner, Side: side, Price: price, Qty: qty})
	fmt.Printf("O %d %d %d\n", id, price, qty)
}

// Limit handles a new limit order.
func (e *Engine) Limit(id int, owner string, side Side, price, qty int, flag string) {
	if !validPrice(price) {
		e.reject(id, "bad")
		return
	}
	if !e.admit(id, qty) {
		return
	}
	if flag == "POST" {
		if best := e.book.Best(side.Opposite()); best != nil && Crosses(side, price, best.Price) {
			e.reject(id, "post")
			return
		}
	}
	if flag == "FOK" && e.book.Available(side, price, owner) < qty {
		e.reject(id, "fok")
		return
	}
	e.used = append(e.used, id)
	left := e.match(id, owner, side, price, qty)
	if left == 0 {
		return
	}
	if flag == "IOC" || flag == "FOK" {
		fmt.Printf("E %d %d\n", id, left)
		return
	}
	e.rest(id, owner, side, price, left)
}

// Market handles a new market order.
func (e *Engine) Market(id int, owner string, side Side, qty int) {
	if !e.admit(id, qty) {
		return
	}
	e.used = append(e.used, id)
	if left := e.match(id, owner, side, 0, qty); left > 0 {
		fmt.Printf("E %d %d\n", id, left)
	}
}

// Stop parks a stop order.
func (e *Engine) Stop(id int, owner string, side Side, trigger, qty int) {
	if !validPrice(trigger) {
		e.reject(id, "bad")
		return
	}
	if !e.admit(id, qty) {
		return
	}
	e.used = append(e.used, id)
	e.stops = append(e.stops, &StopOrder{ID: id, Owner: owner, Side: side, Trigger: trigger, Qty: qty})
	fmt.Printf("P %d %d %d\n", id, trigger, qty)
}

func (e *Engine) triggered(s *StopOrder) bool {
	if e.last == 0 {
		return false
	}
	if s.Side == Buy {
		return e.last >= s.Trigger
	}
	return e.last <= s.Trigger
}

// RunStops fires stop orders one at a time, always the oldest one that the
// latest trade price has reached, until none is due.
func (e *Engine) RunStops() {
	for {
		fired := false
		for i, s := range e.stops {
			if !e.triggered(s) {
				continue
			}
			e.stops = append(e.stops[:i:i], e.stops[i+1:]...)
			fmt.Printf("G %d\n", s.ID)
			if left := e.match(s.ID, s.Owner, s.Side, 0, s.Qty); left > 0 {
				fmt.Printf("E %d %d\n", s.ID, left)
			}
			fired = true
			break
		}
		if !fired {
			return
		}
	}
}

// Cancel removes a resting or parked order.
func (e *Engine) Cancel(id int) {
	if o := e.book.Find(id); o != nil {
		e.book.Remove(o)
		fmt.Printf("C %d %d\n", id, o.Qty)
		return
	}
	for i, s := range e.stops {
		if s.ID == id {
			e.stops = append(e.stops[:i:i], e.stops[i+1:]...)
			fmt.Printf("C %d %d\n", id, s.Qty)
			return
		}
	}
	e.reject(id, "unknown")
}

// Amend changes a resting order. Shrinking it at the same price keeps its
// place in the queue; anything else re-enters it as a new limit order.
func (e *Engine) Amend(id, price, qty int) {
	o := e.book.Find(id)
	if o == nil {
		e.reject(id, "unknown")
		return
	}
	if !validPrice(price) || qty <= 0 || qty > MaxQty {
		e.reject(id, "bad")
		return
	}
	fmt.Printf("A %d %d %d\n", id, price, qty)
	if price == o.Price && qty <= o.Qty {
		o.Qty = qty
		return
	}
	e.book.Remove(o)
	if left := e.match(id, o.Owner, o.Side, price, qty); left > 0 {
		e.rest(id, o.Owner, o.Side, price, left)
	}
}

// CancelOwner pulls every resting and parked order of one owner.
func (e *Engine) CancelOwner(owner string) {
	count, total := 0, 0
	var mine []*Order
	for _, side := range e.book.sides {
		for _, level := range side {
			for _, o := range level.Orders {
				if o.Owner == owner {
					mine = append(mine, o)
				}
			}
		}
	}
	for _, o := range mine {
		e.book.Remove(o)
		count++
		total += o.Qty
	}
	var keep []*StopOrder
	for _, s := range e.stops {
		if s.Owner == owner {
			count++
			total += s.Qty
			continue
		}
		keep = append(keep, s)
	}
	e.stops = keep
	fmt.Printf("X %s %d %d\n", owner, count, total)
}

// Depth prints the k best price levels on each side as price:quantity:orders.
func (e *Engine) Depth(k int) {
	if k < 1 || k > 20 {
		fmt.Println("R ? bad")
		return
	}
	var parts [2]string
	for side := range parts {
		var levels []string
		for i, level := range e.book.sides[side] {
			if i == k {
				break
			}
			levels = append(levels, fmt.Sprintf("%d:%d:%d", level.Price, level.Total(), len(level.Orders)))
		}
		if len(levels) == 0 {
			parts[side] = "-"
		} else {
			parts[side] = strings.Join(levels, ",")
		}
	}
	fmt.Printf("D %s %s\n", parts[Buy], parts[Sell])
}

// Queue reports how much is queued ahead of a resting order.
func (e *Engine) Queue(id int) {
	o := e.book.Find(id)
	if o == nil {
		e.reject(id, "unknown")
		return
	}
	fmt.Printf("Q %d %d\n", id, e.book.Ahead(o))
}
