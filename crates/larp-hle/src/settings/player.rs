//! The settings menu's Game page (F1 or F10, then Left/Right to the page):
//! the player's own options and actions beside the title's settings.
//!
//! Options, kept in the settings file's `[player]` section and changed at
//! once:
//! - English keyboard (`english_keyboard`, `LARP_IME_ENGLISH`): the game
//!   window gets an English keyboard layout and no input method, so another
//!   language's input method does not take the keys;
//! - Map key speed (`map_key_speed`, `LARP_KEY_STICK_MENU`): how far the
//!   keyboard's stand-in pad pushes the sticks while the title is paused, on
//!   a start screen or in a menu, so WASD moves a map's or menu's selection
//!   slower (`crate::modules::gameinput`); in play the keys stay full.
//!
//! Actions: save the settings; save and restart; save and quit; clear the
//! shader cache (at a restart: [`at_start`] deletes the translated shaders
//! and the pipelines before they are opened); reset every option of every
//! page to its default; export the save to `Saves` beside the title's
//! executable and import one from there ([`saves`]); zip the logs for a bug
//! report ([`logs`]). A restart and a quit end the title as closing its
//! window does (`crate::modules::lifecycle::end_title`: suspended first,
//! with its second to save); a restart then starts `larp` again with the
//! same arguments.
//!
//! Ported from Darner's darner-gpu/src/host/menu.rs (the player rows and
//! actions; its rendering switches are not ported), darner-gpu/src/lib.rs
//! (`key_stick_menu`), darner-hle/src/modules/lifecycle.rs
//! (`english_input`) and darner-hle/src/mousehook.rs (the pause flags).

mod logs;
mod saves;
mod zip;

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use larp_gpu::overlay::{self, Band, Panel, Row, Tone};

use super::menu::{
    self, ABOUT_ROWS, BACK, COLUMNS, CONFIRM, DOWN, EFFECT_ROWS, LABEL_AT, LEFT, NEXT_PAGE, PREV_PAGE, RIGHT, UP,
    VALUE_AT, VISIBLE, WHEN_AT, row, rule, span, wrap,
};
use super::{State, file, save};

/// The settings file's section of the Game page's options.
const SECTION: &str = "player";

/// One of the Game page's options: its key in the file, its name and
/// description, the variable that wins over the file, its values as the
/// file writes them, and the one `default` stands for.
struct Value {
    key: &'static str,
    label: &'static str,
    about: &'static str,
    env: &'static str,
    choices: &'static [&'static str],
    default: usize,
    effect: &'static str,
}

const IME: usize = 0;
const KEY_SPEED: usize = 1;

const VALUES: [Value; 2] = [
    Value {
        key: "english_keyboard",
        label: "English keyboard",
        about: "On: the game window uses an English keyboard layout and no input method (IME), so another \
                language's input method does not take the keys. Off leaves the window as Windows has it.",
        env: "LARP_IME_ENGLISH",
        choices: &["off", "on"],
        default: 0,
        effect: "Takes effect at once, in the game window.",
    },
    Value {
        key: "map_key_speed",
        label: "Map key speed",
        about: "How far the keys push the stand-in pad's sticks while the title is paused, on its map or in a \
                menu, so WASD moves the selection slower. 1 is full speed; in play the keys are not changed.",
        env: "LARP_KEY_STICK_MENU",
        choices: &["0.25", "0.4", "0.5", "0.75", "1"],
        default: 2,
        effect: "Takes effect at once.",
    },
];

/// A choice's number: off 0 and on 1, else the number it is.
fn number(v: &Value, i: usize) -> f32 {
    match v.choices[i] {
        "off" => 0.0,
        "on" => 1.0,
        t => t.parse().unwrap_or(1.0),
    }
}

/// The choice of `v` a file's value names: `Some(None)` for `default`.
fn parse(v: &Value, text: &str) -> Option<Option<usize>> {
    if text.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    if let Some(i) = v.choices.iter().position(|c| c.eq_ignore_ascii_case(text)) {
        return Some(Some(i));
    }
    let n = text.parse::<f32>().ok()?;
    (0..v.choices.len()).find(|&i| (number(v, i) - n).abs() < 1e-4).map(Some)
}

/// The environment's value of `v`, if its variable is set to one it takes:
/// its text and number.
fn env(v: &Value) -> Option<(String, f32)> {
    let text = std::env::var(v.env).ok()?;
    let t = text.trim();
    let n = match t.to_ascii_lowercase().as_str() {
        "on" | "1" if v.choices[0] == "off" => Some(1.0),
        "off" | "0" if v.choices[0] == "off" => Some(0.0),
        _ if v.choices[0] == "off" => None,
        _ => t.parse::<f32>().ok().filter(|f| f.is_finite()).map(|f| f.clamp(0.1, 1.0)),
    };
    match n {
        Some(n) => Some((t.to_owned(), n)),
        None => {
            tracing::warn!("settings: {}={text} is not a value this option takes, not used", v.env);
            None
        }
    }
}

/// The Game page's actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Save,
    Restart,
    Quit,
    ClearShaders,
    Reset,
    Export,
    Import,
    ZipLogs,
    Close,
}

/// An action's line: its name, the column's word (what it does to the
/// game), and its description.
struct Line {
    action: Action,
    label: &'static str,
    does: &'static str,
    about: &'static str,
}

const ACTIONS: [Line; 9] = [
    Line {
        action: Action::Save,
        label: "Save settings",
        does: "",
        about: "Writes the settings file now. Each change is written as you make it too: this only makes sure.",
    },
    Line {
        action: Action::Restart,
        label: "Save and restart",
        does: "restarts",
        about: "Writes the settings and starts the game again with them (Enter twice). Progress since the \
                title's last save may be lost.",
    },
    Line {
        action: Action::Quit,
        label: "Save and quit",
        does: "closes",
        about: "Writes the settings and closes the game (Enter twice). Progress since the title's last save may \
                be lost.",
    },
    Line {
        action: Action::ClearShaders,
        label: "Clear shader cache",
        does: "restarts",
        about: "Deletes the translated shaders and the pipelines made so far and restarts (Enter twice). They \
                are made again as the game needs them: expect stutter for a while. Saves are kept.",
    },
    Line {
        action: Action::Reset,
        label: "Reset all to defaults",
        does: "",
        about: "Every option of every page back to its default, written to the settings file (Enter twice). \
                Saves are kept.",
    },
    Line {
        action: Action::Export,
        label: "Export save",
        does: "",
        about: "Zips your save into Saves, in the folder of the title's executable: send that zip to share it. \
                Your save stays as it is; the title's own settings are left out.",
    },
    Line {
        action: Action::Import,
        label: "Import save",
        does: "restarts",
        about: "Put a save zip into Saves in the title's folder, then pick it from the list. Your save now is \
                zipped into Saves first, and your title settings are kept.",
    },
    Line {
        action: Action::ZipLogs,
        label: "Zip logs for a bug report",
        does: "",
        about: "Zips the run's log and the crash and stall logs and shows the zip in File Explorer: attach it \
                to your report. No saves, settings or game files go in it.",
    },
    Line {
        action: Action::Close,
        label: "Close menu",
        does: "",
        about: "Closes the menu. F1 or F10 opens it again.",
    },
];

/// The Game page's lines: the options, then the actions.
const LINES: usize = VALUES.len() + ACTIONS.len();

/// The import's list of the saves in `Saves`.
struct Picking {
    names: Vec<String>,
    at: usize,
    top: usize,
}

/// The Game page's state, in the settings' state.
#[derive(Default)]
pub(super) struct Player {
    cursor: usize,
    top: usize,
    /// While a value is being chosen: its index in the option's picks (0
    /// the default).
    edit: Option<usize>,
    /// Per option: the file's choice (`None`: default).
    picks: [Option<usize>; VALUES.len()],
    /// Per option: the environment's value, when a variable fixes it.
    env: [Option<(String, f32)>; VALUES.len()],
    /// An action that asks for a second Enter, after the first.
    armed: Option<Action>,
    /// A line for the panel: what an action did, or asks.
    note: Option<String>,
    picking: Option<Picking>,
}

impl Player {
    /// The value option `i` has in this run.
    fn value(&self, i: usize) -> f32 {
        let v = &VALUES[i];
        match &self.env[i] {
            Some((_, n)) => *n,
            None => number(v, self.picks[i].unwrap_or(v.default)),
        }
    }

    fn text(&self, i: usize, pick: Option<usize>) -> String {
        let v = &VALUES[i];
        match pick {
            Some(c) => v.choices[c].to_owned(),
            None => format!("default ({})", v.choices[v.default]),
        }
    }
}

/// Whether `key` is one of the Game page's (the settings' own load leaves
/// it to [`load`]).
pub(super) fn is_key(key: &str) -> bool {
    VALUES.iter().any(|v| v.key == key)
}

/// The Game page's options from the settings file (at `path`), given to
/// what reads them.
pub(super) fn load(file: &file::File, path: &Path) -> Player {
    let mut p = Player::default();
    for e in file.entries() {
        let Some(i) = VALUES.iter().position(|v| v.key == e.key) else { continue };
        match parse(&VALUES[i], e.value) {
            Some(pick) => p.picks[i] = pick,
            None => tracing::warn!(
                "settings: {} line {}: `{}` is not a value of {} (default, {}), ignored",
                path.display(),
                e.line,
                e.value,
                e.key,
                VALUES[i].choices.join(", ")
            ),
        }
    }
    for (i, v) in VALUES.iter().enumerate() {
        p.env[i] = env(v);
    }
    let mut said = Vec::new();
    for (i, v) in VALUES.iter().enumerate() {
        apply(i, p.value(i));
        said.push(match &p.env[i] {
            Some((text, _)) => format!("{}={text} ({})", v.key, v.env),
            None => format!("{}={}", v.key, p.text(i, p.picks[i])),
        });
    }
    println!("settings       game page: {}", said.join(", "));
    p
}

/// The Game page's options as the settings file is written when there is
/// none.
pub(super) fn default_text() -> String {
    let mut out = format!("\n; The player's own options (the menu's Game page).\n[{SECTION}]\n");
    for v in &VALUES {
        out.push('\n');
        out.push_str(&format!("; {}. {}\n", v.label, v.about));
        out.push_str(&format!(
            "; Values: default ({}), {}. {} {} wins over it.\n",
            v.choices[v.default],
            v.choices.join(", "),
            v.effect,
            v.env
        ));
        out.push_str(&format!("{} = default\n", v.key));
    }
    out
}

// --- What the options change ---

/// English keyboard is on.
static IME_ON: AtomicBool = AtomicBool::new(false);
/// English keyboard changed the game window (a later off gives it back).
static IME_TAKEN: AtomicBool = AtomicBool::new(false);
/// Map key speed, as f32 bits (0: not loaded, [`DEFAULT_KEY_SPEED`]).
static KEY_SPEED_BITS: AtomicU32 = AtomicU32::new(0);
const DEFAULT_KEY_SPEED: f32 = 0.5;
/// The title's window ([`window_message`]).
static WINDOW: AtomicUsize = AtomicUsize::new(0);

/// Option `i` takes the value `v` in this run.
fn apply(i: usize, v: f32) {
    match i {
        IME => {
            IME_ON.store(v != 0.0, Ordering::Relaxed);
            // On the window's own thread: the keyboard layout is a thread's.
            let hwnd = WINDOW.load(Ordering::Relaxed);
            if hwnd != 0 {
                // SAFETY: a message to a window of ours; a window gone takes none.
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd as _, english_message(), 0, 0)
                };
            }
        }
        KEY_SPEED => KEY_SPEED_BITS.store(v.clamp(0.1, 1.0).to_bits(), Ordering::Relaxed),
        _ => {}
    }
}

/// Our window message that applies English keyboard on the window's
/// thread.
fn english_message() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    // SAFETY: a constant, terminated name.
    *ID.get_or_init(|| unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(windows_sys::core::w!(
            "larp.english_keyboard"
        ))
    })
}

/// A message to the title's window (`crate::modules::lifecycle`), before
/// the title's procedure: true if it was ours and is not to be passed on.
/// Its focus and our own message apply English keyboard.
pub fn window_message(hwnd: windows_sys::Win32::Foundation::HWND, message: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_SETFOCUS;
    if message == WM_SETFOCUS {
        WINDOW.store(hwnd as usize, Ordering::Relaxed);
        english_input(hwnd);
        return false;
    }
    if message >= 0xC000 && message == english_message() {
        english_input(hwnd);
        return true;
    }
    false
}

/// The title made a top-level window (`crate::modules::lifecycle`).
pub fn window_made(hwnd: windows_sys::Win32::Foundation::HWND) {
    WINDOW.store(hwnd as usize, Ordering::Relaxed);
    english_input(hwnd);
}

/// English keyboard on the window `hwnd`, on its thread: no input method
/// and the US English layout while it is on; the window's own input
/// method back when it is turned off.
fn english_input(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse as kb;
    #[link(name = "imm32")]
    unsafe extern "system" {
        fn ImmAssociateContextEx(hwnd: windows_sys::Win32::Foundation::HWND, himc: *mut c_void, flags: u32) -> i32;
    }
    /// `IACE_DEFAULT`: the window's default input context back.
    const IACE_DEFAULT: u32 = 0x10;
    if hwnd.is_null() {
        return;
    }
    if !IME_ON.load(Ordering::Relaxed) {
        if IME_TAKEN.swap(false, Ordering::Relaxed) {
            // SAFETY: the title's window, on its thread.
            unsafe { ImmAssociateContextEx(hwnd, std::ptr::null_mut(), IACE_DEFAULT) };
        }
        return;
    }
    IME_TAKEN.store(true, Ordering::Relaxed);
    static ENGLISH: OnceLock<usize> = OnceLock::new();
    // SAFETY: detaches the input method from the game window only (other
    // windows keep theirs), and makes US English this thread's layout if
    // the PC has it.
    unsafe {
        ImmAssociateContextEx(hwnd, std::ptr::null_mut(), 0);
        let layout = *ENGLISH.get_or_init(|| {
            let mut layouts = vec![std::ptr::null_mut(); kb::GetKeyboardLayoutList(0, std::ptr::null_mut()).max(0) as usize];
            let count = kb::GetKeyboardLayoutList(layouts.len() as i32, layouts.as_mut_ptr()).max(0) as usize;
            let found = layouts.iter().take(count).find(|&&h| h as usize & 0xffff_ffff == 0x0409_0409).copied();
            found.unwrap_or(std::ptr::null_mut()) as usize
        });
        if layout != 0 {
            kb::ActivateKeyboardLayout(layout as kb::HKL, 0);
        }
    }
}

/// The title's image, when it is the build the pause flags below are of.
static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
/// The title's flags, as RVAs in its `.data` (the build `larp_game::hooks`
/// has a table for): its front end shows, the player paused it, a menu
/// paused it, the system paused it; and its local player (none on its
/// start screens).
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;

/// Whether the title is paused, on a start screen or in a menu (read only).
fn title_in_menu() -> bool {
    let base = TITLE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return false;
    }
    // SAFETY: set only for the build these RVAs are of, mapped at `base`;
    // plain reads of its globals.
    unsafe {
        [UI_FRONTEND_ACTIVE, USER_PAUSE, MENU_PAUSE, SYS_PAUSE].iter().any(|&at| ((base + at) as *const u8).read_volatile() != 0)
            || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0
    }
}

/// The factor for the stand-in pad's sticks the keys push
/// (`crate::modules::gameinput`): Map key speed while the title is paused,
/// on a start screen or in a menu, else 1.
pub fn key_stick_factor() -> f32 {
    let bits = KEY_SPEED_BITS.load(Ordering::Relaxed);
    let f = if bits == 0 { DEFAULT_KEY_SPEED } else { f32::from_bits(bits) };
    if f >= 1.0 || !title_in_menu() { 1.0 } else { f }
}

// --- The start ---

/// The cache's folder (`LARP_CACHE_DIR`), for Clear shader cache.
static CACHE: OnceLock<PathBuf> = OnceLock::new();
/// The mark in the cache's folder that asks the next start to clear the
/// shaders.
const CLEAR_MARK: &str = "clear-shaders";

/// At the start, before the shader cache is opened: the cache's folder
/// noted, and the translated shaders and the pipelines deleted if Clear
/// shader cache asked for it.
pub fn at_start(cache: &Path) {
    let _ = CACHE.set(cache.to_path_buf());
    let mark = cache.join(CLEAR_MARK);
    if !mark.exists() {
        return;
    }
    for sub in ["shaders", "pipelines"] {
        let dir = cache.join(sub);
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => println!("shader cache   {} deleted (Clear shader cache)", dir.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!("shader cache: {} not deleted ({e})", dir.display()),
        }
    }
    if let Err(e) = std::fs::remove_file(&mark) {
        tracing::warn!("shader cache: {} not removed ({e})", mark.display());
    }
}

/// At the start, once the title is mapped at `base` and before it runs: a
/// staged save import put in place, and the pause flags read for Map key
/// speed if this is their build.
pub fn start(blake3_hex: &str, base: usize) {
    saves::apply_at_start();
    if larp_game::hooks::hooks(blake3_hex).is_some() {
        TITLE_BASE.store(base, Ordering::Release);
    }
}

// --- The page ---

/// What the menu does after an action of the page.
pub(super) enum Then {
    Stay,
    /// To the page this many before or after.
    Page(isize),
    Close,
}

/// Where `pick` stands in an option's picks: the default first.
fn index(pick: Option<usize>) -> usize {
    pick.map_or(0, |i| i + 1)
}

/// The menu closed: a choice, a list or a second Enter waiting is
/// dropped.
pub(super) fn closed(p: &mut Player) {
    p.edit = None;
    p.picking = None;
    p.armed = None;
    p.note = None;
}

/// An action of the menu's on the page.
pub(super) fn act(s: &mut State, act: u32) -> Then {
    // A second Enter must come next.
    let armed = s.player.armed.take();
    s.player.note = None;
    if s.player.picking.is_some() {
        pick_act(s, act, armed);
        return Then::Stay;
    }
    let at = s.player.cursor.min(LINES - 1);
    if let Some(e) = s.player.edit {
        let n = VALUES[at].choices.len() + 1;
        if act & (UP | LEFT) != 0 {
            s.player.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.player.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.player.edit = None;
            change(s, at, e.checked_sub(1));
        } else if act & BACK != 0 {
            s.player.edit = None;
        }
        return Then::Stay;
    }
    if act & UP != 0 {
        s.player.cursor = (at + LINES - 1) % LINES;
    } else if act & DOWN != 0 {
        s.player.cursor = (at + 1) % LINES;
    } else if act & (LEFT | PREV_PAGE) != 0 {
        return Then::Page(-1);
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        return Then::Page(1);
    } else if act & CONFIRM != 0 {
        if at < VALUES.len() {
            match &s.player.env[at] {
                Some(_) => {
                    s.player.note = Some(format!("Fixed by {} in the environment: not changed here.", VALUES[at].env))
                }
                None => s.player.edit = Some(index(s.player.picks[at])),
            }
        } else {
            return run(s, ACTIONS[at - VALUES.len()].action, armed);
        }
    } else if act & BACK != 0 {
        return Then::Close;
    }
    let at = s.player.cursor;
    if at < s.player.top {
        s.player.top = at;
    } else if at >= s.player.top + VISIBLE {
        s.player.top = at + 1 - VISIBLE;
    }
    Then::Stay
}

/// Option `i`'s file value becomes `to`: written at once, and given at once.
fn change(s: &mut State, i: usize, to: Option<usize>) {
    if s.player.picks[i] == to {
        return;
    }
    let v = &VALUES[i];
    let was = s.player.text(i, s.player.picks[i]);
    s.player.picks[i] = to;
    s.file.set_in(v.key, to.map_or("default", |c| v.choices[c]), SECTION);
    let saved = written(s);
    apply(i, s.player.value(i));
    println!("settings       menu: {} {was} -> {}, at once; {saved}", v.key, s.player.text(i, to));
}

/// The settings file written: what the log and the panel say of it.
fn written(s: &State) -> String {
    match save(&s.path, &s.file.text()) {
        Ok(()) => format!("written to {}", s.path.display()),
        Err(e) => format!("not written to {} ({e})", s.path.display()),
    }
}

/// Asks for a second Enter on `action`, saying what it will do.
fn arm(s: &mut State, action: Action, ask: &str) -> Then {
    s.player.armed = Some(action);
    s.player.note = Some(ask.to_owned());
    Then::Stay
}

fn run(s: &mut State, action: Action, armed: Option<Action>) -> Then {
    let again = armed == Some(action);
    match action {
        Action::Save => {
            let saved = written(s);
            println!("settings       menu: saved, {saved}");
            s.player.note = Some(format!("Saved: {saved}."));
        }
        Action::Restart if !again => return arm(s, action, "Enter again: save, close the game and start it again."),
        Action::Restart => {
            let saved = written(s);
            println!("settings       menu: saved ({saved}), restarting");
            restart("settings menu: save and restart");
            return Then::Close;
        }
        Action::Quit if !again => return arm(s, action, "Enter again: save and close the game."),
        Action::Quit => {
            let saved = written(s);
            println!("settings       menu: saved ({saved}), closing the game");
            crate::modules::lifecycle::end_title("settings menu: save and quit", Box::new(|| {}));
            return Then::Close;
        }
        Action::ClearShaders if !again => {
            return arm(s, action, "Enter again: save, close the game, clear the shader cache and start again.");
        }
        Action::ClearShaders => {
            let Some(cache) = CACHE.get() else {
                s.player.note = Some("The shader cache's folder is not known in this run: nothing cleared.".to_owned());
                return Then::Stay;
            };
            if let Err(e) = std::fs::write(cache.join(CLEAR_MARK), "cleared at the next start\r\n") {
                s.player.note = Some(format!("Could not ask for the clear ({e}): nothing cleared."));
                return Then::Stay;
            }
            let saved = written(s);
            println!("settings       menu: saved ({saved}); the shader cache is cleared at the restart");
            restart("settings menu: clear shader cache");
            return Then::Close;
        }
        Action::Reset if !again => return arm(s, action, "Enter again: every option of every page back to its default."),
        Action::Reset => reset(s),
        Action::Export => export(s),
        Action::Import => {
            let names = saves::share().map(|share| saves::exports(&share)).unwrap_or_default();
            s.player.picking = Some(Picking { names, at: 0, top: 0 });
        }
        Action::ZipLogs => zip_logs(s),
        Action::Close => return Then::Close,
    }
    Then::Stay
}

/// Ends the title and starts `larp` again with this run's arguments.
fn restart(why: &'static str) {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    crate::modules::lifecycle::end_title(why, Box::new(move || crate::modules::lifecycle::relaunch(args)));
}

/// Every option of every page back to its default.
fn reset(s: &mut State) {
    let free: Vec<usize> = (0..s.opts.len()).filter(|&o| s.opts[o].env.is_none()).collect();
    for o in free {
        menu::change(s, o, None);
    }
    for i in 0..VALUES.len() {
        change(s, i, None);
    }
    let saved = written(s);
    println!("settings       menu: every option back to its default; {saved}");
    s.player.note = Some(
        "Every option is back to its default. Those that take effect at the next start need a restart.".to_owned(),
    );
}

fn export(s: &mut State) {
    let (Some(data), Some(share)) = (saves::data(), saves::share()) else {
        s.player.note = Some("The save's folders are not known in this run.".to_owned());
        return;
    };
    let name = format!("save {}", saves::stamp());
    s.player.note = Some(match saves::export(&data, &share, &name) {
        Ok(to) => {
            println!("save export    {}", to.display());
            format!("Exported to Saves: {name}.zip")
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "Nothing to export: the game has not saved yet.".to_owned(),
        Err(e) => {
            tracing::warn!("save export: not written to {} ({e})", share.display());
            format!("Export failed: {e}")
        }
    });
}

/// The import list's actions.
fn pick_act(s: &mut State, act: u32, armed: Option<Action>) {
    let Some(p) = s.player.picking.as_mut() else { return };
    // The saves, then a line back.
    let lines = p.names.len() + 1;
    let at = p.at.min(lines - 1);
    if act & UP != 0 {
        p.at = (at + lines - 1) % lines;
    } else if act & DOWN != 0 {
        p.at = (at + 1) % lines;
    } else if act & BACK != 0 {
        s.player.picking = None;
        return;
    } else if act & CONFIRM != 0 {
        if at == p.names.len() {
            s.player.picking = None;
            return;
        }
        let name = p.names[at].clone();
        if armed != Some(Action::Import) {
            s.player.armed = Some(Action::Import);
            s.player.note = Some(format!("Enter again: import {name} and restart the game."));
            return;
        }
        import(s, &name);
        return;
    }
    let at = p.at;
    if at < p.top {
        p.top = at;
    } else if at >= p.top + VISIBLE {
        p.top = at + 1 - VISIBLE;
    }
}

/// Stages the save `name` from `Saves` and restarts: it is put in place at
/// the start.
fn import(s: &mut State, name: &str) {
    let (Some(data), Some(share)) = (saves::data(), saves::share()) else {
        s.player.note = Some("The save's folders are not known in this run.".to_owned());
        return;
    };
    if let Err(e) = saves::stage(&data, &share, name) {
        tracing::warn!("save import: {name} not staged ({e})");
        s.player.note = Some(if e.kind() == std::io::ErrorKind::NotFound {
            "Import failed: no save in that zip.".to_owned()
        } else {
            format!("Import failed: {e}")
        });
        return;
    }
    println!("save import    {name} staged: put in place at the restart");
    s.player.picking = None;
    s.player.note = Some("Imported: the game restarts now.".to_owned());
    let _ = written(s);
    restart("settings menu: import save");
}

/// Zips the logs on a thread of its own (a long log takes a moment); the
/// panel says how it went when it is done.
fn zip_logs(s: &mut State) {
    let zipping = std::thread::Builder::new().name("larp: zip logs".to_owned()).spawn(|| {
        let note = match logs::make() {
            Ok((zip, names)) => {
                println!("logs zip       {} ({})", zip.display(), names.join(", "));
                logs::show(&zip);
                let name = zip.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                format!("Zipped {} logs into {name}: File Explorer shows it.", names.len())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "No log found: nothing was zipped.".to_owned(),
            Err(e) => {
                tracing::warn!("logs zip: not written ({e})");
                format!("The logs were not zipped ({e}).")
            }
        };
        let mut guard = super::state();
        if let Some(s) = guard.as_mut() {
            s.player.note = Some(note);
            menu::redraw(s);
        }
    });
    s.player.note = Some(match zipping {
        Ok(_) => "Zipping the logs, one moment.".to_owned(),
        Err(e) => format!("The logs could not be zipped ({e})."),
    });
}

/// The page's panel, shown from the next present.
pub(super) fn show(s: &State) {
    let p = &s.player;
    let mut rows = vec![menu::title_row(menu::GAME_PAGE)];
    if let Some(pick) = &p.picking {
        show_picking(p, pick, &mut rows);
    } else {
        show_lines(p, &mut rows);
    }
    overlay::show(Panel { columns: COLUMNS, rows });
}

/// `text` wrapped into `count` rows of `tone`.
fn block(rows: &mut Vec<Row>, text: &str, count: usize, tone: Tone) {
    let mut lines = wrap(text, (COLUMNS - 2) as usize);
    lines.resize(count, String::new());
    for line in lines.into_iter().take(count) {
        rows.push(row(Band::Plain, vec![span(1, line, tone)]));
    }
}

fn show_lines(p: &Player, rows: &mut Vec<Row>) {
    let at = p.cursor.min(LINES - 1);
    rows.push(row(
        Band::Plain,
        vec![
            span(1, "Your own options and actions.", Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{LINES}", at + 1), Tone::Dim),
        ],
    ));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let line = p.top + slot;
        if line >= LINES {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        }
        let selected = line == at;
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = Vec::new();
        if line < VALUES.len() {
            spans.push(span(LABEL_AT, VALUES[line].label, label_tone));
            match (&p.env[line], p.edit.filter(|_| selected)) {
                (Some((text, _)), _) => {
                    spans.push(span(VALUE_AT, text.clone(), Tone::Fixed));
                    spans.push(span(WHEN_AT, "environment", Tone::Fixed));
                }
                (None, Some(e)) => {
                    spans.push(span(VALUE_AT, format!("< {} >", p.text(line, e.checked_sub(1))), Tone::Value));
                    spans.push(span(WHEN_AT, "now", Tone::Now));
                }
                (None, None) => {
                    spans.push(span(VALUE_AT, p.text(line, p.picks[line]), Tone::Value));
                    spans.push(span(WHEN_AT, "now", Tone::Now));
                }
            }
        } else {
            let a = &ACTIONS[line - VALUES.len()];
            spans.push(span(LABEL_AT, a.label, label_tone));
            if !a.does.is_empty() {
                spans.push(span(WHEN_AT, a.does, Tone::Later));
            }
        }
        rows.push(row(if selected { Band::Selected } else { Band::Plain }, spans));
    }
    rows.push(rule());
    let (about, effect, effect_tone) = if at < VALUES.len() {
        let v = &VALUES[at];
        match &p.env[at] {
            Some((text, _)) => {
                (v.about, format!("Fixed by {}={text} in the environment; the file's value is not used.", v.env), Tone::Fixed)
            }
            None => (v.about, v.effect.to_owned(), Tone::Now),
        }
    } else {
        (ACTIONS[at - VALUES.len()].about, String::new(), Tone::Now)
    };
    // An action's description takes the effect's rows too.
    if at < VALUES.len() {
        block(rows, about, ABOUT_ROWS, Tone::Text);
        block(rows, &effect, EFFECT_ROWS, effect_tone);
    } else {
        block(rows, about, ABOUT_ROWS + EFFECT_ROWS, Tone::Text);
    }
    let note = p.note.clone().unwrap_or_default();
    let tone = if p.armed.is_some() { Tone::Fixed } else { Tone::Later };
    rows.push(row(Band::Plain, vec![span(1, note, tone)]));
    rows.push(rule());
    let hints = if p.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move   Left/Right page   A/Enter do   B/Esc close   F1 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
}

fn show_picking(p: &Player, pick: &Picking, rows: &mut Vec<Row>) {
    let lines = pick.names.len() + 1;
    let at = pick.at.min(lines - 1);
    rows.push(row(
        Band::Plain,
        vec![
            span(1, format!("Import save: {} in Saves", pick.names.len()), Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{lines}", at + 1), Tone::Dim),
        ],
    ));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let line = pick.top + slot;
        if line >= lines {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        }
        let selected = line == at;
        let tone = if selected { Tone::Heading } else { Tone::Text };
        let text: String = if line == pick.names.len() {
            "Back".to_owned()
        } else {
            pick.names[line].chars().take((COLUMNS - LABEL_AT - 2) as usize).collect()
        };
        rows.push(row(if selected { Band::Selected } else { Band::Plain }, vec![span(LABEL_AT, text, tone)]));
    }
    rows.push(rule());
    let about = if pick.names.is_empty() {
        "None yet: put a save zip into Saves, in the folder of the title's executable, then open this list again."
    } else {
        "The save picked is put in place at a restart, which follows at once. Your save now is zipped into Saves \
         first, and your title settings are kept."
    };
    block(rows, about, ABOUT_ROWS + EFFECT_ROWS, Tone::Text);
    let note = p.note.clone().unwrap_or_default();
    rows.push(row(Band::Plain, vec![span(1, note, Tone::Fixed)]));
    rows.push(rule());
    rows.push(row(Band::Plain, vec![span(1, "Up/Down pick   A/Enter twice imports   B/Esc back", Tone::Dim)]));
}
