// Package queue is an in-memory work queue with leases, per-key ordering and
// dead-lettering.
//
// # Publishing
//
// The queue holds at most Options.Capacity messages, counting every message
// that has been accepted and not yet removed (ready, leased or waiting out a
// delay). Publish blocks while it is full, until there is room, ctx is done
// (returns ctx.Err()) or the queue stops accepting (returns ErrClosed).
// Blocked Publish calls are admitted in the order they blocked, and a new call
// does not overtake them. The queue keeps its own copy of body.
//
// # Delivery
//
// Receive blocks until a message is deliverable, ctx is done or the queue is
// finished (ErrClosed). Of the deliverable messages it takes the one with the
// lowest ID, and IDs increase in the order messages are accepted. A message is
// never leased to two deliveries at once.
//
// Messages with the same non-empty Key are handled one at a time and in ID
// order: while one of them is leased or waiting out a delay, and until it is
// removed, no later one is delivered. Messages with an empty Key are
// independent.
//
// # Leases
//
// A delivery holds its message for Options.LeaseTimeout from the moment
// Receive hands it out; Extend(d) moves the deadline to d from now. The attempt
// fails if the deadline passes (at that moment, whether or not anyone is calling
// the queue) or on Nack. A failed message is deliverable again, after the delay
// given to Nack, unless that was attempt number Options.MaxAttempts: then it is
// removed and passed to Options.DeadLetter.
//
// Ack removes the message. Once a delivery has been acked, nacked or has
// expired, its Ack, Nack and Extend return ErrStale and change nothing, also
// when the same message has been delivered again since.
//
// DeadLetter (may be nil) is called exactly once per dead message, with the
// message as last delivered, after it has been removed. It may call any method
// of the queue except Drain and Close, including a Publish that has to wait for
// room.
//
// Stats counts messages in the queue: Leased are held by a delivery, Delayed are
// waiting out a Nack delay, and Ready are all others (including ones waiting
// behind an earlier message with the same key).
//
// # Shutdown
//
// Drain stops accepting: blocked and later Publish calls return ErrClosed.
// Receive, Ack, Nack and Extend keep working until the queue is empty; from
// then on Receive returns ErrClosed. Drain returns nil once the queue is empty
// and every DeadLetter call has returned, or ctx.Err() if ctx is done first, in
// which case the queue stays draining and Drain may be called again.
//
// Close stops at once: blocked and later Publish and Receive calls return
// ErrClosed, as do Ack, Nack and Extend, the remaining messages are discarded,
// and no DeadLetter call starts after Close returns. A Drain in progress
// returns ErrClosed. Close may be called more than once. After Close the queue
// keeps no goroutine running.
package queue

import (
	"context"
	"errors"
	"sort"
	"sync"
	"time"
)

var (
	ErrClosed = errors.New("queue: closed")
	ErrStale  = errors.New("queue: delivery is no longer current")
)

type Options struct {
	Capacity     int           // at least 1
	LeaseTimeout time.Duration // positive
	MaxAttempts  int           // at least 1
	DeadLetter   func(Message)
}

type Message struct {
	ID      uint64
	Key     string
	Body    []byte
	Attempt int // 1 on first delivery
}

type Delivery struct {
	Message
	q *Queue
}

type Stats struct {
	Ready, Leased, Delayed int
}

type entry struct {
	msg     Message
	leased  bool
	notUntil time.Time
	timer   *time.Timer
}

type Queue struct {
	mu       sync.Mutex
	cond     *sync.Cond
	opts     Options
	nextID   uint64
	entries  map[uint64]*entry
	closed   bool
	draining bool
}

func New(opts Options) *Queue {
	q := &Queue{opts: opts, entries: map[uint64]*entry{}}
	q.cond = sync.NewCond(&q.mu)
	return q
}

func (q *Queue) Publish(ctx context.Context, key string, body []byte) (uint64, error) {
	q.mu.Lock()
	defer q.mu.Unlock()
	for len(q.entries) >= q.opts.Capacity && !q.closed && !q.draining {
		q.cond.Wait()
		if err := ctx.Err(); err != nil {
			return 0, err
		}
	}
	if q.closed || q.draining {
		return 0, ErrClosed
	}
	q.nextID++
	q.entries[q.nextID] = &entry{msg: Message{ID: q.nextID, Key: key, Body: body}}
	q.cond.Signal()
	return q.nextID, nil
}

func (q *Queue) pick() *entry {
	ids := make([]uint64, 0, len(q.entries))
	for id := range q.entries {
		ids = append(ids, id)
	}
	sort.Slice(ids, func(i, j int) bool { return ids[i] < ids[j] })
	busy := map[string]bool{}
	for _, id := range ids {
		e := q.entries[id]
		if e.leased {
			busy[e.msg.Key] = e.msg.Key != ""
			continue
		}
		if time.Now().Before(e.notUntil) || busy[e.msg.Key] {
			continue
		}
		return e
	}
	return nil
}

func (q *Queue) Receive(ctx context.Context) (*Delivery, error) {
	q.mu.Lock()
	defer q.mu.Unlock()
	for {
		if q.closed || (q.draining && len(q.entries) == 0) {
			return nil, ErrClosed
		}
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		if e := q.pick(); e != nil {
			e.leased = true
			e.msg.Attempt++
			e.timer = time.AfterFunc(q.opts.LeaseTimeout, func() { q.fail(e.msg.ID, 0) })
			return &Delivery{Message: e.msg, q: q}, nil
		}
		q.cond.Wait()
	}
}

func (q *Queue) fail(id uint64, delay time.Duration) error {
	q.mu.Lock()
	defer q.mu.Unlock()
	e, ok := q.entries[id]
	if !ok || !e.leased {
		return ErrStale
	}
	e.timer.Stop()
	e.leased = false
	if e.msg.Attempt >= q.opts.MaxAttempts {
		delete(q.entries, id)
		if q.opts.DeadLetter != nil {
			q.opts.DeadLetter(e.msg)
		}
	} else {
		e.notUntil = time.Now().Add(delay)
	}
	q.cond.Signal()
	return nil
}

func (d *Delivery) Ack() error {
	q := d.q
	q.mu.Lock()
	defer q.mu.Unlock()
	e, ok := q.entries[d.ID]
	if !ok || !e.leased {
		return ErrStale
	}
	e.timer.Stop()
	delete(q.entries, d.ID)
	q.cond.Signal()
	return nil
}

func (d *Delivery) Nack(delay time.Duration) error { return d.q.fail(d.ID, delay) }

func (d *Delivery) Extend(by time.Duration) error {
	d.q.mu.Lock()
	defer d.q.mu.Unlock()
	e, ok := d.q.entries[d.ID]
	if !ok || !e.leased {
		return ErrStale
	}
	e.timer.Reset(by)
	return nil
}

func (q *Queue) Stats() Stats {
	q.mu.Lock()
	defer q.mu.Unlock()
	var s Stats
	for _, e := range q.entries {
		switch {
		case e.leased:
			s.Leased++
		case time.Now().Before(e.notUntil):
			s.Delayed++
		default:
			s.Ready++
		}
	}
	return s
}

func (q *Queue) Drain(ctx context.Context) error {
	q.mu.Lock()
	defer q.mu.Unlock()
	q.draining = true
	q.cond.Broadcast()
	for len(q.entries) > 0 {
		q.cond.Wait()
		if err := ctx.Err(); err != nil {
			return err
		}
	}
	return nil
}

func (q *Queue) Close() {
	q.mu.Lock()
	defer q.mu.Unlock()
	q.closed = true
	q.cond.Broadcast()
}
