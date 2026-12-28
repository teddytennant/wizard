//! Channels with Go's semantics.
//!
//! - `Chan::new(cap)`: a FIFO holding up to `cap` values. With `cap == 0` there
//!   is no buffer: a send completes only by handing its value to a receiver.
//! - `send` blocks until the value is accepted; it gives the value back if the
//!   channel is closed (before or while waiting).
//! - `recv` blocks until it has a value; `None` once the channel is closed and
//!   drained. Values buffered before `close` are still received.
//! - `try_send` / `try_recv` never wait for another thread to arrive. On an
//!   unbuffered channel they succeed only if a partner is already blocked.
//! - Operations blocked on a channel are served in the order they blocked, and
//!   a newly arriving operation does not overtake them.
//! - `close` returns true for the call that closed the channel.
//! - `len` is the number of buffered values.
//! - `select` performs exactly one of its cases, blocking until one can run,
//!   like Go's `select`. A case on a closed channel can always run. The other
//!   cases have no effect; their send values are dropped. A select never pairs
//!   with itself, and two selects can pair with each other. The same channel may
//!   appear in several cases. When the same cases are ready call after call,
//!   none of them is starved.
//! - `try_select` does the same but returns `None` if no case can run now.
use crate::sync::{Condvar, Mutex};
use std::collections::hash_map::RandomState;
use std::collections::VecDeque;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq)]
pub enum TrySendError<T> {
    Full(T),
    Closed(T),
}

#[derive(Debug, PartialEq, Eq)]
pub enum TryRecvError {
    Empty,
    Closed,
}

pub enum Case<T> {
    Recv(Chan<T>),
    Send(Chan<T>, T),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome<T> {
    Received(T),
    /// A receive case on a closed, drained channel.
    Closed,
    Sent,
    /// A send case on a closed channel.
    SendClosed(T),
}

struct Slot<T> {
    done: bool,
    result: Option<(usize, Outcome<T>)>,
}

/// One blocked operation. It may be queued on several channels; the first to
/// claim it wins.
struct Waiter<T> {
    slot: Mutex<Slot<T>>,
    wake: Condvar,
}

impl<T> Waiter<T> {
    fn complete(&self, case: usize, outcome: Outcome<T>) -> Result<(), Outcome<T>> {
        let mut slot = self.slot.lock().unwrap();
        if slot.done {
            return Err(outcome);
        }
        slot.done = true;
        slot.result = Some((case, outcome));
        self.wake.notify_one();
        Ok(())
    }
}

struct State<T> {
    buf: VecDeque<T>,
    recvq: VecDeque<(Arc<Waiter<T>>, usize)>,
    sendq: VecDeque<(Arc<Waiter<T>>, usize, T)>,
    closed: bool,
}

impl<T> State<T> {
    fn next_sender(&mut self) -> Option<T> {
        while let Some((w, case, value)) = self.sendq.pop_front() {
            if w.complete(case, Outcome::Sent).is_ok() {
                return Some(value);
            }
        }
        None
    }

    fn poll_recv(&mut self) -> Option<Outcome<T>> {
        if let Some(value) = self.buf.pop_front() {
            if let Some(next) = self.next_sender() {
                self.buf.push_back(next);
            }
            return Some(Outcome::Received(value));
        }
        match self.next_sender() {
            Some(value) => Some(Outcome::Received(value)),
            None => self.closed.then_some(Outcome::Closed),
        }
    }

    fn poll_send(&mut self, cap: usize, mut value: T) -> Result<Outcome<T>, T> {
        if self.closed {
            return Ok(Outcome::SendClosed(value));
        }
        while let Some((w, case)) = self.recvq.pop_front() {
            match w.complete(case, Outcome::Received(value)) {
                Ok(()) => return Ok(Outcome::Sent),
                Err(Outcome::Received(v)) => value = v,
                Err(_) => unreachable!(),
            }
        }
        if self.buf.len() < cap {
            self.buf.push_back(value);
            return Ok(Outcome::Sent);
        }
        Err(value)
    }
}

struct Inner<T> {
    state: Mutex<State<T>>,
    cap: usize,
}

pub struct Chan<T>(Arc<Inner<T>>);

impl<T> Clone for Chan<T> {
    fn clone(&self) -> Self {
        Chan(self.0.clone())
    }
}

impl<T> Chan<T> {
    pub fn new(cap: usize) -> Self {
        Chan(Arc::new(Inner {
            state: Mutex::new(State {
                buf: VecDeque::new(),
                recvq: VecDeque::new(),
                sendq: VecDeque::new(),
                closed: false,
            }),
            cap,
        }))
    }

    pub fn capacity(&self) -> usize {
        self.0.cap
    }

    pub fn len(&self) -> usize {
        self.0.state.lock().unwrap().buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn send(&self, value: T) -> Result<(), T> {
        match select(vec![Case::Send(self.clone(), value)]).1 {
            Outcome::Sent => Ok(()),
            Outcome::SendClosed(v) => Err(v),
            _ => unreachable!(),
        }
    }

    pub fn recv(&self) -> Option<T> {
        match select(vec![Case::Recv(self.clone())]).1 {
            Outcome::Received(v) => Some(v),
            _ => None,
        }
    }

    pub fn try_send(&self, value: T) -> Result<(), TrySendError<T>> {
        match self.0.state.lock().unwrap().poll_send(self.0.cap, value) {
            Ok(Outcome::SendClosed(v)) => Err(TrySendError::Closed(v)),
            Ok(_) => Ok(()),
            Err(v) => Err(TrySendError::Full(v)),
        }
    }

    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        match self.0.state.lock().unwrap().poll_recv() {
            Some(Outcome::Received(v)) => Ok(v),
            Some(_) => Err(TryRecvError::Closed),
            None => Err(TryRecvError::Empty),
        }
    }

    pub fn close(&self) -> bool {
        let mut s = self.0.state.lock().unwrap();
        if s.closed {
            return false;
        }
        s.closed = true;
        while let Some((w, case)) = s.recvq.pop_front() {
            let _ = w.complete(case, Outcome::Closed);
        }
        while let Some((w, case, v)) = s.sendq.pop_front() {
            let _ = w.complete(case, Outcome::SendClosed(v));
        }
        true
    }
}

pub fn try_select<T>(cases: Vec<Case<T>>) -> Option<(usize, Outcome<T>)> {
    run(cases, false)
}

pub fn select<T>(cases: Vec<Case<T>>) -> (usize, Outcome<T>) {
    run(cases, true).expect("a blocking select always fires")
}

fn run<T>(cases: Vec<Case<T>>, block: bool) -> Option<(usize, Outcome<T>)> {
    let channel = |c: &Case<T>| match c {
        Case::Recv(ch) | Case::Send(ch, _) => ch.clone(),
    };
    let mut channels: Vec<Chan<T>> = cases.iter().map(channel).collect();
    channels.sort_by_key(|c| Arc::as_ptr(&c.0) as usize);
    channels.dedup_by(|a, b| Arc::ptr_eq(&a.0, &b.0));
    let index: Vec<usize> = cases
        .iter()
        .map(|c| {
            let ch = channel(c);
            channels.iter().position(|x| Arc::ptr_eq(&x.0, &ch.0)).unwrap()
        })
        .collect();
    let mut locks: Vec<_> = channels.iter().map(|c| c.0.state.lock().unwrap()).collect();

    let n = cases.len();
    let mut order: Vec<usize> = (0..n).collect();
    if n > 1 {
        let mut seed = RandomState::new().build_hasher().finish();
        for i in (1..n).rev() {
            order.swap(i, (seed % (i as u64 + 1)) as usize);
            seed = seed.rotate_right(11).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
    let mut cases: Vec<Option<Case<T>>> = cases.into_iter().map(Some).collect();
    for i in order {
        match cases[i].take().unwrap() {
            Case::Recv(ch) => match locks[index[i]].poll_recv() {
                Some(out) => return Some((i, out)),
                None => cases[i] = Some(Case::Recv(ch)),
            },
            Case::Send(ch, v) => match locks[index[i]].poll_send(ch.0.cap, v) {
                Ok(out) => return Some((i, out)),
                Err(v) => cases[i] = Some(Case::Send(ch, v)),
            },
        }
    }
    if !block {
        return None;
    }
    let waiter = Arc::new(Waiter { slot: Mutex::new(Slot { done: false, result: None }), wake: Condvar::new() });
    for (i, case) in cases.into_iter().enumerate() {
        match case.unwrap() {
            Case::Recv(_) => locks[index[i]].recvq.push_back((waiter.clone(), i)),
            Case::Send(_, v) => locks[index[i]].sendq.push_back((waiter.clone(), i, v)),
        }
    }
    drop(locks);
    let mut slot = waiter.slot.lock().unwrap();
    while !slot.done {
        slot = waiter.wake.wait(slot).unwrap();
    }
    let result = slot.result.take();
    drop(slot);
    for c in &channels {
        let mut s = c.0.state.lock().unwrap();
        s.recvq.retain(|(w, _)| !Arc::ptr_eq(w, &waiter));
        s.sendq.retain(|(w, _, _)| !Arc::ptr_eq(w, &waiter));
    }
    result
}
