//! The mouse's 1:1 aim, the vehicle camera's auto-centre, and what mouse and
//! keyboard reads of the title's state (`modules::gameinput::mnk`). Ported
//! from Darner's `darner-hle/src/mousehook.rs` (the same build; its offsets
//! are `darner_game::input`'s).
//!
//! The aim: `look_pull` fills the look block both of the title's player
//! cameras read (`+0` heading and `+4` pitch, radians, from the pad). On its
//! return the mouse's motion since the last frame, times the sensitivity and
//! the block's own zoom scale (`+0x30`, `+0x34`), is added to them, so the
//! camera turns by exactly the motion, at any frame rate and with no stick
//! acceleration. The motion is counted only while mouse and keyboard holds
//! the mouse; on the title's weapon wheel it moves the right stick instead.
//!
//! The auto-centre: the vehicle camera calls `camFollowAutoCenter::Update`;
//! with the auto-centre off (the default with mouse and keyboard, F8 and
//! the settings menu switch it) its output and springs are set back to the
//! camera's current heading and pitch after each call in a vehicle, so the
//! camera stays where the mouse left it.
//!
//! Both are entered through one thunk of ours (`darner_mnk_thunk`), which
//! keeps the call's return address aside, runs the title's function with
//! its arguments untouched and then calls ours with the first argument, as
//! `darner_loader::call_after` does; `look_pull` is reached through a detour
//! of its first instructions, the auto-centre through its one call.
//!
//! Not ported: Darner's map drag and zoom, its mouse hover in menus and
//! its map detection (their hooks of the title's UI); the map counts as a
//! menu where the title raises a pause for it.

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use darner_game::input::{InputGlobals, InputHooks};

use crate::modules::gameinput::mnk;

/// The image's base once a known build's hooks were placed (or, without
/// the aim hook, its globals are read only).
static BASE: AtomicUsize = AtomicUsize::new(0);
static GLOBALS: Mutex<Option<InputGlobals>> = Mutex::new(None);
static AIM_PLACED: AtomicBool = AtomicBool::new(false);
static AUTO_CENTRE_PLACED: AtomicBool = AtomicBool::new(false);
/// When the camera last read its look block, in microseconds of `now_us`.
static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
static LAST_SEAT: AtomicU8 = AtomicU8::new(0);

const ENTITY_TYPE_VEHICLE: u8 = 2;
const ENTITY_TYPE_PED: u8 = 3;
const INVALID_HANDLE_IDX: u32 = 0x0001_ffff;
/// `CVehicleModelInfo`: `+0x99 & 7 == 5` a vehicle's model, `+0x1dc` its
/// type (1 plane, 5 helicopter, 6 blimp are aircraft).
const MODEL_TYPE_MASK: u8 = 0x07;
const MODEL_TYPE_VEHICLE: u8 = 5;
const VEH_MODEL_TYPE_OFF: u64 = 0x1dc;
const VEH_TYPE_AIRCRAFT_MASK: u32 = 0x62;
/// Ped components: a seated vehicle (`+0xdb2 & 1`, `+0xda0`), and the
/// vehicle state (`+0x10 & 0x20`, `+0x898`).
const PED_COMP_VEH_ALT: usize = 0x46;
const PED_COMP_VEHICLE: usize = 0x47;
const PED_IN_VEHICLE_BIT: u32 = 0x20;
/// The component registry's stride per entity type, and where in an entry
/// the seat component's slot is.
const GLOBAL_COMP_REG_STRIDE: usize = 0x238;
const VEH_SEAT_COMP_SLOT_OFF: usize = 0x77;
/// HUD component hashes: the weapon / equipment / radio wheel, the pause
/// menu, the shop menu.
const HUD_QUICK_SELECT: u32 = 0x2c79_0e9c;
const HUD_PAUSE_MENU: u32 = 0x01c4_6ad2;
const HUD_SHOP_MENU: u32 = 0x4ce0_2008;

/// The player's seat in a vehicle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VehicleSeat {
    #[default]
    None,
    Driver,
    AircraftPilot,
    Passenger,
}

fn now_us() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

fn base_and_globals() -> Option<(usize, InputGlobals)> {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    let g = *GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
    g.map(|g| (base, g))
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

fn ptr_ok_u16(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 1) == 0
}

/// Whether the aim hook is placed.
pub fn aim_placed() -> bool {
    AIM_PLACED.load(Ordering::Relaxed)
}

/// Whether the auto-centre hook is placed.
pub fn auto_centre_placed() -> bool {
    AUTO_CENTRE_PLACED.load(Ordering::Relaxed)
}

/// Whether the camera reads the look block now (within the last quarter
/// second): the aim hook then takes the mouse's motion.
pub fn aim_live() -> bool {
    let last = LAST_LOOK_US.load(Ordering::Relaxed);
    aim_placed() && last != 0 && now_us().saturating_sub(last) < 250_000
}

// ---------------------------------------------------------------------------
// The thunk.

/// What runs before a hooked call (its first two arguments; `None`: nothing
/// after it) and after it (its first argument and what `before` gave).
type Before = fn(usize, usize) -> Option<[u64; 3]>;
type After = fn(usize, [u64; 3]);

#[derive(Clone, Copy)]
struct Site {
    /// What the thunk jumps to: the title's function, or the detour's copy
    /// of its first instructions.
    callee: usize,
    before: Option<Before>,
    after: After,
}

static SITES: Mutex<Vec<Site>> = Mutex::new(Vec::new());

thread_local! {
    /// The calls under way on this thread: site, return address, the first
    /// argument, what `before` gave.
    static UNDER_WAY: RefCell<Vec<(usize, usize, usize, Option<[u64; 3]>)>> = const { RefCell::new(Vec::new()) };
}

extern "C" fn enter(site: usize, back: usize, first: usize, second: usize) -> usize {
    let s = SITES.lock().unwrap_or_else(|e| e.into_inner())[site];
    let ctx = match s.before {
        Some(before) => std::panic::catch_unwind(|| before(first, second)).ok().flatten(),
        None => Some([0; 3]),
    };
    UNDER_WAY.with_borrow_mut(|calls| calls.push((site, back, first, ctx)));
    s.callee
}

extern "C" fn leave() -> usize {
    let Some((site, back, first, ctx)) = UNDER_WAY.with_borrow_mut(|calls| calls.pop()) else {
        // No return address to go back to: nothing else is safe.
        std::process::abort();
    };
    if let Some(ctx) = ctx {
        let after = SITES.lock().unwrap_or_else(|e| e.into_inner())[site].after;
        let _ = std::panic::catch_unwind(|| after(first, ctx));
    }
    back
}

unsafe extern "C" {
    fn darner_mnk_thunk();
}

// As `darner_loader`'s `darner_after_thunk`, with the second argument (rdx)
// given to `enter` too. Entered from a stub with the site in r11 and the
// return address on top of the stack.
std::arch::global_asm!(
    "
    .globl darner_mnk_thunk
    .def darner_mnk_thunk; .scl 2; .type 32; .endef
darner_mnk_thunk:
    push rcx
    push rdx
    push r8
    push r9
    sub rsp, 0x68
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    mov [rsp + 0x60], r10
    mov r9, rdx
    mov r8, rcx
    mov rdx, [rsp + 0x88]
    mov rcx, r11
    call {enter}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    mov r10, [rsp + 0x60]
    add rsp, 0x68
    pop r9
    pop r8
    pop rdx
    pop rcx
    lea r11, [rip + 2f]
    mov [rsp], r11
    jmp rax
2:
    sub rsp, 0x40
    mov [rsp + 0x20], rax
    movups [rsp + 0x28], xmm0
    call {leave}
    mov r11, rax
    mov rax, [rsp + 0x20]
    movups xmm0, [rsp + 0x28]
    add rsp, 0x40
    jmp r11
    ",
    enter = sym enter,
    leave = sym leave,
);

/// A new site, and the stub that enters the thunk for it: `mov r11, site;
/// mov rax, thunk; jmp rax`, in a page of its own.
fn stub(site: Site) -> Option<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect};
    const STUB: usize = 24;
    let index = {
        let mut sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
        sites.push(site);
        sites.len() - 1
    };
    let mut code = [0xCCu8; STUB];
    code[..2].copy_from_slice(&[0x49, 0xBB]);
    code[2..10].copy_from_slice(&(index as u64).to_le_bytes());
    code[10..12].copy_from_slice(&[0x48, 0xB8]);
    code[12..20].copy_from_slice(&(darner_mnk_thunk as *const () as u64).to_le_bytes());
    code[20..22].copy_from_slice(&[0xFF, 0xE0]);
    // SAFETY: a fresh allocation of ours, written and then made executable.
    unsafe {
        let at = VirtualAlloc(std::ptr::null(), STUB, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
        if at == 0 {
            return None;
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, STUB);
        let mut was = 0u32;
        VirtualProtect(at as *const _, STUB, PAGE_EXECUTE_READ, &mut was);
        Some((index, at))
    }
}

fn set_callee(index: usize, callee: usize) {
    SITES.lock().unwrap_or_else(|e| e.into_inner())[index].callee = callee;
}

// ---------------------------------------------------------------------------
// The aim.

/// The motion given to the last look block and when: a second camera that
/// reads another block within 1.5 ms (the two blend) gets the same motion.
static BLEND: Mutex<(usize, u64, i32, i32)> = Mutex::new((0, 0, 0, 0));

fn motion_for_block(block: usize, now: u64) -> (i32, i32) {
    let mut latch = BLEND.lock().unwrap_or_else(|e| e.into_inner());
    let (last_block, last_us, last_dx, last_dy) = *latch;
    if last_block != 0 && block != last_block && now.saturating_sub(last_us) < 1_500 {
        return (last_dx, last_dy);
    }
    let (dx, dy) = mnk::take_motion();
    *latch = (block, now, dx, dy);
    (dx, dy)
}

/// After `look_pull(block)`: the mouse's motion added to the heading and the
/// pitch it wrote.
fn look_returned(block: usize, _: [u64; 3]) {
    if !ptr_ok(block as u64) {
        return;
    }
    let now = now_us();
    LAST_LOOK_US.store(now, Ordering::Relaxed);
    if !mnk::on() || !mnk::captured() || is_radial_wheel_active() {
        return;
    }
    let (dx, dy) = motion_for_block(block, now);
    if dx == 0 && dy == 0 {
        return;
    }
    let Some((base, g)) = base_and_globals() else {
        return;
    };
    let sens = mnk::sensitivity();
    // SAFETY: `block` is the live look block the title's function has just
    // filled (`+0x00..+0x98`); the clock lies in the image's data.
    unsafe {
        let b = block as *mut u8;
        let zoom = |at: usize| {
            let v = b.add(at).cast::<f32>().read_unaligned();
            if v.is_finite() && (0.02..=2.0).contains(&v) { v } else { 1.0 }
        };
        let (sx, sy) = (zoom(0x30), zoom(0x34));
        // Mouse right turns right (heading down), mouse up looks up (pitch up).
        let dh = -(dx as f32) * sens * sx;
        let dp = if mnk::invert_y() { dy as f32 } else { -(dy as f32) } * sens * sy;
        let heading = b.cast::<f32>();
        let pitch = b.add(0x04).cast::<f32>();
        let (h, p) = (heading.read_unaligned(), pitch.read_unaligned());
        heading.write_unaligned(if h.is_finite() { h + dh } else { dh });
        pitch.write_unaligned(if p.is_finite() { p + dp } else { dp });
        // The block's "look input given" marks: its weight, the time, the flag.
        let now_ms = ((base + g.engine_time_ms) as *const u32).read_unaligned();
        b.add(0x8c).cast::<f32>().write_unaligned(1.0);
        b.add(0x90).cast::<u32>().write_unaligned(now_ms);
        b.add(0x94).write(1);
    }
}

// ---------------------------------------------------------------------------
// The auto-centre.

/// Before `camFollowAutoCenter::Update(this, flag)`: in a vehicle, with the
/// auto-centre off and `flag` 0, the camera's heading and pitch now.
fn auto_centre_before(ac: usize, flag: usize) -> Option<[u64; 3]> {
    if !mnk::auto_centre_bypassed() || flag & 0xff != 0 || vehicle_seat() == VehicleSeat::None {
        return None;
    }
    let ac = ac as u64;
    if !ptr_ok(ac) {
        return None;
    }
    // SAFETY: `+0xd8` and `+0xe0` of a live auto-centre hold pointers to
    // the camera's heading and pitch.
    let (h, p) = unsafe {
        let h = ((ac + 0xd8) as *const u64).read_unaligned();
        let p = ((ac + 0xe0) as *const u64).read_unaligned();
        if !ptr_ok(h) || !ptr_ok(p) {
            return None;
        }
        ((h as *const f32).read_unaligned(), (p as *const f32).read_unaligned())
    };
    (h.is_finite() && p.is_finite()).then_some([ac, u64::from(h.to_bits()), u64::from(p.to_bits())])
}

/// Sets a damped spring to rest at `val` (`camDampedSpring::Reset`).
///
/// # Safety
/// `spring` is a live 0x1c-byte spring.
unsafe fn reset_spring(spring: *mut u8, val: f32) {
    // SAFETY: per the caller.
    unsafe {
        spring.cast::<f32>().write_unaligned(val);
        spring.add(0x04).cast::<f32>().write_unaligned(0.0);
        spring.add(0x10).cast::<f32>().write_unaligned(val);
        spring.add(0x18).cast::<f32>().write_unaligned(1.0);
    }
}

/// After the update: its output and springs back at the heading and pitch
/// read before it.
fn auto_centre_after(_: usize, ctx: [u64; 3]) {
    let [ac, h, p] = ctx;
    let (h, p) = (f32::from_bits(h as u32), f32::from_bits(p as u32));
    if !ptr_ok(ac) {
        return;
    }
    let out = [h, p, 0.0f32, 0.0f32];
    // SAFETY: `ac` is the live auto-centre `auto_centre_before` read, of the
    // layout of `camFollowAutoCenter::Update` and `::Reset`.
    unsafe {
        let out_ptr = ((ac + 0xe8) as *const u64).read_unaligned();
        if ptr_ok(out_ptr) {
            (out_ptr as *mut [f32; 4]).write_unaligned(out);
        }
        let a = ac as *mut u8;
        a.add(0xf0).cast::<[f32; 4]>().write_unaligned(out);
        reset_spring(a.add(0x48), 0.0);
        reset_spring(a.add(0x64), 0.0);
        reset_spring(a.add(0x80), h);
        reset_spring(a.add(0x9c), p);
        a.add(0x178).cast::<f32>().write_unaligned(0.0);
    }
}

// ---------------------------------------------------------------------------
// The title's state.

/// Whether the HUD component `hash` is up, in the HUD manager's sorted
/// table at `entries` of `count`.
///
/// # Safety
/// `entries` points into a `count`-entry table of the HUD manager.
unsafe fn hud_comp_visible(base: usize, g: &InputGlobals, entries: u64, count: usize, hash: u32) -> bool {
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = entries + (mid * 16) as u64;
        // SAFETY: inside the table, per the caller.
        let entry_hash = unsafe { (entry as *const u32).read_unaligned() };
        match entry_hash.cmp(&hash) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                // SAFETY: the entry's component, checked to be a standard
                // one by its state function before its fields are read.
                unsafe {
                    let comp = ((entry + 8) as *const u64).read_unaligned();
                    if !ptr_ok(comp) {
                        return false;
                    }
                    let vtbl = (comp as *const u64).read_unaligned();
                    if !ptr_ok(vtbl) || ((vtbl + 0x28) as *const u64).read_unaligned() != (base + g.hud_standard_state_fn) as u64 {
                        return false;
                    }
                    // Up: state 2, not suppressed, shown.
                    if ((comp + 0x3a) as *const u8).read() != 2 || ((comp + 0x38) as *const u16).read_unaligned() != 0 {
                        return false;
                    }
                    let vis = ((comp + 0x34) as *const u32).read_unaligned();
                    return (vis & 2) != 0 || (vis & 1) == 0;
                }
            }
        }
    }
    false
}

/// The HUD manager's table, if it reads.
///
/// # Safety
/// `base` is the known build's image.
unsafe fn hud_table(base: usize, g: &InputGlobals) -> Option<(u64, usize)> {
    // SAFETY: a global of the image's data, then the manager's fields.
    unsafe {
        let mgr = ((base + g.ui_hud_manager) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return None;
        }
        let entries = ((mgr + 0x20) as *const u64).read_unaligned();
        let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
        ((1..=4096).contains(&count) && ptr_ok(entries)).then_some((entries, count))
    }
}

/// Whether the title's weapon / equipment / radio wheel is up (and no menu).
pub fn is_radial_wheel_active() -> bool {
    let Some((base, g)) = base_and_globals() else {
        return false;
    };
    // SAFETY: globals of the known build's image.
    unsafe {
        let byte = |at: usize| *((base + at) as *const u8);
        if byte(g.ui_frontend_active) != 0
            || byte(g.user_pause) != 0
            || byte(g.menu_pause) != 0
            || byte(g.sys_pause) != 0
            || ((base + g.local_player) as *const u64).read_unaligned() == 0
        {
            return false;
        }
        let Some((entries, count)) = hud_table(base, &g) else {
            return false;
        };
        !hud_comp_visible(base, &g, entries, count, HUD_PAUSE_MENU)
            && !hud_comp_visible(base, &g, entries, count, HUD_SHOP_MENU)
            && hud_comp_visible(base, &g, entries, count, HUD_QUICK_SELECT)
    }
}

/// Whether the title is in a menu, paused, on a modal screen or not yet in
/// the world (no local player); false for an unknown build.
pub fn is_menu_or_paused() -> bool {
    menu_or_paused_cause().is_some()
}

/// The first of the checks of [`is_menu_or_paused`] that holds.
pub fn menu_or_paused_cause() -> Option<&'static str> {
    let (base, g) = base_and_globals()?;
    // SAFETY: globals of the known build's image, then the managers' fields.
    unsafe {
        let byte = |at: usize| *((base + at) as *const u8);
        if byte(g.ui_frontend_active) != 0 {
            return Some("frontend");
        }
        if byte(g.user_pause) != 0 {
            return Some("user_pause");
        }
        if byte(g.menu_pause) != 0 {
            return Some("menu_pause");
        }
        if byte(g.sys_pause) != 0 {
            return Some("sys_pause");
        }
        if ((base + g.local_player) as *const u64).read_unaligned() == 0 {
            return Some("no_local_player");
        }
        if let Some((entries, count)) = hud_table(base, &g) {
            if hud_comp_visible(base, &g, entries, count, HUD_PAUSE_MENU) {
                return Some("hud_pause_menu");
            }
            if hud_comp_visible(base, &g, entries, count, HUD_SHOP_MENU) {
                return Some("hud_shop_menu");
            }
            if hud_comp_visible(base, &g, entries, count, HUD_QUICK_SELECT) {
                return None;
            }
        }
        if ((base + g.extra_pause) as *const u32).read_unaligned() != 0 {
            return Some("extra_pause");
        }
        let modal = ((base + g.ui_modal_manager) as *const u64).read_unaligned();
        if ptr_ok(modal) && ((modal + 0x14) as *const u32).read_unaligned() != 0 {
            return Some("modal");
        }
    }
    None
}

/// An entity's component from a `(stride, map, pools)` table.
///
/// # Safety
/// `map` and `pools` are the title's tables of that stride.
unsafe fn ecs_slot_ptr(ent_idx: usize, stride: usize, map: u64, pools: u64, comp_id: usize) -> Option<u64> {
    if ent_idx == INVALID_HANDLE_IDX as usize
        || !(1..=512).contains(&stride)
        || comp_id >= stride
        || !ptr_ok_u16(map)
        || !ptr_ok(pools)
    {
        return None;
    }
    // SAFETY: per the caller; `comp_id < stride`.
    unsafe {
        let slot = (map as *const u16).add(ent_idx * stride + comp_id).read_unaligned();
        if slot == 0xffff {
            return None;
        }
        let pool_base = ((pools + (comp_id * 16) as u64) as *const u64).read_unaligned();
        let elem_size = ((pools + (comp_id * 16 + 8) as u64) as *const u64).read_unaligned();
        if !ptr_ok(pool_base) || !(1..=0x4_0000).contains(&elem_size) {
            return None;
        }
        let comp = pool_base.checked_add(u64::from(slot).checked_mul(elem_size)?)?;
        ptr_ok(comp).then_some(comp)
    }
}

/// A ped's component `comp_id`.
///
/// # Safety
/// `base` is the known build's image.
unsafe fn ped_ecs_comp(base: usize, g: &InputGlobals, ped_handle: u32, comp_id: usize) -> Option<u64> {
    if (ped_handle & 0x003e_0000) != 0x0006_0000 {
        return None;
    }
    let ent_idx = (ped_handle & INVALID_HANDLE_IDX) as usize;
    // SAFETY: globals of the image's data.
    unsafe {
        let stride = ((base + g.ped_component_stride) as *const u32).read_unaligned() as usize;
        let map = ((base + g.ped_component_map) as *const u64).read_unaligned();
        let pools = ((base + g.ped_component_pools) as *const u64).read_unaligned();
        ecs_slot_ptr(ent_idx, stride, map, pools, comp_id)
    }
}

/// The ped a pool reference names.
///
/// # Safety
/// `base` is the known build's image.
unsafe fn ped_from_pool_ref(base: usize, g: &InputGlobals, ped_ref: u32) -> Option<u64> {
    let idx = ped_ref & INVALID_HANDLE_IDX;
    if idx == INVALID_HANDLE_IDX {
        return None;
    }
    // SAFETY: the ped pool, its fields checked before they are followed.
    unsafe {
        let mut pool = ((base + g.ped_pool) as *const u64).read_unaligned();
        if !ptr_ok(pool) {
            pool = ((base + g.entity_pool_ped) as *const u64).read_unaligned();
        }
        if !ptr_ok(pool) {
            return None;
        }
        let storage = (pool as *const u64).read_unaligned();
        let elem_size = u64::from(((pool + 0x08) as *const u32).read_unaligned());
        let flags_ptr = ((pool + 0x28) as *const u64).read_unaligned();
        let occ_mask = ((pool + 0x30) as *const u32).read_unaligned();
        if !ptr_ok(storage) || !ptr_ok(flags_ptr) || occ_mask == 0 || !(1..=0x4_0000).contains(&elem_size) {
            return None;
        }
        let flag = ((flags_ptr + u64::from(idx) * 4) as *const u32).read_unaligned();
        if (flag & occ_mask) != occ_mask || (flag & 0x07fe_0000) != (ped_ref & 0xfffe_0000) {
            return None;
        }
        let ped = storage.checked_add(u64::from(idx).checked_mul(elem_size)?)?;
        (ptr_ok(ped) && ((ped + 0x30) as *const u8).read() == ENTITY_TYPE_PED).then_some(ped)
    }
}

/// The vehicle the player's ped is in.
///
/// # Safety
/// `base` is the known build's image, `player` its local player.
unsafe fn vehicle_ped_is_in(base: usize, g: &InputGlobals, player: u64, ped_handle: u32) -> Option<u64> {
    // SAFETY: the ped's type checked, then its components.
    unsafe {
        if ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return None;
        }
        if let Some(c) = ped_ecs_comp(base, g, ped_handle, PED_COMP_VEHICLE) {
            let flags = ((c + 0x10) as *const u32).read_unaligned();
            let veh = ((c + 0x898) as *const u64).read_unaligned();
            if flags & PED_IN_VEHICLE_BIT != 0 && ptr_ok(veh) && ((veh + 0x30) as *const u8).read() == ENTITY_TYPE_VEHICLE {
                return Some(veh);
            }
        }
        if let Some(c) = ped_ecs_comp(base, g, ped_handle, PED_COMP_VEH_ALT)
            && ((c + 0xdb2) as *const u8).read() & 1 != 0
        {
            let veh = ((c + 0xda0) as *const u64).read_unaligned();
            if ptr_ok(veh) && ((veh + 0x30) as *const u8).read() == ENTITY_TYPE_VEHICLE {
                return Some(veh);
            }
        }
        None
    }
}

/// Whether the player drives `veh`.
///
/// # Safety
/// `base` is the known build's image, `veh` a vehicle.
unsafe fn drives(base: usize, g: &InputGlobals, veh: u64, player: u64) -> bool {
    // SAFETY: the vehicle's handle, its seat component through the
    // registry, the driver seat's ped reference.
    unsafe {
        let handle = ((veh + 0x9c) as *const u32).read_unaligned();
        if (handle & 0x003e_0000) != 0x0004_0000 {
            return false;
        }
        let ent_idx = (handle & INVALID_HANDLE_IDX) as usize;
        let type_idx = ((handle >> 17) & 0x1f) as usize;
        let reg = base + g.component_registry + type_idx * GLOBAL_COMP_REG_STRIDE;
        let stride = ((reg + 0x14) as *const u32).read_unaligned() as usize;
        let comp_slot = *((reg + VEH_SEAT_COMP_SLOT_OFF) as *const u8) as usize;
        if comp_slot == 0xff {
            return false;
        }
        let map = ((reg + 0x20) as *const u64).read_unaligned();
        let pools = ((reg + 0x30) as *const u64).read_unaligned();
        let Some(seat_comp) = ecs_slot_ptr(ent_idx, stride, map, pools, comp_slot) else {
            return false;
        };
        let seats = seat_comp + 0x40;
        let driver_seat = *(seats as *const u8) as u64;
        if driver_seat > 0x0f {
            return false;
        }
        let ped_ref = ((seats + 0x44 + driver_seat * 4) as *const u32).read_unaligned();
        ped_from_pool_ref(base, g, ped_ref) == Some(player)
    }
}

/// Whether `veh` flies (plane, helicopter, blimp).
///
/// # Safety
/// `veh` is a vehicle.
unsafe fn is_aircraft(veh: u64) -> bool {
    let veh = veh & !0x0f;
    // SAFETY: the vehicle's model info, checked to be a vehicle's.
    unsafe {
        let model = ((veh + 0x20) as *const u64).read_unaligned();
        if !ptr_ok(model) || (((model + 0x99) as *const u8).read() & MODEL_TYPE_MASK) != MODEL_TYPE_VEHICLE {
            return false;
        }
        let kind = ((model + VEH_MODEL_TYPE_OFF) as *const u32).read_unaligned();
        kind <= 6 && (VEH_TYPE_AIRCRAFT_MASK >> kind) & 1 != 0
    }
}

/// The local player's seat in a vehicle, read from the title's memory;
/// `None` in menus, outside a vehicle or for an unknown build.
pub fn vehicle_seat() -> VehicleSeat {
    let seat = match base_and_globals() {
        Some((base, g)) if !is_menu_or_paused() => {
            // SAFETY: the known build's globals; every pointer followed is checked.
            unsafe {
                let player = ((base + g.local_player) as *const u64).read_unaligned();
                if !ptr_ok(player) {
                    VehicleSeat::None
                } else {
                    let handle = ((player + 0x9c) as *const u32).read_unaligned();
                    match vehicle_ped_is_in(base, &g, player, handle) {
                        None => VehicleSeat::None,
                        Some(veh) if drives(base, &g, veh, player) => {
                            if is_aircraft(veh) { VehicleSeat::AircraftPilot } else { VehicleSeat::Driver }
                        }
                        Some(_) => VehicleSeat::Passenger,
                    }
                }
            }
        }
        _ => VehicleSeat::None,
    };
    let code = seat as u8;
    if LAST_SEAT.swap(code, Ordering::Relaxed) != code {
        tracing::debug!(?seat, "mouse and keyboard: vehicle seat changed");
    }
    seat
}

// ---------------------------------------------------------------------------

/// Places the aim and auto-centre hooks in the image at `base`, if it is a
/// build we have them for; the title's state is read for that build either
/// way. `DARNER_NATIVE_MOUSE=0` leaves the aim hook out (the mouse then
/// moves the right stick). Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let Some(h) = darner_game::input::hooks(blake3_hex) else {
        tracing::warn!("hook: none for this build (mouse aim, vehicle auto-centre): the mouse moves the right stick");
        return;
    };
    place(h, base);
}

fn place(h: &InputHooks, base: usize) {
    *GLOBALS.lock().unwrap_or_else(|e| e.into_inner()) = Some(h.globals);
    BASE.store(base, Ordering::Release);
    if std::env::var_os("DARNER_NATIVE_MOUSE").is_some_and(|v| v == "0") {
        tracing::info!("mouse and keyboard: the 1:1 aim hook is off (DARNER_NATIVE_MOUSE=0)");
    } else if let Some((index, at)) = stub(Site { callee: 0, before: None, after: look_returned }) {
        static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`; the detour compares the first instructions; no title code
        // runs yet.
        match unsafe { darner_loader::detour(base + h.look_pull, h.look_pull_entry, &[], at, &ORIGINAL) } {
            Ok(()) => {
                set_callee(index, ORIGINAL.load(Ordering::Acquire));
                AIM_PLACED.store(true, Ordering::Relaxed);
                tracing::debug!("hook: look_pull at title+{:#x} (mouse aim)", h.look_pull);
            }
            Err(e) => tracing::warn!("hook: look_pull at title+{:#x} not placed (mouse aim): {e}", h.look_pull),
        }
    }
    let b = h.auto_centre_call_bytes;
    let callee = (base + h.auto_centre_call + 5).wrapping_add_signed(i32::from_le_bytes([b[1], b[2], b[3], b[4]]) as isize);
    if let Some((_, at)) = stub(Site { callee, before: Some(auto_centre_before), after: auto_centre_after }) {
        // SAFETY: as above; `call_site` compares the call's bytes.
        match unsafe { darner_loader::call_site(base + h.auto_centre_call, &h.auto_centre_call_bytes, at) } {
            Ok(()) => {
                AUTO_CENTRE_PLACED.store(true, Ordering::Relaxed);
                tracing::debug!("hook: auto-centre call at title+{:#x} (vehicle camera)", h.auto_centre_call);
            }
            Err(e) => tracing::warn!("hook: auto-centre call at title+{:#x} not placed: {e}", h.auto_centre_call),
        }
    }
}
