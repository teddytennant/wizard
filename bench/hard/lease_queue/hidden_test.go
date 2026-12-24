package queue

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"strings"
	"sync"
	"testing"
	"testing/synctest"
	"time"
)

const lease = 10 * time.Second

var bg = context.Background()

func bubble(t *testing.T, f func(t *testing.T)) {
	synctest.Test(t, f)
}

func pub(t *testing.T, q *Queue, key, body string) uint64 {
	t.Helper()
	ctx, cancel := context.WithTimeout(bg, time.Millisecond)
	defer cancel()
	id, err := q.Publish(ctx, key, []byte(body))
	if err != nil {
		t.Fatalf("publish %q: %v", body, err)
	}
	return id
}

// take receives a message that must be deliverable right now.
func take(t *testing.T, q *Queue, want string) *Delivery {
	t.Helper()
	ctx, cancel := context.WithTimeout(bg, time.Millisecond)
	defer cancel()
	d, err := q.Receive(ctx)
	if err != nil {
		t.Fatalf("receive %q: %v", want, err)
	}
	if string(d.Body) != want {
		t.Fatalf("received %q, want %q", d.Body, want)
	}
	return d
}

func none(t *testing.T, q *Queue) {
	t.Helper()
	ctx, cancel := context.WithTimeout(bg, time.Millisecond)
	defer cancel()
	d, err := q.Receive(ctx)
	if !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("expected nothing deliverable, got %v %v", d, err)
	}
}

type result[T any] struct {
	done bool
	v    T
	err  error
}

func async[T any](f func() (T, error)) func() result[T] {
	var mu sync.Mutex
	var r result[T]
	go func() {
		v, err := f()
		mu.Lock()
		defer mu.Unlock()
		r = result[T]{true, v, err}
	}()
	return func() result[T] {
		synctest.Wait()
		mu.Lock()
		defer mu.Unlock()
		return r
	}
}

func apub(ctx context.Context, q *Queue, key, body string) func() result[uint64] {
	return async(func() (uint64, error) { return q.Publish(ctx, key, []byte(body)) })
}
func arecv(ctx context.Context, q *Queue) func() result[*Delivery] {
	return async(func() (*Delivery, error) { return q.Receive(ctx) })
}
func adrain(ctx context.Context, q *Queue) func() result[int] {
	return async(func() (int, error) { return 0, q.Drain(ctx) })
}

func ok(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}
func is(t *testing.T, err, want error) {
	t.Helper()
	if !errors.Is(err, want) {
		t.Fatalf("got error %v, want %v", err, want)
	}
}
func stats(t *testing.T, q *Queue, ready, leased, delayed int) {
	t.Helper()
	synctest.Wait()
	if s := q.Stats(); s != (Stats{ready, leased, delayed}) {
		t.Fatalf("stats %+v, want ready %d leased %d delayed %d", s, ready, leased, delayed)
	}
}

type dead struct {
	mu   sync.Mutex
	msgs []string
}

func (d *dead) add(m Message) {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.msgs = append(d.msgs, fmt.Sprintf("%s/%d", m.Body, m.Attempt))
}
func (d *dead) is(t *testing.T, want ...string) {
	t.Helper()
	synctest.Wait()
	d.mu.Lock()
	defer d.mu.Unlock()
	got := slices.Clone(d.msgs)
	slices.Sort(got)
	slices.Sort(want)
	if !slices.Equal(got, want) {
		t.Fatalf("dead letters %q, want %q", got, want)
	}
}

func opts(cap, attempts int, d *dead) Options {
	o := Options{Capacity: cap, LeaseTimeout: lease, MaxAttempts: attempts}
	if d != nil {
		o.DeadLetter = d.add
	}
	return o
}

func TestBodyIsCopied(t *testing.T) {
	bubble(t, func(t *testing.T) {
		q := New(opts(4, 3, nil))
		defer q.Close()
		b := []byte("abc")
		_, err := q.Publish(bg, "", b)
		ok(t, err)
		b[0] = 'X'
		d := take(t, q, "abc")
		ok(t, d.Nack(0))
		take(t, q, "abc")
	})
}

func TestKeyOrder(t *testing.T) {
	bubble(t, func(t *testing.T) {
		q := New(opts(10, 3, nil))
		defer q.Close()
		a := pub(t, q, "k", "a")
		b := pub(t, q, "k", "b")
		pub(t, q, "", "x")
		pub(t, q, "", "y")
		pub(t, q, "j", "c")
		if b <= a {
			t.Fatal("ids must increase")
		}
		d := take(t, q, "a")
		x := take(t, q, "x")
		take(t, q, "y")
		take(t, q, "c")
		none(t, q)
		ok(t, x.Ack())
		ok(t, d.Nack(5*time.Second))
		due := time.Now().Add(5 * time.Second)
		none(t, q)
		stats(t, q, 1, 2, 1)
		r := arecv(bg, q)
		time.Sleep(time.Until(due) - time.Nanosecond)
		if r().done {
			t.Fatal("delivered before the delay was over")
		}
		time.Sleep(time.Nanosecond)
		got := r()
		if !got.done || string(got.v.Body) != "a" || got.v.Attempt != 2 {
			t.Fatalf("after the delay: %+v", got)
		}
		none(t, q)
		ok(t, got.v.Ack())
		take(t, q, "b")
	})
}

func TestExpiry(t *testing.T) {
	bubble(t, func(t *testing.T) {
		var dl dead
		q := New(opts(4, 2, &dl))
		defer q.Close()
		pub(t, q, "k", "a")
		pub(t, q, "k", "b")
		first := take(t, q, "a")
		r := arecv(bg, q)
		time.Sleep(lease - time.Millisecond - time.Nanosecond)
		if r().done {
			t.Fatal("lease ran out early")
		}
		time.Sleep(time.Millisecond + time.Nanosecond)
		got := r()
		if !got.done || string(got.v.Body) != "a" || got.v.Attempt != 2 {
			t.Fatalf("a blocked receiver should get an expired message: %+v", got)
		}
		is(t, first.Ack(), ErrStale)
		is(t, first.Nack(0), ErrStale)
		is(t, first.Extend(time.Hour), ErrStale)
		stats(t, q, 1, 1, 0)
		// nobody calls anything: the dead letter still arrives, on time
		time.Sleep(lease - time.Nanosecond)
		dl.is(t)
		time.Sleep(time.Nanosecond)
		dl.is(t, "a/2")
		is(t, got.v.Ack(), ErrStale)
		take(t, q, "b")
	})
}

func TestStaleTimerDoesNotExpireALaterLease(t *testing.T) {
	bubble(t, func(t *testing.T) {
		q := New(opts(4, 5, nil))
		defer q.Close()
		pub(t, q, "", "a")
		d := take(t, q, "a")
		time.Sleep(6 * time.Second)
		ok(t, d.Nack(0))
		e := take(t, q, "a")
		time.Sleep(6 * time.Second)
		stats(t, q, 0, 1, 0)
		ok(t, e.Extend(20*time.Second))
		time.Sleep(19 * time.Second)
		stats(t, q, 0, 1, 0)
		ok(t, e.Extend(time.Second))
		time.Sleep(time.Second)
		stats(t, q, 1, 0, 0)
		is(t, e.Ack(), ErrStale)
		f := take(t, q, "a")
		is(t, d.Ack(), ErrStale)
		is(t, e.Nack(0), ErrStale)
		ok(t, f.Ack())
		is(t, f.Ack(), ErrStale)
		stats(t, q, 0, 0, 0)
	})
}

func TestAttemptsRunOut(t *testing.T) {
	bubble(t, func(t *testing.T) {
		var dl dead
		q := New(opts(4, 1, &dl))
		defer q.Close()
		pub(t, q, "k", "a")
		pub(t, q, "k", "b")
		ok(t, take(t, q, "a").Nack(time.Hour))
		dl.is(t, "a/1")
		take(t, q, "b")
		time.Sleep(time.Hour)
		dl.is(t, "a/1", "b/1")
		stats(t, q, 0, 0, 0)
	})
}

func TestBackpressureIsFIFO(t *testing.T) {
	bubble(t, func(t *testing.T) {
		q := New(opts(1, 3, nil))
		defer q.Close()
		pub(t, q, "", "a")
		ctx, cancel := context.WithCancel(bg)
		p1 := apub(bg, q, "", "p1")
		synctest.Wait()
		p2 := apub(ctx, q, "", "p2")
		synctest.Wait()
		p3 := apub(bg, q, "", "p3")
		synctest.Wait()
		d := take(t, q, "a")
		if p1().done {
			t.Fatal("a leased message still takes room")
		}
		ok(t, d.Ack())
		if r := p1(); !r.done || r.err != nil || p2().done || p3().done {
			t.Fatal("expected exactly the first publisher to get in")
		}
		cancel()
		is(t, p2().err, context.Canceled)
		d = take(t, q, "p1")
		ok(t, d.Ack())
		late := apub(bg, q, "", "late")
		if r := p3(); !r.done || r.err != nil || late().done {
			t.Fatal("the third publisher should be next")
		}
		ok(t, take(t, q, "p3").Ack())
		if r := late(); !r.done || r.err != nil {
			t.Fatal("late publisher stuck")
		}
		take(t, q, "late")
	})
}

func TestCancelRacingWithRoom(t *testing.T) {
	for range 200 {
		bubble(t, func(t *testing.T) {
			q := New(opts(1, 3, nil))
			defer q.Close()
			pub(t, q, "", "a")
			d := take(t, q, "a")
			ctx, cancel := context.WithCancel(bg)
			p1 := apub(ctx, q, "", "p1")
			synctest.Wait()
			p2 := apub(bg, q, "", "p2")
			synctest.Wait()
			go cancel()
			ok(t, d.Ack())
			r1 := p1()
			if r1.err != nil {
				is(t, r1.err, context.Canceled)
				if !p2().done {
					t.Fatal("room left unused after a cancel")
				}
				take(t, q, "p2")
				none(t, q)
			} else {
				ok(t, take(t, q, "p1").Ack())
				if !p2().done {
					t.Fatal("second publisher stuck")
				}
				take(t, q, "p2")
			}
		})
	}
}

func TestCancelledReceiverLosesNothing(t *testing.T) {
	for range 200 {
		bubble(t, func(t *testing.T) {
			q := New(opts(2, 3, nil))
			defer q.Close()
			ctx, cancel := context.WithCancel(bg)
			r1 := arecv(ctx, q)
			synctest.Wait()
			r2 := arecv(bg, q)
			synctest.Wait()
			go cancel()
			pub(t, q, "", "a")
			a, b := r1(), r2()
			if a.err != nil {
				is(t, a.err, context.Canceled)
				if !b.done || b.err != nil {
					t.Fatal("message stranded")
				}
			} else if b.done {
				t.Fatal("delivered twice")
			}
		})
	}
}

func TestManyReceiversWake(t *testing.T) {
	bubble(t, func(t *testing.T) {
		q := New(opts(8, 3, nil))
		defer q.Close()
		var rs []func() result[*Delivery]
		for range 5 {
			rs = append(rs, arecv(bg, q))
		}
		synctest.Wait()
		for i := range 5 {
			pub(t, q, "", fmt.Sprint(i))
		}
		for _, r := range rs {
			if !r().done {
				t.Fatal("receiver left waiting with messages ready")
			}
		}
	})
}

func TestDeadLetterMayUseTheQueue(t *testing.T) {
	bubble(t, func(t *testing.T) {
		var q *Queue
		calls := 0
		var mu sync.Mutex
		o := opts(2, 1, nil)
		o.DeadLetter = func(m Message) {
			q.Stats()
			if !strings.HasPrefix(string(m.Body), "dlq:") {
				if _, err := q.Publish(bg, "", append([]byte("dlq:"), m.Body...)); err != nil {
					t.Error(err)
				}
				mu.Lock()
				calls++
				mu.Unlock()
			}
		}
		q = New(o)
		defer q.Close()
		pub(t, q, "", "a")
		pub(t, q, "", "b")
		p := apub(bg, q, "", "c")
		synctest.Wait()
		d := take(t, q, "a")
		n := async(func() (int, error) { return 0, d.Nack(0) })
		synctest.Wait()
		if !p().done {
			t.Fatal("the blocked publisher was first in line")
		}
		// the queue is full again, so the dead letter's publish waits
		ok(t, take(t, q, "b").Ack())
		if r := n(); !r.done || r.err != nil {
			t.Fatal("nack stuck")
		}
		ok(t, take(t, q, "c").Ack())
		take(t, q, "dlq:a")
		// by expiry, with the queue full
		pub(t, q, "", "e")
		time.Sleep(lease)
		synctest.Wait()
		mu.Lock()
		defer mu.Unlock()
		if calls != 1 {
			t.Fatalf("calls %d", calls)
		}
	})
}

func TestWaitingDeadLetterDoesNotStallExpiry(t *testing.T) {
	bubble(t, func(t *testing.T) {
		block := make(chan struct{})
		var mu sync.Mutex
		var seen []string
		o := opts(4, 1, nil)
		o.DeadLetter = func(m Message) {
			mu.Lock()
			seen = append(seen, string(m.Body))
			mu.Unlock()
			<-block
		}
		q := New(o)
		defer q.Close()
		defer close(block)
		pub(t, q, "", "a")
		pub(t, q, "", "b")
		take(t, q, "a")
		time.Sleep(time.Second)
		take(t, q, "b")
		time.Sleep(2 * lease)
		stats(t, q, 0, 0, 0)
		mu.Lock()
		defer mu.Unlock()
		if len(seen) != 2 {
			t.Fatalf("dead letters %v", seen)
		}
	})
}

func TestDrain(t *testing.T) {
	bubble(t, func(t *testing.T) {
		release := make(chan struct{})
		var dl dead
		o := opts(2, 2, nil)
		o.DeadLetter = func(m Message) {
			<-release
			dl.add(m)
		}
		q := New(o)
		defer q.Close()
		pub(t, q, "k", "a")
		pub(t, q, "k", "b")
		blocked := apub(bg, q, "", "c")
		synctest.Wait()
		ctx, cancel := context.WithTimeout(bg, time.Second)
		defer cancel()
		first := adrain(ctx, q)
		is(t, blocked().err, ErrClosed)
		_, err := q.Publish(bg, "", nil)
		is(t, err, ErrClosed)
		time.Sleep(time.Second)
		is(t, first().err, context.DeadlineExceeded)
		_, err = q.Publish(bg, "", nil)
		is(t, err, ErrClosed)
		second := adrain(bg, q)
		ok(t, take(t, q, "a").Nack(0))
		a := take(t, q, "a")
		waiting := arecv(bg, q)
		if waiting().done {
			t.Fatal("receive returned while b is still to come")
		}
		ok(t, a.Ack())
		got := waiting()
		if !got.done || got.err != nil || string(got.v.Body) != "b" {
			t.Fatalf("%+v", got)
		}
		other := arecv(bg, q)
		ok(t, got.v.Nack(3*time.Second))
		if other().done || second().done {
			t.Fatal("finished with a delayed message outstanding")
		}
		time.Sleep(3 * time.Second)
		b := other()
		if !b.done || b.err != nil {
			t.Fatalf("%+v", b)
		}
		last := arecv(bg, q)
		n := async(func() (int, error) { return 0, b.v.Nack(0) })
		synctest.Wait()
		is(t, last().err, ErrClosed)
		if second().done {
			t.Fatal("drain returned with a DeadLetter call still running")
		}
		close(release)
		if r := second(); !r.done || r.err != nil {
			t.Fatalf("drain: %+v", r)
		}
		ok(t, n().err)
		ok(t, q.Drain(bg))
		dl.is(t, "b/2")
	})
}

func TestDrainByExpiry(t *testing.T) {
	bubble(t, func(t *testing.T) {
		var dl dead
		q := New(opts(2, 1, &dl))
		defer q.Close()
		pub(t, q, "", "a")
		take(t, q, "a")
		d := adrain(bg, q)
		r := arecv(bg, q)
		time.Sleep(lease)
		if x := d(); !x.done || x.err != nil {
			t.Fatalf("drain: %+v", x)
		}
		is(t, r().err, ErrClosed)
		dl.is(t, "a/1")
	})
}

func TestClose(t *testing.T) {
	bubble(t, func(t *testing.T) {
		var dl dead
		q := New(opts(2, 1, &dl))
		pub(t, q, "k", "a")
		pub(t, q, "k", "b")
		d := take(t, q, "a")
		p := apub(bg, q, "", "c")
		r := arecv(bg, q)
		ctx := context.Background()
		synctest.Wait()
		dr := adrain(ctx, q)
		synctest.Wait()
		q.Close()
		q.Close()
		is(t, p().err, ErrClosed)
		is(t, r().err, ErrClosed)
		is(t, dr().err, ErrClosed)
		is(t, d.Ack(), ErrClosed)
		is(t, d.Nack(0), ErrClosed)
		is(t, d.Extend(time.Second), ErrClosed)
		_, err := q.Publish(bg, "", nil)
		is(t, err, ErrClosed)
		_, err = q.Receive(bg)
		is(t, err, ErrClosed)
		time.Sleep(10 * lease)
		dl.is(t)
	})
}

func TestStress(t *testing.T) {
	bubble(t, func(t *testing.T) {
		var mu sync.Mutex
		holder := map[string]bool{}
		lastAcked := map[string]int{}
		var deadN, ackN int
		o := opts(5, 3, nil)
		o.DeadLetter = func(m Message) {
			mu.Lock()
			defer mu.Unlock()
			deadN++
		}
		q := New(o)
		defer q.Close()
		var wg, pubs sync.WaitGroup
		for k := range 4 {
			pubs.Go(func() {
				for i := 1; i <= 25; i++ {
					_, err := q.Publish(bg, fmt.Sprint("k", k), fmt.Append(nil, i))
					if err != nil {
						t.Error(err)
						return
					}
				}
			})
		}
		for w := range 6 {
			wg.Go(func() {
				for i := 0; ; i++ {
					d, err := q.Receive(bg)
					if err != nil {
						return
					}
					var n int
					fmt.Sscan(string(d.Body), &n)
					mu.Lock()
					if holder[d.Key] {
						t.Errorf("two leases on key %s", d.Key)
					}
					if n != lastAcked[d.Key]+1 {
						t.Errorf("key %s: got %d after %d", d.Key, n, lastAcked[d.Key])
					}
					holder[d.Key] = true
					mu.Unlock()
					time.Sleep(time.Duration(w+i%3) * time.Second)
					mu.Lock()
					holder[d.Key] = false
					switch (w + i) % 4 {
					case 0:
						if d.Attempt == 3 {
							lastAcked[d.Key] = n // this Nack removes it
						}
						mu.Unlock()
						d.Nack(time.Duration(i%2) * time.Second)
					default:
						// recorded before Ack releases the key
						lastAcked[d.Key] = n
						ackN++
						mu.Unlock()
						ok(t, d.Ack())
					}
				}
			})
		}
		pubs.Wait()
		ok(t, q.Drain(bg))
		wg.Wait()
		if ackN+deadN != 100 {
			t.Errorf("%d acked and %d dead, want 100 in total", ackN, deadN)
		}
	})
}
