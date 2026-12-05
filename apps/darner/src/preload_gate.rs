//! Live controls for a running preload: how much of the PC it may use, and pause.
//!
//! `DARNER_PRELOAD_CONTROLS=1` (off by default; read once). With it off every function
//! here does nothing and no thread is started, so the preload runs as it always did.
//!
//! With it on, the window of `darner play` (`preload_ui`) writes one line at a time to the
//! stdin of `darner preload`: `limit <percent>`, `pause` or `go`. This process reads them
//! on a small thread. Each of the three steps asks [`wait_turn`] for a permit before each
//! operation (one shader, one chunk of pipelines for a child process with its retries, one
//! pipeline of the library) and drops it when the operation is done, so:
//!
//! - a limit of `p` percent lets `max(1, ceil(p x threads / 100))` operations run at once.
//!   No worker owns a slot: whichever asks while a permit is free takes it, so a worker
//!   that has to wait never holds back work the others can do, and every step still ends
//!   (the library's fixed slices all get done, only slower);
//! - a pause hands out no new permit;
//! - a limit lowered or a pause applies to the next permit asked for, and work that has
//!   begun always finishes. A step 2 child process (40 pipelines) runs on
//!   until it is done, and no child is started while waiting, so nothing is waiting for a
//!   line from a child and the 180 s silent-child watchdog (`warm::run_child`) has nothing
//!   to time.
//!
//! `DARNER_PRELOAD_LOAD=<percent>` (1 to 100, also only with the controls on) is the
//! limit the preload starts with; the window shows it.
// The window (and so most of the line writing) is Windows only.
#![cfg_attr(not(windows), allow(dead_code))]

use std::io::BufRead;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

/// How long a parked thread sleeps between looks at the state.
const PARKED: Duration = Duration::from_millis(100);

/// One line of the control channel.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Control {
    /// `limit <percent>`: 1 to 100.
    Limit(usize),
    /// `pause`: no new work.
    Pause,
    /// `go`: carry on.
    Go,
    /// `stop`: finish the work in hand, save and end (`DARNER_PRELOAD_SAVE_PARTIAL=1`); the gate opens.
    Stop,
}

impl Control {
    /// The line that says it, without the newline.
    pub(crate) fn line(self) -> String {
        match self {
            Control::Limit(p) => format!("limit {p}"),
            Control::Pause => "pause".into(),
            Control::Go => "go".into(),
            Control::Stop => "stop".into(),
        }
    }

    /// Reads a line. Anything not understood is `None` (and is ignored by the listener).
    pub(crate) fn parse(line: &str) -> Option<Control> {
        let mut words = line.split_whitespace();
        let command = words.next()?;
        let control = match command {
            "pause" => Control::Pause,
            "go" => Control::Go,
            "stop" => Control::Stop,
            "limit" => Control::Limit(percent(words.next()?)?),
            _ => return None,
        };
        // No trailing words.
        words.next().is_none().then_some(control)
    }
}

/// A percentage, `50` or `50%`: 1 to 100 (more is held to 100, 0 and anything else is not one).
pub(crate) fn percent(text: &str) -> Option<usize> {
    let n: usize = text.trim().trim_end_matches('%').trim().parse().ok()?;
    (n > 0).then_some(n.min(100))
}

/// The start preset, `DARNER_PRELOAD_LOAD`: 100 (no limit) when it is not set or not a percentage.
pub(crate) fn start_percent() -> usize {
    std::env::var("DARNER_PRELOAD_LOAD").ok().and_then(|v| percent(&v)).unwrap_or(100)
}

/// How many of `threads` may work at `percent`: at least one, all at 100.
pub(crate) fn slots(percent: usize, threads: usize) -> usize {
    (percent.clamp(1, 100) * threads).div_ceil(100).max(1)
}

/// The state the controls change.
pub(crate) struct Gate {
    percent: AtomicUsize,
    paused: AtomicBool,
    /// Permits out now.
    running: AtomicUsize,
    /// A stop was asked for: nothing is parked any more.
    stopped: AtomicBool,
}

/// One operation's permit: held while it runs, given back on drop.
#[must_use = "the permit is held until it is dropped"]
pub(crate) struct Turn<'a>(Option<&'a Gate>);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        if let Some(gate) = self.0 {
            gate.running.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Gate {
    pub(crate) const fn new() -> Self {
        Gate { percent: AtomicUsize::new(100), paused: AtomicBool::new(false), running: AtomicUsize::new(0), stopped: AtomicBool::new(false) }
    }

    pub(crate) fn apply(&self, control: Control) {
        match control {
            Control::Limit(p) => self.percent.store(p.clamp(1, 100), Ordering::Relaxed),
            Control::Pause => self.paused.store(true, Ordering::Relaxed),
            Control::Go => self.paused.store(false, Ordering::Relaxed),
            Control::Stop => {
                self.stopped.store(true, Ordering::Relaxed);
                self.paused.store(false, Ordering::Relaxed);
            }
        }
    }

    /// Takes a permit if one is free now (not paused, fewer than the limit of `threads` out).
    /// A stopped gate (`stop` asked for) hands one out at once: nothing is parked any more.
    fn try_enter(&self, threads: usize) -> Option<Turn<'_>> {
        if self.stopped.load(Ordering::Relaxed) {
            self.running.fetch_add(1, Ordering::AcqRel);
            return Some(Turn(Some(self)));
        }
        if self.paused.load(Ordering::Relaxed) {
            return None;
        }
        let limit = slots(self.percent.load(Ordering::Relaxed), threads);
        let mut out = self.running.load(Ordering::Acquire);
        loop {
            if out >= limit {
                return None;
            }
            match self.running.compare_exchange_weak(out, out + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Turn(Some(self))),
                Err(now) => out = now,
            }
        }
    }

    /// Returns with a permit once one is free: for one operation of a step of `threads` workers.
    pub(crate) fn enter(&self, threads: usize) -> Turn<'_> {
        loop {
            if let Some(turn) = self.try_enter(threads) {
                return turn;
            }
            std::thread::sleep(PARKED);
        }
    }
}

static GATE: Gate = Gate::new();

/// `DARNER_PRELOAD_CONTROLS=1`, read once.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DARNER_PRELOAD_CONTROLS").is_some_and(|v| v == "1"))
}

/// Called by a worker thread (of `threads` in its step) before each operation: the permit
/// it holds while the operation runs. Returns at once, with nothing to hold, when the
/// controls are off.
pub(crate) fn wait_turn(threads: usize) -> Turn<'static> {
    if enabled() { GATE.enter(threads) } else { Turn(None) }
}

/// Reads the control lines from `input` until it ends; each one understood is applied to `gate`.
/// `on_stop` is `Some` when this process was started to listen for the window's stop
/// (`DARNER_PRELOAD_SAVE_PARTIAL=1`, `warm::stop::listening`): a `stop` line and the end of the
/// input (the window gone) both call it, and the reader ends. It is the one reader of stdin;
/// without it the end of the input changes nothing.
fn listen_to(gate: &Gate, input: impl BufRead, on_stop: Option<&dyn Fn()>) {
    for line in input.lines().map_while(Result::ok) {
        if let Some(control) = Control::parse(&line) {
            gate.apply(control);
            if control == Control::Stop {
                if let Some(stop) = on_stop {
                    stop();
                }
                return;
            }
        }
    }
    // The end of the input (the window went away without a word): carry on as it was, unless
    // this process listens for a stop, where the pipe closing is one.
    if let Some(stop) = on_stop {
        gate.apply(Control::Stop);
        stop();
    }
}

/// `darner preload` calls it first: sets the start preset and starts reading stdin, when
/// the controls are on.
pub(crate) fn start() {
    if !enabled() {
        return;
    }
    GATE.apply(Control::Limit(start_percent()));
    let spawned = std::thread::Builder::new().name("darner-preload-controls".into()).spawn(|| {
        let stop = || crate::warm::stop::request();
        listen_to(&GATE, std::io::stdin().lock(), crate::warm::stop::listening().then_some(&stop as &dyn Fn()));
    });
    if let Err(e) = spawned {
        println!("(The preload's controls could not start: {e}. It runs without them.)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_and_written_back() {
        assert_eq!(Control::parse("limit 50"), Some(Control::Limit(50)));
        assert_eq!(Control::parse("  limit 10% \r\n"), Some(Control::Limit(10)));
        assert_eq!(Control::parse("limit 500"), Some(Control::Limit(100)));
        assert_eq!(Control::parse("pause"), Some(Control::Pause));
        assert_eq!(Control::parse("go"), Some(Control::Go));
        for bad in ["", "limit", "limit 0", "limit x", "limit 5 6", "pause now", "stop now", "LIMIT 5"] {
            assert_eq!(Control::parse(bad), None, "{bad:?}");
        }
        for c in [Control::Limit(80), Control::Pause, Control::Go, Control::Stop] {
            assert_eq!(Control::parse(&c.line()), Some(c));
        }
    }

    #[test]
    fn a_percentage_becomes_threads_and_one_always_works() {
        assert_eq!(slots(100, 14), 14);
        assert_eq!(slots(80, 14), 12);
        assert_eq!(slots(50, 14), 7);
        assert_eq!(slots(10, 14), 2);
        assert_eq!(slots(10, 4), 1);
        assert_eq!(slots(1, 32), 1);
        assert_eq!(slots(10, 0), 1);
        assert_eq!(slots(0, 8), 1);
        assert_eq!(slots(200, 8), 8);
    }

    #[test]
    fn the_limit_caps_the_permits_and_pause_hands_out_none() {
        let gate = Gate::new();
        let all: Vec<_> = (0..8).map(|_| gate.try_enter(8).expect("100 %")).collect();
        assert!(gate.try_enter(8).is_none());
        drop(all);
        gate.apply(Control::Limit(50));
        let held: Vec<_> = (0..4).map(|_| gate.try_enter(8).expect("50 % of 8")).collect();
        assert!(gate.try_enter(8).is_none());
        // The same percentage on a step with fewer threads (2 of 3), and one always works.
        assert!(gate.try_enter(3).is_none(), "4 are out already");
        drop(held);
        let two: Vec<_> = (0..3).filter_map(|_| gate.try_enter(3)).collect();
        assert_eq!(two.len(), 2);
        drop(two);
        gate.apply(Control::Limit(1));
        assert!(gate.try_enter(8).is_some());
        gate.apply(Control::Limit(100));
        gate.apply(Control::Pause);
        assert!(gate.try_enter(8).is_none());
        gate.apply(Control::Go);
        assert!(gate.try_enter(8).is_some());
    }

    #[test]
    fn a_permit_is_given_back_and_pause_lets_work_in_progress_finish() {
        let gate = Gate::new();
        gate.apply(Control::Limit(25));
        let one = gate.try_enter(4).unwrap();
        gate.apply(Control::Pause);
        assert!(gate.try_enter(4).is_none());
        drop(one);
        assert_eq!(gate.running.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_waiting_worker_goes_on_when_the_limit_is_raised() {
        use std::sync::Arc;
        let gate = Arc::new(Gate::new());
        gate.apply(Control::Pause);
        let (done, waiter) = (Arc::new(AtomicBool::new(false)), Arc::clone(&gate));
        let flag = Arc::clone(&done);
        let t = std::thread::spawn(move || {
            let _turn = waiter.enter(4);
            flag.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(Duration::from_millis(250));
        assert!(!done.load(Ordering::SeqCst), "it worked through a pause");
        gate.apply(Control::Go);
        t.join().unwrap();
        assert!(done.load(Ordering::SeqCst));
    }

    /// The library step: every worker owns a fixed slice and takes a permit per pipeline.
    /// At 50 % every slice must still be done, and never more than the limit at once.
    #[test]
    fn fixed_slices_all_get_done_below_max() {
        use std::sync::Arc;
        use std::sync::mpsc::channel;
        let gate = Arc::new(Gate::new());
        gate.apply(Control::Limit(50));
        let (now, most, done) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (tx, rx) = channel();
        let (g, n, m, d) = (Arc::clone(&gate), Arc::clone(&now), Arc::clone(&most), Arc::clone(&done));
        std::thread::spawn(move || {
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        for _ in 0..3 {
                            let _turn = g.enter(4);
                            m.fetch_max(n.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(5));
                            n.fetch_sub(1, Ordering::SeqCst);
                            d.fetch_add(1, Ordering::SeqCst);
                        }
                    });
                }
            });
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(20)).expect("the slices did not all finish at 50 %");
        assert_eq!(done.load(Ordering::SeqCst), 12);
        assert!(most.load(Ordering::SeqCst) <= 2, "{} at once", most.load(Ordering::SeqCst));
    }

    #[test]
    fn the_listener_applies_what_it_understands_and_ignores_the_rest() {
        let gate = Gate::new();
        listen_to(&gate, &b"limit 10\nnonsense\npause\n\nlimit 80\ngo\n"[..], None);
        assert!(!gate.paused.load(Ordering::Relaxed));
        assert_eq!(gate.percent.load(Ordering::Relaxed), 80);
        // Ending in a pause stays paused: the end of the input changes nothing.
        listen_to(&gate, &b"pause\n"[..], None);
        assert!(gate.try_enter(4).is_none());
        listen_to(&gate, &b""[..], None);
        assert!(gate.try_enter(4).is_none());
    }

    #[test]
    fn a_stop_line_opens_the_gate_and_calls_the_stop_and_the_end_of_input_does_too_when_listening() {
        use std::cell::Cell;
        let gate = Gate::new();
        let calls = Cell::new(0);
        let stop = || calls.set(calls.get() + 1);
        listen_to(&gate, &b"pause\nlimit 10\nstop\npause\n"[..], Some(&stop));
        assert_eq!(calls.get(), 1, "the reader ended at the stop line");
        assert!(gate.try_enter(4).is_some(), "a stopped gate parks nothing, paused or limited");
        let gate = Gate::new();
        listen_to(&gate, &b"pause\n"[..], Some(&stop));
        assert_eq!(calls.get(), 2, "the pipe closing is a stop");
        assert!(gate.try_enter(4).is_some());
        // Not listening: a stop line still opens the gate, the end of the input is nothing.
        let gate = Gate::new();
        listen_to(&gate, &b"pause\n"[..], None);
        assert!(gate.try_enter(4).is_none());
        assert_eq!(Control::parse("stop"), Some(Control::Stop));
        assert_eq!(Control::Stop.line(), crate::warm::stop::STOP_LINE);
    }

    #[test]
    fn the_controls_are_off_unless_asked_for() {
        // The test environment does not set the switch; nothing waits.
        if std::env::var_os("DARNER_PRELOAD_CONTROLS").is_none() {
            assert!(!enabled());
            let _turn = wait_turn(1);
        }
    }
}
