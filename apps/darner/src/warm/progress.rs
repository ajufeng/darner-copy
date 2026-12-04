//! `DARNER_PRELOAD_SAVE_PARTIAL=1` (off by default): the preload's last step (`into_library`)
//! saves the host pipeline library in chunks and, after each save, writes down which title
//! pipelines that saved file holds, in `pipelines/library-progress.txt`. A preload stopped in
//! that step (Play now, Quit, a crash, the process ended) leaves it behind, and the next one
//! leaves those pipelines out instead of making or loading them again.
//!
//! The record counts only for the library it was written with: the same translator and
//! settings, driver and sampler order (`known::fingerprint`), the same card, and the very
//! file that save wrote (`known::library_stamp`: its length and the hash of its ends). A
//! library the host refused (another driver or card), dropped (another build's translator) or
//! that a game run saved again since, and a record that is not whole, count for nothing: the
//! step then makes everything, as without the switch. A wrong record would only leave a
//! pipeline to be made in game; it is never read as more than a list of names to skip.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The record's file, in the pipelines folder beside `warm-done.txt`.
pub(super) const FILE: &str = "library-progress.txt";

/// How often the library is saved with the switch on and `DARNER_PRELOAD_SAVE_EVERY` unset:
/// a stop loses at most this much of the step (each save writes the whole file).
const EVERY: Duration = Duration::from_secs(180);

/// The record's format.
const VERSION: &str = "1";

/// Whether the switch is on: only the value `1`.
pub(crate) fn on() -> bool {
    std::env::var_os("DARNER_PRELOAD_SAVE_PARTIAL").is_some_and(|v| v == "1")
}

/// How often the library is saved: `DARNER_PRELOAD_SAVE_EVERY`'s interval (`save_every`), else [`EVERY`].
pub(super) fn interval(save_every: Option<Duration>) -> Duration {
    save_every.unwrap_or(EVERY)
}

/// What one save of the library held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Record {
    /// `known::fingerprint()`: translator and its settings, driver, static sampler order.
    pub(super) key: String,
    /// The card's name.
    pub(super) card: String,
    /// The stamp of the library file that save wrote.
    pub(super) library: String,
    /// The title keys of the pipelines stored in it by the preloads that wrote this record.
    pub(super) keys: Vec<String>,
}

fn one_line(s: &str) -> bool {
    !s.is_empty() && !s.contains(['\n', '\r'])
}

impl Record {
    fn text(&self) -> String {
        let mut text = format!(
            "version={VERSION}\nkey={}\ncard={}\nlibrary={}\ncount={}\n",
            self.key,
            self.card,
            self.library,
            self.keys.len()
        );
        for key in &self.keys {
            text.push_str(key);
            text.push('\n');
        }
        text.push_str("end\n");
        text
    }

    /// `None` for anything that is not a whole record of this version: it then counts for nothing.
    fn parse(text: &str) -> Option<Record> {
        let mut lines = text.lines();
        let mut field = |name: &str| lines.next()?.strip_prefix(name)?.strip_prefix('=').map(str::to_owned);
        if field("version")? != VERSION {
            return None;
        }
        let (key, card, library) = (field("key")?, field("card")?, field("library")?);
        let count: usize = field("count")?.parse().ok()?;
        let keys: Vec<String> = lines.by_ref().take(count).map(str::to_owned).collect();
        let whole = keys.len() == count
            && keys.iter().all(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_hexdigit()))
            && lines.next() == Some("end")
            && lines.next().is_none();
        (whole && [&key, &card, &library].iter().all(|s| one_line(s))).then_some(Record { key, card, library, keys })
    }

    /// The keys to leave out, when the record is for this `key`, `card` and the library just
    /// opened (`stamp`; `None`: a new or refused library, which holds none of them).
    pub(super) fn stored(&self, key: &str, card: &str, stamp: Option<&str>) -> Option<HashSet<&str>> {
        (self.key == key && self.card == card && stamp == Some(self.library.as_str()))
            .then(|| self.keys.iter().map(String::as_str).collect())
    }
}

/// The record's path in the pipelines folder `dir`.
pub(super) fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// Writes `record` in `dir`: a temporary file renamed over the record, so a start never reads
/// half of one (a stop in the middle of the write leaves the older record or none).
pub(super) fn write(dir: &Path, record: &Record) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = path(dir);
    let temp = dir.join(format!("{FILE}.tmp-{}", std::process::id()));
    std::fs::write(&temp, record.text())?;
    std::fs::rename(&temp, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

/// The record in `dir`, when there is a whole one.
pub(super) fn read(dir: &Path) -> Option<Record> {
    Record::parse(&std::fs::read_to_string(path(dir)).ok()?)
}

/// Removes the record: the step ended and saved everything.
pub(super) fn clear(dir: &Path) {
    let _ = std::fs::remove_file(path(dir));
}

/// The pipelines of `all` (numbers into `keys`) that `stored` does not hold, in their order,
/// and how many were left out.
pub(super) fn left_to_make(all: &[usize], keys: &[String], stored: &HashSet<&str>) -> (Vec<usize>, usize) {
    let left: Vec<usize> = all.iter().copied().filter(|&n| !stored.contains(keys[n].as_str())).collect();
    let skipped = all.len() - left.len();
    (left, skipped)
}

/// One chunked save of `into_library`'s saver. Switch off (`record` is `None`): `keep` only,
/// as before. On: the pipelines `finished` holds (made and stored before this call) are taken,
/// `keep_stamped` saves, and when it says which file now holds them the record in `dir` is
/// written with them added; when it cannot say, they are put back for the next save.
pub(super) fn save_round(
    dir: &Path,
    keys: &[String],
    finished: &std::sync::Mutex<Vec<usize>>,
    record: Option<&mut Record>,
    keep: impl FnOnce(),
    keep_stamped: impl FnOnce() -> Option<String>,
) {
    let Some(record) = record else {
        keep();
        return;
    };
    let lock = || finished.lock().unwrap_or_else(|e| e.into_inner());
    // Taken before the save: each was stored before it was put there.
    let taken = std::mem::take(&mut *lock());
    let Some(stamp) = keep_stamped() else {
        lock().extend(taken);
        return;
    };
    record.keys.extend(taken.iter().filter_map(|&n| keys.get(n)).cloned());
    record.library = stamp;
    if let Err(e) = write(dir, record) {
        println!("DARNER_PRELOAD_SAVE_PARTIAL: could not write {}: {e}", path(dir).display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_off_saves_as_before_and_writes_no_record() {
        let dir = tempfile::tempdir().unwrap();
        let keys = vec![A.to_owned()];
        let finished = std::sync::Mutex::new(vec![0]);
        let (mut kept, mut stamped) = (0, 0);
        save_round(dir.path(), &keys, &finished, None, || kept += 1, || {
            stamped += 1;
            Some("1-00".into())
        });
        assert_eq!((kept, stamped), (1, 0));
        assert!(!path(dir.path()).exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_save_records_what_it_holds_and_a_save_that_did_not_write_records_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let keys = vec![A.to_owned(), B.to_owned()];
        let finished = std::sync::Mutex::new(vec![1]);
        // A record kept from an earlier preload: its keys stay in the new one.
        let mut r = Record { keys: vec![A.to_owned()], ..record(&[]) };
        save_round(dir.path(), &keys, &finished, Some(&mut r), || panic!("not the plain save"), || None);
        assert!(!path(dir.path()).exists(), "nothing written: no record");
        assert_eq!(*finished.lock().unwrap(), vec![1], "put back for the next save");

        save_round(dir.path(), &keys, &finished, Some(&mut r), || panic!("not the plain save"), || Some("9-abc".into()));
        assert!(finished.lock().unwrap().is_empty());
        let read = read(dir.path()).unwrap();
        assert_eq!(read.keys, vec![A.to_owned(), B.to_owned()]);
        assert_eq!(read.library, "9-abc");
        assert_eq!(read, r);
    }

    const A: &str = "0123456789abcdef0123456789abcdef";
    const B: &str = "fedcba9876543210fedcba9876543210";

    fn record(keys: &[&str]) -> Record {
        Record {
            key: "00112233aabbccdd".into(),
            card: "Some Card 8GB".into(),
            library: "2048-0011223344556677".into(),
            keys: keys.iter().map(|k| (*k).to_owned()).collect(),
        }
    }

    #[test]
    fn a_record_is_written_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()), None);
        write(dir.path(), &record(&[A, B])).unwrap();
        assert_eq!(read(dir.path()), Some(record(&[A, B])));
        // Written again, it replaces the older one; no temporary file is left.
        write(dir.path(), &record(&[A])).unwrap();
        assert_eq!(read(dir.path()), Some(record(&[A])));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        write(dir.path(), &record(&[])).unwrap();
        assert_eq!(read(dir.path()), Some(record(&[])));
        clear(dir.path());
        assert_eq!(read(dir.path()), None);
    }

    #[test]
    fn a_record_that_is_not_whole_counts_for_nothing() {
        let whole = record(&[A, B]).text();
        assert!(Record::parse(&whole).is_some());
        // Cut anywhere (a write stopped half-way): never read as a shorter list.
        // (Only the last newline missing is still the whole record.)
        for cut in 0..whole.len() - 1 {
            assert_eq!(Record::parse(&whole[..cut]), None, "cut at {cut}");
        }
        assert_eq!(Record::parse(""), None);
        assert_eq!(Record::parse(&whole.replace("count=2", "count=3")), None);
        assert_eq!(Record::parse(&whole.replace("count=2", "count=1")), None);
        assert_eq!(Record::parse(&whole.replace("version=1", "version=2")), None);
        assert_eq!(Record::parse(&whole.replace(A, "not a key")), None);
        assert_eq!(Record::parse(&format!("{whole}{A}\n")), None, "something after the end");
    }

    #[test]
    fn a_record_for_another_library_translator_driver_or_card_is_ignored() {
        let r = record(&[A, B]);
        let (key, card, stamp) = (r.key.clone(), r.card.clone(), r.library.clone());
        let stored = r.stored(&key, &card, Some(&stamp)).unwrap();
        assert_eq!(stored, HashSet::from([A, B]));
        assert_eq!(r.stored("ffffffffffffffff", &card, Some(&stamp)), None, "translator or driver");
        assert_eq!(r.stored(&key, "Other Card", Some(&stamp)), None, "card");
        assert_eq!(r.stored(&key, &card, Some("4096-0011223344556677")), None, "library saved again since");
        assert_eq!(r.stored(&key, &card, None), None, "library refused or new");
    }

    #[test]
    fn the_stored_pipelines_are_left_out_in_order() {
        let keys: Vec<String> = [A, B, "aaaabbbbccccddddaaaabbbbccccdddd"].iter().map(|k| (*k).to_owned()).collect();
        let r = record(&[B]);
        let stored = r.stored(&r.key, &r.card, Some(&r.library)).unwrap();
        assert_eq!(left_to_make(&[2, 0, 1], &keys, &stored), (vec![2, 0], 1));
        assert_eq!(left_to_make(&[], &keys, &stored), (vec![], 0));
        assert_eq!(left_to_make(&[0, 2], &keys, &HashSet::new()), (vec![0, 2], 0));
    }

    #[test]
    fn the_interval_is_save_every_or_three_minutes() {
        assert_eq!(interval(None), Duration::from_secs(180));
        assert_eq!(interval(Some(Duration::from_secs(45))), Duration::from_secs(45));
    }
}
