//! The speed and memory that `docs/design.md` promises. Run it with `just bench` on a quiet machine.

use std::time::{Duration, Instant};

use crate::support::Terminal;

const KEYS: usize = 200;

/// Times from a key to the screen that shows it.
fn typing(t: &mut Terminal) -> Vec<Duration> {
    let mut times: Vec<Duration> = Vec::new();
    for n in 0..KEYS {
        let c = char::from(b'a' + u8::try_from(n % 26).unwrap());
        let before = t.text();
        let line = before.lines().rfind(|l| l.starts_with('›')).unwrap_or_default().to_owned();
        let wanted = if n % 40 == 0 { format!("› {c}") } else { format!("{line}{c}") };
        if n % 40 == 0 && n > 0 {
            t.send("\x15");
            t.sees("Write the next");
        }
        let start = Instant::now();
        t.send(&c.to_string());
        t.until("the key", |s| s.lines().any(|l| l == wanted));
        times.push(start.elapsed());
        std::thread::sleep(Duration::from_millis(7));
    }
    times.sort_unstable();
    times
}

/// Processor time used so far, and memory in MiB.
fn usage(t: &Terminal) -> (Duration, u64) {
    let pid = t.child.process_id().unwrap();
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let fields: Vec<u64> =
        stat.rsplit(')').next().unwrap().split_whitespace().skip(11).take(2).map(|f| f.parse().unwrap()).collect();
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let memory = status.lines().find_map(|l| l.strip_prefix("VmRSS:")).unwrap();
    let memory: u64 = memory.trim().trim_end_matches(" kB").parse().unwrap();
    // A tick is 10 ms on every Linux we use.
    (Duration::from_millis((fields[0] + fields[1]) * 10), memory / 1024)
}

#[test]
#[ignore = "needs a quiet machine and a release build"]
fn a_long_session_stays_fast() {
    let start = Instant::now();
    let mut t = Terminal::start(&["demo", "--history", "10000", "--pace", "2"], 160, 50);
    t.sees("Ask the agent");
    println!("open with 10,000 entries: {:?}", start.elapsed());

    // Nothing happens, so nothing may be drawn.
    std::thread::sleep(Duration::from_secs(1));
    let (frames, (before, _)) = (t.frames(), usage(&t));
    std::thread::sleep(Duration::from_secs(3));
    let (after, memory) = usage(&t);
    println!(
        "idle: {} frames, {:?} of processor time in 3 s, {memory} MiB",
        t.frames() - frames,
        after.saturating_sub(before)
    );
    assert_eq!(t.frames(), frames);
    assert!(after.saturating_sub(before) <= Duration::from_millis(20));

    t.send("/long\r");
    t.sees("Part 1");
    let (before, frames, start) = (usage(&t).0, t.frames(), Instant::now());
    let times = typing(&mut t);
    let elapsed = start.elapsed();
    let (after, memory) = usage(&t);
    let (middle, p95, worst) = (times[KEYS / 2], times[KEYS * 95 / 100], times[KEYS - 1]);
    println!("key to screen while it streams: median {middle:?}, p95 {p95:?}, worst {worst:?}");
    let share = after.saturating_sub(before).as_secs_f64() / elapsed.as_secs_f64() * 100.0;
    println!("streaming: {} frames in {elapsed:?}, {share:.0}% of a processor, {memory} MiB", t.frames() - frames);
    assert!(p95 <= Duration::from_millis(16), "{p95:?}");
    assert!(memory < 200, "{memory} MiB");

    // Scrolling through the history while text arrives.
    let mut pages: Vec<Duration> = Vec::new();
    for _ in 0..100 {
        let before = t.text();
        let start = Instant::now();
        t.send("\x1b[5~");
        t.until("a page", |s| s != before);
        pages.push(start.elapsed());
        std::thread::sleep(Duration::from_millis(5));
    }
    pages.sort_unstable();
    println!("page up: median {:?}, p95 {:?}", pages[50], pages[95]);
    assert!(pages[95] <= Duration::from_millis(33));
    t.quit();
}
