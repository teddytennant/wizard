//! What check.py builds around the generated kernel: the other side of `lab verify`, and with
//! `speed` the clock.

use std::hint::black_box;
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

use anyhow::Result;
use kernel::{Json, State, canonical, lower};

#[path = "../../src/agent/kernel.rs"]
#[allow(warnings)]
#[forbid(unsafe_code)]
mod kernel;
mod replay;

fn main() -> Result<()> {
    let lines = std::io::stdin().lock().lines();
    if std::env::args().nth(1).as_deref() == Some("speed") {
        return speed(&lines.collect::<std::io::Result<Vec<_>>>()?);
    }
    let mut out = std::io::stdout().lock();
    for line in lines {
        let answer = Json::parse(&line?).and_then(|case| replay::replay(&case));
        let answer = match answer {
            Ok((harness, actions)) => Json::from([
                ("harness", Json::Map(harness)),
                (
                    "next",
                    Json::List(actions.into_iter().map(Json::from).collect()),
                ),
            ]),
            Err(err) => Json::from([("error", format!("{err:#}").into())]),
        };
        writeln!(out, "{}", canonical(&answer))?;
        out.flush()?;
    }
    Ok(())
}

/// A pass over the cases does what `wizard -p --harness` does with the kernel, and nothing else.
/// Prints the steps in one and the microseconds the best one took.
fn speed(lines: &[String]) -> Result<()> {
    let (mut best, mut steps) = (Duration::MAX, 0);
    let began = Instant::now();
    let mut passes = 0;
    while passes < 5 || (began.elapsed() < Duration::from_secs(3) && passes < 1000) {
        let start = Instant::now();
        steps = 0;
        for line in lines {
            steps += pass(line)?;
        }
        best = best.min(start.elapsed());
        passes += 1;
    }
    println!("{steps} {:.3}", best.as_secs_f64() * 1e6);
    Ok(())
}

fn pass(line: &str) -> Result<usize> {
    let case = Json::parse(line)?;
    let harness = lower(case.at("spec")?, case.str_at("model")?)?;
    let mut state = State::new(harness, &case, &[])?;
    let log = case.list_at("log")?;
    for event in log {
        black_box(canonical(event));
        state.add(event)?;
        let action = state.decide()?;
        if action.str_at("do")? == "sample" {
            black_box(state.request_sha()?);
            black_box(state.messages_text()?);
        }
    }
    Ok(log.len())
}
