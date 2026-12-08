//! Frame twins, check mode (`DARNER_FRAME_TWINS=check`; off by default):
//! what giving some GPU-written title textures a second host copy, chosen
//! by frame parity, would cost and which textures qualify. Counting and log
//! lines only: nothing recorded into any host list changes, nor the order,
//! waits, barriers or states of a submission, nor which host copy any use
//! resolves to.
//!
//! Why: at native 1440p frame N+1's geometry could draw while frame N's
//! lighting still reads, if what N+1 writes is not what N reads. With two
//! copies of a frame-local texture, one per frame parity, the two frames
//! touch different memory (`scarlett-results/overlap-study-20261208/
//! twins-design.md`). Correctness would rest on a mask per texture of the
//! copies that hold its latest content, kept per list in submission order:
//! a list whose copy is stale and whose first use of it is not a whole
//! write gets a carry (a copy from a valid one) in its prelude. Here the
//! mask is simulated with virtual copies keyed (title resource, parity)
//! while one real copy stays in use.
//!
//! - Record time ([`opened`]): each host list guesses its frame's parity,
//!   `(presented + 1) & 1`, when it is reset or opened as a part.
//! - Per list ([`texture`], [`whole`], [`program`]): its title textures'
//!   first use (a whole write, a partial write or a read: the overlap
//!   census's signal, `crate::alias_rt::current_init` and the census's
//!   whole hooks), whether it writes or reads them, the program bound at
//!   the first use, and the texture's identity and kind. The title's
//!   barriers, restorations and slots shown unsampled are no use.
//! - At submission ([`walk`]), on the thread that sends it, the title's
//!   lists in submission order with the submission's true frame
//!   ([`title_frame`]): parity misses, carries by cause and bytes, and per
//!   texture the first use of each of the last [`W`] frames it was used in:
//!   E1 (a whole write first in every one), E2 (a partial write first in
//!   every one, at most [`E2_MOST`] bytes). A carry of an E1 texture is a
//!   break.
//!
//! Textures that cannot be twinned by kind (filled by the title, depth with
//! unordered access and a colour twin, on aliased tiles, sharing a copy,
//! read back by the CPU, present planes, format aliases) are counted by kind
//! and not simulated. Uses from host lists that are not the title's are
//! counted as `outside`; lookups made with no list in hand (present,
//! captures) are not counted.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// What `DARNER_FRAME_TWINS` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Off,
    /// Counting only (`check`; `1` too until the copies are built).
    Check,
}

/// `DARNER_FRAME_TWINS` as given: the mode, and whether `1` asked for
/// copies that are not built yet.
fn parse(value: Option<&str>) -> (Mode, bool) {
    match value.map(str::trim) {
        Some("check") => (Mode::Check, false),
        Some("1") => (Mode::Check, true),
        _ => (Mode::Off, false),
    }
}

/// The mode, read once.
pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("DARNER_FRAME_TWINS").ok();
        let (mode, early) = parse(value.as_deref());
        if early {
            tracing::warn!("DARNER_FRAME_TWINS=1: the second copies are not built yet; running as =check (counting only)");
        }
        if mode == Mode::Check {
            tracing::info!(
                "DARNER_FRAME_TWINS=check: what second host copies by frame parity would cost and which textures qualify (counting only)"
            );
        }
        mode
    })
}

#[inline]
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

/// Frames a texture's first uses are learned over.
const W: usize = 32;
/// The most bytes of an E2 texture (carried every frame).
const E2_MOST: u64 = 4 << 20;
/// The most textures the learner keeps (more are counted, not kept).
const LEARNER_MOST: usize = 4096;
/// Frames unused after which a texture is forgotten.
const FORGET_AFTER: u64 = 600;
/// Break lines logged one by one.
const BREAK_LINES: u64 = 16;
/// Texture lines a listing logs at most.
const LIST_LINES: usize = 120;
/// No list position.
const NONE: u16 = u16::MAX;

/// `DARNER_FRAME_TWINS_MB`: the most memory twins may take (512).
fn budget_bytes() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| std::env::var("DARNER_FRAME_TWINS_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(512)) << 20
}

/// A texture's first use in a list or a frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum First {
    /// A write of every texel: a whole clear or copy.
    Whole,
    /// A write of some texels, or of all of them for all that is known.
    PartialWrite,
    Read,
}

impl First {
    fn name(self) -> &'static str {
        match self {
            First::Whole => "Whole",
            First::PartialWrite => "PartialWrite",
            First::Read => "Read",
        }
    }
}

/// What a texture is to twinning.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    /// GPU-written, plain committed or in a texture heap.
    Twinnable = 0,
    /// The title fills it (no target, depth or unordered access flag).
    Filled = 1,
    /// Depth with unordered access: shaders write a colour twin.
    DepthTwin = 2,
    /// On `crate::alias_rt`'s shared tiles.
    AliasedTiles = 3,
    /// May take another texture's host copy (`DARNER_ALIAS_SHARE`).
    Shared = 4,
    /// Read back by the CPU (`crate::texback`).
    Texback = 5,
    /// A present plane, resolved outside any list.
    Present = 6,
    /// Placed over another texture in another format, copied at bind.
    Alias = 7,
}

const KINDS: usize = 8;
const KIND_NAMES: [&str; KINDS] = ["twinnable", "filled", "depth-twin", "aliased tiles", "shared", "texback", "present", "alias"];

/// What a texture's kind is found from: the title's flags (1 target, 2
/// depth, 4 unordered access) and what the layer made of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Facts {
    pub(crate) flags: u32,
    pub(crate) tiles: bool,
    pub(crate) shared: bool,
    pub(crate) texback: bool,
    pub(crate) present: bool,
    pub(crate) alias: bool,
}

/// The kind a texture of `f` is.
pub(crate) fn kind_of(f: &Facts) -> Kind {
    if f.flags & 7 == 0 {
        Kind::Filled
    } else if f.flags & 6 == 6 {
        Kind::DepthTwin
    } else if f.tiles {
        Kind::AliasedTiles
    } else if f.shared {
        Kind::Shared
    } else if f.texback {
        Kind::Texback
    } else if f.present {
        Kind::Present
    } else if f.alias {
        Kind::Alias
    } else {
        Kind::Twinnable
    }
}

/// What names a texture: its title memory, size and format (DXGI's).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Ident {
    at: u64,
    width: u32,
    height: u32,
    format: u32,
}

/// A title texture's uses in one list.
#[derive(Clone, Copy, Debug)]
struct Use {
    first: First,
    wrote: bool,
    read: bool,
    uses: u32,
    /// The program bound at its first use ([`NONE`]: none).
    prog: u16,
    id: Ident,
    bytes: u64,
    facts: Facts,
}

/// What one recording noted.
struct Uses {
    textures: HashMap<usize, Use>,
    progs: Vec<Box<str>>,
    prog_at: HashMap<Box<str>, u16>,
    prog: u16,
}

impl Uses {
    fn new() -> Uses {
        Uses { textures: HashMap::new(), progs: Vec::new(), prog_at: HashMap::new(), prog: NONE }
    }

    /// A use of title texture `key`; `whole`: the use writes every texel;
    /// `named` gives its identity, size and facts at its first use only.
    fn texture(&mut self, key: usize, read: bool, write: bool, whole: bool, named: impl FnOnce() -> (Ident, u64, Facts)) {
        let prog = self.prog;
        match self.textures.get_mut(&key) {
            None => {
                let first = match (write, whole) {
                    (true, true) => First::Whole,
                    (true, false) => First::PartialWrite,
                    _ => First::Read,
                };
                let (id, bytes, facts) = named();
                self.textures.insert(key, Use { first, wrote: write, read, uses: 1, prog, id, bytes, facts });
            }
            Some(u) => {
                u.wrote |= write;
                u.read |= read;
                u.uses += 1;
            }
        }
    }

    /// The use just noted of `key` wrote every texel.
    fn whole(&mut self, key: usize) {
        if let Some(u) = self.textures.get_mut(&key)
            && u.first == First::PartialWrite
            && u.uses == 1
        {
            u.first = First::Whole;
        }
    }

    fn program(&mut self, name: &str) {
        self.prog = match self.prog_at.get(name) {
            Some(&p) => p,
            None if self.progs.len() < usize::from(NONE) - 1 => {
                let p = self.progs.len() as u16;
                self.progs.push(name.into());
                self.prog_at.insert(name.into(), p);
                p
            }
            None => NONE,
        };
    }

    fn name(&self, prog: u16) -> &str {
        self.progs.get(usize::from(prog)).map_or("(no pipeline)", |p| p)
    }
}

/// A host list's part: its parity guess and what its recording noted.
///
/// The notes are written by the thread that records the list and read by
/// the thread that submits it, after the list is closed and handed over:
/// the same hand-over as the list's `states`, under a mutex of the list's
/// own that no other list takes (uncontended but for that hand-over).
#[derive(Default)]
pub(crate) struct Slot {
    parity: AtomicU8,
    /// The present count the guess was taken at, plus one (0: none).
    guessed_at: AtomicU64,
    /// The recording last walked, plus one: met again, it is a recording
    /// submitted twice.
    walked: AtomicU64,
    uses: Mutex<Option<Box<Uses>>>,
}

/// The list of `slot` opens for recording (a reset, or a part after a
/// cut): its parity is guessed; `reset`: what it noted goes.
pub(crate) fn opened(slot: &Slot, reset: bool) {
    if !on() {
        return;
    }
    // (The parity is guessed at the first use noted after this ([`guess`]),
    // which is when a copy would be chosen: taken here it is taken long
    // before the recording by a list that is reset at landing or opened
    // ahead. Run `twc-1`: 124 of 224 lists a frame "recorded later".)
    if reset {
        slot.walked.store(0, Relaxed);
        slot.guessed_at.store(0, Relaxed);
        *slot.uses.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// The parity guessed for `slot`'s recording, at its first note: the frame
/// the title began the recording in when this thread translates one of its
/// ([`late`], `crate::list::thin`: our threads translate a list after the
/// title has gone on; taken from the present count then, 38 lists a frame
/// took the next frame's parity, run `twc-2`; with the title's own frame
/// 0.0, run `twc-5`), else the present count's.
fn guess(slot: &Slot) {
    let frame = match LATE.get() {
        0 => crate::queue::presented() + 1,
        frame => frame,
    };
    slot.parity.store((frame & 1) as u8, Relaxed);
    slot.guessed_at.store(frame, Relaxed);
}

thread_local! {
    /// The title's frame of the recording this thread translates now
    /// ([`late`]; 0: none).
    static LATE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// While it lives, lists recorded on this thread belong to `frame`.
pub(crate) struct Late(u64);

/// This thread translates a recording the title began in its frame `frame`
/// (0: not known) until the value returned is dropped
/// (`crate::list::thin`'s `translate_on`).
pub(crate) fn late(frame: u64) -> Late {
    if !on() {
        return Late(0);
    }
    Late(LATE.replace(frame))
}

impl Drop for Late {
    fn drop(&mut self) {
        if on() {
            LATE.set(self.0);
        }
    }
}

/// Uses of title textures in host lists that are not the title's.
static OUTSIDE: AtomicU64 = AtomicU64::new(0);

/// A title texture `resource` (host copy `copy`) used in host state
/// `state` by the list of `slot` (`title`: one of the title's lists),
/// from `crate::host::HostList::transition`.
pub(crate) fn texture(slot: &Slot, title: bool, resource: crate::object::This, copy: &crate::resource::HostTexture, state: u32) {
    use crate::alias_rt::Via;
    if !on() {
        return;
    }
    // (As the overlap census: a barrier changes a state and touches no
    // texel; a restoration puts one back.)
    if matches!(crate::alias_rt::current_via(), Via::Barrier | Via::Idle) || crate::alias_rt::is_restoring() {
        return;
    }
    if !title {
        OUTSIDE.fetch_add(1, Relaxed);
        return;
    }
    let whole = crate::alias_rt::current_init();
    let (read, write, _) = crate::overlap::state_use(state);
    let mut uses = slot.uses.lock().unwrap_or_else(|e| e.into_inner());
    if uses.is_none() {
        guess(slot);
    }
    uses.get_or_insert_with(|| Box::new(Uses::new())).texture(resource as usize, read, write, whole, || named(resource, copy));
}

/// Texture `resource`'s identity, bytes and facts.
fn named(resource: crate::object::This, copy: &crate::resource::HostTexture) -> (Ident, u64, Facts) {
    let tiles = copy.aliased_rt.is_some();
    let Some((at, desc)) = crate::resource::texture_memory(resource) else {
        return (Ident { at: resource as u64, ..Ident::default() }, copy.bytes(), Facts { tiles, ..Facts::default() });
    };
    let (_, width, height, _, _, format) = desc.shape();
    let flags = desc.flags();
    // (The lookups below only for what could be twinned so far.)
    let plain = flags & 7 != 0 && flags & 6 != 6 && !tiles;
    let aliased = plain && crate::resource::is_aliased(resource);
    let shared = aliased && flags & 4 == 0 && crate::resource::alias_share();
    let facts = Facts {
        flags,
        tiles,
        shared,
        texback: plain && crate::texback::wanted(resource),
        present: false,
        alias: aliased && !shared,
    };
    (Ident { at: at as u64, width: width as u32, height, format }, copy.bytes(), facts)
}

/// The use just noted of title texture `resource` wrote every texel (the
/// overlap census's whole hooks, `crate::overlap::whole`).
pub(crate) fn whole(slot: &Slot, resource: crate::object::This) {
    if !on() {
        return;
    }
    if let Some(uses) = slot.uses.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        uses.whole(resource as usize);
    }
}

/// The title's list of `slot` binds pipeline `name`.
pub(crate) fn program(slot: &Slot, name: &str) {
    if !on() {
        return;
    }
    let mut uses = slot.uses.lock().unwrap_or_else(|e| e.into_inner());
    if uses.is_none() {
        guess(slot);
    }
    uses.get_or_insert_with(|| Box::new(Uses::new())).program(name);
}

/// The present planes seen last (title resources).
static PLANES: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static PLANE_NEXT: AtomicUsize = AtomicUsize::new(0);

/// Title texture `resource` is presented as a plane.
pub(crate) fn plane(resource: Option<crate::object::This>) {
    let Some(resource) = resource.filter(|r| !r.is_null()) else { return };
    let key = resource as usize;
    if PLANES.iter().any(|p| p.load(Relaxed) == key) {
        return;
    }
    PLANES[PLANE_NEXT.fetch_add(1, Relaxed) % PLANES.len()].store(key, Relaxed);
}

fn is_plane(key: usize) -> bool {
    PLANES.iter().any(|p| p.load(Relaxed) == key)
}

thread_local! {
    /// The title's frame of the submission this thread sends now.
    static FRAME: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The submission this thread sends next is of the title's frame `frame`
/// (`crate::streamline::render_submit_begin`).
pub(crate) fn title_frame(frame: u64) {
    if on() {
        FRAME.set(frame);
    }
}

// ---------------------------------------------------------------- the walk

/// Why a list would carry a texture.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cause {
    /// Its first use writes part of it, at the right parity.
    InPlace = 0,
    /// Its first use reads it (history), at the right parity.
    History = 1,
    /// Its parity guess was wrong.
    Miss = 2,
    /// A recording submitted again.
    Resubmitted = 3,
}

const CAUSE_NAMES: [&str; 4] = ["in-place", "history", "miss", "resubmitted"];

/// A list using copy `q` of a texture with the copies `valid` (bit per
/// parity) holding its latest content: the carry it needs, if any, and the
/// mask after it. `miss`: its parity guess was wrong; `resubmitted`: a
/// recording submitted again.
fn step(valid: &mut u8, q: u8, first: First, wrote: bool, miss: bool, resubmitted: bool) -> Option<Cause> {
    let bit = 1 << q;
    let mut carry = None;
    if *valid & bit == 0 && first != First::Whole {
        carry = Some(if resubmitted {
            Cause::Resubmitted
        } else if miss {
            Cause::Miss
        } else if first == First::PartialWrite {
            Cause::InPlace
        } else {
            Cause::History
        });
        *valid |= bit;
    }
    if wrote {
        *valid = bit;
    }
    carry
}

/// Why a list's parity guess was wrong.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MissCause {
    /// Guessed at a present count before the submission's frame's.
    BeforePresent = 0,
    /// A recording submitted again.
    Twice = 1,
    /// Guessed after it (the line sends a frame's lists late).
    Later = 2,
}

const MISS_NAMES: [&str; 3] = ["recorded before present", "submitted twice", "recorded later"];

/// A list guessed `guess` at present count `guessed_at` (plus one; 0 none)
/// and submitted in frame `frame`: whether that is a miss, and why.
fn miss(guess: u8, guessed_at: u64, frame: u64, resubmitted: bool) -> Option<MissCause> {
    if guessed_at == 0 || u64::from(guess) == frame & 1 {
        return None;
    }
    Some(if resubmitted {
        MissCause::Twice
    } else if guessed_at < frame {
        MissCause::BeforePresent
    } else {
        MissCause::Later
    })
}

/// A texture in one frame: its first use in submission order, the first
/// list position that writes it and the last that reads it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FrameUse {
    frame: u64,
    first: First,
    first_write: u16,
    last_read: u16,
}

/// What a texture is to the learner.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    E1,
    E2,
    Neither,
}

/// The class of a texture of `bytes` with first uses `ring`.
fn class(ring: &VecDeque<FrameUse>, bytes: u64) -> Class {
    if ring.is_empty() {
        Class::Neither
    } else if ring.iter().all(|f| f.first == First::Whole) {
        Class::E1
    } else if bytes <= E2_MOST && ring.iter().all(|f| f.first == First::PartialWrite) {
        Class::E2
    } else {
        Class::Neither
    }
}

/// A texture's frame use in list `pos` of `frame`, its first use there
/// `first`, written or read.
fn learn(ring: &mut VecDeque<FrameUse>, frame: u64, pos: u16, first: First, wrote: bool, read: bool) {
    match ring.back_mut() {
        Some(f) if f.frame >= frame => {
            if f.first_write == NONE && wrote {
                f.first_write = pos;
            }
            if read {
                f.last_read = pos;
            }
        }
        _ => {
            if ring.len() == W {
                ring.pop_front();
            }
            ring.push_back(FrameUse {
                frame,
                first,
                first_write: if wrote { pos } else { NONE },
                last_read: if read { pos } else { NONE },
            });
        }
    }
}

/// A texture the learner keeps.
struct Tex {
    id: Ident,
    bytes: u64,
    kind: Kind,
    /// Copies holding its latest content, a bit per parity.
    valid: u8,
    ring: VecDeque<FrameUse>,
    last_frame: u64,
    breaks: u32,
    /// The program at the first use of its latest frame.
    first_prog: Box<str>,
}

/// Counts since the last summary line.
#[derive(Default, Clone)]
struct Window {
    frames: u64,
    lists: [u64; 2],
    misses: [u64; 3],
    unguessed: u64,
    carries: [u64; 4],
    carry_bytes: [u64; 4],
    breaks: u64,
    /// Filled textures used, with their bytes.
    filled: HashMap<usize, u64>,
    /// The first frame counted.
    since: u64,
}

struct Sim {
    textures: HashMap<usize, Tex>,
    frame: u64,
    pos: u32,
    lists_a_frame: VecDeque<u32>,
    window: Window,
    breaks: u64,
    by_lead: HashMap<Box<str>, u32>,
    dropped: u64,
    outside_at: u64,
    summary_at: std::time::Instant,
    listing_at: std::time::Instant,
}

impl Sim {
    fn new() -> Sim {
        let now = std::time::Instant::now();
        Sim {
            textures: HashMap::new(),
            frame: 0,
            pos: 0,
            lists_a_frame: VecDeque::new(),
            window: Window::default(),
            breaks: 0,
            by_lead: HashMap::new(),
            dropped: 0,
            outside_at: 0,
            summary_at: now,
            listing_at: now,
        }
    }

    /// The next title list of `frame`: its position in the frame.
    fn next_list(&mut self, frame: u64) -> u16 {
        if frame > self.frame {
            if self.frame != 0 {
                if self.lists_a_frame.len() == W {
                    self.lists_a_frame.pop_front();
                }
                self.lists_a_frame.push_back(self.pos);
            }
            if self.window.frames == 0 {
                self.window.since = frame;
            }
            self.window.frames += 1;
            self.frame = frame;
            self.pos = 0;
            if frame.is_multiple_of(64) {
                self.textures.retain(|_, t| t.last_frame + FORGET_AFTER >= frame);
            }
        }
        let pos = self.pos.min(u32::from(NONE) - 1) as u16;
        self.pos += 1;
        pos
    }

    /// One title list as submitted: its guess, frame and uses.
    fn list(&mut self, guess: u8, guessed_at: u64, frame: u64, resubmitted: bool, uses: Option<&Uses>) {
        let pos = self.next_list(frame);
        let missed = miss(guess, guessed_at, frame, resubmitted);
        if guessed_at == 0 {
            self.window.unguessed += 1;
        }
        // (A list without a guess would take the frame's copy.)
        let q = if guessed_at == 0 { (frame & 1) as u8 } else { guess };
        self.window.lists[usize::from(q)] += 1;
        if let Some(m) = missed {
            self.window.misses[m as usize] += 1;
        }
        let Some(uses) = uses else { return };
        let lead = uses.progs.first().map_or("(no pipeline)", |p| p);
        for (&key, u) in &uses.textures {
            let facts = Facts { present: is_plane(key), ..u.facts };
            let kind = kind_of(&facts);
            if kind == Kind::Filled {
                self.window.filled.insert(key, u.bytes);
                continue;
            }
            if !self.textures.contains_key(&key) && self.textures.len() >= LEARNER_MOST {
                self.dropped += 1;
                continue;
            }
            let prog = uses.name(u.prog);
            let t = self.textures.entry(key).or_insert_with(|| Tex {
                id: u.id,
                bytes: u.bytes,
                kind,
                valid: 1,
                ring: VecDeque::new(),
                last_frame: frame,
                breaks: 0,
                first_prog: prog.into(),
            });
            if t.id != u.id {
                // (Another texture at a released one's address.)
                *t = Tex { id: u.id, bytes: u.bytes, kind, valid: 1, ring: VecDeque::new(), last_frame: frame, breaks: 0, first_prog: prog.into() };
            }
            t.kind = kind;
            t.bytes = u.bytes;
            t.last_frame = t.last_frame.max(frame);
            let was = class(&t.ring, t.bytes);
            if t.ring.back().is_none_or(|f| f.frame < frame) && *t.first_prog != *prog {
                t.first_prog = prog.into();
            }
            learn(&mut t.ring, frame, pos, u.first, u.wrote, u.read);
            if kind != Kind::Twinnable {
                continue;
            }
            let Some(cause) = step(&mut t.valid, q, u.first, u.wrote, missed.is_some(), resubmitted) else { continue };
            self.window.carries[cause as usize] += 1;
            self.window.carry_bytes[cause as usize] += t.bytes;
            if was == Class::E1 {
                t.breaks += 1;
                self.window.breaks += 1;
                self.breaks += 1;
                *self.by_lead.entry(lead.into()).or_default() += 1;
                if self.breaks <= BREAK_LINES {
                    tracing::info!(
                        "frame twins: break {}x{} f{} @{:#x} first use {} list {}/{} lead [{}] carry {:.1}",
                        t.id.width,
                        t.id.height,
                        t.id.format,
                        t.id.at,
                        u.first.name(),
                        frame,
                        pos,
                        lead,
                        mb(t.bytes)
                    );
                }
            }
        }
    }

    /// The summary of the window, which starts over.
    fn summary(&mut self) -> Summary {
        let w = std::mem::take(&mut self.window);
        let outside = OUTSIDE.load(Relaxed);
        let mut s = Summary {
            frames: w.frames,
            lists: w.lists,
            misses: w.misses,
            unguessed: w.unguessed,
            carries: w.carries,
            carry_bytes: w.carry_bytes,
            breaks: w.breaks,
            breaks_total: self.breaks,
            outside: outside - std::mem::replace(&mut self.outside_at, outside),
            dropped: self.dropped,
            ..Summary::default()
        };
        s.refused[Kind::Filled as usize] = (w.filled.len() as u64, w.filled.values().sum());
        let mut candidates: Vec<u64> = Vec::new();
        for t in self.textures.values().filter(|t| t.last_frame >= w.since) {
            if t.kind != Kind::Twinnable {
                let r = &mut s.refused[t.kind as usize];
                *r = (r.0 + 1, r.1 + t.bytes);
                continue;
            }
            match class(&t.ring, t.bytes) {
                Class::E1 => s.e1 = (s.e1.0 + 1, s.e1.1 + t.bytes),
                Class::E2 => s.e2 = (s.e2.0 + 1, s.e2.1 + t.bytes),
                Class::Neither => continue,
            }
            candidates.push(t.bytes);
        }
        // (The largest first, while the budget holds.)
        candidates.sort_unstable_by(|a, b| b.cmp(a));
        let mut room = budget_bytes();
        for bytes in candidates {
            if bytes <= room {
                room -= bytes;
            } else {
                s.cap = (s.cap.0 + 1, s.cap.1 + bytes);
            }
        }
        s
    }

    /// The listing: candidates and GPU-written textures refused by kind.
    fn listing(&self) -> Vec<String> {
        let median = |mut v: Vec<u16>| -> String {
            if v.is_empty() {
                return "-".into();
            }
            v.sort_unstable();
            v[v.len() / 2].to_string()
        };
        let lists = median(self.lists_a_frame.iter().map(|&n| n.min(u32::from(NONE) - 1) as u16).collect());
        let mut shown: Vec<(&Tex, &str)> = self
            .textures
            .values()
            .filter_map(|t| {
                if t.kind != Kind::Twinnable {
                    return Some((t, KIND_NAMES[t.kind as usize]));
                }
                match class(&t.ring, t.bytes) {
                    Class::E1 => Some((t, "E1")),
                    Class::E2 => Some((t, "E2")),
                    Class::Neither => None,
                }
            })
            .collect();
        shown.sort_unstable_by(|a, b| b.0.bytes.cmp(&a.0.bytes));
        let mut out: Vec<String> = shown
            .into_iter()
            .take(LIST_LINES)
            .map(|(t, what)| {
                let mut most = (First::Read, 0);
                for f in [First::Whole, First::PartialWrite, First::Read] {
                    let n = t.ring.iter().filter(|u| u.first == f).count();
                    if n > most.1 {
                        most = (f, n);
                    }
                }
                let first_write = median(t.ring.iter().map(|u| u.first_write).filter(|&p| p != NONE).collect());
                let last_read = median(t.ring.iter().map(|u| u.last_read).filter(|&p| p != NONE).collect());
                texture_line(what, &t.id, t.bytes, most.0, most.1, t.ring.len(), &first_write, &last_read, &lists, &t.first_prog, t.breaks)
            })
            .collect();
        if !self.by_lead.is_empty() {
            let mut leads: Vec<(&str, u32)> = self.by_lead.iter().map(|(p, n)| (&**p, *n)).collect();
            leads.sort_unstable_by(|a, b| b.1.cmp(&a.1));
            let text: Vec<String> = leads.iter().take(8).map(|(p, n)| format!("[{p}] {n}")).collect();
            out.push(format!("frame twins: breaks by lead program: {}", text.join(", ")));
        }
        out
    }
}

/// Bytes in MiB.
fn mb(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1 << 20)
}

#[allow(clippy::too_many_arguments)]
fn texture_line(
    what: &str,
    id: &Ident,
    bytes: u64,
    first: First,
    n: usize,
    frames: usize,
    first_write: &str,
    last_read: &str,
    lists: &str,
    prog: &str,
    breaks: u32,
) -> String {
    format!(
        "frame twins: texture {what} {}x{} format {} @{:#x} {:.1} MB; first use {} in {n} of {frames} frames; first write at list {first_write}, last read at list {last_read} of {lists}; first program [{prog}]; breaks {breaks}",
        id.width,
        id.height,
        id.format,
        id.at,
        mb(bytes),
        first.name()
    )
}

/// What the summary line says.
#[derive(Default, Clone, PartialEq, Debug)]
struct Summary {
    e1: (u64, u64),
    e2: (u64, u64),
    cap: (u64, u64),
    frames: u64,
    lists: [u64; 2],
    misses: [u64; 3],
    unguessed: u64,
    carries: [u64; 4],
    carry_bytes: [u64; 4],
    breaks: u64,
    breaks_total: u64,
    outside: u64,
    /// By [`Kind`] (count, bytes); the first is unused.
    refused: [(u64, u64); KINDS],
    dropped: u64,
}

impl Summary {
    fn text(&self) -> String {
        let per = |n: u64| n as f64 / self.frames.max(1) as f64;
        let misses: u64 = self.misses.iter().sum();
        let carries: u64 = self.carries.iter().sum();
        let carry_bytes: u64 = self.carry_bytes.iter().sum();
        let miss_parts: Vec<String> = MISS_NAMES.iter().zip(self.misses).map(|(n, v)| format!("{n} {:.1}", per(v))).collect();
        let carry_parts: Vec<String> = CAUSE_NAMES.iter().zip(self.carries).map(|(n, v)| format!("{n} {:.1}", per(v))).collect();
        let refused: Vec<String> = (1..KINDS)
            .map(|k| format!("{} {} ({:.1} MB)", KIND_NAMES[k], self.refused[k].0, mb(self.refused[k].1)))
            .chain(std::iter::once(format!("cap {} ({:.1} MB)", self.cap.0, mb(self.cap.1))))
            .collect();
        format!(
            "frame twins (check): would-be twins {} ({:.1} MB; E1 {} {:.1} MB, E2 {} {:.1} MB); lists A {:.1} B {:.1}/frame; \
             parity misses {:.1}/frame ({}; unguessed {:.1}); carries {:.1}/frame {:.1} MB ({}); breaks {} ({} in all); \
             outside lookups {:.1}/frame (host lists not the title's; lookups with no list not counted); refused: {}; \
             learner dropped {}; frames {}",
            self.e1.0 + self.e2.0,
            mb(self.e1.1 + self.e2.1),
            self.e1.0,
            mb(self.e1.1),
            self.e2.0,
            mb(self.e2.1),
            per(self.lists[0]),
            per(self.lists[1]),
            per(misses),
            miss_parts.join(", "),
            per(self.unguessed),
            per(carries),
            mb(carry_bytes) / self.frames.max(1) as f64,
            carry_parts.join(", "),
            self.breaks,
            self.breaks_total,
            per(self.outside),
            refused.join(", "),
            self.dropped,
            self.frames
        )
    }
}

static SIM: Mutex<Option<Sim>> = Mutex::new(None);

/// A title submission: its title lists in submission order, each as its
/// slot and recording number. On the thread that sends it, once per
/// submission (the submission lock orders them); the simulation's one
/// mutex is taken here only.
pub(crate) fn walk<'a>(lists: impl Iterator<Item = (&'a Slot, u64)>) {
    if !on() {
        return;
    }
    let frame = FRAME.get();
    if frame == 0 {
        return;
    }
    let mut sim = SIM.lock().unwrap_or_else(|e| e.into_inner());
    let sim = sim.get_or_insert_with(Sim::new);
    for (slot, recording) in lists {
        let resubmitted = slot.walked.swap(recording + 1, Relaxed) == recording + 1;
        let uses = slot.uses.lock().unwrap_or_else(|e| e.into_inner());
        sim.list(slot.parity.load(Relaxed), slot.guessed_at.load(Relaxed), frame, resubmitted, uses.as_deref());
    }
    if sim.summary_at.elapsed() >= std::time::Duration::from_secs(5) {
        sim.summary_at = std::time::Instant::now();
        tracing::info!("{}", sim.summary().text());
    }
    if sim.listing_at.elapsed() >= std::time::Duration::from_secs(30) {
        sim.listing_at = std::time::Instant::now();
        for line in sim.listing() {
            tracing::info!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u8 = 0;
    const B: u8 = 1;

    #[test]
    fn off_unless_check_or_one() {
        assert_eq!(parse(None), (Mode::Off, false));
        assert_eq!(parse(Some("0")), (Mode::Off, false));
        assert_eq!(parse(Some("check")), (Mode::Check, false));
        assert_eq!(parse(Some("1")), (Mode::Check, true));
    }

    #[test]
    fn a_whole_write_first_needs_no_carry() {
        let mut valid = 1 << A;
        assert_eq!(step(&mut valid, B, First::Whole, true, false, false), None);
        assert_eq!(valid, 1 << B);
    }

    #[test]
    fn a_read_first_of_a_stale_copy_carries_history() {
        let mut valid = 1 << A;
        assert_eq!(step(&mut valid, B, First::Read, false, false, false), Some(Cause::History));
        assert_eq!(valid, 1 << A | 1 << B);
    }

    #[test]
    fn a_partial_write_first_carries_in_place_and_leaves_one_valid() {
        let mut valid = 1 << A;
        assert_eq!(step(&mut valid, B, First::PartialWrite, true, false, false), Some(Cause::InPlace));
        assert_eq!(valid, 1 << B);
        // (The valid copy needs none.)
        assert_eq!(step(&mut valid, B, First::PartialWrite, true, false, false), None);
    }

    #[test]
    fn a_wrong_parity_and_a_resubmission_carry_by_their_cause() {
        let mut valid = 1 << A;
        assert_eq!(step(&mut valid, B, First::Read, false, true, false), Some(Cause::Miss));
        let mut valid = 1 << A;
        assert_eq!(step(&mut valid, B, First::PartialWrite, true, true, true), Some(Cause::Resubmitted));
    }

    #[test]
    fn two_readers_of_a_stale_copy_carry_once() {
        let mut valid = 1 << A;
        assert_eq!(step(&mut valid, B, First::Read, false, false, false), Some(Cause::History));
        assert_eq!(step(&mut valid, B, First::Read, false, false, false), None);
        assert_eq!(step(&mut valid, A, First::Read, false, false, false), None);
    }

    #[test]
    fn misses_are_told_by_cause() {
        // Frame 8 (presented 7): guessed at 7 + 1 with parity 0.
        assert_eq!(miss(0, 8, 8, false), None);
        assert_eq!(miss(1, 7, 8, false), Some(MissCause::BeforePresent));
        assert_eq!(miss(1, 7, 8, true), Some(MissCause::Twice));
        assert_eq!(miss(1, 9, 8, false), Some(MissCause::Later));
        assert_eq!(miss(1, 0, 8, false), None);
        let mut sim = Sim::new();
        sim.list(1, 7, 8, false, None);
        sim.list(0, 8, 8, false, None);
        assert_eq!(sim.window.misses, [1, 0, 0]);
        assert_eq!(sim.window.lists, [1, 1]);
    }

    fn ring(firsts: &[First]) -> VecDeque<FrameUse> {
        let mut r = VecDeque::new();
        for (i, &f) in firsts.iter().enumerate() {
            learn(&mut r, i as u64 + 1, 3, f, f != First::Read, true);
            learn(&mut r, i as u64 + 1, 9, First::Read, false, true);
        }
        r
    }

    #[test]
    fn the_learner_tells_e1_e2_and_neither() {
        assert_eq!(class(&ring(&[First::Whole; 5]), 64 << 20), Class::E1);
        assert_eq!(class(&ring(&[First::PartialWrite; 5]), 4 << 20), Class::E2);
        assert_eq!(class(&ring(&[First::PartialWrite; 5]), (4 << 20) + 1), Class::Neither);
        assert_eq!(class(&ring(&[First::Whole, First::Read]), 1 << 20), Class::Neither);
        assert_eq!(class(&VecDeque::new(), 1), Class::Neither);
        let r = ring(&[First::Whole; 40]);
        assert_eq!(r.len(), W);
        assert_eq!((r[0].first_write, r[0].last_read), (3, 9));
    }

    fn uses_of(key: usize, read: bool, write: bool, whole: bool, flags: u32) -> Uses {
        let mut u = Uses::new();
        u.program("[lead]");
        u.texture(key, read, write, whole, || (Ident { at: 0x1000, width: 64, height: 64, format: 28 }, 1 << 20, Facts { flags, ..Facts::default() }));
        u
    }

    #[test]
    fn a_carry_of_an_e1_texture_is_a_break() {
        let mut sim = Sim::new();
        // Frames 2..6: cleared whole first, each list at its parity.
        for frame in 2..6 {
            sim.list((frame & 1) as u8, frame, frame, false, Some(&uses_of(7, true, true, true, 1)));
        }
        assert_eq!(sim.breaks, 0);
        assert_eq!(class(&sim.textures[&7].ring, 1 << 20), Class::E1);
        // Frame 6: cleared whole into A, then read by a list that took the
        // wrong parity (B, stale since).
        sim.list(0, 6, 6, false, Some(&uses_of(7, true, true, true, 1)));
        assert_eq!(sim.breaks, 0);
        sim.list(1, 5, 6, false, Some(&uses_of(7, true, false, false, 1)));
        assert_eq!(sim.breaks, 1);
        assert_eq!(sim.window.carries[Cause::Miss as usize], 1);
        assert_eq!(sim.by_lead.get("[lead]"), Some(&1));
        assert_eq!(sim.textures[&7].breaks, 1);
    }

    #[test]
    fn the_whole_hook_marks_only_a_first_use() {
        let mut u = uses_of(1, true, true, false, 1);
        u.whole(1);
        assert_eq!(u.textures[&1].first, First::Whole);
        let mut u = uses_of(2, true, true, false, 1);
        u.texture(2, true, true, false, || unreachable!());
        u.whole(2);
        assert_eq!(u.textures[&2].first, First::PartialWrite);
    }

    #[test]
    fn kinds_follow_the_flags_and_the_layers_facts() {
        let f = |flags| Facts { flags, ..Facts::default() };
        assert_eq!(kind_of(&f(0)), Kind::Filled);
        assert_eq!(kind_of(&f(1)), Kind::Twinnable);
        assert_eq!(kind_of(&f(4)), Kind::Twinnable);
        assert_eq!(kind_of(&f(2)), Kind::Twinnable);
        assert_eq!(kind_of(&f(6)), Kind::DepthTwin);
        assert_eq!(kind_of(&Facts { tiles: true, ..f(1) }), Kind::AliasedTiles);
        assert_eq!(kind_of(&Facts { shared: true, ..f(1) }), Kind::Shared);
        assert_eq!(kind_of(&Facts { texback: true, ..f(4) }), Kind::Texback);
        assert_eq!(kind_of(&Facts { present: true, ..f(1) }), Kind::Present);
        assert_eq!(kind_of(&Facts { alias: true, ..f(1) }), Kind::Alias);
        // Filled first: the title's own textures are never anything else.
        assert_eq!(kind_of(&Facts { tiles: true, present: true, ..f(0) }), Kind::Filled);
    }

    #[test]
    fn refused_textures_are_not_simulated() {
        let mut sim = Sim::new();
        sim.list(1, 1, 2, false, Some(&uses_of(3, true, false, false, 6)));
        sim.list(1, 1, 2, false, Some(&uses_of(4, true, false, false, 0)));
        assert_eq!(sim.window.carries, [0; 4]);
        assert_eq!(sim.textures[&3].kind, Kind::DepthTwin);
        assert!(!sim.textures.contains_key(&4));
        let s = sim.summary();
        assert_eq!(s.refused[Kind::DepthTwin as usize], (1, 1 << 20));
        assert_eq!(s.refused[Kind::Filled as usize], (1, 1 << 20));
    }

    #[test]
    fn the_summary_line_reads_as_designed() {
        let s = Summary {
            e1: (34, 120 << 20),
            e2: (7, 5 << 20),
            frames: 10,
            lists: [3180, 3170],
            carries: [70, 0, 0, 0],
            carry_bytes: [52 << 20, 0, 0, 0],
            ..Summary::default()
        };
        let text = s.text();
        assert!(text.starts_with("frame twins (check): would-be twins 41 (125.0 MB; E1 34 120.0 MB, E2 7 5.0 MB); lists A 318.0 B 317.0/frame; "), "{text}");
        assert!(text.contains("parity misses 0.0/frame (recorded before present 0.0, submitted twice 0.0, recorded later 0.0; unguessed 0.0)"), "{text}");
        assert!(text.contains("carries 7.0/frame 5.2 MB (in-place 7.0, history 0.0, miss 0.0, resubmitted 0.0); breaks 0 (0 in all)"), "{text}");
        assert!(text.contains("refused: filled 0 (0.0 MB), depth-twin 0 (0.0 MB), aliased tiles 0 (0.0 MB), shared 0 (0.0 MB), texback 0 (0.0 MB), present 0 (0.0 MB), alias 0 (0.0 MB), cap 0 (0.0 MB)"), "{text}");
        assert!(text.ends_with("learner dropped 0; frames 10"), "{text}");
        let line = texture_line("E1", &Ident { at: 0x2000, width: 2560, height: 1440, format: 10 }, 28 << 20, First::Whole, 32, 32, "4", "150", "175", "[p]", 0);
        assert_eq!(
            line,
            "frame twins: texture E1 2560x1440 format 10 @0x2000 28.0 MB; first use Whole in 32 of 32 frames; first write at list 4, last read at list 150 of 175; first program [[p]]; breaks 0"
        );
    }
}
