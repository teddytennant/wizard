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
use std::collections::VecDeque;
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

struct State<T> {
    buf: VecDeque<T>,
    closed: bool,
}

struct Inner<T> {
    state: Mutex<State<T>>,
    not_empty: Condvar,
    not_full: Condvar,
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
            state: Mutex::new(State { buf: VecDeque::new(), closed: false }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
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
        let mut s = self.0.state.lock().unwrap();
        while !s.closed && s.buf.len() >= self.0.cap.max(1) {
            s = self.0.not_full.wait(s).unwrap();
        }
        if s.closed {
            return Err(value);
        }
        s.buf.push_back(value);
        self.0.not_empty.notify_one();
        Ok(())
    }

    pub fn recv(&self) -> Option<T> {
        let mut s = self.0.state.lock().unwrap();
        while s.buf.is_empty() && !s.closed {
            s = self.0.not_empty.wait(s).unwrap();
        }
        let value = s.buf.pop_front();
        self.0.not_full.notify_one();
        value
    }

    pub fn try_send(&self, value: T) -> Result<(), TrySendError<T>> {
        let mut s = self.0.state.lock().unwrap();
        if s.closed {
            return Err(TrySendError::Closed(value));
        }
        if s.buf.len() >= self.0.cap.max(1) {
            return Err(TrySendError::Full(value));
        }
        s.buf.push_back(value);
        self.0.not_empty.notify_one();
        Ok(())
    }

    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let mut s = self.0.state.lock().unwrap();
        match s.buf.pop_front() {
            Some(v) => {
                self.0.not_full.notify_one();
                Ok(v)
            }
            None if s.closed => Err(TryRecvError::Closed),
            None => Err(TryRecvError::Empty),
        }
    }

    pub fn close(&self) -> bool {
        let mut s = self.0.state.lock().unwrap();
        let first = !s.closed;
        s.closed = true;
        self.0.not_empty.notify_one();
        first
    }
}

pub fn try_select<T>(cases: Vec<Case<T>>) -> Option<(usize, Outcome<T>)> {
    for (i, case) in cases.into_iter().enumerate() {
        match case {
            Case::Recv(ch) => match ch.try_recv() {
                Ok(v) => return Some((i, Outcome::Received(v))),
                Err(TryRecvError::Closed) => return Some((i, Outcome::Closed)),
                Err(TryRecvError::Empty) => {}
            },
            Case::Send(ch, v) => match ch.try_send(v) {
                Ok(()) => return Some((i, Outcome::Sent)),
                Err(TrySendError::Closed(v)) => return Some((i, Outcome::SendClosed(v))),
                Err(TrySendError::Full(_)) => {}
            },
        }
    }
    None
}

pub fn select<T>(mut cases: Vec<Case<T>>) -> (usize, Outcome<T>) {
    loop {
        for i in 0..cases.len() {
            match cases.remove(i) {
                Case::Recv(ch) => match ch.try_recv() {
                    Ok(v) => return (i, Outcome::Received(v)),
                    Err(TryRecvError::Closed) => return (i, Outcome::Closed),
                    Err(TryRecvError::Empty) => cases.insert(i, Case::Recv(ch)),
                },
                Case::Send(ch, v) => match ch.try_send(v) {
                    Ok(()) => return (i, Outcome::Sent),
                    Err(TrySendError::Closed(v)) => return (i, Outcome::SendClosed(v)),
                    Err(TrySendError::Full(v)) => cases.insert(i, Case::Send(ch, v)),
                },
            }
        }
        std::thread::yield_now();
    }
}
