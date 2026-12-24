mod chan;
mod sync;

use chan::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use sync::thread::{spawn, JoinHandle};
use sync::{settle, Mutex};

type C = Chan<u32>;

/// A thread whose completion can be observed without joining it.
struct Task<T> {
    done: Arc<AtomicUsize>,
    h: JoinHandle<T>,
}
impl<T: Send + 'static> Task<T> {
    fn new(f: impl FnOnce() -> T + Send + 'static) -> Self {
        let done = Arc::new(AtomicUsize::new(0));
        let d = done.clone();
        let h = spawn(move || {
            let v = f();
            d.store(1, Ordering::SeqCst);
            v
        });
        Task { done, h }
    }
    fn done(&self) -> bool {
        self.done.load(Ordering::SeqCst) == 1
    }
    fn join(self) -> T {
        self.h.join().unwrap()
    }
}
fn sender(c: &C, v: u32) -> Task<Result<(), u32>> {
    let c = c.clone();
    Task::new(move || c.send(v))
}
fn receiver(c: &C) -> Task<Option<u32>> {
    let c = c.clone();
    Task::new(move || c.recv())
}
fn selector(cases: Vec<Case<u32>>) -> Task<(usize, Outcome<u32>)> {
    Task::new(move || select(cases))
}
fn r(c: &C) -> Case<u32> {
    Case::Recv(c.clone())
}
fn s(c: &C, v: u32) -> Case<u32> {
    Case::Send(c.clone(), v)
}

fn buffered() {
    let c = C::new(2);
    assert_eq!(c.capacity(), 2);
    assert_eq!(c.try_recv(), Err(TryRecvError::Empty));
    c.send(1).unwrap();
    assert_eq!(c.try_send(2), Ok(()));
    assert_eq!(c.try_send(3), Err(TrySendError::Full(3)));
    assert_eq!(c.len(), 2);
    assert_eq!(c.recv(), Some(1));
    assert_eq!(c.try_recv(), Ok(2));
    assert_eq!(c.len(), 0);
}

fn rendezvous() {
    let c = C::new(0);
    assert_eq!(c.try_send(1), Err(TrySendError::Full(1)));
    assert_eq!(c.try_recv(), Err(TryRecvError::Empty));
    let t = sender(&c, 5);
    settle();
    assert!(!t.done(), "send on an unbuffered channel returned with no receiver");
    assert_eq!(c.len(), 0);
    assert_eq!(c.try_recv(), Ok(5));
    assert_eq!(t.join(), Ok(()));
    let t = receiver(&c);
    settle();
    assert_eq!(c.try_send(6), Ok(()));
    assert_eq!(c.try_send(7), Err(TrySendError::Full(7)), "that receiver is already taken");
    assert_eq!(t.join(), Some(6));
}

fn order_of_blocked() {
    for cap in [0u32, 1] {
        let c = C::new(cap as usize);
        if cap == 1 {
            c.send(100).unwrap();
        }
        let mut senders = vec![];
        for v in 1..=4 {
            senders.push(sender(&c, v));
            settle();
        }
        let first = if cap == 1 { 100 } else { 1 };
        assert_eq!(c.recv(), Some(first));
        if cap == 1 {
            assert_eq!(c.try_send(9), Err(TrySendError::Full(9)), "overtook a blocked sender");
        }
        let want: &[u32] = if cap == 1 { &[1, 2, 3, 4] } else { &[2, 3, 4] };
        for &v in want {
            assert_eq!(c.recv(), Some(v));
        }
        for t in senders {
            assert_eq!(t.join(), Ok(()));
        }
        let mut receivers = vec![];
        for _ in 0..4 {
            receivers.push(receiver(&c));
            settle();
        }
        for v in 0..4 {
            c.send(v).unwrap();
        }
        for (v, t) in receivers.into_iter().enumerate() {
            assert_eq!(t.join(), Some(v as u32));
        }
    }
}

fn close() {
    let c = C::new(0);
    let rs = [receiver(&c), receiver(&c), receiver(&c)];
    let sel = selector(vec![r(&c)]);
    settle();
    assert!(c.close());
    assert!(!c.close());
    for t in rs {
        assert_eq!(t.join(), None);
    }
    assert_eq!(sel.join(), (0, Outcome::Closed));
    assert_eq!(c.send(1), Err(1));
    assert_eq!(c.try_send(2), Err(TrySendError::Closed(2)));
    assert_eq!(c.try_recv(), Err(TryRecvError::Closed));
    assert_eq!(c.recv(), None);
    for cap in [0, 1] {
        let c = C::new(cap);
        if cap == 1 {
            c.send(9).unwrap();
        }
        let a = sender(&c, 1);
        let b = sender(&c, 2);
        let x = selector(vec![s(&c, 3)]);
        settle();
        c.close();
        assert_eq!(a.join(), Err(1));
        assert_eq!(b.join(), Err(2));
        assert_eq!(x.join(), (0, Outcome::SendClosed(3)));
        if cap == 1 {
            assert_eq!(c.recv(), Some(9));
        }
        assert_eq!(c.recv(), None);
    }
}

fn close_races_with_traffic() {
    let c = C::new(1);
    let senders: Vec<_> = (0..3).map(|v| sender(&c, v)).collect();
    let receivers: Vec<_> = (0..2).map(|_| receiver(&c)).collect();
    c.close();
    let mut seen = vec![];
    for t in receivers {
        seen.extend(t.join());
    }
    let mut refused = vec![];
    for t in senders {
        if let Err(v) = t.join() {
            refused.push(v);
        }
    }
    while let Some(v) = c.recv() {
        seen.push(v);
    }
    seen.extend(refused);
    seen.sort();
    assert_eq!(seen, vec![0, 1, 2], "a value was lost or duplicated");
}

fn select_blocks() {
    let (a, b) = (C::new(0), C::new(0));
    assert!(try_select(vec![r(&a), s(&b, 1)]).is_none());
    let t = selector(vec![r(&a), r(&b)]);
    settle();
    assert!(!t.done());
    b.send(4).unwrap();
    assert_eq!(t.join(), (1, Outcome::Received(4)));
    // nothing of that select may linger
    assert_eq!(a.try_send(5), Err(TrySendError::Full(5)));
    let u = sender(&a, 6);
    settle();
    assert!(!u.done());
    assert_eq!(a.recv(), Some(6));
    u.join().unwrap();
    let t = selector(vec![s(&a, 7), s(&b, 8)]);
    settle();
    assert_eq!(b.recv(), Some(8));
    assert_eq!(t.join(), (1, Outcome::Sent));
    assert_eq!(a.try_recv(), Err(TryRecvError::Empty));
    let w = receiver(&a);
    settle();
    assert_eq!(try_select(vec![s(&a, 9)]), Some((0, Outcome::Sent)));
    assert_eq!(w.join(), Some(9));
    let w = sender(&a, 10);
    settle();
    assert_eq!(try_select(vec![r(&b), r(&a)]), Some((1, Outcome::Received(10))));
    w.join().unwrap();
}

fn select_does_not_pair_with_itself() {
    let c = C::new(0);
    assert!(try_select(vec![s(&c, 1), r(&c)]).is_none());
    let t = selector(vec![s(&c, 1), r(&c)]);
    settle();
    assert!(!t.done());
    assert_eq!(c.recv(), Some(1));
    assert_eq!(t.join(), (0, Outcome::Sent));
    let t = selector(vec![s(&c, 1), r(&c)]);
    settle();
    c.send(2).unwrap();
    assert_eq!(t.join(), (1, Outcome::Received(2)));
    let t = selector(vec![s(&c, 1), r(&c), r(&c), s(&c, 2)]);
    let u = selector(vec![s(&c, 3), r(&c)]);
    let a = t.join();
    let b = u.join();
    check_pair(&a, &[Some(1), None, None, Some(2)], &b, &[Some(3), None]);
}

/// Exactly one side sent and the other received that value.
fn check_pair(a: &(usize, Outcome<u32>), av: &[Option<u32>], b: &(usize, Outcome<u32>), bv: &[Option<u32>]) {
    match (&a.1, &b.1) {
        (Outcome::Sent, Outcome::Received(v)) => assert!(av[a.0] == Some(*v) && bv[b.0].is_none(), "{a:?} {b:?}"),
        (Outcome::Received(v), Outcome::Sent) => assert!(bv[b.0] == Some(*v) && av[a.0].is_none(), "{a:?} {b:?}"),
        _ => panic!("two selects did not pair up: {a:?} {b:?}"),
    }
}

fn selects_pair_with_each_other() {
    for cap in [0, 0, 0] {
        let (x, y) = (C::new(cap), C::new(cap));
        let a = selector(vec![s(&x, 1), r(&y)]);
        let b = selector(vec![r(&x), s(&y, 2)]);
        check_pair(&a.join(), &[Some(1), None], &b.join(), &[None, Some(2)]);
    }
    // opposite case order on the same two channels
    let (x, y) = (C::new(0), C::new(0));
    let a = selector(vec![r(&x), r(&y)]);
    let b = selector(vec![r(&y), r(&x)]);
    let c = selector(vec![s(&y, 1), s(&x, 2)]);
    let d = selector(vec![s(&x, 3), s(&y, 4)]);
    let mut got = vec![];
    for t in [a, b] {
        match t.join().1 {
            Outcome::Received(v) => got.push(v),
            o => panic!("{o:?}"),
        }
    }
    c.join();
    d.join();
    assert_eq!(x.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(y.try_recv(), Err(TryRecvError::Empty));
    assert_ne!(got[0], got[1]);
}

fn select_and_close() {
    let (a, b) = (C::new(0), C::new(0));
    let t = selector(vec![r(&a), r(&b)]);
    let v = selector(vec![r(&b)]);
    settle();
    b.close();
    assert_eq!(t.join(), (1, Outcome::Closed));
    assert_eq!(v.join(), (0, Outcome::Closed));
    assert_eq!(a.try_send(1), Err(TrySendError::Full(1)));
    let b = C::new(0);
    let u = selector(vec![s(&a, 1), s(&b, 2)]);
    settle();
    b.close();
    assert_eq!(u.join(), (1, Outcome::SendClosed(2)));
    assert_eq!(a.try_recv(), Err(TryRecvError::Empty));
    let t = selector(vec![r(&a), r(&b)]);
    assert_eq!(t.join(), (1, Outcome::Closed));
    // closing while selects are still arriving
    let (a, b) = (C::new(0), C::new(0));
    let t = selector(vec![r(&a), r(&b)]);
    let u = selector(vec![s(&a, 1), s(&b, 2)]);
    b.close();
    match (t.join(), u.join()) {
        ((0, Outcome::Received(1)), (0, Outcome::Sent)) => {}
        ((1, Outcome::Received(2)), (1, Outcome::Sent)) => {}
        ((1, Outcome::Closed), (1, Outcome::SendClosed(2))) => {}
        other => panic!("{other:?}"),
    }
}

fn not_starved() {
    let (a, b) = (C::new(1), C::new(1));
    let mut n = [0; 2];
    for _ in 0..400 {
        let _ = a.try_send(1);
        let _ = b.try_send(2);
        n[select(vec![r(&a), r(&b)]).0] += 1;
    }
    assert!(n[0] >= 50 && n[1] >= 50, "starved: {n:?}");
    let mut n = [0; 2];
    let _ = a.try_send(1);
    let _ = b.try_recv();
    for _ in 0..400 {
        n[try_select(vec![r(&a), s(&b, 1)]).unwrap().0] += 1;
        let _ = a.try_send(1);
        let _ = b.try_recv();
    }
    assert!(n[0] >= 50 && n[1] >= 50, "starved: {n:?}");
}

fn traffic() {
    let data = [C::new(0), C::new(2), C::new(0)];
    let got = Arc::new(Mutex::new(Vec::new()));
    let producers: Vec<_> = (0..3u32)
        .map(|p| {
            let d = data.clone();
            spawn(move || {
                for i in 0..4u32 {
                    let v = p * 100 + i;
                    match (p + i) % 3 {
                        0 => d[(i % 3) as usize].send(v).unwrap(),
                        _ => {
                            let (_, o) = select(vec![s(&d[0], v), s(&d[1], v), s(&d[2], v)]);
                            assert_eq!(o, Outcome::Sent);
                        }
                    }
                }
            })
        })
        .collect();
    let consumers: Vec<_> = (0..3)
        .map(|k| {
            let d = data.clone();
            let got = got.clone();
            spawn(move || {
                let mut open = vec![d[0].clone(), d[1].clone(), d[2].clone()];
                while !open.is_empty() {
                    let (i, o) = if k == 0 && open.len() == 3 {
                        match try_select(open.iter().map(r).collect()) {
                            Some(x) => x,
                            None => select(open.iter().map(r).collect()),
                        }
                    } else {
                        select(open.iter().map(r).collect())
                    };
                    match o {
                        Outcome::Received(v) => got.lock().unwrap().push(v),
                        Outcome::Closed => {
                            open.remove(i);
                        }
                        o => panic!("{o:?}"),
                    }
                }
            })
        })
        .collect();
    for t in producers {
        t.join().unwrap();
    }
    for c in &data {
        c.close();
    }
    for t in consumers {
        t.join().unwrap();
    }
    let mut v = got.lock().unwrap().clone();
    v.sort();
    let want: Vec<u32> = (0..3).flat_map(|p| (0..4).map(move |i| p * 100 + i)).collect();
    assert_eq!(v, want, "a value was lost or duplicated");
}

fn main() {
    let all: [(&str, fn(), u64); 13] = [
        ("buffered", buffered, 20),
        ("rendezvous", rendezvous, 200),
        ("order of blocked operations", order_of_blocked, 100),
        ("close", close, 150),
        ("close racing traffic", close_races_with_traffic, 400),
        ("select blocks", select_blocks, 200),
        ("select with itself", select_does_not_pair_with_itself, 300),
        ("selects with each other", selects_pair_with_each_other, 300),
        ("select and close", select_and_close, 300),
        ("ready cases", not_starved, 3),
        ("traffic", traffic, 250),
        ("close again", close, 30),
        ("rendezvous again", rendezvous, 30),
    ];
    for (name, body, seeds) in all {
        for seed in 1..=seeds {
            sync::run(name, seed, body);
        }
        println!("ok {name}");
    }
    println!("PASS {}", std::env::args().nth(1).unwrap_or_default());
}
