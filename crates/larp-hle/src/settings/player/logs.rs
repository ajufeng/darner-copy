//! The logs for a report in one zip (the menu's Game page, "Zip logs for a
//! bug report").
//!
//! A report needs the run's log and the crash logs, and finding them in
//! several folders is where reports go wrong; plain logs are also large,
//! while deflate at level 9 packs one to about a tenth. So this writes
//! `<data>\reports\larp-logs-<date>-<time>.zip` (`<data>`: `LARP_DATA_DIR`,
//! else `%LOCALAPPDATA%\larp\data`) with whatever of these exists:
//!
//! - the run's log: the file `LARP_LOG_FILE` names, if it is a `.log`, else
//!   the newest `*.log` in `<data>\logs`;
//! - `stalls.log` in `<data>`;
//! - per title folder `<data>\<title id>`: `crashes.log`, and the newest
//!   `*.crash.log` in its `temp`.
//!
//! Nothing else: no saves, settings, shaders or game files. A file over
//! [`MOST`] is cut to its last [`TAIL`] bytes (the end holds the crash) and
//! `README.txt` in the zip says so. In the zipped copies the user folder in
//! paths is written as `%USERPROFILE%`.
//!
//! Ported from Darner's darner-gpu/src/log_zip.rs.

use std::io;
use std::path::{Path, PathBuf};

use super::zip;

/// The largest log put in the zip whole; a bigger one gets only its last
/// [`TAIL`] bytes. Lower than a command's would be: the zip is built in the
/// game's own memory.
const MOST: u64 = 64 << 20;
/// How much of the end of a log over [`MOST`] goes in the zip.
const TAIL: u64 = 64 << 20;
/// Deflate's strongest level: logs are text, packed once and read once.
const LEVEL: i32 = 9;

/// The data folder: the parent of the title folders (`<data>\<title id>`).
fn home() -> Option<PathBuf> {
    let storage = crate::runtime::title().storage;
    // `<data>\<title id>\storage`.
    storage.parent()?.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
}

/// The log this run writes (`LARP_LOG_FILE`), if any.
fn current_log() -> Option<PathBuf> {
    std::env::var_os("LARP_LOG_FILE").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// The title folders in `data`: `<data>\<title id>`, the id as eight hex digits.
fn titles_in(data: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(data) else { return Vec::new() };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.len() == 8 && name.bytes().all(|b| b.is_ascii_hexdigit()) && e.path().is_dir()
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// The newest file in `dir` whose name `wanted` takes.
fn newest(dir: &Path, wanted: impl Fn(&str) -> bool) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()) && wanted(&e.file_name().to_string_lossy()))
        .filter_map(|e| Some((e.metadata().and_then(|m| m.modified()).ok()?, e.path())))
        .max()
        .map(|(_, path)| path)
}

/// What goes into the zip: `(name in the zip, file)`.
fn pick(home: &Path, titles: &[PathBuf], current: Option<&Path>) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    // Only `.log` files, whatever `LARP_LOG_FILE` names: never a dump, cache or save.
    let run = current
        .filter(|p| p.is_file() && name_of(p).ends_with(".log"))
        .map(Path::to_path_buf)
        .or_else(|| newest(&home.join("logs"), |n| n.ends_with(".log")));
    if let Some(run) = run {
        out.push((name_of(&run), run));
    }
    let stalls = home.join("stalls.log");
    if stalls.is_file() {
        out.push(("stalls.log".to_owned(), stalls));
    }
    for title in titles {
        let id = name_of(title);
        let crashes = title.join("crashes.log");
        if crashes.is_file() {
            out.push((format!("{id}/crashes.log"), crashes));
        }
        if let Some(crash) = newest(&title.join("temp"), |n| n.ends_with(".crash.log")) {
            out.push((format!("{id}/temp/{}", name_of(&crash)), crash));
        }
    }
    out
}

fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// What [`hide_profile`] writes for the user's folder in a path, and for the name in `Users\<name>`.
const PROFILE: &[u8] = b"%USERPROFILE%";
const NAME: &[u8] = b"%USERNAME%";

/// `text` with the user's folder `profile` (`C:\Users\<name>`, as `\`, `/` or `\\`, any case)
/// written as `%USERPROFILE%`, and `Users\<name>` without the drive as `Users\%USERNAME%`:
/// the user folder stays out of the paths in a report posted in public (not 8.3 short paths,
/// not the name elsewhere in the text). Only a whole name is taken
/// (`<name>2` is another user's). `None`: nothing to hide.
fn hide_profile(text: &[u8], profile: &str) -> Option<Vec<u8>> {
    let profile = profile.trim_end_matches(['\\', '/']);
    let name = profile.rsplit(['\\', '/']).next().filter(|n| !n.is_empty() && *n != profile)?;
    let mut finds: Vec<(Vec<u8>, &[u8], usize)> = Vec::new();
    for sep in ["\\", "/", "\\\\"] {
        let full = profile.replace(['\\', '/'], sep);
        // (Kept: the `Users\` before the name; the name alone is replaced.)
        let users = format!("Users{sep}{name}");
        finds.push((full.into_bytes(), PROFILE, 0));
        finds.push((users.into_bytes(), NAME, 5 + sep.len()));
    }
    let firsts: Vec<u8> = finds.iter().map(|(f, ..)| f[0].to_ascii_lowercase()).collect();
    let part_of_name = |b: u8| b.is_ascii_alphanumeric() || b"_.-".contains(&b);
    let (mut out, mut from, mut at, mut any) = (Vec::new(), 0, 0, false);
    while at < text.len() {
        let first = text[at].to_ascii_lowercase();
        let hit = firsts.contains(&first).then(|| {
            finds.iter().find(|(find, ..)| {
                text.get(at..at + find.len()).is_some_and(|s| s.eq_ignore_ascii_case(find))
                    && !text.get(at + find.len()).is_some_and(|&b| part_of_name(b))
            })
        });
        match hit.flatten() {
            Some((find, with, keep)) => {
                out.extend_from_slice(&text[from..at + keep]);
                out.extend_from_slice(with);
                at += find.len();
                from = at;
                any = true;
            }
            None => at += 1,
        }
    }
    any.then(|| {
        out.extend_from_slice(&text[from..]);
        out
    })
}

/// Zips `files` into `<reports>\<name>`: the zip's path and the names of
/// the logs in it.
fn write(files: &[(String, PathBuf)], reports: &Path, name: &str, when: (u16, u16), profile: Option<&str>) -> io::Result<(PathBuf, Vec<String>)> {
    if files.is_empty() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no logs found"));
    }
    let (mut entries, mut notes, mut hidden) = (Vec::new(), String::new(), false);
    for (inside, path) in files {
        let size = std::fs::metadata(path)?.len();
        let mut data = if size > MOST {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = std::fs::File::open(path)?;
            file.seek(SeekFrom::Start(size.saturating_sub(TAIL)))?;
            let mut cut = Vec::new();
            file.take(TAIL).read_to_end(&mut cut)?;
            let from = cut.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
            cut.drain(..from);
            notes.push_str(&format!(
                "{inside}: {} MB, over the {} MB a report zip takes whole; only its last {} MB is here, from a whole line\r\n",
                size >> 20,
                MOST >> 20,
                TAIL >> 20
            ));
            cut
        } else {
            std::fs::read(path)?
        };
        if let Some(less) = profile.and_then(|p| hide_profile(&data, p)) {
            data = less;
            hidden = true;
        }
        entries.push((inside.clone(), data));
    }
    if hidden {
        notes.push_str(
            "The user folder in paths is written as %USERPROFILE% (and Users\<name> as Users\%USERNAME%) in these copies; \
             the logs on the PC are unchanged. Short 8.3 paths (NAME~1) and the user name outside a path are not replaced: \
             look through the logs before you post them.\r\n",
        );
    }
    if !notes.is_empty() {
        entries.push(("README.txt".to_owned(), notes.into_bytes()));
    }
    let written: Vec<String> = entries.iter().map(|(n, _)| n.clone()).filter(|n| n != "README.txt").collect();
    let bytes = zip::write_packed(&entries, when, LEVEL)?;
    std::fs::create_dir_all(reports)?;
    let to = reports.join(name);
    let part = reports.join(format!("{name}.part"));
    std::fs::write(&part, bytes)?;
    std::fs::rename(&part, &to).inspect_err(|_| drop(std::fs::remove_file(&part)))?;
    Ok((to, written))
}

/// Zips the logs for a report: the zip's path and the names of the logs in
/// it.
pub(super) fn make() -> io::Result<(PathBuf, Vec<String>)> {
    let home = home().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no data folder in this run"))?;
    let files = pick(&home, &titles_in(&home), current_log().as_deref());
    let name = format!("larp-logs-{}.zip", super::saves::compact_stamp());
    let profile = std::env::var("USERPROFILE").ok();
    write(&files, &home.join("reports"), &name, super::saves::dos_now(), profile.as_deref())
}

/// Opens File Explorer with `zip` selected.
pub(super) fn show(zip: &Path) {
    use std::os::windows::process::CommandExt;
    if let Err(e) = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", zip.display())).spawn() {
        tracing::warn!("logs zip: File Explorer did not open ({e}) for {}", zip.display());
    }
}
