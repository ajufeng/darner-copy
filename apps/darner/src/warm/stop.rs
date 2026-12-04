//! The stop `darner preload` hears from the window that started it (with
//! `DARNER_PRELOAD_SAVE_PARTIAL=1`; off otherwise).
//!
//! The window starts the preload with `DARNER_PRELOAD_STOP_STDIN=1` (set by it, not a switch
//! to set by hand) and a pipe on its stdin. A line `stop` on that pipe, or the pipe closing
//! (the window is gone), sets [`requested`]. Step 3 (`into_library`) looks at it before each
//! pipeline: the workers finish the one in hand, are joined, and the final save runs, so what
//! was made since the last chunked save is kept. Steps 1 and 2 do not look at it (the window
//! only asks when step 3 is running); they only check it once, before step 3 begins.
//!
//! Without `DARNER_PRELOAD_STOP_STDIN=1` nothing reads stdin: a preload started from a
//! console or a script whose stdin is closed is never stopped by that.

use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};

/// What the window writes to the preload's stdin.
pub(crate) const STOP_LINE: &str = "stop";

/// Set by the window's environment: this preload listens on its stdin.
pub(crate) const LISTEN: &str = "DARNER_PRELOAD_STOP_STDIN";

static STOP: AtomicBool = AtomicBool::new(false);

/// Whether a stop was asked for.
pub(crate) fn requested() -> bool {
    STOP.load(Ordering::Acquire)
}

/// Sets the stop (for the controls' reader of the same stdin, see `preload_gate`).
pub(crate) fn request() {
    STOP.store(true, Ordering::Release);
}

/// Whether this process was started to listen for a stop on its stdin.
pub(crate) fn listening() -> bool {
    std::env::var_os(LISTEN).is_some_and(|v| v == "1")
}

/// Starts the thread that reads stdin, when this process was started to listen.
pub(crate) fn listen() {
    // With `DARNER_PRELOAD_CONTROLS=1` the controls' reader owns stdin (`preload_gate::listen_to`): one reader.
    if !listening() || crate::preload_gate::enabled() {
        return;
    }
    let _ = std::thread::Builder::new().name("darner-preload-stop".into()).spawn(|| read_until_stop(std::io::stdin(), &STOP));
}

/// Reads `input` line by line until a line `stop`, or its end or a read error (the other
/// side is gone), and sets `flag`. Other lines are ignored.
pub(crate) fn read_until_stop(input: impl Read, flag: &AtomicBool) {
    for line in BufReader::new(input).lines() {
        match line {
            Ok(line) if line.trim() == STOP_LINE => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    flag.store(true, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stop_line_sets_the_flag_and_other_lines_do_not() {
        let flag = AtomicBool::new(false);
        read_until_stop(&b"hello\n\nstop\nmore\n"[..], &flag);
        assert!(flag.load(Ordering::Acquire));
    }

    #[test]
    fn the_input_closing_is_a_stop_too() {
        let flag = AtomicBool::new(false);
        read_until_stop(&b"hello\nstill here\n"[..], &flag);
        assert!(flag.load(Ordering::Acquire));
        let flag = AtomicBool::new(false);
        read_until_stop(&b""[..], &flag);
        assert!(flag.load(Ordering::Acquire));
    }

    #[test]
    fn a_pipe_that_is_open_and_quiet_does_not_stop() {
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let (read, mut write) = std::io::pipe().unwrap();
        let seen = flag.clone();
        let reader = std::thread::spawn(move || read_until_stop(read, &seen));
        {
            use std::io::Write;
            write.write_all(b"not yet\n").unwrap();
            write.flush().unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!flag.load(Ordering::Acquire));
        {
            use std::io::Write;
            write.write_all(b"stop\n").unwrap();
        }
        reader.join().unwrap();
        assert!(flag.load(Ordering::Acquire));
    }
}
