use chans::{select, Case, Chan, Outcome};
use std::thread;

#[test]
fn pipeline() {
    let a = Chan::new(4);
    let b = a.clone();
    let t = thread::spawn(move || {
        for i in 0..100 {
            a.send(i).unwrap();
        }
        a.close();
    });
    let mut got = Vec::new();
    while let Some(v) = b.recv() {
        got.push(v);
    }
    t.join().unwrap();
    assert_eq!(got, (0..100).collect::<Vec<_>>());
}

#[test]
fn select_ready() {
    let a = Chan::new(1);
    let b: Chan<i32> = Chan::new(1);
    a.send(7).unwrap();
    let (i, out) = select(vec![Case::Recv(b), Case::Recv(a)]);
    assert_eq!((i, out), (1, Outcome::Received(7)));
}
