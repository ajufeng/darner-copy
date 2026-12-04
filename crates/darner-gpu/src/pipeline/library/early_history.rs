//! Persist first-use hints even when the driver library isn't available or its save is deferred.
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

static HISTORY: History = History::new();
static RUNNING: Mutex<bool> = Mutex::new(false);

pub(super) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DARNER_EARLY_CHECKPOINT").is_some_and(|value| value == "1"))
}

fn writer_lease(dir: &Path, wait: Duration) -> io::Result<fs::File> {
    let path = dir.join("early-pipelines.lock");
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true).share_mode(0);
    let started = Instant::now();
    loop {
        match options.open(&path) {
            Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                let remaining = wait.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return Err(error);
                }
                std::thread::sleep(remaining.min(Duration::from_millis(10)));
            }
            result => return result,
        }
    }
}

struct History {
    dirty: AtomicBool,
    writer: Mutex<()>,
}

impl History {
    const fn new() -> Self {
        Self {
            dirty: AtomicBool::new(false),
            writer: Mutex::new(()),
        }
    }

    fn flush(&self, dir: &Path, wait: Duration, snapshot: impl FnOnce() -> Vec<String>) -> io::Result<()> {
        let _writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return Ok(());
        }
        let result = (|| {
            fs::create_dir_all(dir)?;
            // Separate processes may share a cache. Keep one stable lock file (do not
            // unlink it) and merge with the latest snapshot before atomic publication.
            let _lease = writer_lease(dir, wait)?;
            let path = dir.join(super::EARLY_FILE);
            let old = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(e),
            };
            let mut keys: BTreeSet<_> = old
                .lines()
                .filter(|k| !k.is_empty())
                .map(str::to_owned)
                .collect();
            let previous = keys.len();
            for key in snapshot() {
                if keys.len() >= super::EARLY_MAX {
                    break;
                }
                keys.insert(key);
            }
            if keys.len() > previous {
                let text = keys.into_iter().collect::<Vec<_>>().join("\n");
                super::write_atomically(&path, text.as_bytes())?;
            }
            Ok(())
        })();
        if result.is_err() {
            self.dirty.store(true, Ordering::Release);
        }
        result
    }
}

pub(super) fn checkpoint(wait: Duration) -> bool {
    let Some(dir) = super::DIR.get() else { return true };
    match HISTORY.flush(dir, wait, || super::used().iter().flatten().cloned().collect()) {
        Ok(()) => true,
        Err(error) => {
            if wait.is_zero() {
                tracing::debug!(%error, "early pipeline history not yet saved");
            } else {
                tracing::warn!(%error, "early pipeline history not saved at exit");
            }
            false
        }
    }
}

pub(super) fn changed() {
    HISTORY.dirty.store(true, Ordering::Release);
    let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
    if *running || super::DIR.get().is_none() {
        return;
    }
    // Coalesce the opening's burst of draws without doing disk I/O on a recording
    // thread. No worker is started by read-only warm-up or when no new key appears.
    match std::thread::Builder::new()
        .name("darner-early-save".into())
        .spawn(|| {
            let mut failures = 0;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                failures = if checkpoint(Duration::ZERO) { 0 } else { failures + 1 };
                let mut active = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
                // Keep the dirty flag after repeated I/O failure. New observations
                // or a final checkpoint can retry without spinning forever.
                if failures >= 3 || !HISTORY.dirty.load(Ordering::Acquire) {
                    *active = false;
                    break;
                }
            }
        }) {
        Ok(_) => *running = true,
        Err(error) => tracing::warn!(%error, "early pipeline history worker not started"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn final_checkpoint_waits_for_another_writer_to_release_the_lease() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let file = dir.join(super::super::EARLY_FILE);
        fs::write(&file, "prior").unwrap();
        let history = History::new();
        let lease = writer_lease(dir, Duration::ZERO).unwrap();
        history.dirty.store(true, Ordering::Release);
        assert!(history.flush(dir, Duration::ZERO, || vec!["new".into()]).is_err());

        let owner = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            drop(lease);
        });
        history.flush(dir, Duration::from_secs(2), || vec!["new".into()]).unwrap();
        owner.join().unwrap();
        assert_eq!(fs::read_to_string(file).unwrap(), "new\nprior");
    }

    #[test]
    fn checkpoint_retries_without_losing_old_or_concurrently_observed_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let file = dir.join(super::super::EARLY_FILE);
        fs::write(&file, "prior").unwrap();
        let history = History::new();
        history
            .flush(dir, Duration::ZERO, || panic!("read-only warm must not publish"))
            .unwrap();
        let lease = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .share_mode(0)
            .open(dir.join("early-pipelines.lock"))
            .unwrap();
        history.dirty.store(true, Ordering::Release);
        assert!(history.flush(dir, Duration::ZERO, || vec!["new".into()]).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "prior");
        drop(lease);
        history
            .flush(dir, Duration::ZERO, || {
                // Observation racing a snapshot is picked up by the next checkpoint.
                history.dirty.store(true, Ordering::Release);
                vec!["new".into()]
            })
            .unwrap();
        history.flush(dir, Duration::ZERO, || vec!["late".into()]).unwrap();
        assert_eq!(fs::read_to_string(file).unwrap(), "late\nnew\nprior");
    }
}
