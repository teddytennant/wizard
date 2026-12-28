//! Deterministic implementation of `crate::sync`: real threads, one running at a time.
use std::cell::{Cell, UnsafeCell};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::LockResult;

#[derive(Clone, Copy, PartialEq)]
enum St {
    Run,
    Mutex(usize),
    Cond(usize),
    Join(usize),
    Settle,
    Done,
}

struct Sched {
    threads: Vec<St>,
    current: usize,
    rng: u64,
    steps: u64,
    seed: u64,
    scenario: &'static str,
    pct: bool,
    prio: Vec<u64>,
}

static SCHED: std::sync::Mutex<Sched> = std::sync::Mutex::new(Sched {
    threads: Vec::new(),
    current: 0,
    rng: 1,
    steps: 0,
    seed: 0,
    scenario: "",
    pct: false,
    prio: Vec::new(),
});
static TURN: std::sync::Condvar = std::sync::Condvar::new();
thread_local!(static ME: Cell<usize> = const { Cell::new(0) });

pub fn fail(why: &str) -> ! {
    let (name, seed) = SCHED.try_lock().map(|s| (s.scenario, s.seed)).unwrap_or(("?", 0));
    println!("FAIL scenario {name}, seed {seed}: {why}");
    std::process::exit(1);
}

impl Sched {
    fn rnd(&mut self, n: usize) -> usize {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        ((self.rng >> 11) % n as u64) as usize
    }

    fn pick(&mut self) -> Result<Option<usize>, &'static str> {
        self.steps += 1;
        if self.steps > 100_000 {
            return Err("no progress after 100000 steps (spinning or livelock)");
        }
        if self.rnd(12) == 0 {
            let w: Vec<usize> = (0..self.threads.len()).filter(|&i| matches!(self.threads[i], St::Cond(_))).collect();
            if !w.is_empty() {
                let i = w[self.rnd(w.len())];
                self.threads[i] = St::Run;
            }
        }
        let run: Vec<usize> = (0..self.threads.len()).filter(|&i| self.threads[i] == St::Run).collect();
        if run.is_empty() {
            if let Some(i) = self.threads.iter().position(|&t| t == St::Settle) {
                self.threads[i] = St::Run;
                return Ok(Some(i));
            }
            if self.threads.iter().all(|&t| t == St::Done) {
                return Ok(None);
            }
            return Err("deadlock: every thread is blocked");
        }
        let mut p = run[self.rnd(run.len())];
        if self.pct {
            p = *run.iter().max_by_key(|&&i| self.prio[i]).unwrap();
            if self.rnd(15) == 0 {
                self.prio[p] = self.rnd(1000) as u64;
            }
        }
        Ok(Some(p))
    }
}

/// Give up the processor in state `st` and return once scheduled again.
fn switch(st: St) {
    let me = ME.with(Cell::get);
    let mut s = SCHED.lock().unwrap();
    s.threads[me] = st;
    match s.pick() {
        Ok(Some(next)) => s.current = next,
        Ok(None) => return,
        Err(why) => {
            drop(s);
            fail(why)
        }
    }
    TURN.notify_all();
    if st == St::Done {
        return;
    }
    while s.current != me {
        s = TURN.wait(s).unwrap();
    }
}

fn wake(f: impl Fn(St) -> bool) {
    let mut s = SCHED.lock().unwrap();
    for t in s.threads.iter_mut() {
        if f(*t) {
            *t = St::Run;
        }
    }
}

pub fn settle() {
    switch(St::Settle);
}

pub fn run(scenario: &'static str, seed: u64, body: fn()) {
    {
        let mut s = SCHED.lock().unwrap();
        s.threads = vec![St::Run];
        s.prio = vec![500];
        s.current = 0;
        s.steps = 0;
        s.seed = seed;
        s.scenario = scenario;
        s.pct = seed % 2 == 1;
        s.rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    }
    ME.with(|m| m.set(0));
    if std::panic::catch_unwind(body).is_err() {
        fail("panicked (see message above)");
    }
    let unfinished = SCHED.lock().unwrap().threads.iter().skip(1).any(|&t| t != St::Done);
    if unfinished {
        fail("threads still running after the scenario");
    }
}

pub struct Mutex<T: ?Sized> {
    owner: AtomicUsize,
    data: UnsafeCell<T>,
}
unsafe impl<T: ?Sized + Send> Send for Mutex<T> {}
unsafe impl<T: ?Sized + Send> Sync for Mutex<T> {}

pub struct MutexGuard<'a, T: ?Sized> {
    lock: &'a Mutex<T>,
}

impl<T> Mutex<T> {
    pub const fn new(t: T) -> Self {
        Mutex { owner: AtomicUsize::new(0), data: UnsafeCell::new(t) }
    }
}
impl<T: ?Sized> Mutex<T> {
    fn addr(&self) -> usize {
        &self.owner as *const _ as usize
    }
    fn acquire(&self) {
        let me = ME.with(Cell::get) + 1;
        loop {
            match self.owner.load(Ordering::SeqCst) {
                0 => break,
                o if o == me => fail("locked a mutex twice on one thread"),
                _ => switch(St::Mutex(self.addr())),
            }
        }
        self.owner.store(me, Ordering::SeqCst);
    }
    fn release(&self) {
        self.owner.store(0, Ordering::SeqCst);
        let a = self.addr();
        wake(|t| t == St::Mutex(a));
    }
    pub fn lock(&self) -> LockResult<MutexGuard<'_, T>> {
        switch(St::Run);
        self.acquire();
        Ok(MutexGuard { lock: self })
    }
}
impl<T: ?Sized> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}
impl<T: ?Sized> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}
impl<T: ?Sized> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.release();
        if !std::thread::panicking() {
            switch(St::Run);
        }
    }
}

pub struct Condvar {
    id: u8,
}
impl Condvar {
    pub const fn new() -> Self {
        Condvar { id: 0 }
    }
    fn addr(&self) -> usize {
        &self.id as *const _ as usize
    }
    pub fn wait<'a, T>(&self, guard: MutexGuard<'a, T>) -> LockResult<MutexGuard<'a, T>> {
        let lock = guard.lock;
        std::mem::forget(guard);
        lock.release();
        switch(St::Cond(self.addr()));
        lock.acquire();
        Ok(MutexGuard { lock })
    }
    pub fn wait_while<'a, T, F: FnMut(&mut T) -> bool>(
        &self,
        mut guard: MutexGuard<'a, T>,
        mut condition: F,
    ) -> LockResult<MutexGuard<'a, T>> {
        while condition(&mut guard) {
            guard = self.wait(guard)?;
        }
        Ok(guard)
    }
    pub fn notify_one(&self) {
        let a = self.addr();
        {
            let mut s = SCHED.lock().unwrap();
            let w: Vec<usize> = (0..s.threads.len()).filter(|&i| s.threads[i] == St::Cond(a)).collect();
            if !w.is_empty() {
                let i = w[s.rnd(w.len())];
                s.threads[i] = St::Run;
            }
        }
        switch(St::Run);
    }
    pub fn notify_all(&self) {
        let a = self.addr();
        wake(|t| t == St::Cond(a));
        switch(St::Run);
    }
}

pub mod thread {
    use super::*;

    pub struct JoinHandle<T> {
        id: usize,
        os: std::thread::JoinHandle<T>,
    }

    pub fn spawn<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
        let id = {
            let mut s = SCHED.lock().unwrap();
            s.threads.push(St::Run);
            let p = s.rnd(1000) as u64;
            s.prio.push(p);
            s.threads.len() - 1
        };
        let os = std::thread::spawn(move || {
            ME.with(|m| m.set(id));
            {
                let mut s = SCHED.lock().unwrap();
                while s.current != id {
                    s = TURN.wait(s).unwrap();
                }
            }
            let out = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
                Ok(v) => v,
                Err(_) => fail("a thread panicked (see message above)"),
            };
            wake(|t| t == St::Join(id));
            switch(St::Done);
            out
        });
        switch(St::Run);
        JoinHandle { id, os }
    }

    impl<T> JoinHandle<T> {
        pub fn join(self) -> std::thread::Result<T> {
            while SCHED.lock().unwrap().threads[self.id] != St::Done {
                switch(St::Join(self.id));
            }
            self.os.join()
        }
    }
}
