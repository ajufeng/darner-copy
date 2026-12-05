//! Mouse and keyboard: the settings menu's Controls = mouse and keyboard
//! (`DARNER_CONTROLS`). Ported from Darner's `darner-hle/src/modules/mnk.rs`
//! and the native mouse parts of its `gameinput.rs`.
//!
//! The keys of `bindings.ini` (beside the settings file, written with the
//! defaults the first time; `DARNER_MNK_BINDINGS` names another) press the
//! stand-in pad's buttons, triggers and left stick, in place of the
//! keyboard's fixed table (`FALLBACK_BUTTONS`). The file is read again a
//! moment after it is saved. The mouse is held in the window while the
//! title plays (raw input, the cursor hidden and kept in the window), and
//! aims the camera 1:1 through the look hook (`crate::mousehook`); where
//! that hook is not placed, and while the title's weapon wheel is up, the
//! mouse moves the right stick instead. In the title's menus, on its map,
//! with the settings menu (F1) open or the window in the background the
//! mouse is let go; the keys keep working, and the wheel moves the d-pad
//! up and down where `bindings.ini` binds it to nothing. In a vehicle's
//! driver seat MoveUp and MoveDown also press the right and left triggers.
//! F8 switches the vehicle camera's auto-centre.
//!
//! With a pad, Mouse capture (the F1 menu's, `crate::settings::player`)
//! holds and hides the pointer the same way while the title plays, and lets
//! it go at the same points; the mouse then moves nothing (Darner's
//! `DARNER_MOUSE_CAPTURE`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use darner_game::pad::PadControl;
use darner_game::settings::Input;
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyboardLayout, MAPVK_VSC_TO_VK, MapVirtualKeyExW};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP,
    VIEW, X, Y,
};
use crate::mousehook::{self, VehicleSeat};

/// The file written where there is none.
const DEFAULT_BINDINGS: &str = include_str!("bindings.ini");

// ---------------------------------------------------------------------------
// The options (`darner_game::settings::Input`), set by the settings file and
// menu (`crate::settings`).

/// Controls = mouse and keyboard.
static ON: AtomicBool = AtomicBool::new(false);
/// The button prompts asked for: 0 Xbox, 1 PlayStation, 2 keys, `NONE` the
/// default.
static PROMPTS: AtomicU8 = AtomicU8::new(NONE);
/// The vehicle camera's auto-centre: 0 off, 1 on, `NONE` the default
/// (off with mouse and keyboard). F8 sets it too, for this run.
static AUTO_CENTRE: AtomicU8 = AtomicU8::new(NONE);
/// The mouse sensitivity's multiple, as f32 bits.
static SENSITIVITY: AtomicU32 = AtomicU32::new(0x3F80_0000);
static INVERT_Y: AtomicBool = AtomicBool::new(false);
const NONE: u8 = u8::MAX;

/// The native aim's turn per mouse count at 1x, in radians, scaled by the
/// title's zoom (Darner's `DARNER_MOUSE_SENS` default).
const BASE_SENSITIVITY: f32 = 0.0015;

/// The settings' value of one of the mouse and keyboard options (`None`:
/// its default).
pub(crate) fn set_option(input: Input, value: Option<f64>) {
    let byte = |v: Option<f64>| v.map_or(NONE, |v| v as u8);
    match input {
        Input::Controls => {
            let on = value.is_some_and(|v| v >= 1.0);
            if ON.swap(on, Relaxed) != on {
                tracing::info!(on, "mouse and keyboard: controls changed");
                if !on {
                    release();
                }
            }
        }
        Input::Prompts => PROMPTS.store(byte(value), Relaxed),
        Input::VehicleAutoCentre => AUTO_CENTRE.store(byte(value), Relaxed),
        Input::MouseSensitivity => {
            let v = value.map_or(1.0, |v| v as f32).clamp(0.05, 10.0);
            SENSITIVITY.store(v.to_bits(), Relaxed);
        }
        Input::MouseInvertY => INVERT_Y.store(value.is_some_and(|v| v >= 1.0), Relaxed),
    }
}

/// A line for the settings menu on how one of the options stands.
pub(crate) fn status(input: Input) -> String {
    match input {
        Input::Controls if on() => match config() {
            Some(_) => format!(
                "bindings from {}; {}",
                bindings_path().display(),
                if mousehook::aim_placed() {
                    "the mouse aims 1:1"
                } else {
                    "no aim hook for this build: the mouse moves the right stick"
                }
            ),
            None => format!("{} does not read: the keyboard's own table is used", bindings_path().display()),
        },
        Input::Controls => String::new(),
        Input::Prompts => match prompt_style() {
            Some(Prompts::Keys) => "this run: keys".to_owned(),
            Some(Prompts::PlayStation) => "this run: PlayStation".to_owned(),
            None => "this run: Xbox".to_owned(),
        },
        Input::VehicleAutoCentre if !mousehook::auto_centre_placed() => "no hook for this build".to_owned(),
        Input::VehicleAutoCentre => (if auto_centre_bypassed() { "off now" } else { "on now" }).to_owned(),
        Input::MouseSensitivity | Input::MouseInvertY => String::new(),
    }
}

/// Whether mouse and keyboard is on.
pub fn on() -> bool {
    ON.load(Relaxed)
}

/// What the title's button prompts show instead of its Xbox buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompts {
    PlayStation,
    Keys,
}

/// The prompts asked for: the option, or keys with mouse and keyboard;
/// `None` for the title's own Xbox buttons.
pub fn prompt_style() -> Option<Prompts> {
    match PROMPTS.load(Relaxed) {
        0 => None,
        1 => Some(Prompts::PlayStation),
        2 => Some(Prompts::Keys),
        _ => on().then_some(Prompts::Keys),
    }
}

/// Whether the vehicle camera's auto-centre is bypassed.
pub(crate) fn auto_centre_bypassed() -> bool {
    match AUTO_CENTRE.load(Relaxed) {
        0 => true,
        1 => false,
        _ => on(),
    }
}

/// The native aim's turn per mouse count, in radians at the title's zoom 1.
pub(crate) fn sensitivity() -> f32 {
    BASE_SENSITIVITY * f32::from_bits(SENSITIVITY.load(Relaxed))
}

pub(crate) fn invert_y() -> bool {
    INVERT_Y.load(Relaxed)
}

// ---------------------------------------------------------------------------
// `bindings.ini`.

const BUTTONS: &[(&str, u32)] = &[
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("LB", LEFT_SHOULDER),
    ("RB", RIGHT_SHOULDER),
    ("LS", LEFT_STICK),
    ("RS", RIGHT_STICK),
    ("Menu", MENU),
    ("View", VIEW),
    ("DpadUp", UP),
    ("DpadDown", DOWN),
    ("DpadLeft", LEFT),
    ("DpadRight", RIGHT),
];
/// The triggers, the left stick's four ways and the right stick's (look).
const AXES: [&str; 10] =
    ["LT", "RT", "MoveLeft", "MoveRight", "MoveDown", "MoveUp", "LookLeft", "LookRight", "LookDown", "LookUp"];

/// The mouse wheel as two pseudo virtual keys. Real keyboards have no VK 0x0E or 0x0F (both
/// unassigned, above the mouse buttons 0x01-0x06), so they cannot collide with a key.
const WHEEL_UP: u8 = 0x0E;
const WHEEL_DOWN: u8 = 0x0F;

#[derive(Clone, Debug)]
struct Bindings {
    buttons: Vec<(u8, u32)>,
    axes: [Vec<u8>; 10],
    sensitivity: f32,
}

impl Bindings {
    fn binds_wheel(&self) -> bool {
        let wheel = |k: &u8| matches!(*k, WHEEL_UP | WHEEL_DOWN);
        self.buttons.iter().any(|(k, _)| wheel(k)) || self.axes.iter().flatten().any(wheel)
    }
}

fn key(name: &str) -> Option<u8> {
    let name = name.trim().to_ascii_uppercase();
    if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(name.as_bytes()[0]);
    }
    if let Some(hex) = name.strip_prefix("0X") {
        return u8::from_str_radix(hex, 16).ok().filter(|v| *v > 0 && *v < 255);
    }
    Some(match name.as_str() {
        "MOUSE1" => 1,
        "MOUSE2" => 2,
        "MOUSE3" => 4,
        "MOUSE4" => 5,
        "MOUSE5" => 6,
        "WHEELUP" => WHEEL_UP,
        "WHEELDOWN" => WHEEL_DOWN,
        "BACKSPACE" => 8,
        "TAB" => 9,
        "ENTER" => 13,
        "SHIFT" => 16,
        "CTRL" => 17,
        "ALT" => 18,
        "ESC" => 27,
        "SPACE" => 32,
        "LEFT" => 37,
        "UP" => 38,
        "RIGHT" => 39,
        "DOWN" => 40,
        _ => return None,
    })
}

fn parse(file: &str) -> Result<Bindings, String> {
    let mut b = Bindings {
        buttons: Vec::new(),
        axes: Default::default(),
        sensitivity: 0.135,
    };
    for (i, line) in file.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let err = || format!("invalid binding on line {}: {}", i + 1, line);
        let (out, input) = line.split_once('=').ok_or_else(err)?;
        let out = out.trim();
        if out.eq_ignore_ascii_case("Sensitivity") {
            b.sensitivity = input
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|s| s.is_finite() && *s > 0.0)
                .ok_or_else(err)?;
            continue;
        }
        let keys = input.split(',').map(|k| key(k).ok_or_else(err)).collect::<Result<Vec<_>, _>>()?;
        if let Some((_, bit)) = BUTTONS.iter().find(|(name, _)| name.eq_ignore_ascii_case(out)) {
            b.buttons.extend(keys.into_iter().map(|k| (k, *bit)));
        } else {
            let index = AXES.iter().position(|s| s.eq_ignore_ascii_case(out)).ok_or_else(err)?;
            b.axes[index].extend(keys);
        }
    }
    Ok(b)
}

/// The bindings' file ([`bindings_path`]), written with the defaults first
/// if there is none (the settings menu's KEY BINDINGS opens it).
pub fn bindings_written() -> std::io::Result<PathBuf> {
    let path = bindings_path();
    if !path.exists() {
        std::fs::write(&path, DEFAULT_BINDINGS)?;
        println!("bindings       {} written with the defaults", path.display());
    }
    Ok(path)
}

/// Mouse capture with a pad: the pointer held while the title plays.
fn pad_capture() -> bool {
    !on() && crate::settings::player::mouse_capture()
}

/// With a pad and Mouse capture on, at every poll: the pointer held in the
/// window while it has the focus and the title plays, let go in its menus,
/// on its map, with the settings menu open or after a click away.
fn hold_for_pad() {
    if !pad_capture() {
        if CAPTURED.load(Relaxed) {
            release();
        }
        return;
    }
    let hwnd = window();
    // SAFETY: plain queries.
    let focused = !hwnd.is_null() && unsafe { wm::GetForegroundWindow() } == hwnd;
    let menu = MENU_TAKES.load(Relaxed) || darner_gpu::pipeline::holding_input();
    if !focused || menu || mousehook::is_menu_or_paused() || !ARMED.load(Relaxed) {
        release();
    } else {
        capture(hwnd);
    }
}

/// Where the bindings are: `DARNER_MNK_BINDINGS`, else `bindings.ini` beside
/// the settings file.
pub fn bindings_path() -> PathBuf {
    match std::env::var_os("DARNER_MNK_BINDINGS").filter(|v| !v.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => crate::runtime::title().settings_file().with_file_name("bindings.ini"),
    }
}

/// Reads the bindings, writing the file with the defaults first if there is
/// none.
fn load(path: &std::path::Path) -> Result<Bindings, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::write(path, DEFAULT_BINDINGS) {
                Ok(()) => println!("bindings       {} written with the defaults", path.display()),
                Err(e) => tracing::warn!("mouse and keyboard: {} not written ({e}), the defaults are used", path.display()),
            }
            DEFAULT_BINDINGS.to_owned()
        }
        Err(e) => return Err(format!("{} not read: {e}", path.display())),
    };
    parse(&text)
}

/// What was read, and when the file was looked at.
struct Loaded {
    path: PathBuf,
    modified: Option<SystemTime>,
    checked: Instant,
    bindings: Option<Arc<Bindings>>,
}

/// How often the file's time is looked at.
const RECHECK: Duration = Duration::from_secs(1);

/// The bindings, read the first time and again when the file changed; a
/// file that no longer reads keeps the last bindings. `None` while no
/// version of the file has read.
fn config() -> Option<Arc<Bindings>> {
    static LOADED: Mutex<Option<Loaded>> = Mutex::new(None);
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let modified = |path: &std::path::Path| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    match loaded.as_mut() {
        None => {
            let path = bindings_path();
            let bindings = match load(&path) {
                Ok(b) => {
                    tracing::info!(path = %path.display(), "mouse and keyboard: bindings read");
                    Some(Arc::new(b))
                }
                Err(e) => {
                    tracing::warn!("mouse and keyboard: {e}; the keyboard's own table is used");
                    None
                }
            };
            *loaded = Some(Loaded {
                modified: modified(&path),
                path,
                checked: now,
                bindings,
            });
        }
        Some(l) if now.duration_since(l.checked) >= RECHECK => {
            l.checked = now;
            let m = modified(&l.path);
            if m != l.modified {
                l.modified = m;
                match load(&l.path) {
                    Ok(b) => {
                        tracing::info!(path = %l.path.display(), "mouse and keyboard: bindings read again");
                        l.bindings = Some(Arc::new(b));
                    }
                    Err(e) => tracing::warn!("mouse and keyboard: {e}; the last bindings are kept"),
                }
            }
        }
        Some(_) => {}
    }
    loaded.as_ref().and_then(|l| l.bindings.clone())
}

/// The keys bound to each gamepad control, first choice first, for the key
/// prompts (`crate::prompts::use_bound_keys`); `None` while mouse and
/// keyboard is off or the file does not read. The right stick is the
/// mouse, so it has none unless look keys are bound.
pub fn prompt_keys() -> Option<Vec<(PadControl, Vec<u8>)>> {
    on().then(config).flatten().map(|b| bound_controls(&b))
}

fn bound_controls(b: &Bindings) -> Vec<(PadControl, Vec<u8>)> {
    const BUTTON_CONTROLS: [(u32, PadControl); 14] = [
        (A, PadControl::A),
        (B, PadControl::B),
        (X, PadControl::X),
        (Y, PadControl::Y),
        (LEFT_SHOULDER, PadControl::LeftShoulder),
        (RIGHT_SHOULDER, PadControl::RightShoulder),
        (LEFT_STICK, PadControl::LeftStick),
        (RIGHT_STICK, PadControl::RightStick),
        (MENU, PadControl::Menu),
        (VIEW, PadControl::View),
        (UP, PadControl::Up),
        (DOWN, PadControl::Down),
        (LEFT, PadControl::Left),
        (RIGHT, PadControl::Right),
    ];
    // In `AXES`' order.
    const AXIS_CONTROLS: [PadControl; 10] = [
        PadControl::LeftTrigger,
        PadControl::RightTrigger,
        PadControl::LeftStickLeft,
        PadControl::LeftStickRight,
        PadControl::LeftStickDown,
        PadControl::LeftStickUp,
        PadControl::RightStickLeft,
        PadControl::RightStickRight,
        PadControl::RightStickDown,
        PadControl::RightStickUp,
    ];
    let buttons = BUTTON_CONTROLS.iter().map(|&(bit, control)| {
        let keys = b.buttons.iter().filter(|&&(_, on)| on == bit).map(|&(key, _)| key);
        (control, keys.collect())
    });
    // A look way with no key stays the mouse's in the prompts.
    let axes = AXIS_CONTROLS
        .iter()
        .zip(&b.axes)
        .enumerate()
        .filter(|(i, (_, keys))| *i < 6 || !keys.is_empty())
        .map(|(_, (&control, keys))| (control, keys.clone()));
    buttons.chain(axes).collect()
}

/// For the key prompts: the letter the player's keyboard prints where the
/// US layout has each of A to Z, for the letters read by their place.
pub fn printed_letters() -> [u8; 26] {
    // SAFETY: plain queries of this thread's layout.
    let layout = unsafe { GetKeyboardLayout(0) };
    std::array::from_fn(|i| {
        let letter = b'A' + i as u8;
        // SAFETY: a plain query.
        darner_game::pad::letter_in_layout(letter, |scan| unsafe { MapVirtualKeyExW(scan, MAPVK_VSC_TO_VK, layout) })
    })
}

// ---------------------------------------------------------------------------
// The window's messages (`crate::modules::lifecycle`'s procedure): mouse
// buttons, wheel, raw motion, focus and the cursor.

/// The title's window, once one of its messages was seen.
static WINDOW: AtomicUsize = AtomicUsize::new(0);
/// Raw input is registered for the window.
static RAW_REGISTERED: AtomicBool = AtomicBool::new(false);
/// The mouse is held: hidden, kept in the window, its motion counted.
static CAPTURED: AtomicBool = AtomicBool::new(false);
/// The player wants it held: cleared when the window loses the focus, set
/// again by a click in the window.
static ARMED: AtomicBool = AtomicBool::new(true);
/// The left button press that held the mouse is not the title's.
static SWALLOW_LEFT: AtomicBool = AtomicBool::new(false);
/// Mouse motion counted while held, not yet taken.
static RAW_DX: AtomicI32 = AtomicI32::new(0);
static RAW_DY: AtomicI32 = AtomicI32::new(0);
/// The mouse buttons the window's procedure has seen down, one bit per
/// virtual key (1, 2, 4, 5, 6).
static LATCHED: AtomicU32 = AtomicU32::new(0);

fn window() -> HWND {
    WINDOW.load(Relaxed) as HWND
}

/// A message of the title's window, before the title's procedure. `Some`
/// is the answer when the title is not to see it.
pub(crate) fn window_message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
    if !on() && !pad_capture() {
        if CAPTURED.load(Relaxed) {
            release();
        }
        return None;
    }
    // A top-level window of the title's: the one its picture is in.
    // SAFETY: plain queries.
    if unsafe { wm::GetParent(hwnd) }.is_null() {
        WINDOW.store(hwnd as usize, Relaxed);
    }
    if !RAW_REGISTERED.load(Relaxed) {
        register_raw_mouse(hwnd);
    }
    match message {
        wm::WM_INPUT => {
            if CAPTURED.load(Relaxed) {
                raw_motion(lparam);
            }
            None
        }
        wm::WM_MOUSEWHEEL => {
            let delta = (wparam >> 16) as u16 as i16;
            wheel().scroll(i32::from(delta));
            None
        }
        wm::WM_LBUTTONDOWN if !CAPTURED.load(Relaxed) && !ARMED.load(Relaxed) => {
            // A click in the window holds the mouse again; the click is not the title's.
            ARMED.store(true, Relaxed);
            SWALLOW_LEFT.store(true, Relaxed);
            Some(0)
        }
        wm::WM_LBUTTONUP if SWALLOW_LEFT.swap(false, Relaxed) => Some(0),
        wm::WM_LBUTTONDOWN
        | wm::WM_LBUTTONUP
        | wm::WM_RBUTTONDOWN
        | wm::WM_RBUTTONUP
        | wm::WM_MBUTTONDOWN
        | wm::WM_MBUTTONUP
        | wm::WM_XBUTTONDOWN
        | wm::WM_XBUTTONUP => {
            note_button(message, wparam);
            None
        }
        wm::WM_KILLFOCUS => {
            focus_lost();
            None
        }
        wm::WM_ACTIVATEAPP if wparam == 0 => {
            focus_lost();
            None
        }
        wm::WM_ACTIVATE if wparam & 0xFFFF == 0 => {
            focus_lost();
            None
        }
        // The cursor is hidden over the window while the mouse is held.
        wm::WM_SETCURSOR if CAPTURED.load(Relaxed) && (lparam & 0xFFFF) as u32 == wm::HTCLIENT => {
            // SAFETY: a plain call on the window's own thread.
            unsafe { wm::SetCursor(std::ptr::null_mut()) };
            Some(1)
        }
        _ => None,
    }
}

fn focus_lost() {
    ARMED.store(false, Relaxed);
    LATCHED.store(0, Relaxed);
    SWALLOW_LEFT.store(false, Relaxed);
    *wheel() = Wheel::default();
    release();
}

pub(crate) fn note_button(message: u32, wparam: WPARAM) {
    let (vk, held) = match message {
        wm::WM_LBUTTONDOWN => (1u8, true),
        wm::WM_LBUTTONUP => (1u8, false),
        wm::WM_RBUTTONDOWN => (2, true),
        wm::WM_RBUTTONUP => (2, false),
        wm::WM_MBUTTONDOWN => (4, true),
        wm::WM_MBUTTONUP => (4, false),
        // `wparam`'s high word: XBUTTON1 is Mouse4, XBUTTON2 is Mouse5.
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
            let which = ((wparam >> 16) & 0xffff) as u16;
            (if which == 2 { 6 } else { 5 }, message == wm::WM_XBUTTONDOWN)
        }
        _ => return,
    };
    if held {
        LATCHED.fetch_or(1 << vk, Relaxed);
    } else {
        LATCHED.fetch_and(!(1 << vk), Relaxed);
    }
}

fn register_raw_mouse(hwnd: HWND) {
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RegisterRawInputDevices};
    let device = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: 0,
        hwndTarget: hwnd,
    };
    // SAFETY: one device, pointing at a window of this thread.
    let ok = unsafe { RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32) } != 0;
    RAW_REGISTERED.store(true, Relaxed);
    if ok {
        tracing::info!("mouse and keyboard: raw mouse input registered on the title's window");
    } else {
        tracing::warn!(error = %std::io::Error::last_os_error(), "mouse and keyboard: raw mouse input not registered");
    }
}

/// Adds a `WM_INPUT`'s mouse motion to the counts.
fn raw_motion(lparam: LPARAM) {
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE,
    };
    let mut buf = [0u64; 8];
    let mut size = size_of_val(&buf) as u32;
    // SAFETY: a stack buffer large enough for a mouse's `RAWINPUT` (48 bytes).
    let read = unsafe {
        GetRawInputData(
            lparam as HRAWINPUT,
            RID_INPUT,
            buf.as_mut_ptr().cast(),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if read == u32::MAX || (read as usize) < size_of::<RAWINPUTHEADER>() {
        return;
    }
    // SAFETY: 8-byte aligned, and at least a header was written.
    let raw = unsafe { &*(buf.as_ptr() as *const RAWINPUT) };
    if raw.header.dwType != RIM_TYPEMOUSE {
        return;
    }
    // SAFETY: a mouse's data, by its type.
    let mouse = unsafe { &raw.data.mouse };
    // Absolute pointers (remote desktops, tablets) are read from the cursor
    // at each poll instead (`take_cursor_offset`).
    if mouse.usFlags & MOUSE_MOVE_ABSOLUTE == 0 {
        RAW_DX.fetch_add(mouse.lLastX, Relaxed);
        RAW_DY.fetch_add(mouse.lLastY, Relaxed);
    }
}

/// The window's client area in screen coordinates; `None` for an empty or
/// gone window.
fn client_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    // SAFETY: plain queries.
    unsafe {
        if wm::GetClientRect(hwnd, &mut rect) == 0 || rect.right <= 0 || rect.bottom <= 0 {
            return None;
        }
        let mut top_left = POINT { x: 0, y: 0 };
        let mut bottom_right = POINT { x: rect.right, y: rect.bottom };
        if ClientToScreen(hwnd, &mut top_left) == 0 || ClientToScreen(hwnd, &mut bottom_right) == 0 {
            return None;
        }
        Some(RECT { left: top_left.x, top: top_left.y, right: bottom_right.x, bottom: bottom_right.y })
    }
}

/// Holds the mouse: the cursor kept in the window's middle third, hidden
/// by the window's procedure.
fn capture(hwnd: HWND) {
    let Some(rect) = client_rect(hwnd) else {
        return;
    };
    if !CAPTURED.swap(true, Relaxed) {
        RAW_DX.store(0, Relaxed);
        RAW_DY.store(0, Relaxed);
        tracing::info!("mouse and keyboard: mouse held");
        // SAFETY: has the window's thread set its cursor again (hidden).
        unsafe {
            wm::PostMessageW(hwnd, wm::WM_SETCURSOR, hwnd as usize, (wm::HTCLIENT as isize) | ((wm::WM_MOUSEMOVE as isize) << 16));
        }
    }
    let center = POINT { x: (rect.left + rect.right) / 2, y: (rect.top + rect.bottom) / 2 };
    // SAFETY: plain calls; the clip and the position are the window's own area.
    unsafe {
        wm::ClipCursor(&rect);
        let mut at = POINT::default();
        if wm::GetCursorPos(&mut at) != 0 && (at.x != center.x || at.y != center.y) {
            wm::SetCursorPos(center.x, center.y);
        }
    }
}

/// Lets the mouse go.
fn release() {
    if CAPTURED.swap(false, Relaxed) {
        RAW_DX.store(0, Relaxed);
        RAW_DY.store(0, Relaxed);
        tracing::info!("mouse and keyboard: mouse let go");
        // SAFETY: plain calls.
        unsafe {
            wm::ClipCursor(std::ptr::null());
            let hwnd = window();
            if !hwnd.is_null() {
                wm::PostMessageW(hwnd, wm::WM_SETCURSOR, hwnd as usize, (wm::HTCLIENT as isize) | ((wm::WM_MOUSEMOVE as isize) << 16));
            }
        }
    }
}

/// Whether the mouse is held (the look hook adds its motion to the camera).
pub(crate) fn captured() -> bool {
    CAPTURED.load(Relaxed)
}

/// The mouse motion counted since the last call, for the look hook.
pub(crate) fn take_motion() -> (i32, i32) {
    (RAW_DX.swap(0, Relaxed), RAW_DY.swap(0, Relaxed))
}

// ---------------------------------------------------------------------------
// The wheel.

/// A notch presses its pseudo key this long, then lets go for `WHEEL_GAP_MS`.
const WHEEL_DELTA: i32 = 120;
const WHEEL_PULSE_MS: u64 = 70;
const WHEEL_GAP_MS: u64 = 40;
const WHEEL_QUEUE_MAX: usize = 16;

/// Turns wheel deltas into key presses: each whole notch is one short press
/// of its pseudo key, played one after another.
#[derive(Default)]
struct Wheel {
    rest: i32,
    queue: std::collections::VecDeque<u8>,
    now: Option<(u8, u64)>,
    free_at: u64,
}

impl Wheel {
    fn scroll(&mut self, delta: i32) {
        if delta != 0 && self.rest != 0 && (delta < 0) != (self.rest < 0) {
            self.rest = 0;
        }
        self.rest = self.rest.saturating_add(delta);
        let key = if self.rest > 0 { WHEEL_UP } else { WHEEL_DOWN };
        let n = (self.rest / WHEEL_DELTA).unsigned_abs() as usize;
        self.rest %= WHEEL_DELTA;
        for _ in 0..n {
            if self.queue.len() < WHEEL_QUEUE_MAX {
                self.queue.push_back(key);
            }
        }
    }

    fn poll(&mut self, ms: u64) -> Option<u8> {
        if let Some((key, until)) = self.now {
            if ms < until {
                return Some(key);
            }
            self.now = None;
            self.free_at = until + WHEEL_GAP_MS;
        }
        if ms >= self.free_at
            && let Some(key) = self.queue.pop_front()
        {
            self.now = Some((key, ms + WHEEL_PULSE_MS));
            return Some(key);
        }
        None
    }
}

fn wheel() -> MutexGuard<'static, Wheel> {
    static WHEEL: OnceLock<Mutex<Wheel>> = OnceLock::new();
    WHEEL.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// The poll: the stand-in pad.

/// The settings menu (F1) takes this poll's input (`super::menu_input`).
static MENU_TAKES: AtomicBool = AtomicBool::new(false);

pub(super) fn menu_takes(taken: bool) {
    MENU_TAKES.store(taken, Relaxed);
}

/// The mouse as a right stick: where the look hook is not placed, and for
/// the title's weapon wheel.
#[derive(Default)]
struct Stick {
    velocity: [f32; 2],
    stick: [f32; 2],
    last: Option<Instant>,
    last_motion: Option<Instant>,
    /// The weapon wheel's pointer, -1 to 1 each way.
    wheel: Option<[f32; 2]>,
}

impl Stick {
    /// Mouse motion as a stick pushed by its speed.
    fn update_look(&mut self, delta: [i32; 2], now: Instant, elapsed: Duration, sensitivity: f32) {
        if delta != [0, 0] {
            self.last_motion = Some(now);
        }
        if self.last_motion.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(40)) {
            self.velocity = [0.0; 2];
            self.stick = [0.0; 2];
            return;
        }
        let seconds = elapsed.as_secs_f32().max(0.001);
        let weight = 1.0 - (-seconds / 0.020).exp();
        // Filter velocity before limiting it: clamping bursts first loses motion at low frame rates.
        for (v, d) in self.velocity.iter_mut().zip([delta[0] as f32, -(delta[1] as f32)]) {
            let target = d * sensitivity * 0.008 / seconds;
            *v += weight * (target - *v);
        }
        let length = self.velocity[0].hypot(self.velocity[1]);
        if length <= 0.001 {
            self.stick = [0.0; 2];
        } else {
            // Small movements past the title's dead zone, keeping their direction.
            let gain = (0.24 + 0.76 * length.min(1.0)) / length;
            self.stick = self.velocity.map(|v| v * gain);
        }
    }

    /// Mouse motion as a pointer on the weapon wheel: the stick held at
    /// full push toward it once it is past the middle.
    fn update_wheel(&mut self, delta: [i32; 2]) -> [f32; 2] {
        const COUNTS_ACROSS: f32 = 300.0;
        const DEAD_ZONE: f32 = 0.28;
        let w = self.wheel.get_or_insert([0.0; 2]);
        w[0] += delta[0] as f32 / COUNTS_ACROSS;
        w[1] -= delta[1] as f32 / COUNTS_ACROSS;
        let length = w[0].hypot(w[1]);
        if length > 1.0 {
            w[0] /= length;
            w[1] /= length;
        }
        if length < DEAD_ZONE { [0.0; 2] } else { w.map(|v| v / length.min(1.0)) }
    }
}

fn stick() -> MutexGuard<'static, Stick> {
    static STICK: OnceLock<Mutex<Stick>> = OnceLock::new();
    STICK.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a held key `held` is the key a binding names (`bound`): the same
/// key, or the left or right one of a binding to plain Shift, Ctrl or Alt
/// (the keyboard is read by its left and right keys only).
fn same_key(bound: u8, held: u8) -> bool {
    bound == held || matches!((bound, held), (0x10, 0xA0 | 0xA1) | (0x11, 0xA2 | 0xA3) | (0x12, 0xA4 | 0xA5))
}

/// The stand-in pad of mouse and keyboard for this poll, `keys` the keys
/// held (none without the focus); `None` while mouse and keyboard is off or
/// `bindings.ini` has never read (the keyboard's own table then).
pub(super) fn pad(keys: &[KeyState]) -> Option<PadState> {
    if !on() {
        hold_for_pad();
        return None;
    }
    let b = config()?;
    let hwnd = window();
    // SAFETY: plain queries.
    let focused = !hwnd.is_null() && unsafe { wm::GetForegroundWindow() } == hwnd;
    let menu = MENU_TAKES.load(Relaxed) || darner_gpu::pipeline::holding_input();
    let title_menu = mousehook::is_menu_or_paused();
    if !focused || menu {
        release();
        *stick() = Stick::default();
        *wheel() = Wheel::default();
        return Some(PadState::default());
    }
    if title_menu || !ARMED.load(Relaxed) {
        release();
    } else {
        capture(hwnd);
    }
    f8_auto_centre(keys);

    static START: OnceLock<Instant> = OnceLock::new();
    let now = Instant::now();
    let ms = now.duration_since(*START.get_or_init(|| now)).as_millis() as u64;
    let wheel_key = wheel().poll(ms);
    // The letters counted by their place, in the window's layout.
    let layout = {
        // SAFETY: plain queries.
        let thread = unsafe { wm::GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) };
        unsafe { GetKeyboardLayout(thread) }
    };
    let latched = LATCHED.load(Relaxed);
    let swallow_left = SWALLOW_LEFT.load(Relaxed);
    let held = |vk: u8| match vk {
        WHEEL_UP | WHEEL_DOWN => wheel_key == Some(vk),
        1 if swallow_left => false,
        // SAFETY: a plain query.
        1..=6 => latched & (1 << vk) != 0 || unsafe { GetAsyncKeyState(i32::from(vk)) } < 0,
        _ => {
            let vk = darner_game::pad::letter_in_layout(vk, |scan| {
                // SAFETY: a plain query.
                unsafe { MapVirtualKeyExW(scan, MAPVK_VSC_TO_VK, layout) }
            });
            keys.iter().any(|k| same_key(vk, k.virtual_key))
        }
    };
    let axis = |i: usize| -> f32 { if b.axes[i].iter().any(|&vk| held(vk)) { 1.0 } else { 0.0 } };
    let mut buttons = b.buttons.iter().filter(|(vk, _)| held(*vk)).fold(0, |all, (_, bit)| all | bit);
    // In the title's menus an unbound wheel moves the d-pad.
    if title_menu && !b.binds_wheel() {
        match wheel_key {
            Some(WHEEL_UP) => buttons |= UP,
            Some(WHEEL_DOWN) => buttons |= DOWN,
            _ => {}
        }
    }
    let (lt, rt, left_x, up, down) = (axis(0), axis(1), axis(3) - axis(2), axis(5), axis(4));
    let driving = !title_menu && mousehook::vehicle_seat() == VehicleSeat::Driver;
    let (left_trigger, right_trigger, left_y) = if driving { (lt.max(down), rt.max(up), 0.0) } else { (lt, rt, up - down) };
    let (keys_x, keys_y) = (axis(7) - axis(6), axis(9) - axis(8));

    // The mouse: the look hook takes its motion while it is placed and the
    // camera reads it; otherwise, and on the weapon wheel, the right stick.
    let mut s = stick();
    let elapsed = s.last.map_or(Duration::from_millis(8), |last| now.duration_since(last));
    s.last = Some(now);
    let radial = mousehook::is_radial_wheel_active();
    let (mouse_x, mouse_y) = if !captured() {
        *s = Stick { last: Some(now), ..Stick::default() };
        (0.0, 0.0)
    } else if radial {
        let (dx, dy) = take_motion();
        let [x, y] = s.update_wheel([dx, dy]);
        (x, y)
    } else if mousehook::aim_live() {
        s.wheel = None;
        s.stick = [0.0; 2];
        (0.0, 0.0)
    } else {
        s.wheel = None;
        let (dx, dy) = take_motion();
        let dy = if invert_y() { -dy } else { dy };
        s.update_look([dx, dy], now, elapsed, b.sensitivity);
        (s.stick[0], s.stick[1])
    };
    let look = |keys: f32, mouse: f32| if keys != 0.0 { keys } else { mouse };
    Some(PadState {
        buttons,
        left_trigger,
        right_trigger,
        left_x,
        left_y,
        right_x: look(keys_x, mouse_x),
        right_y: look(keys_y, mouse_y),
    })
}

/// F8: the vehicle camera's auto-centre on or off for this run.
fn f8_auto_centre(keys: &[KeyState]) {
    const F8: u8 = 0x77;
    static HELD: AtomicBool = AtomicBool::new(false);
    let held = keys.iter().any(|k| k.virtual_key == F8);
    if HELD.swap(held, Relaxed) != held && held {
        let bypassed = !auto_centre_bypassed();
        AUTO_CENTRE.store(u8::from(!bypassed), Relaxed);
        tracing::info!(auto_centre = !bypassed, "mouse and keyboard: vehicle camera auto-centre switched (F8)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_bindings_read() {
        let b = parse(DEFAULT_BINDINGS).unwrap();
        assert_eq!(b.axes[1], [1], "RT = Mouse1");
        assert_eq!(b.axes[0], [2], "LT = Mouse2");
        assert!(b.buttons.contains(&(b'F', Y)));
        assert!(!b.binds_wheel());
        assert!(parse("RT=NotAKey").is_err());
    }

    #[test]
    fn prompts_name_the_bound_keys() {
        let b = parse("A = Shift, Enter\nRT = Mouse1\nMoveUp = W").unwrap();
        let keys = bound_controls(&b);
        let of = |control| keys.iter().find(|(c, _)| *c == control).map(|(_, k)| k.clone());
        assert_eq!(of(PadControl::A), Some(vec![16, 13]));
        assert_eq!(of(PadControl::RightTrigger), Some(vec![1]));
        assert_eq!(of(PadControl::LeftStickUp), Some(vec![b'W']));
        assert_eq!(of(PadControl::B), Some(vec![]));
        assert_eq!(of(PadControl::RightStickUp), None, "the mouse");
    }

    #[test]
    fn wheel_notch_is_one_pulse_then_gap() {
        let mut w = Wheel::default();
        w.scroll(120);
        assert_eq!(w.poll(1000), Some(WHEEL_UP));
        assert_eq!(w.poll(1069), Some(WHEEL_UP));
        assert_eq!(w.poll(1070), None);
        w.scroll(-240);
        assert_eq!(w.poll(1080), None);
        assert_eq!(w.poll(1110), Some(WHEEL_DOWN));
        assert_eq!(w.poll(1180), None);
        assert_eq!(w.poll(1220), Some(WHEEL_DOWN));
    }

    #[test]
    fn continuous_motion_and_release() {
        let mut m = Stick::default();
        let start = Instant::now();
        let dt = Duration::from_millis(8);
        m.update_look([1, 0], start, dt, 0.135);
        assert!(m.stick[0] > 0.24);
        for i in 1..12 {
            m.update_look([20, -20], start + dt * i, dt, 0.135);
        }
        assert!((m.stick[0] - m.stick[1]).abs() < 0.001);
        m.update_look([0, 0], start + dt * 17, dt, 0.135);
        assert_eq!(m.stick, [0.0; 2]);
    }

    #[test]
    fn the_wheel_pointer_holds_its_direction() {
        let mut m = Stick::default();
        assert_eq!(m.update_wheel([30, 0]), [0.0; 2], "inside the dead zone");
        let [x, y] = m.update_wheel([300, 0]);
        assert!((x - 1.0).abs() < 1e-4 && y.abs() < 1e-4);
        let [x, y] = m.update_wheel([0, 0]);
        assert!((x - 1.0).abs() < 1e-4 && y.abs() < 1e-4, "held without motion");
    }

    #[test]
    fn plain_modifiers_match_either_side() {
        assert!(same_key(0x10, 0xA1));
        assert!(same_key(0x11, 0xA2));
        assert!(!same_key(0x10, 0xA2));
    }
}
