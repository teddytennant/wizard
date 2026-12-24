package main

// Side of an order.
type Side int

const (
	Buy Side = iota
	Sell
)

func (s Side) Opposite() Side {
	return 1 - s
}

// Order is a resting limit order.
type Order struct {
	ID    int
	Owner string
	Side  Side
	Price int
	Qty   int
}

// Level holds the orders at one price, oldest first.
type Level struct {
	Price  int
	Orders []*Order
}

// Total is the open quantity at this price.
func (l *Level) Total() int {
	n := 0
	for _, o := range l.Orders {
		n += o.Qty
	}
	return n
}

// Book is both sides of the market, each with the best price first.
type Book struct {
	sides [2][]*Level
}

func better(side Side, a, b int) bool {
	if side == Buy {
		return a > b
	}
	return a < b
}

// Crosses reports whether an incoming order on side with limit price can
// trade against a resting order at the resting price. A limit of 0 means
// a market order.
func Crosses(side Side, limit, resting int) bool {
	if limit == 0 {
		return true
	}
	if side == Buy {
		return resting <= limit
	}
	return resting >= limit
}

// Best returns the best level on a side, or nil.
func (b *Book) Best(side Side) *Level {
	if len(b.sides[side]) == 0 {
		return nil
	}
	return b.sides[side][0]
}

// Add puts an order at the back of its price level.
func (b *Book) Add(o *Order) {
	levels := b.sides[o.Side]
	i := 0
	for i < len(levels) && better(o.Side, levels[i].Price, o.Price) {
		i++
	}
	if i < len(levels) && levels[i].Price == o.Price {
		levels[i].Orders = append(levels[i].Orders, o)
		return
	}
	levels = append(levels, nil)
	copy(levels[i+1:], levels[i:])
	levels[i] = &Level{Price: o.Price, Orders: []*Order{o}}
	b.sides[o.Side] = levels
}

// Find returns the resting order with this id, or nil.
func (b *Book) Find(id int) *Order {
	for _, side := range b.sides {
		for _, level := range side {
			for _, o := range level.Orders {
				if o.ID == id {
					return o
				}
			}
		}
	}
	return nil
}

// Remove takes a resting order off the book.
func (b *Book) Remove(o *Order) {
	levels := b.sides[o.Side]
	for i, level := range levels {
		if level.Price != o.Price {
			continue
		}
		for j, other := range level.Orders {
			if other == o {
				level.Orders = append(level.Orders[:j:j], level.Orders[j+1:]...)
				break
			}
		}
		if len(level.Orders) == 0 {
			b.sides[o.Side] = append(levels[:i:i], levels[i+1:]...)
		}
		return
	}
}

// Ahead is the quantity queued in front of o at its price.
func (b *Book) Ahead(o *Order) int {
	for _, level := range b.sides[o.Side] {
		if level.Price != o.Price {
			continue
		}
		n := 0
		for _, other := range level.Orders {
			if other == o {
				return n
			}
			n += other.Qty
		}
	}
	return 0
}

// Available is how much an order from owner could fill right now. The
// owner's own orders do not count: they are cancelled, not traded.
func (b *Book) Available(side Side, limit int, owner string) int {
	n := 0
	for _, level := range b.sides[side.Opposite()] {
		if !Crosses(side, limit, level.Price) {
			break
		}
		for _, o := range level.Orders {
			if o.Owner != owner {
				n += o.Qty
			}
		}
	}
	return n
}
