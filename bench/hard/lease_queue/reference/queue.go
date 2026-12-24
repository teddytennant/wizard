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
	"slices"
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
	e *entry
}

type Stats struct {
	Ready, Leased, Delayed int
}

type entry struct {
	msg Message
	// lease is the delivery that currently holds the message, or nil.
	lease    *Delivery
	deadline time.Time
	notUntil time.Time
}

type publisher struct {
	key  string
	body []byte
	id   uint64
	done chan struct{} // closed once admitted
}

type Queue struct {
	mu      sync.Mutex
	opts    Options
	nextID  uint64
	entries []*entry // by ID
	waiting []*publisher
	// changed is closed and replaced whenever anything a waiter looks at changes.
	changed  chan struct{}
	timer    *time.Timer
	armed    time.Time // when the timer is due, zero if it is not set
	dying    int // DeadLetter calls in progress
	draining bool
	closed   bool
}

func New(opts Options) *Queue {
	q := &Queue{opts: opts, changed: make(chan struct{})}
	q.timer = time.AfterFunc(time.Hour, q.tick)
	q.timer.Stop()
	return q
}

// update brings leases up to date, admits publishers, rearms the timer and
// wakes waiters if any of that changed something. The caller holds mu and must run the returned dead letters
// with deliver after unlocking.
func (q *Queue) update() []Message {
	if q.closed {
		return nil
	}
	now := time.Now()
	var dead []Message
	var next time.Time
	// a deadline or delay has passed since the timer was set
	changed := !q.armed.IsZero() && !now.Before(q.armed)
	soonest := func(t time.Time) {
		if next.IsZero() || t.Before(next) {
			next = t
		}
	}
	q.entries = slices.DeleteFunc(q.entries, func(e *entry) bool {
		if e.lease != nil && !now.Before(e.deadline) {
			changed = true
			if q.failLocked(e, 0) {
				dead = append(dead, e.msg)
				return true
			}
		}
		if e.lease != nil {
			soonest(e.deadline)
		} else if now.Before(e.notUntil) {
			soonest(e.notUntil)
		}
		return false
	})
	for len(q.waiting) > 0 && len(q.entries) < q.opts.Capacity {
		p := q.waiting[0]
		q.waiting = q.waiting[1:]
		q.add(p)
		close(p.done)
		changed = true
	}
	q.timer.Stop()
	q.armed = next
	if !next.IsZero() {
		q.timer.Reset(next.Sub(now))
	}
	if q.opts.DeadLetter == nil {
		dead = nil
	}
	q.dying += len(dead)
	if changed {
		q.wake()
	}
	return dead
}

func (q *Queue) wake() {
	close(q.changed)
	q.changed = make(chan struct{})
}

// deliver runs dead letter callbacks, each on its own goroutine so that one
// that waits for room cannot hold up the caller.
func (q *Queue) deliver(dead []Message) {
	for _, m := range dead {
		go func() {
			q.opts.DeadLetter(m)
			q.mu.Lock()
			defer q.mu.Unlock()
			q.dying--
			q.wake()
		}()
	}
}

// failLocked ends the current lease and reports whether the message is dead.
func (q *Queue) failLocked(e *entry, delay time.Duration) bool {
	e.lease = nil
	e.notUntil = time.Now().Add(delay)
	return e.msg.Attempt >= q.opts.MaxAttempts
}

func (q *Queue) tick() {
	q.mu.Lock()
	dead := q.update()
	q.mu.Unlock()
	q.deliver(dead)
}

func (q *Queue) add(p *publisher) {
	q.nextID++
	p.id = q.nextID
	q.entries = append(q.entries, &entry{msg: Message{ID: p.id, Key: p.key, Body: p.body}})
}

func (q *Queue) Publish(ctx context.Context, key string, body []byte) (uint64, error) {
	if err := ctx.Err(); err != nil {
		return 0, err
	}
	p := &publisher{key: key, body: slices.Clone(body), done: make(chan struct{})}
	q.mu.Lock()
	for {
		select {
		case <-p.done:
			q.mu.Unlock()
			return p.id, nil
		default:
		}
		if q.closed || q.draining {
			q.mu.Unlock()
			return 0, ErrClosed
		}
		if !slices.Contains(q.waiting, p) {
			q.waiting = append(q.waiting, p)
			dead := q.update()
			if len(dead) > 0 {
				q.mu.Unlock()
				q.deliver(dead)
				q.mu.Lock()
			}
			continue
		}
		changed := q.changed
		q.mu.Unlock()
		select {
		case <-p.done:
			return p.id, nil
		case <-changed:
			q.mu.Lock()
		case <-ctx.Done():
			q.mu.Lock()
			defer q.mu.Unlock()
			select {
			case <-p.done:
				return p.id, nil
			default:
			}
			q.waiting = slices.DeleteFunc(q.waiting, func(x *publisher) bool { return x == p })
			return 0, ctx.Err()
		}
	}
}

func (q *Queue) deliverable() *entry {
	now := time.Now()
	blocked := map[string]bool{}
	for _, e := range q.entries {
		if key := e.msg.Key; key != "" {
			if blocked[key] {
				continue
			}
			blocked[key] = true
		}
		if e.lease == nil && !now.Before(e.notUntil) {
			return e
		}
	}
	return nil
}

func (q *Queue) Receive(ctx context.Context) (*Delivery, error) {
	for {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		q.mu.Lock()
		dead := q.update()
		if q.closed || (q.draining && len(q.entries) == 0) {
			q.mu.Unlock()
			q.deliver(dead)
			return nil, ErrClosed
		}
		if e := q.deliverable(); e != nil {
			e.msg.Attempt++
			d := &Delivery{Message: e.msg, q: q, e: e}
			d.Body = slices.Clone(e.msg.Body)
			e.lease = d
			e.deadline = time.Now().Add(q.opts.LeaseTimeout)
			dead = append(dead, q.update()...)
			q.mu.Unlock()
			q.deliver(dead)
			return d, nil
		}
		changed := q.changed
		q.mu.Unlock()
		q.deliver(dead)
		select {
		case <-changed:
		case <-ctx.Done():
		}
	}
}

// with runs f on the delivery's message if the delivery still holds it.
func (d *Delivery) with(f func(e *entry) []Message) error {
	q := d.q
	q.mu.Lock()
	dead := q.update()
	var err error
	switch {
	case q.closed:
		err = ErrClosed
	case d.e.lease != d:
		err = ErrStale
	default:
		dead = append(dead, f(d.e)...)
		dead = append(dead, q.update()...)
		q.wake()
	}
	q.mu.Unlock()
	q.deliver(dead)
	return err
}

func (q *Queue) remove(e *entry) {
	q.entries = slices.DeleteFunc(q.entries, func(x *entry) bool { return x == e })
}

func (d *Delivery) Ack() error {
	return d.with(func(e *entry) []Message {
		e.lease = nil
		d.q.remove(e)
		return nil
	})
}

func (d *Delivery) Nack(delay time.Duration) error {
	return d.with(func(e *entry) []Message {
		if !d.q.failLocked(e, delay) {
			return nil
		}
		d.q.remove(e)
		if d.q.opts.DeadLetter == nil {
			return nil
		}
		d.q.dying++
		return []Message{e.msg}
	})
}

func (d *Delivery) Extend(by time.Duration) error {
	return d.with(func(e *entry) []Message {
		e.deadline = time.Now().Add(by)
		return nil
	})
}

func (q *Queue) Stats() Stats {
	q.mu.Lock()
	dead := q.update()
	var s Stats
	now := time.Now()
	for _, e := range q.entries {
		switch {
		case e.lease != nil:
			s.Leased++
		case now.Before(e.notUntil):
			s.Delayed++
		default:
			s.Ready++
		}
	}
	q.mu.Unlock()
	q.deliver(dead)
	return s
}

func (q *Queue) Drain(ctx context.Context) error {
	q.mu.Lock()
	q.draining = true
	q.waiting = nil
	q.wake()
	for {
		dead := q.update()
		done := len(q.entries) == 0 && q.dying == 0
		closed := q.closed
		changed := q.changed
		q.mu.Unlock()
		q.deliver(dead)
		switch {
		case closed:
			return ErrClosed
		case done:
			return nil
		case ctx.Err() != nil:
			return ctx.Err()
		}
		if len(dead) == 0 {
			select {
			case <-changed:
			case <-ctx.Done():
			}
		}
		q.mu.Lock()
	}
}

func (q *Queue) Close() {
	q.mu.Lock()
	defer q.mu.Unlock()
	if q.closed {
		return
	}
	q.closed = true
	q.entries, q.waiting = nil, nil
	q.timer.Stop()
	q.wake()
}
