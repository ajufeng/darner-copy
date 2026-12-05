//! The replacement shaders built into darner.exe (`build.rs` `embed`): when
//! neither `DARNER_SHADER_REPLACE` nor a `shader-replace` folder beside the
//! executable (or `..\..\shader-replace`, the repository's layout) is there,
//! they are unpacked into `%LOCALAPPDATA%\darner\shader-replace\<build>` and
//! `DARNER_SHADER_REPLACE` names that folder, so the executable alone runs.

use std::path::{Path, PathBuf};

mod list {
    include!(concat!(env!("OUT_DIR"), "/embedded_shaders.rs"));
}

/// Before anything reads the replacements (at the top of `main`, no other
/// thread yet). Any failure is printed and leaves the old behaviour.
pub fn ensure() {
    if std::env::var_os("DARNER_SHADER_REPLACE").is_some() || list::FILES.is_empty() {
        return;
    }
    let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
    if let Some(at) = &beside {
        let found = [Some(at.clone()), at.parent().and_then(Path::parent).map(Path::to_path_buf)]
            .into_iter()
            .flatten()
            .any(|d| d.join("shader-replace").is_dir());
        if found {
            return;
        }
    }
    match unpack() {
        // SAFETY: called first thing in main, before any other thread starts.
        Ok(dir) => unsafe { std::env::set_var("DARNER_SHADER_REPLACE", &dir) },
        Err(e) => println!("built-in replacement shaders not unpacked: {e}"),
    }
}

fn unpack() -> Result<PathBuf, String> {
    let local = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).ok_or("no LOCALAPPDATA")?;
    let dir = PathBuf::from(local).join("darner").join("shader-replace").join(env!("DARNER_BUILD"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for (name, bytes) in list::FILES {
        let to = dir.join(name);
        if std::fs::metadata(&to).is_ok_and(|m| m.len() == bytes.len() as u64) {
            continue;
        }
        let part = to.with_extension("part");
        std::fs::write(&part, bytes).map_err(|e| format!("{}: {e}", part.display()))?;
        std::fs::rename(&part, &to).map_err(|e| format!("{}: {e}", to.display()))?;
    }
    Ok(dir)
}
