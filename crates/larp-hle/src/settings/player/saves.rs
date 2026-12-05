//! Sharing the title's saves from the menu's Game page (Export save,
//! Import save).
//!
//! A save is the title's data folder's `saves` (the save containers,
//! `crate::modules::xgamesave`) and `storage` (its persistent local
//! storage), under `<data>\<title id>`. Export writes both into one zip in
//! `Saves` beside the title's executable, to send as it is; another player
//! puts that zip into their own `Saves` and picks it in the menu's list. An
//! import is staged (`import-pending` in the title's data folder) and put in
//! place at the next start, before the title runs ([`apply_at_start`]): the
//! running title holds its saves and would write over an import with its
//! next autosave. The save it replaces is zipped into `Saves` first
//! ("backup before import ..."), so nothing is lost.
//!
//! The title keeps its own settings (picture, controls, sound) in a save
//! container whose name starts `SettingsProfileSettings`: never exported nor
//! imported, and the player's own is kept when an import replaces the save.
//!
//! Ported from Darner's darner-gpu/src/save_share.rs (without its temporary
//! folder crate: the scratch folders here are plain folders in the title's
//! data folder, removed when done).

use std::io;
use std::path::{Path, PathBuf};

use super::zip;

/// The folders of `<data>\<title id>` that make a save.
pub(super) const PARTS: [&str; 2] = ["saves", "storage"];
/// An import must have this part.
const NEEDED: &str = "saves";
/// Where an import waits for the next start, in `<data>\<title id>`.
const PENDING: &str = "import-pending";
/// Backups go here when the game folder cannot be written.
const BACKUPS: &str = "save-backups";
/// The title's own settings' container.
const SETTINGS: &str = "SettingsProfileSettings";

fn is_settings(name: &str) -> bool {
    name.starts_with(SETTINGS)
}

/// `<data>\<title id>`: the running title's data folder, which holds its
/// `saves` and `storage` (`crate::runtime::Title`).
pub(super) fn data() -> Option<PathBuf> {
    let storage = crate::runtime::title().storage;
    storage.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
}

/// `Saves` beside the title's executable.
pub(super) fn share() -> Option<PathBuf> {
    let exe = crate::runtime::main_image().and_then(crate::runtime::image_path)?;
    Some(exe.parent()?.join("Saves"))
}

/// `SYSTEMTIME`.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetLocalTime(time: *mut SystemTime);
}

/// The local time now.
fn now() -> SystemTime {
    let mut t = SystemTime::default();
    // SAFETY: a `SYSTEMTIME` the call fills in.
    unsafe { GetLocalTime(&mut t) };
    t
}

/// The local time as a name's part: `2026-12-05 21-04-09`.
pub(super) fn stamp() -> String {
    let t = now();
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second)
}

/// The local time as `20261205-210409`.
pub(super) fn compact_stamp() -> String {
    let t = now();
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second)
}

/// The local time in a zip's (MS-DOS) form: `(time, date)`.
pub(super) fn dos_now() -> (u16, u16) {
    let t = now();
    let time = (t.hour << 11) | (t.minute << 5) | (t.second / 2);
    let date = (t.year.saturating_sub(1980) << 9) | (t.month << 5) | t.day;
    (time, date)
}

fn bad(text: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text.into())
}

/// A new, empty scratch folder in `data`, named from `prefix`.
fn scratch(data: &Path, prefix: &str) -> io::Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir = data.join(format!("{prefix}{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(data)?;
    std::fs::create_dir(&dir)?;
    Ok(dir)
}

/// The files under `dir` as zip entries named from `prefix`, the title's
/// settings container left out.
fn gather(dir: &Path, prefix: &str, out: &mut Vec<zip::Entry>) -> io::Result<()> {
    out.push((format!("{prefix}/"), Vec::new()));
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            if is_settings(&entry.file_name().to_string_lossy()) {
                continue;
            }
            gather(&entry.path(), &name, out)?;
        } else {
            out.push((name, std::fs::read(entry.path())?));
        }
    }
    Ok(())
}

/// Where a zip's entry goes in the title's data folder: under `saves` or
/// `storage`, at the top of the zip or in one folder around them (a zip
/// zipped again by hand). `None`: an entry that is no part of a save (or
/// the title's settings), left out. A name reaching out of the folder is
/// refused.
fn place(name: &str) -> io::Result<Option<PathBuf>> {
    let parts: Vec<&str> = name.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    for p in &parts {
        if *p == ".." || p.chars().any(|c| c.is_control() || r#"<>:"|?*"#.contains(c)) || p.ends_with([' ', '.']) {
            return Err(bad(format!("{name}: not a name a save has")));
        }
    }
    if parts.iter().any(|p| is_settings(p)) {
        return Ok(None);
    }
    let part = parts
        .iter()
        .take(2)
        .enumerate()
        .find_map(|(at, p)| PARTS.iter().find(|k| p.eq_ignore_ascii_case(k)).map(|k| (at, *k)));
    Ok(part.map(|(at, part)| std::iter::once(part).chain(parts[at + 1..].iter().copied()).collect::<PathBuf>()))
}

/// Zips the save in `data` into `<share>\<name>.zip`.
pub(super) fn export(data: &Path, share: &Path, name: &str) -> io::Result<PathBuf> {
    if !data.join(NEEDED).is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no save yet"));
    }
    let to = share.join(format!("{name}.zip"));
    if to.exists() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} exists", to.display())));
    }
    let mut entries = Vec::new();
    for part in PARTS {
        let from = data.join(part);
        if from.is_dir() {
            gather(&from, part, &mut entries)?;
        }
    }
    let bytes = zip::write(&entries, dos_now())?;
    std::fs::create_dir_all(share)?;
    let part = share.join(format!("{name}.zip.part"));
    std::fs::write(&part, bytes)?;
    std::fs::rename(&part, &to).inspect_err(|_| drop(std::fs::remove_file(&part)))?;
    Ok(to)
}

/// The saves in `share` an import can take, newest first: zips, and save
/// folders put there as they are.
pub(super) fn exports(share: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(share) else { return Vec::new() };
    let mut found: Vec<(std::time::SystemTime, String)> = entries
        .flatten()
        .filter(|e| {
            let path = e.path();
            if path.is_dir() {
                path.join(NEEDED).is_dir()
            } else {
                path.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip"))
            }
        })
        .filter_map(|e| {
            let when = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            Some((when, e.file_name().into_string().ok()?))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().map(|(_, name)| name).collect()
}

fn copy_dir(from: &Path, to: &Path, settings: bool) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            if !settings && is_settings(&entry.file_name().to_string_lossy()) {
                continue;
            }
            copy_dir(&entry.path(), &target, settings)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn unzip(bytes: &[u8], to: &Path) -> io::Result<()> {
    let mut placed = Vec::new();
    for (name, data) in zip::read(bytes)? {
        if let Some(at) = place(&name)? {
            let folder = name.ends_with('/');
            if !folder && at.components().count() == 1 {
                return Err(bad(format!("{name}: expected a save directory")));
            }
            placed.push((folder, at, data));
        }
    }
    if !placed.iter().any(|(_, at, _)| at.starts_with(NEEDED)) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no save in that zip (no saves folder)"));
    }
    for (folder, at, data) in placed {
        let path = to.join(at);
        if folder {
            std::fs::create_dir_all(&path)?;
        } else {
            if let Some(up) = path.parent() {
                std::fs::create_dir_all(up)?;
            }
            std::fs::write(&path, data)?;
        }
    }
    Ok(())
}

/// Stages `<share>\<name>` (a zip or a save folder) to be put in place at
/// the next start. An import staged before is replaced; on a failure it is
/// kept.
pub(super) fn stage(data: &Path, share: &Path, name: &str) -> io::Result<()> {
    let from = share.join(name);
    let is_zip = from.is_file();
    if !is_zip && !from.join(NEEDED).is_dir() {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("{} has no save", from.display())));
    }
    let work = scratch(data, "import-staging-")?;
    let done = stage_in(data, &from, is_zip, &work);
    match &done {
        // A restore that failed keeps the scratch folder: it holds the
        // previous import.
        Err(e) if e.to_string().contains("It is kept at") => {}
        _ => drop(std::fs::remove_dir_all(&work)),
    }
    done
}

fn stage_in(data: &Path, from: &Path, is_zip: bool, work: &Path) -> io::Result<()> {
    let replacement = work.join("replacement");
    if is_zip {
        unzip(&std::fs::read(from)?, &replacement)?;
    } else {
        for part in PARTS {
            let source = from.join(part);
            if part == NEEDED || source.is_dir() {
                copy_dir(&source, &replacement.join(part), false)?;
            }
        }
    }
    let pending = data.join(PENDING);
    let previous = work.join("previous");
    let had_previous = match std::fs::rename(&pending, &previous) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    if let Err(error) = std::fs::rename(&replacement, &pending) {
        if had_previous && let Err(restore_error) = std::fs::rename(&previous, &pending) {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "could not stage the import ({error}). Could not restore the previous import ({restore_error}). It is kept at {}",
                    previous.display(),
                ),
            ));
        }
        return Err(error);
    }
    Ok(())
}

/// Copies the title's settings containers of `old` into `new` where `new`
/// has none.
fn keep_settings(old: &Path, new: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(old)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let target = new.join(entry.file_name());
        if is_settings(&entry.file_name().to_string_lossy()) {
            if !target.exists() {
                copy_dir(&entry.path(), &target, true)?;
            }
        } else if target.is_dir() || !target.exists() {
            keep_settings(&entry.path(), &target)?;
        }
    }
    Ok(())
}

fn staged(data: &Path) -> bool {
    data.join(PENDING).join(NEEDED).is_dir()
}

/// Puts a staged import in place: the save there now is zipped first (into
/// `share`, else `save-backups` in `data`). The backup's path, or `None`
/// when nothing was staged.
fn apply(data: &Path, share: &Path, stamp: &str) -> io::Result<Option<PathBuf>> {
    if !staged(data) {
        return Ok(None);
    }
    let work = scratch(data, "import-apply-")?;
    let done = apply_in(data, share, stamp, &work);
    match &done {
        Err(e) if e.to_string().contains("Recovery files are at") => {}
        _ => drop(std::fs::remove_dir_all(&work)),
    }
    done
}

fn apply_in(data: &Path, share: &Path, stamp: &str, work: &Path) -> io::Result<Option<PathBuf>> {
    let pending = data.join(PENDING);
    let parts: Vec<_> = PARTS.into_iter().filter(|&part| part == NEEDED || pending.join(part).is_dir()).collect();
    let prepared = work.join("prepared");
    let previous = work.join("previous");
    std::fs::create_dir(&previous)?;
    let mut originals = Vec::with_capacity(parts.len());
    for &part in &parts {
        let old = data.join(part);
        let next = prepared.join(part);
        copy_dir(&pending.join(part), &next, false)?;
        match std::fs::metadata(&old) {
            Ok(metadata) if metadata.is_dir() => {
                keep_settings(&old, &next)?;
                originals.push(part);
            }
            Ok(_) => return Err(bad(format!("{}: expected a save directory", old.display()))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    let name = format!("backup before import {stamp}");
    let backup = if data.join(NEEDED).is_dir() {
        match export(data, share, &name) {
            Ok(to) => Some(to),
            Err(_) => Some(export(data, &data.join(BACKUPS), &name)?),
        }
    } else {
        None
    };
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(2 * parts.len() + 1);
    let mut move_path = |from: PathBuf, to: PathBuf| -> io::Result<()> {
        std::fs::rename(&from, &to)?;
        moves.push((from, to));
        Ok(())
    };
    let applied = (|| {
        for part in &originals {
            move_path(data.join(part), previous.join(part))?;
        }
        for part in &parts {
            move_path(prepared.join(part), data.join(part))?;
        }
        move_path(pending.clone(), work.join("queued"))
    })();
    if let Err(error) = applied {
        let mut restore_error = None;
        for (from, to) in moves.into_iter().rev() {
            if let Err(error) = std::fs::rename(to, from) {
                let _ = restore_error.get_or_insert(error);
            }
        }
        if let Some(restore_error) = restore_error {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "could not apply the import ({error}). Could not restore a directory ({restore_error}). Recovery files are at {}",
                    work.display(),
                ),
            ));
        }
        return Err(error);
    }
    Ok(Some(backup.unwrap_or_else(|| data.join(PARTS[0]))))
}

/// At the start, before the title runs: a staged import put in place.
pub(super) fn apply_at_start() {
    let (Some(data), Some(share)) = (data(), share()) else { return };
    match apply(&data, &share, &stamp()) {
        Ok(None) => {}
        Ok(Some(backup)) => println!(
            "save import    put in place; the save it replaced was zipped to {}",
            backup.display()
        ),
        Err(e) => tracing::warn!("save import: could not be put in place ({e}); the save is as it was"),
    }
}
