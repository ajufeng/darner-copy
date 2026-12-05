//! The window shown while shaders are preloaded (F1's PRELOAD SHADERS, and the preload a
//! start runs by itself): what step it is at, how far, about how long it still takes, and
//! two buttons: play now (the preload stops, what it made is kept, and the next preload
//! goes on from there) or quit.
//!
//! The work is `darner preload <folder> --all` in a process of its own, as before; this
//! reads the lines it prints (they still go to the console window too) and shows them as
//! a bar. `--all`: every pipeline the title created in earlier runs is made (some 84,000,
//! of which a run draws with about 2,000), not only the ones those runs drew with, so a
//! place seen for the first time has its pipelines made already.
//!
//! The window says what the preload is doing as well as how far: the time in the step, a
//! line naming the activity from the last line read (opening the saved library, making
//! pipelines, saving it), and a note when the count has stood still for a minute while the
//! compiles go on. The preload's lines, and what it logs, are also written to
//! `<home>\logs\darner-preload-<time>-<pid>.log`, which a player can attach to a report.
//!
//! Drawn by hand with GDI in the project's colours, so it needs no manifest and no common
//! controls.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{ChildStdin, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::preload_gate::{self, Control};

/// How the preload ended.
pub(crate) enum Outcome {
    /// It ran to its end (or could not be started).
    Finished(std::io::Result<ExitStatus>),
    /// "Play now": stopped by the player; what was made is kept.
    PlayNow,
    /// The window was closed or "Quit" pressed: nothing is started.
    Quit,
}

use darner_core::i18n::{format as tr_format, text as tr};

/// The steps of a preload, as the window names them.
const STEPS: [&str; 3] = [
    "preload.step.translate",
    "preload.step.build",
    "preload.step.store",
];

/// What the preload is doing, from the last line that said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Activity {
    None,
    /// Opening the saved pipeline library, before the first pipeline is made.
    Opening,
    /// Making pipelines; a slow one takes seconds.
    Building,
    /// Writing the library, the last thing step 3 does.
    Saving,
    /// A save found another Darner writing the library and was skipped.
    LockHeld,
}

/// How long the window waits for the preload to save and exit after asking it to stop
/// (`DARNER_PRELOAD_SAVE_PARTIAL=1`, step 3), before it kills it. A save of the library
/// takes seconds (1 to 2 GB) plus the pipelines in hand (seconds each); a kill in the middle
/// of the write leaves the older library, so this is long.
const STOP_WAIT: Duration = Duration::from_secs(60);

/// A count standing still this long, with compiles going on, gets a note.
const STILL_AFTER: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct Progress {
    /// 0 before the first line, then 1 to 3 ([`STEPS`]).
    step: usize,
    done: u64,
    total: u64,
    /// When the step's first count came, for the time left.
    since: Option<Instant>,
    /// When the step began, for the time in it.
    step_since: Option<Instant>,
    /// When the count last changed.
    changed: Option<Instant>,
    activity: Activity,
    /// A `compile memory` line was seen: the compiles are going on.
    compiling: bool,
}

impl Progress {
    const NEW: Progress = Progress {
        step: 0,
        done: 0,
        total: 0,
        since: None,
        step_since: None,
        changed: None,
        activity: Activity::None,
        compiling: false,
    };
}

static PROGRESS: Mutex<Progress> = Mutex::new(Progress::NEW);
/// The log file of this preload, for the window.
static LOG_PATH: Mutex<String> = Mutex::new(String::new());
/// The line that says the pipeline library was saved was seen (the preload's last step is done).
static SAVED: AtomicBool = AtomicBool::new(false);
/// `DARNER_PRELOAD_RESUME`: what the last preload left (the window says so), empty when nothing.
static RESUME: Mutex<String> = Mutex::new(String::new());
/// The preload's process ended by itself.
static ENDED: AtomicBool = AtomicBool::new(false);
/// When the preload was asked to stop and the window waits for it.
static STOPPING: Mutex<Option<Instant>> = Mutex::new(None);
/// 0: nothing chosen; 1: play now; 2: quit.
static CHOICE: AtomicU8 = AtomicU8::new(0);
/// The button under the pointer: 0 none, 1 play now, 2 quit.
static HOVER: AtomicU8 = AtomicU8::new(0);
/// The preload's controls (`DARNER_PRELOAD_CONTROLS=1`): the pipe to its stdin, the load
/// asked for in percent, and whether it is paused. Only the window changes them.
static CONTROL: Mutex<Option<ChildStdin>> = Mutex::new(None);
static LOAD: AtomicUsize = AtomicUsize::new(100);
static PAUSED: AtomicBool = AtomicBool::new(false);

/// Tells the preload (one line on its stdin). A preload that is gone is not an error here.
fn send(control: Control) {
    if let Some(pipe) = CONTROL.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = writeln!(pipe, "{}", control.line()).and_then(|()| pipe.flush());
    }
}

/// Whether the preset and Pause buttons act: not while the preload is asked to stop (it
/// opens its gate for the stop, so a limit or a pause would only confuse).
fn buttons_work(stopping: bool) -> bool {
    !stopping
}

/// A preset button or the pause button was pressed.
fn control(what: Control) {
    match what {
        // The stop is not a button: `try_graceful_stop` sends it.
        Control::Stop => return,
        Control::Limit(p) => LOAD.store(p, Ordering::Relaxed),
        Control::Pause => PAUSED.store(true, Ordering::Relaxed),
        Control::Go => PAUSED.store(false, Ordering::Relaxed),
    }
    send(what);
}

fn progress() -> Progress {
    PROGRESS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The number a line starts with, and the one after ` of `.
fn count_of(line: &str) -> Option<(u64, u64)> {
    let (done, rest) = line.split_once(" of ")?;
    let total: String = rest.chars().take_while(char::is_ascii_digit).collect();
    Some((done.trim().parse().ok()?, total.parse().ok()?))
}

/// The number right before `word` in `line`.
fn number_before(line: &str, word: &str) -> Option<u64> {
    let before = &line[..line.find(word)?];
    let digits: String = before.trim_end().chars().rev().take_while(char::is_ascii_digit).collect();
    digits.chars().rev().collect::<String>().parse().ok()
}

/// What a line the preload printed says of its progress.
fn note(line: &str, p: &mut Progress) {
    let at = |step: usize, done: u64, total: u64, p: &mut Progress| {
        let now = Instant::now();
        if p.step != step {
            p.since = None;
            p.step_since = Some(now);
            p.changed = Some(now);
            p.activity = if step >= 2 { Activity::Building } else { Activity::None };
        }
        if p.since.is_none() && done > 0 {
            p.since = Some(now);
        }
        if (p.done, p.total) != (done, total) {
            p.changed = Some(now);
        }
        (p.step, p.done, p.total) = (step, done, total);
        // A count after "opening" or "saving" means pipelines are being made.
        if done > 0 && step >= 2 && p.activity == Activity::Opening {
            p.activity = Activity::Building;
        }
    };
    if line.contains("compile memory") {
        p.compiling = true;
    } else if line.contains("could not acquire the writer lock") {
        p.activity = Activity::LockHeld;
    } else if line.starts_with("opening the pipeline library") {
        if p.step < 3 {
            at(3, 0, 0, p);
        }
        p.activity = Activity::Opening;
    } else if line.starts_with("saving the pipeline library") {
        p.activity = Activity::Saving;
    } else if let Some(rest) = line.split_once(" shaders in the cache, file ").map(|(_, r)| r) {
        if let Some((file, files)) = count_of(rest) {
            at(1, file, files, p);
        }
    } else if line.contains(" pipelines known, ") {
        at(2, 0, number_before(line, " to make").unwrap_or(0), p);
    } else if line.starts_with("host pipeline library: making ") || line.starts_with("into the pipeline library: ") {
        at(3, 0, number_before(line, " pipelines").unwrap_or(0), p);
    } else if let Some((done, total)) = count_of(line) {
        let library = line.contains(" in the library") || line.contains(" in the pipeline library in ");
        if line.split_once(" of ").is_some_and(|(n, _)| n.bytes().all(|b| b.is_ascii_digit())) {
            at(if library { 3 } else { 2 }, done, total, p);
        }
    }
}

/// The line `warm::into_library` prints once the library is saved: `<made> of <all> in the pipeline library in <s> s`.
fn saved_line(line: &str) -> bool {
    line.split_once(" of ").is_some_and(|(n, rest)| {
        n.bytes().all(|b| b.is_ascii_digit()) && !n.is_empty() && rest.contains(" in the pipeline library in ")
    })
}

/// Where the preload stands now, as the record `DARNER_PRELOAD_RESUME` keeps (`preload_resume`).
pub(crate) fn partial() -> crate::preload_resume::Partial {
    let p = progress();
    crate::preload_resume::Partial {
        step: p.step as u8,
        done: p.done,
        total: p.total,
        finished: SAVED.load(Ordering::Relaxed),
    }
}

/// What the window says of an earlier preload that stopped: "resuming: 63,000 pipelines left".
pub(crate) fn set_resume(left: Option<crate::preload_resume::Left>) {
    let text = match left {
        Some(l) => tr_format(
            if l.files { "preload.resume_files" } else { "preload.resume_pipelines" },
            &[&grouped(l.count)],
        ),
        None => tr("preload.resume").to_owned(),
    };
    *RESUME.lock().unwrap_or_else(|e| e.into_inner()) = text;
}

/// `n` with a comma every three digits.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "about 32 min left" from the step's own pace, once there is enough of it to go by.
fn time_left(p: &Progress, now: Instant) -> Option<String> {
    let secs = now.duration_since(p.since?).as_secs_f64();
    if secs < 8.0 || p.done == 0 || p.total <= p.done {
        return None;
    }
    let left = secs * (p.total - p.done) as f64 / p.done as f64;
    Some(if left < 90.0 {
        tr("preload.progress.minute_left").to_owned()
    } else {
        tr_format("preload.progress.minutes_left", &[&format!("{:.0}", left / 60.0)])
    })
}

/// "7:05" or "1:02:09".
fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The line naming what the preload is doing, for the window; `None` when it has nothing
/// to say. After [`STILL_AFTER`] without a new count, while compiles go on, a pipeline in
/// the making is said to be slow, not stuck.
fn activity_line(p: &Progress, now: Instant) -> Option<String> {
    let still = || {
        let quiet = now.duration_since(p.changed?);
        (p.compiling && quiet >= STILL_AFTER).then_some(quiet)
    };
    Some(match p.activity {
        Activity::None => return None,
        Activity::Opening => tr("preload.activity.opening").to_owned(),
        Activity::Building => match still() {
            Some(quiet) => tr_format("preload.activity.still_working", &[&quiet.as_secs()]),
            None => tr("preload.activity.building").to_owned(),
        },
        Activity::Saving => tr("preload.activity.saving").to_owned(),
        Activity::LockHeld => tr("preload.activity.lock_held").to_owned(),
    })
}

/// The window's hint under the description: step 3's pipelines are written to the
/// library only when it finishes, unless `DARNER_PRELOAD_SAVE_EVERY` or
/// `DARNER_PRELOAD_SAVE_PARTIAL` saves them on the way.
fn play_hint(p: &Progress, saves_on_the_way: bool) -> &'static str {
    if p.step == 3 && !saves_on_the_way { "preload.play_now_description_store" } else { "preload.play_now_description" }
}

/// The lines of the window for `p`: the step with the time in it, the count under the bar,
/// and what it is doing.
fn lines(p: &Progress, now: Instant) -> (String, String, String) {
    let activity = activity_line(p, now).unwrap_or_default();
    if p.step == 0 {
        return (tr("preload.progress.starting").to_owned(), tr("preload.progress.reading_cache").to_owned(), activity);
    }
    let mut step = tr_format("preload.progress.step", &[&p.step, &STEPS.len(), &tr(STEPS[p.step - 1])]);
    if let Some(began) = p.step_since {
        step = tr_format("preload.progress.step_time", &[&step, &clock(now.duration_since(began).as_secs())]);
    }
    if p.total == 0 {
        return (step, tr("preload.progress.counting").to_owned(), activity);
    }
    let what = if p.step == 1 { "preload.progress.files" } else { "preload.progress.pipelines" };
    let mut count = tr_format(
        "preload.progress.count",
        &[&grouped(p.done), &grouped(p.total), &tr(what), &(p.done * 100 / p.total)],
    );
    if let Some(left) = time_left(p, now) {
        count.push_str("  ");
        count.push_str(&left);
    }
    (step, count, activity)
}

/// Where this preload's log goes: `<home>\logs\darner-preload-<time>-<pid>.log`, the five
/// newest of those kept. `None` when the folder cannot be made (the preload then logs to
/// the console only).
fn log_path() -> Option<std::path::PathBuf> {
    const PREFIX: &str = "darner-preload-";
    let logs = crate::play::home().ok()?.join("logs");
    std::fs::create_dir_all(&logs).ok()?;
    let mut old: Vec<_> = std::fs::read_dir(&logs)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(PREFIX))
        .map(|e| (e.file_name(), e.path()))
        .collect();
    // The stamp in the name sorts by time.
    old.sort();
    for (_, gone) in old.iter().rev().skip(4) {
        let _ = std::fs::remove_file(gone);
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    Some(logs.join(format!("{PREFIX}{}-{}.log", crate::play::stamp(now), std::process::id())))
}

/// True for a stderr line the child's logger wrote (a timestamp first, maybe after colour
/// codes, or its `[log]` note): the child's own log file already has it. Anything else is
/// plain output (`Error: ...`, `Caused by:`, a panic message) that only this side can add.
fn is_logged_by_child(line: &str) -> bool {
    let mut s = line;
    // Colour codes (`ESC [ ... m`) the console layer adds on a pipe.
    while let Some(rest) = s.strip_prefix('\u{1b}') {
        match rest.find('m') {
            Some(end) => s = &rest[end + 1..],
            None => break,
        }
    }
    let s = s.trim_start();
    let b = s.as_bytes();
    let stamp = b.len() > 11
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b'T';
    stamp || s.starts_with("[log] ")
}

/// One log line, newline included, written with a single `write_all` under the lock the
/// parent's two reader threads share, so a line of one never lands inside a line of the
/// other. (The child's own logger appends through its own handle: it can still land
/// between two of ours, but the parent's lines no longer split each other.)
fn log_line(file: &Mutex<std::fs::File>, line: &str) {
    use std::io::Write;
    let mut text = String::with_capacity(line.len() + 1);
    text.push_str(line);
    text.push('\n');
    let _ = file.lock().unwrap_or_else(|e| e.into_inner()).write_all(text.as_bytes());
}

/// The lines of `reader` up to its end, bad UTF-8 turned into U+FFFD instead of stopping at
/// the first such line (`BufRead::lines` ends there, the rest of the child's output would be
/// lost, and its pipe left to fill). `\n` and `\r\n` are taken off.
fn lossy_lines(reader: impl std::io::Read) -> impl Iterator<Item = String> {
    let mut reader = BufReader::new(reader);
    let mut bytes = Vec::new();
    std::iter::from_fn(move || {
        bytes.clear();
        // A read error ends the stream like the end does.
        match reader.read_until(b'\n', &mut bytes) {
            Ok(0) | Err(_) => None,
            Ok(_) => {
                let line = String::from_utf8_lossy(&bytes);
                Some(line.trim_end_matches(['\n', '\r']).to_owned())
            }
        }
    })
}

/// Reads the child's stderr line by line: each line goes to `echo` (the console and the
/// progress), and the plain ones, once, to the log file.
fn read_stderr(err: impl std::io::Read, file: Option<std::sync::Arc<Mutex<std::fs::File>>>, mut echo: impl FnMut(&str)) {
    for line in lossy_lines(err) {
        echo(&line);
        if !is_logged_by_child(&line)
            && let Some(file) = file.as_ref()
        {
            log_line(file, &line);
        }
    }
}

/// `text` made to fit by `fits` (true when a string is narrow enough): as it is when it fits, else
/// with the middle of the path replaced by an ellipsis so that the start (the label) and the file
/// name, the end from the last backslash, stay. A name too long for the room alone is cut from its
/// left. Ends in something that fits unless nothing does, then the ellipsis alone.
fn fit_path(text: &str, mut fits: impl FnMut(&str) -> bool) -> String {
    const GAP: char = '\u{2026}';
    if fits(text) {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let tail_at = chars.iter().rposition(|&c| c == '\\').unwrap_or(chars.len() / 2);
    let (head, tail) = chars.split_at(tail_at);
    let join = |head: &[char], tail: &[char]| head.iter().chain(std::iter::once(&GAP)).chain(tail).collect::<String>();
    // The longest start that fits with the whole name after it.
    for keep in (0..=head.len()).rev() {
        let shown = join(&head[..keep], tail);
        if fits(&shown) {
            return shown;
        }
    }
    // The name alone is too long: its end stays.
    for from in 1..tail.len() {
        let shown = join(&[], &tail[from..]);
        if fits(&shown) {
            return shown;
        }
    }
    GAP.to_string()
}

/// Whether a choice is answered by asking the preload to stop (and waiting for its save)
/// instead of killing it: the switch is on, step 3 is the one running (steps 1 and 2 make
/// their pipelines in processes of their own, which only a kill ends, and lose nothing a
/// save would keep), and the pipe to the preload is there.
fn stops_gracefully(save_partial: bool, step: usize, has_pipe: bool) -> bool {
    save_partial && step == 3 && has_pipe
}

/// Writes the stop line to `pipe` and closes it (the end of the pipe says stop too).
fn ask_to_stop(mut pipe: impl Write) -> std::io::Result<()> {
    writeln!(pipe, "{}", crate::warm::stop::STOP_LINE)?;
    pipe.flush()
}

/// Asks the preload to stop when that is possible ([`stops_gracefully`]); true when it did,
/// and the window then waits for it.
fn try_graceful_stop() -> bool {
    let mut pipe = CONTROL.lock().unwrap_or_else(|e| e.into_inner());
    if !stops_gracefully(crate::warm::save_partial_on(), progress().step, pipe.is_some()) {
        return false;
    }
    let Some(pipe) = pipe.take() else { return false };
    if ask_to_stop(pipe).is_err() {
        // Nobody listens: the kill below.
        return false;
    }
    *STOPPING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    true
}

/// How long the stop has taken, while the window waits for it.
fn stopping_for() -> Option<Duration> {
    STOPPING.lock().unwrap_or_else(|e| e.into_inner()).map(|t| t.elapsed())
}

/// Whether the window has waited long enough for a stop (`waited` since the ask).
fn stop_waited_out(waited: Duration) -> bool {
    waited >= STOP_WAIT
}

/// Runs the preload of `folder` with `program` and shows its window until it ends or the
/// player chooses. Without a window (none could be made) it runs to its end as before.
pub(crate) fn run(program: &Path, folder: &Path) -> Outcome {
    *PROGRESS.lock().unwrap_or_else(|e| e.into_inner()) = Progress::NEW;
    ENDED.store(false, Ordering::Relaxed);
    SAVED.store(false, Ordering::Relaxed);
    CHOICE.store(0, Ordering::Relaxed);
    let controls = preload_gate::enabled();
    LOAD.store(preload_gate::start_percent(), Ordering::Relaxed);
    PAUSED.store(false, Ordering::Relaxed);
    *STOPPING.lock().unwrap_or_else(|e| e.into_inner()) = None;
    // Its own log, for a player to attach; the start's log is the title's.
    let log = log_path();
    *LOG_PATH.lock().unwrap_or_else(|e| e.into_inner()) = log.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
    let mut command = Command::new(program);
    // `--all`, or `--used` with DARNER_PRELOAD_EARLY_FIRST=1 (`preload_scope`).
    command.arg("preload").arg(folder).arg(crate::preload_scope::current_argument()).env_remove("DARNER_LOG_FILE");
    if let Some(log) = &log {
        command.env("DARNER_LOG_FILE", log);
    }
    if controls {
        // The window's buttons write their lines here.
        command.stdin(Stdio::piped());
    }
    // stderr too: the log lines (`compile memory`, a save skipped) come there.
    // The pipe is also the stop's (CONTROL). With `DARNER_PRELOAD_SAVE_PARTIAL=1` its stdin is a pipe: a line `stop` (or the pipe
    // closing, this window gone) makes it finish the pipelines in hand, save and exit.
    if crate::warm::save_partial_on() {
        command.env(crate::warm::stop::LISTEN, "1").stdin(Stdio::piped());
    }
    let child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return Outcome::Finished(Err(e)),
    };
    *CONTROL.lock().unwrap_or_else(|e| e.into_inner()) = child.stdin.take();
    // The lines printed (not logged by the child) are added to the same file, by both reader
    // threads through one handle and one lock (`log_line`).
    let file = log
        .as_ref()
        .and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok())
        .map(|f| std::sync::Arc::new(Mutex::new(f)));
    let err_file = file.clone();
    let reader = child.stdout.take().map(|out| {
        std::thread::spawn(move || {
            for line in lossy_lines(out) {
                println!("{line}");
                if let Some(file) = file.as_ref() {
                    log_line(file, &line);
                }
                if saved_line(&line) {
                    SAVED.store(true, Ordering::Relaxed);
                }
                note(&line, &mut PROGRESS.lock().unwrap_or_else(|e| e.into_inner()));
            }
            ENDED.store(true, Ordering::Relaxed);
        })
    });
    let err_reader = child.stderr.take().map(|err| {
        std::thread::spawn(move || {
            read_stderr(err, err_file, |line| {
                eprintln!("{line}");
                note(line, &mut PROGRESS.lock().unwrap_or_else(|e| e.into_inner()));
            })
        })
    });
    window::show();
    let choice = CHOICE.load(Ordering::Relaxed);
    // Closing the pipe is a stop too, for a preload the window leaves in any other way.
    *CONTROL.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if choice != 0 && !ENDED.load(Ordering::Relaxed) {
        // Not ended by itself: it was asked to stop and did not in time (the wait is in the
        // window), or it was not asked. The preload makes pipelines in processes of its own
        // (steps 1 and 2): all of them go. (A job object would need the child suspended at
        // its start to catch its children; `taskkill /T` is what was proven.)
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let status = child.wait();
    if let Some(reader) = reader {
        let _ = reader.join();
    }
    if let Some(reader) = err_reader {
        let _ = reader.join();
    }
    if let Some(log) = &log {
        println!("{}", tr_format("preload.log", &[&log.display()]));
    }
    match choice {
        1 => Outcome::PlayNow,
        2 => Outcome::Quit,
        _ => Outcome::Finished(status),
    }
}

mod window {
    use super::{CHOICE, ENDED, HOVER, LOAD, Ordering, PAUSED, control, lines, preload_gate, progress, stop_waited_out, stopping_for, try_graceful_stop};
    use crate::preload_gate::Control;
    use std::time::Instant;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject,
        DrawTextW, EndPaint, FillRect, FrameRect, GetTextExtentPoint32W, HDC, InvalidateRect, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode,
        SetTextColor,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AdjustWindowRect, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GetClientRect, GetMessageW, GetSystemMetrics, IDC_ARROW, KillTimer, LoadCursorW, LoadIconW, MSG, PostQuitMessage, RegisterClassExW,
        SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, SetForegroundWindow, SetTimer, ShowWindow, TranslateMessage, WM_CLOSE, WM_DESTROY,
        WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_MINIMIZEBOX,
        WS_SYSMENU,
    };

    /// The client area at 96 dots an inch.
    const SIZE: (i32, i32) = (600, 306);
    const MARGIN: i32 = 26;
    /// Play now and Quit, at 96 dots an inch: left, top, right, bottom.
    const PLAY: [i32; 4] = [SIZE.0 - MARGIN - 160, 226, SIZE.0 - MARGIN, 262];
    const QUIT: [i32; 4] = [SIZE.0 - MARGIN - 160 - 12 - 96, 226, SIZE.0 - MARGIN - 160 - 12, 262];
    /// With the controls (`DARNER_PRELOAD_CONTROLS=1`) the window is this much taller: a line
    /// with the load and a row of buttons above Play now and Quit.
    const CONTROLS_HEIGHT: i32 = 52;
    /// The load presets in percent, left to right (the last is "no limit").
    const PRESETS: [usize; 4] = [10, 50, 80, 100];
    /// The pause button, at the right of the preset row.
    const PAUSE: [i32; 4] = [SIZE.0 - MARGIN - 120, 246, SIZE.0 - MARGIN, 270];
    /// Preset `i`'s button.
    fn preset(i: usize) -> [i32; 4] {
        let left = MARGIN + 64 * i as i32;
        [left, 246, left + 56, 270]
    }
    /// What is added to the window's height and to the two buttons' place.
    fn extra() -> i32 {
        if preload_gate::enabled() { CONTROLS_HEIGHT } else { 0 }
    }
    fn lowered(at: [i32; 4]) -> [i32; 4] {
        [at[0], at[1] + extra(), at[2], at[3] + extra()]
    }
    const DT_LEFT: u32 = 0x0;
    const DT_CENTER: u32 = 0x1;
    const DT_VCENTER: u32 = 0x4;
    const DT_SINGLELINE: u32 = 0x20;
    const DT_NOPREFIX: u32 = 0x800;
    const VK_RETURN: usize = 0x0D;

    const fn rgb(r: u32, g: u32, b: u32) -> u32 {
        r | g << 8 | b << 16
    }
    const BACK: u32 = rgb(13, 20, 15);
    const TRACK: u32 = rgb(30, 42, 34);
    const GREEN: u32 = rgb(84, 210, 58);
    const GREEN_HOT: u32 = rgb(120, 232, 92);
    const WHITE: u32 = rgb(240, 246, 241);
    const SOFT: u32 = rgb(160, 182, 167);
    const DIM: u32 = rgb(122, 142, 128);
    const EDGE: u32 = rgb(70, 92, 76);
    const INK: u32 = rgb(8, 22, 10);

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn dpi() -> i32 {
        // SAFETY: a plain query.
        (unsafe { GetDpiForSystem() } as i32).max(96)
    }

    fn scaled(v: i32) -> i32 {
        v * dpi() / 96
    }

    fn rect(at: [i32; 4]) -> RECT {
        RECT { left: scaled(at[0]), top: scaled(at[1]), right: scaled(at[2]), bottom: scaled(at[3]) }
    }

    /// The button at a point of the client area (pixels): 1 play now, 2 quit, 3 to 6 the load
    /// presets, 7 pause or resume, 0 none.
    fn button_at(x: i32, y: i32) -> u8 {
        let inside = |r: RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if inside(rect(lowered(PLAY))) {
            1
        } else if inside(rect(lowered(QUIT))) {
            2
        } else if extra() > 0 {
            if let Some(i) = (0..PRESETS.len()).find(|&i| inside(rect(preset(i)))) {
                3 + i as u8
            } else if inside(rect(PAUSE)) {
                7
            } else {
                0
            }
        } else {
            0
        }
    }

    /// A button with a label: filled when `on`, framed otherwise.
    ///
    /// # Safety
    /// `dc` is a device context to draw into.
    unsafe fn small(dc: HDC, at: [i32; 4], label: &str, on: bool, hot: bool) {
        // SAFETY: `dc` is a device context to draw into (the caller's contract); the rectangle
        // and the frame brush are made here and the brush is deleted before the block ends.
        unsafe {
            let r = rect(at);
            if on {
                fill(dc, &r, if hot { GREEN_HOT } else { GREEN });
            } else {
                if hot {
                    fill(dc, &r, TRACK);
                }
                let edge = CreateSolidBrush(EDGE);
                FrameRect(dc, &r, edge);
                DeleteObject(edge);
            }
            text(dc, label, at, 14, if on { 600 } else { 400 }, if on { INK } else { SOFT }, DT_CENTER | DT_VCENTER);
        }
    }

    /// A load preset or the pause button was pressed.
    fn pressed_control(button: u8) {
        match button {
            3..=6 => control(Control::Limit(PRESETS[button as usize - 3])),
            _ if PAUSED.load(Ordering::Relaxed) => control(Control::Go),
            _ => control(Control::Pause),
        }
    }

    /// # Safety
    /// `dc` is a device context to draw into.
    unsafe fn fill(dc: HDC, r: &RECT, colour: u32) {
        unsafe {
            let brush = CreateSolidBrush(colour);
            FillRect(dc, r, brush);
            DeleteObject(brush);
        }
    }

    /// # Safety
    /// `dc` is a device context to draw into.
    unsafe fn text(dc: HDC, what: &str, at: [i32; 4], size: i32, weight: i32, colour: u32, format: u32) {
        unsafe { draw(dc, what, at, size, weight, colour, format, false) }
    }

    /// As [`text`], with the middle of a path in `what` left out where it does not fit the
    /// row (`super::fit_path`, measured in the row's font): `DT_PATH_ELLIPSIS` did not
    /// shorten a long path at 125 % (120 dpi) in zh-CN and cut off its end.
    ///
    /// # Safety
    /// `dc` is a device context to draw into.
    unsafe fn text_path(dc: HDC, what: &str, at: [i32; 4], size: i32, weight: i32, colour: u32, format: u32) {
        unsafe { draw(dc, what, at, size, weight, colour, format, true) }
    }

    /// # Safety
    /// `dc` is a device context to draw into.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw(dc: HDC, what: &str, at: [i32; 4], size: i32, weight: i32, colour: u32, format: u32, path: bool) {
        unsafe {
            let face = wide(if darner_core::i18n::chinese() { "Microsoft YaHei UI" } else { "Segoe UI" });
            let font = CreateFontW(-scaled(size), 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            let old = SelectObject(dc, font);
            SetTextColor(dc, colour);
            let mut r = rect(at);
            let shown = if path {
                let room = r.right - r.left;
                super::fit_path(what, |candidate| {
                    let w: Vec<u16> = candidate.encode_utf16().collect();
                    let mut extent = windows_sys::Win32::Foundation::SIZE { cx: 0, cy: 0 };
                    // SAFETY: `dc` holds the row's font; `w` is `w.len()` UTF-16 units.
                    let ok = GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32, &mut extent);
                    ok != 0 && extent.cx <= room
                })
            } else {
                what.to_owned()
            };
            let w = wide(&shown);
            DrawTextW(dc, w.as_ptr(), -1, &mut r, format | DT_SINGLELINE | DT_NOPREFIX);
            SelectObject(dc, old);
            DeleteObject(font);
        }
    }

    /// # Safety
    /// `dc` is a device context the size of the client area.
    unsafe fn paint(dc: HDC, client: &RECT) {
        let p = progress();
        let (mut step, count, mut activity) = lines(&p, Instant::now());
        if super::stopping_for().is_some() {
            activity = super::tr("preload.activity.stopping").to_owned();
        }
        let hint = super::play_hint(&p, crate::warm::save_every_from(std::env::var("DARNER_PRELOAD_SAVE_EVERY").ok().as_deref()).is_some() || crate::warm::save_partial_on());
        let log = super::LOG_PATH.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let resume = super::RESUME.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !resume.is_empty() {
            step = format!("{step}  -  {resume}");
        }
        let hover = HOVER.load(Ordering::Relaxed);
        unsafe {
            fill(dc, client, BACK);
            // A green line along the top, the project's colour.
            fill(dc, &RECT { left: 0, top: 0, right: client.right, bottom: scaled(3) }, GREEN);
            SetBkMode(dc, 1);
            let right = SIZE.0 - MARGIN;
            text(dc, super::tr("preload.title"), [MARGIN, 20, right, 52], 24, 600, WHITE, DT_LEFT);
            text(dc, &step, [MARGIN, 58, right, 80], 15, 400, SOFT, DT_LEFT);
            let bar = rect([MARGIN, 92, right, 104]);
            fill(dc, &bar, TRACK);
            if p.total > 0 {
                let width = i64::from(bar.right - bar.left) * p.done.min(p.total) as i64 / p.total as i64;
                fill(dc, &RECT { right: bar.left + width as i32, ..bar }, GREEN);
            }
            text(dc, &count, [MARGIN, 114, right, 136], 15, 400, WHITE, DT_LEFT);
            text(dc, &activity, [MARGIN, 138, right, 158], 13, 400, SOFT, DT_LEFT);
            text(dc, super::tr("preload.description"), [MARGIN, 172, right, 192], 13, 400, DIM, DT_LEFT);
            text(dc, super::tr(hint), [MARGIN, 192, right, 212], 13, 400, DIM, DT_LEFT);
            if !log.is_empty() {
                let shown = super::tr_format("preload.log", &[&log]);
                text_path(dc, &shown, [MARGIN, 276 + extra(), right, 296 + extra()], 11, 400, DIM, DT_LEFT);
            }
            if extra() > 0 {
                let (load, paused) = (LOAD.load(Ordering::Relaxed), PAUSED.load(Ordering::Relaxed));
                let now = if paused {
                    super::tr_format("preload.load_paused", &[&load])
                } else if load >= 100 {
                    super::tr("preload.load_max").to_string()
                } else {
                    super::tr_format("preload.load_now", &[&load])
                };
                text(dc, &now, [MARGIN, 218, right, 240], 13, 400, SOFT, DT_LEFT);
                for (i, p) in PRESETS.iter().enumerate() {
                    let label = if *p >= 100 { super::tr("preload.load_max_button").to_string() } else { format!("{p} %") };
                    small(dc, preset(i), &label, load == *p, hover as usize == 3 + i);
                }
                let label = super::tr(if paused { "preload.resume_button" } else { "preload.pause" });
                small(dc, PAUSE, label, paused, hover == 7);
            }
            let (play_at, quit_at) = (lowered(PLAY), lowered(QUIT));
            let play = rect(play_at);
            fill(dc, &play, if hover == 1 { GREEN_HOT } else { GREEN });
            text(dc, super::tr("preload.play_now"), play_at, 15, 600, INK, DT_CENTER | DT_VCENTER);
            let quit = rect(quit_at);
            if hover == 2 {
                fill(dc, &quit, TRACK);
            }
            let edge = CreateSolidBrush(EDGE);
            FrameRect(dc, &quit, edge);
            DeleteObject(edge);
            text(dc, super::tr("preload.quit"), quit_at, 15, 400, SOFT, DT_CENTER | DT_VCENTER);
        }
    }

    /// A choice: Play now or Quit. The window goes at once, unless the preload is asked to
    /// stop and save (it then stays, saying so, until the preload ended or the wait is over).
    /// A second choice while it waits changes nothing.
    ///
    /// # Safety
    /// `hwnd` is this window.
    unsafe fn choose(hwnd: HWND, choice: u8) {
        if stopping_for().is_some() {
            return;
        }
        CHOICE.store(choice, Ordering::Relaxed);
        if !ENDED.load(Ordering::Relaxed) && try_graceful_stop() {
            // SAFETY: a plain repaint of this window.
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
        } else {
            // SAFETY: as the caller says.
            unsafe { DestroyWindow(hwnd) };
        }
    }

    unsafe extern "system" fn proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let point = || ((lparam & 0xFFFF) as i16 as i32, (lparam >> 16 & 0xFFFF) as i16 as i32);
        unsafe {
            match message {
                WM_ERASEBKGND => return 1,
                WM_PAINT => {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let dc = BeginPaint(hwnd, &mut ps);
                    let mut client: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut client);
                    // Drawn off screen and copied over, so nothing flickers.
                    let mem = CreateCompatibleDC(dc);
                    let bitmap = CreateCompatibleBitmap(dc, client.right, client.bottom);
                    let old = SelectObject(mem, bitmap);
                    paint(mem, &client);
                    BitBlt(dc, 0, 0, client.right, client.bottom, mem, 0, 0, SRCCOPY);
                    SelectObject(mem, old);
                    DeleteObject(bitmap);
                    DeleteDC(mem);
                    EndPaint(hwnd, &ps);
                    return 0;
                }
                WM_TIMER => {
                    if ENDED.load(Ordering::Relaxed) || stopping_for().is_some_and(stop_waited_out) {
                        DestroyWindow(hwnd);
                    } else {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    return 0;
                }
                WM_MOUSEMOVE => {
                    let (x, y) = point();
                    let over = button_at(x, y);
                    if HOVER.swap(over, Ordering::Relaxed) != over {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    return 0;
                }
                WM_LBUTTONUP => {
                    let (x, y) = point();
                    let pressed = button_at(x, y);
                    if pressed >= 3 {
                        // A load preset or pause: the window stays (and does nothing while stopping).
                        if super::buttons_work(stopping_for().is_some()) {
                            pressed_control(pressed);
                            InvalidateRect(hwnd, std::ptr::null(), 0);
                        }
                    } else if pressed != 0 {
                        choose(hwnd, pressed);
                    }
                    return 0;
                }
                WM_KEYDOWN if wparam == VK_RETURN => {
                    choose(hwnd, 1);
                    return 0;
                }
                WM_CLOSE => {
                    choose(hwnd, 2);
                    return 0;
                }
                WM_DESTROY => {
                    KillTimer(hwnd, 1);
                    PostQuitMessage(0);
                    return 0;
                }
                _ => {}
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
    }

    /// Shows the window and returns once it is gone: the preload ended, or a choice was made.
    /// Without a window it waits for the preload's end.
    pub(super) fn show() {
        // SAFETY: a window of our own class on this thread, with its message loop.
        let made = unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let class = wide("DarnerPreload");
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(proc),
                hInstance: instance,
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                // The program's own icon (the first in its resources, `build.rs`).
                hIcon: LoadIconW(instance, std::ptr::without_provenance(1)),
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassExW(&wc);
            let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            let mut r = RECT { left: 0, top: 0, right: scaled(SIZE.0), bottom: scaled(SIZE.1 + extra()) };
            AdjustWindowRect(&mut r, style, 0);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let (x, y) = ((GetSystemMetrics(SM_CXSCREEN) - w) / 2, (GetSystemMetrics(SM_CYSCREEN) - h) / 2);
            let title = wide("Darner");
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                style,
                x.max(0),
                y.max(0),
                w,
                h,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                println!("(The preload's window could not be made: {}. It goes on here.)", std::io::Error::last_os_error());
            }
            if !hwnd.is_null() {
                SetTimer(hwnd, 1, 250, None);
                ShowWindow(hwnd, SW_SHOW);
                SetForegroundWindow(hwnd);
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            !hwnd.is_null()
        };
        if !made {
            while !ENDED.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(lines_in: &[&str]) -> Progress {
        let mut p = Progress::NEW;
        for line in lines_in {
            note(line, &mut p);
        }
        p
    }

    #[test]
    fn the_childs_plain_error_lines_reach_the_log_once_and_its_logged_lines_do_not_repeat() {
        let path = std::env::temp_dir().join(format!("darner-preload-ui-test-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "2026-12-04T10:00:00.000000Z  INFO darner: hello\n").unwrap();
        let file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        let err = "2026-12-04T10:00:00.000000Z  INFO darner: hello\n\
                   \x1b[2m2026-12-04T10:00:01Z\x1b[0m  WARN x: y\n\
                   Error: creating C:/cache/shaders\n\
                   \n\
                   Caused by:\n    \
                   Cannot create a file when that file already exists. (os error 183)\n";
        let mut echoed = 0;
        read_stderr(err.as_bytes(), Some(std::sync::Arc::new(Mutex::new(file))), |_| echoed += 1);
        assert_eq!(echoed, 6);
        let log = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(log.matches("Error: creating C:/cache/shaders").count(), 1);
        assert_eq!(log.matches("(os error 183)").count(), 1);
        assert_eq!(log.matches("Caused by:").count(), 1);
        assert_eq!(log.matches("INFO darner: hello").count(), 1);
        assert_eq!(log.matches("WARN x: y").count(), 0);
    }

    #[test]
    fn only_the_librarys_last_line_says_it_was_saved() {
        assert!(saved_line("5595 of 5595 in the pipeline library in 212 s"));
        assert!(!saved_line("1000 of 5595 in the library, 12 s"));
        assert!(!saved_line("3000 of 62500, 95 s"));
        assert!(!saved_line("into the pipeline library: 5595 pipelines (loading and slow ones), 8 threads"));
    }

    #[test]
    fn a_long_path_keeps_its_label_and_its_file_name() {
        // One unit of width per character.
        let label = "Log: ";
        let long = format!("{label}C:\\Users\\someone\\AppData\\Local\\darner\\logs\\darner-preload-20261204-101500-4242.log");
        for room in [long.chars().count(), 70, 50, 46, 40, 30, 26] {
            let shown = fit_path(&long, |s| s.chars().count() <= room);
            assert!(shown.chars().count() <= room, "{room}: {shown}");
            if room < long.chars().count() {
                assert!(shown.starts_with(label) || room < 46, "{room}: {shown}");
                assert!(shown.ends_with("-4242.log"), "{room}: {shown}");
                assert!(shown.contains('\u{2026}'), "{room}: {shown}");
            } else {
                assert_eq!(shown, long);
            }
        }
        // The file name alone is longer than the room: its end stays.
        let shown = fit_path(&long, |s| s.chars().count() <= 12);
        assert_eq!(shown.chars().count(), 12);
        assert!(shown.starts_with('\u{2026}') && shown.ends_with(".log"), "{shown}");
        // A path with no backslash and nothing that fits.
        assert_eq!(fit_path("abcdef", |s| s.chars().count() <= 1), "\u{2026}");
        // A wide-character label (zh-CN) is cut by characters, never in the middle of one.
        let zh = "\u{65e5}\u{5fd7}\u{ff1a}C:\\a\\b\\c\\d\\e\\f\\g\\x.log";
        let shown = fit_path(zh, |s| s.chars().count() <= 10);
        assert!(shown.starts_with("\u{65e5}\u{5fd7}") && shown.ends_with("\\x.log"), "{shown}");
    }

    #[test]
    fn two_threads_writing_lines_to_one_log_never_split_each_other() {
        let path = std::env::temp_dir().join(format!("darner-preload-ui-lines-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let open = || std::fs::OpenOptions::new().create(true).append(true).open(&path).unwrap();
        let file = std::sync::Arc::new(Mutex::new(open()));
        let writers: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|who| {
                let file = file.clone();
                std::thread::spawn(move || {
                    for n in 0..500 {
                        log_line(&file, &format!("{who} {n} {}", who.repeat(200)));
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let log = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(log.lines().count(), 1000);
        for line in log.lines() {
            let who = &line[..1];
            assert!(line.ends_with(&who.repeat(200)), "{line}");
        }
    }

    #[test]
    fn bad_utf8_in_a_line_does_not_end_the_reading() {
        let bytes: &[u8] = b"first\r\nbad \xff\xfe here\nlast, no newline";
        let lines: Vec<String> = lossy_lines(bytes).collect();
        assert_eq!(lines, ["first", "bad \u{fffd}\u{fffd} here", "last, no newline"]);
        assert_eq!(lossy_lines(&b""[..]).count(), 0);
        assert_eq!(lossy_lines(&b"\n\n"[..]).collect::<Vec<_>>(), ["", ""]);
    }

    #[test]
    fn the_log_name_in_the_module_doc_has_the_pid() {
        let source = include_str!("preload_ui.rs");
        assert!(source.contains("darner-preload-<time>-<pid>.log"));
        let old = ["darner-preload-<time>", ".log"].concat();
        assert!(!source.contains(&old));
    }

    #[test]
    fn a_stopped_pass_is_not_read_as_a_finished_one() {
        let line = crate::warm::final_line(true, 120, 5595, 40.0);
        assert!(!saved_line(&line));
        let p = after(&["into the pipeline library: 5595 pipelines (loading and slow ones), 8 threads", "100 of 5595 in the library, 30 s", &line]);
        assert_eq!((p.step, p.done, p.total), (3, 100, 5595), "the stop line moves nothing");
        // the finished pass's line is read as before
        assert!(saved_line(&crate::warm::final_line(false, 5595, 5595, 212.0)));
    }

    #[test]
    fn the_stop_is_a_control_line_and_the_buttons_wait_while_it_is_asked() {
        assert_eq!(crate::preload_gate::Control::Stop.line(), crate::warm::stop::STOP_LINE);
        assert!(!buttons_work(true));
        assert!(buttons_work(false));
    }

    #[test]
    fn a_file_start_line_with_no_shaders_yet_moves_the_window_to_step_one() {
        let line = crate::translate::progress_line(0, (19, 35, 1_000, 3_760), 9.0);
        let p = after(&[&line]);
        assert_eq!((p.step, p.done, p.total), (1, 19, 35));
    }

    #[test]
    fn the_preloads_lines_are_read_as_steps_and_counts() {
        let p = after(&["25000 shaders in the cache, file 812 of 2410 (33 %, 41 % of bytes), 173 s"]);
        assert_eq!((p.step, p.done, p.total), (1, 812, 2410));
        let known = "83559 pipelines known, 83559 to warm, named in 2.1 s (12 have no host pipeline here); 21000 made before by what is in them (marks, on RTX), 40 the same as another, 3 bad; 62500 to make, 10 processes";
        let p = after(&[known]);
        assert_eq!((p.step, p.done, p.total), (2, 0, 62500));
        let p = after(&[known, "3000 of 62500, 95 s"]);
        assert_eq!((p.step, p.done, p.total), (2, 3000, 62500));
        let p = after(&[known, "3000 of 62500, 95 s", "into the pipeline library: 5595 pipelines (loading and slow ones), 8 threads", "1000 of 5595 in the library, 12 s"]);
        assert_eq!((p.step, p.done, p.total), (3, 1000, 5595));
        // other lines change nothing
        let p = after(&[known, "pipeline 12 abc: the driver refused it", "every pipeline to make answered after 1 rounds"]);
        assert_eq!((p.step, p.done, p.total), (2, 0, 62500));
    }

    #[test]
    fn the_window_says_how_far_and_how_long() {
        assert_eq!(grouped(83559), "83,559");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000000), "1,000,000");
        let now = Instant::now();
        let p = Progress::NEW;
        assert_eq!(lines(&p, now).0, "Getting started");
        let since = now.checked_sub(std::time::Duration::from_secs(600));
        let p = Progress { step: 2, done: 21000, total: 84000, since, ..Progress::NEW };
        let (step, count, _) = lines(&p, now);
        assert_eq!(step, "Step 2 of 3: Building pipelines");
        assert_eq!(count, "21,000 of 84,000 pipelines  (25 %)  about 30 min left");
        // too early to say
        let p = Progress { step: 2, done: 100, total: 84000, since: now.checked_sub(Duration::from_secs(2)), ..Progress::NEW };
        assert_eq!(lines(&p, now).1, "100 of 84,000 pipelines  (0 %)");
    }

    #[test]
    fn the_step_has_its_time_and_the_activity_its_line() {
        assert_eq!(clock(5), "0:05");
        assert_eq!(clock(725), "12:05");
        assert_eq!(clock(3729), "1:02:09");
        let now = Instant::now();
        let ago = |s: u64| now.checked_sub(Duration::from_secs(s));
        let p = Progress { step: 3, total: 822, step_since: ago(125), changed: ago(125), activity: Activity::Building, ..Progress::NEW };
        let (step, count, activity) = lines(&p, now);
        assert_eq!(step, "Step 3 of 3: Storing them for loading  (2:05 in this step)");
        assert_eq!(count, "0 of 822 pipelines  (0 %)");
        assert_eq!(activity, "Making pipelines. A slow one can take seconds.");
    }

    #[test]
    fn what_the_last_line_said_is_the_activity() {
        let known = "into the pipeline library: 822 pipelines (loading and slow ones), 8 threads";
        let p = after(&[known]);
        assert_eq!((p.step, p.activity), (3, Activity::Building));
        let p = after(&[known, "opening the pipeline library"]);
        assert_eq!(p.activity, Activity::Opening);
        // the first count means it is making them
        let p = after(&[known, "opening the pipeline library", "5 of 822 in the library, 3 s"]);
        assert_eq!((p.done, p.activity), (5, Activity::Building));
        let p = after(&[known, "822 of 822 in the library, 90 s", "saving the pipeline library"]);
        assert_eq!(p.activity, Activity::Saving);
        // the library's own warning, from stderr
        let warn = "2026-12-04T10:00:00Z  WARN darner_gpu::pipeline::library: host pipeline library not saved this time: could not acquire the writer lock";
        let p = after(&[known, warn]);
        assert_eq!(p.activity, Activity::LockHeld);
        // the end line is still step 3
        let p = after(&[known, "822 of 822 in the pipeline library in 95 s"]);
        assert_eq!((p.step, p.done, p.total), (3, 822, 822));
        // an opening line first (the preload can say it before the count line): step 3
        let p = after(&["opening the pipeline library"]);
        assert_eq!((p.step, p.activity), (3, Activity::Opening));
        // DARNER_PRELOAD_SAVE_PARTIAL: opening first, its own lines, then the count of those left
        let skipped = "DARNER_PRELOAD_SAVE_PARTIAL: 500 pipelines are in the library an earlier preload saved, 322 left to make";
        let other = "DARNER_PRELOAD_SAVE_PARTIAL: library-progress.txt is for another library, translator, driver or card; making them all";
        let left = "into the pipeline library: 322 pipelines (loading and slow ones), 8 threads";
        let p = after(&["opening the pipeline library", skipped, other, left]);
        assert_eq!((p.step, p.done, p.total, p.activity), (3, 0, 322, Activity::Opening));
    }

    #[test]
    fn a_count_standing_still_is_said_to_be_work_only_while_compiles_go_on() {
        let now = Instant::now();
        let ago = |s: u64| now.checked_sub(Duration::from_secs(s));
        let mut p = Progress { step: 3, done: 3, total: 822, changed: ago(90), activity: Activity::Building, ..Progress::NEW };
        assert_eq!(activity_line(&p, now).unwrap(), "Making pipelines. A slow one can take seconds.");
        note("2026-12-04T10:00:00Z  INFO darner_gpu::compilemem: compile memory: process 900 MB private", &mut p);
        assert!(p.compiling);
        assert_eq!(activity_line(&p, now).unwrap(), "Still working: no new count for 90 s. Large pipelines take a while.");
        // under a minute: the plain line
        p.changed = ago(59);
        assert_eq!(activity_line(&p, now).unwrap(), "Making pipelines. A slow one can take seconds.");
        assert_eq!(activity_line(&Progress::NEW, now), None);
    }

    #[test]
    fn only_step_three_with_the_switch_and_a_pipe_stops_gracefully_else_it_is_killed_as_before() {
        assert!(stops_gracefully(true, 3, true));
        // switch off: the hard kill, as on main
        assert!(!stops_gracefully(false, 3, true));
        // steps 1 and 2 have processes of their own that only a kill ends
        assert!(!stops_gracefully(true, 2, true));
        assert!(!stops_gracefully(true, 0, true));
        // no pipe (the preload could not be given one)
        assert!(!stops_gracefully(true, 3, false));
    }

    #[test]
    fn the_stop_is_one_line_and_the_wait_is_bounded() {
        let mut sent = Vec::new();
        ask_to_stop(&mut sent).unwrap();
        assert_eq!(sent, b"stop\n");
        assert!(!stop_waited_out(STOP_WAIT - Duration::from_secs(1)));
        assert!(stop_waited_out(STOP_WAIT));
    }

    #[test]
    fn the_play_now_hint_is_true_for_step_three() {
        let p = Progress { step: 3, ..Progress::NEW };
        assert_eq!(play_hint(&p, false), "preload.play_now_description_store");
        assert_eq!(play_hint(&p, true), "preload.play_now_description");
        assert_eq!(play_hint(&Progress { step: 2, ..Progress::NEW }, false), "preload.play_now_description");
    }
}

#[cfg(test)]
mod demo {
    use super::*;

    /// `DARNER_PRELOAD_DEMO=<seconds>`: the window with a count that moves, to look at it.
    #[test]
    #[ignore = "opens a window; run with DARNER_PRELOAD_DEMO"]
    fn the_window_for_a_look() {
        let Some(secs) = std::env::var("DARNER_PRELOAD_DEMO").ok().and_then(|v| v.parse::<u64>().ok()) else { return };
        ENDED.store(false, Ordering::Relaxed);
        *PROGRESS.lock().unwrap() = Progress {
            step: 2,
            done: 21000,
            total: 83559,
            since: Instant::now().checked_sub(std::time::Duration::from_secs(640)),
            ..Progress::NEW
        };
        std::thread::spawn(move || {
            for _ in 0..secs * 4 {
                std::thread::sleep(std::time::Duration::from_millis(250));
                PROGRESS.lock().unwrap().done += 40;
            }
            ENDED.store(true, Ordering::Relaxed);
        });
        window::show();
    }
}
