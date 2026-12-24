package queue

import (
	"context"
	"testing"
	"time"
)

func TestRoundTrip(t *testing.T) {
	ctx := context.Background()
	q := New(Options{Capacity: 4, LeaseTimeout: time.Second, MaxAttempts: 3})
	defer q.Close()
	for _, body := range []string{"a", "b"} {
		if _, err := q.Publish(ctx, "k", []byte(body)); err != nil {
			t.Fatal(err)
		}
	}
	for _, want := range []string{"a", "b"} {
		d, err := q.Receive(ctx)
		if err != nil || string(d.Body) != want {
			t.Fatal(d, err)
		}
		if err := d.Ack(); err != nil {
			t.Fatal(err)
		}
	}
}
