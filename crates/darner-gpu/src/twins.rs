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
//!
//! `DARNER_FRAME_TWINS=1` (stage T1b): the copies are real. A texture the
//! learner finds E1 or E2 over [`W`] frames, twinnable by kind and never
//! used through a view in a heap shaders read nor by a host list not the
//! title's (`crate::resource`'s `twin_described`: such views and lists see
//! copy A only), gets a [`Pair`] while the twins' memory stays under
//! `DARNER_FRAME_TWINS_MB`, the largest first. Copy B is made at the first
//! lookup that asks for it.
//!
//! - Lookups ([`copy_in`], `crate::resource::host_copy_in`): a title list's
//!   first lookup of a texture fixes the copy it uses for the whole
//!   recording (I1): B if the texture has a pair and the recording's parity
//!   is odd, else A. Every later lookup in the recording, and in the parts
//!   cut from it ([`hand_to`]), gets that copy, whatever happens to the pair
//!   meanwhile. Lists not the title's, and lookups with no list, get A.
//! - The parity is the recording's frame: the title's present count when it
//!   began the recording ([`late`]), or where no such frame is in hand (a
//!   list recorded at the title's call) the present count plus one, each
//!   counted. `DARNER_FRAME_TWINS_FLIP=<n>` gives every n-th recording the
//!   other parity, so that carries are made (pictures must not change).
//! - The mask ([`walk`]): at submission, on the thread that sends it, in
//!   the card's order, each title list's uses of twinned copies update the
//!   pair's `valid`; a copy outside it whose first use in the list is not a
//!   whole write gets a carry from the valid copy, recorded in the list's
//!   prelude (`crate::host::HostList::prepare_prelude`), which runs on the
//!   same queue right before the list (I2, I4).
//! - A described use of a twinned texture demotes it: new recordings use A;
//!   the normal rule brings A up to date at the next list using it, and the
//!   pair goes once A is valid and no list holds B.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::resource::HostTexture;

/// What `DARNER_FRAME_TWINS` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Off,
    /// Counting only (`check`).
    Check,
    /// Second copies, carries and masks (`1`).
    On,
}

/// `DARNER_FRAME_TWINS` as given.
fn parse(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some("check") => Mode::Check,
        Some("1") => Mode::On,
        _ => Mode::Off,
    }
}

/// The switch of a second queue that is on, if one is: the carries keep the
/// card's order on one queue only.
fn second_queue() -> Option<&'static str> {
    ["DARNER_ASYNC_QUEUE", "DARNER_STRETCH_QUEUE", "DARNER_TITLE_ASYNC_COMPUTE"]
        .into_iter()
        .find(|name| std::env::var(name).is_ok_and(|v| !matches!(v.trim(), "" | "0" | "off")))
}

/// The mode, read once.
pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("DARNER_FRAME_TWINS").ok();
        let mut mode = parse(value.as_deref());
        if mode == Mode::On
            && let Some(name) = second_queue()
        {
            tracing::error!(
                "DARNER_FRAME_TWINS=1 refused: {name} is on, and the carries between the two copies keep the card's order on one queue only; running as =check (counting only)"
            );
            mode = Mode::Check;
        }
        match mode {
            Mode::Check => tracing::info!(
                "DARNER_FRAME_TWINS=check: what second host copies by frame parity would cost and which textures qualify (counting only)"
            ),
            Mode::On => tracing::info!(
                budget_mb = budget_bytes() >> 20,
                flip = flip_every(),
                "DARNER_FRAME_TWINS=1: second host copies by frame parity for textures written whole (or small and written in place) every frame and never read through a heap"
            ),
            Mode::Off => {}
        }
        mode
    })
}

#[inline]
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

/// Whether the second copies are made and used (`DARNER_FRAME_TWINS=1`).
#[inline]
pub(crate) fn copies() -> bool {
    mode() == Mode::On
}

/// `DARNER_FRAME_TWINS_FLIP=<n>`: every n-th recording takes the other
/// parity (0: none), a test of the carries.
fn flip_every() -> u64 {
    static N: OnceLock<u64> = OnceLock::new();
    *N.get_or_init(|| std::env::var("DARNER_FRAME_TWINS_FLIP").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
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

/// `DARNER_FRAME_TWINS_MB`: the most memory twins may take (1024).
fn budget_bytes() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| std::env::var("DARNER_FRAME_TWINS_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1024)) << 20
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
    /// `=1`: the copy of each title texture the recording uses, by title
    /// resource, fixed at its first lookup ([`copy_in`]). Holds the copies
    /// (and pairs) until the list is reset.
    chosen: Mutex<HashMap<usize, Chosen>>,
    /// `=1`: the carries of the recording's submissions the walk found, one
    /// entry a submission in the walk's order, taken by its preludes in the
    /// same order ([`walk`], [`carries`]).
    carries: Mutex<VecDeque<Vec<Carry>>>,
    /// `=1`: the carries' sources, held until the list is reset (the card
    /// may copy from them until its flight lands; the list's own states
    /// hold the destinations).
    held: Mutex<Vec<Arc<HostTexture>>>,
}

/// The copy a recording uses of a title texture.
pub(crate) struct Chosen {
    copy: Arc<HostTexture>,
    /// The texture's pair when the copy was chosen (none: it had none then).
    pair: Option<Arc<Pair>>,
    /// Which copy: 0 A, 1 B.
    q: u8,
}

/// A copy a list's prelude makes before the list: `to` (the copy the list
/// uses) from `from` (the copy that holds the texture's latest content).
pub(crate) struct Carry {
    pub(crate) from: Arc<HostTexture>,
    pub(crate) to: Arc<HostTexture>,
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
        if copies() {
            // (Every submission of the recording has run: the copies and
            // pairs it held may go.)
            slot.chosen.lock().unwrap_or_else(|e| e.into_inner()).clear();
            slot.held.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }
}

/// Parity guesses taken from the recording's frame ([`late`]) and from the
/// present count, and recordings given the other parity
/// (`DARNER_FRAME_TWINS_FLIP`).
static SOURCES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The parity guessed for `slot`'s recording, at its first note: the frame
/// the title began the recording in when this thread translates one of its
/// ([`late`], `crate::list::thin`: our threads translate a list after the
/// title has gone on; taken from the present count then, 38 lists a frame
/// took the next frame's parity, run `twc-2`; with the title's own frame
/// 0.0, run `twc-5`), else the present count's.
fn guess(slot: &Slot) {
    let frame = match LATE.get() {
        0 => {
            SOURCES[1].fetch_add(1, Relaxed);
            crate::queue::presented() + 1
        }
        frame => {
            SOURCES[0].fetch_add(1, Relaxed);
            frame
        }
    };
    let mut parity = (frame & 1) as u8;
    let n = flip_every();
    if n > 0 && copies() {
        static GUESSES: AtomicU64 = AtomicU64::new(0);
        if GUESSES.fetch_add(1, Relaxed) % n == n - 1 {
            parity ^= 1;
            SOURCES[2].fetch_add(1, Relaxed);
        }
    }
    slot.parity.store(parity, Relaxed);
    slot.guessed_at.store(frame, Relaxed);
}

/// The parity of `slot`'s recording, guessed now if not yet.
fn parity(slot: &Slot) -> u8 {
    if slot.guessed_at.load(Relaxed) == 0 {
        guess(slot);
    }
    slot.parity.load(Relaxed)
}

/// `=1`: the copy of title texture `key` (host copy A `a`) the recording of
/// `slot` uses. In a title list (`title`) the one its first lookup chose,
/// else chosen now ([`Slot::chosen`]): B if the texture has a pair (`pair`)
/// not demoted and the recording's parity is odd (made now by `make_b` if
/// it is not made yet), else A. A in any other list (counted if twinned).
pub(crate) fn copy_in(
    slot: &Slot,
    title: bool,
    key: usize,
    a: Arc<HostTexture>,
    pair: impl FnOnce() -> Option<Arc<Pair>>,
    make_b: impl FnOnce(&HostTexture) -> Option<Arc<HostTexture>>,
) -> Arc<HostTexture> {
    if !title {
        if pair().is_some() {
            outside();
        }
        return a;
    }
    let mut chosen = slot.chosen.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = chosen.get(&key) {
        return c.copy.clone();
    }
    // (A pair holds the copy A it was made for, and pins it: no other is
    // made while it lives. Checked all the same.)
    let pair = pair().filter(|p| Arc::ptr_eq(&p.a, &a));
    let mut c = Chosen { copy: a, pair, q: 0 };
    if let Some(p) = &c.pair
        && parity(slot) == 1
        && let Some(b) = p.b_for(|| make_b(&p.a))
    {
        c.copy = b;
        c.q = 1;
    }
    let copy = c.copy.clone();
    chosen.insert(key, c);
    copy
}

/// `=1`: a recording goes on in a new part (a cut, `crate::list`): the part
/// uses the copies the recording chose so far, and its parity, so that what
/// the title set before the cut (targets bound on the new part) names the
/// same copies as what the part records.
pub(crate) fn hand_to(from: &Slot, to: &Slot) {
    if !copies() {
        return;
    }
    to.parity.store(from.parity.load(Relaxed), Relaxed);
    to.guessed_at.store(from.guessed_at.load(Relaxed), Relaxed);
    let chosen = from.chosen.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = to.chosen.lock().unwrap_or_else(|e| e.into_inner());
    for (&key, c) in chosen.iter() {
        next.entry(key).or_insert_with(|| Chosen { copy: c.copy.clone(), pair: c.pair.clone(), q: c.q });
    }
}

/// `=1`: the carries of the next submission of `slot`'s recording, for its
/// prelude (`crate::host::HostList::prepare_prelude`, in the walk's order);
/// their sources are held until the list is reset.
pub(crate) fn carries(slot: &Slot) -> Vec<Carry> {
    // (Tests queue carries without the switch, [`tests`].)
    if !copies() && !cfg!(test) {
        return Vec::new();
    }
    let carries = slot.carries.lock().unwrap_or_else(|e| e.into_inner()).pop_front().unwrap_or_default();
    if !carries.is_empty() {
        slot.held.lock().unwrap_or_else(|e| e.into_inner()).extend(carries.iter().map(|c| c.from.clone()));
    }
    carries
}

/// A state a use of a twinned texture may name: render target, depth write
/// or read, copy or resolve source or destination, common. Anything else
/// (shader reads, unordered access) goes through a view in a heap, which
/// shows copy A ([`Pair`]).
pub(crate) fn plain_state(state: u32) -> bool {
    const PLAIN: u32 = 0x4 | 0x10 | 0x20 | 0x400 | 0x800 | 0x1000 | 0x2000;
    state & !PLAIN == 0
}

/// Lookups of twinned textures with no title list in hand.
static OUTSIDE_LOOKUPS: AtomicU64 = AtomicU64::new(0);
/// Pairs demoted, and of them those demoted in a recording that had chosen
/// B (its read through a heap view sees A).
static DEMOTED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `=1`: a twinned texture was looked up by a host list not the title's or
/// with no list in hand (it gets copy A).
pub(crate) fn outside() {
    OUTSIDE_LOOKUPS.fetch_add(1, Relaxed);
}

/// `=1`: twinned title texture `key` with pair `pair` had a described use
/// (or one in a host list not the title's) in the list of `slot`: new
/// recordings use A from now on.
pub(crate) fn demote(pair: &Pair, slot: &Slot, key: usize) {
    if pair.demote() {
        DEMOTED[0].fetch_add(1, Relaxed);
        let late = slot.chosen.lock().unwrap_or_else(|e| e.into_inner()).get(&key).is_some_and(|c| c.q == 1);
        if late {
            DEMOTED[1].fetch_add(1, Relaxed);
        }
    }
}

// --------------------------------------------------------------- the pairs

/// Pairs alive by class (E1, E2): how many and copy A's bytes; second copies
/// made and their bytes since the start; second copies the card refused.
static PAIRS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static B_MADE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A twinned title texture: its two host copies, A (the title resource's
/// own, `crate::resource`'s `Hosted::made`) and B, and which of them hold
/// its latest content in the card's order. Held by the title resource while
/// it is twinned, and by every recording that chose one of its copies.
pub(crate) struct Pair {
    /// The title resource (its address).
    key: usize,
    a: Arc<HostTexture>,
    /// Made at the first lookup that asks for it ([`Pair::b_for`]).
    b: OnceLock<Arc<HostTexture>>,
    state: Mutex<PairState>,
    /// A bit a copy: those that hold the latest content. Changed only by
    /// [`walk`], on the thread that sends a submission, in the card's order.
    valid: AtomicU8,
    class: Class,
    bytes: u64,
    id: Ident,
}

#[derive(Default)]
struct PairState {
    /// New recordings use A.
    demoted: bool,
    /// The card refused copy B: every recording uses A.
    failed: bool,
    /// Let go by its title resource ([`Pair::done`]).
    unpaired: bool,
}

impl Pair {
    fn new(key: usize, a: Arc<HostTexture>, class: Class, id: Ident) -> Pair {
        let bytes = a.bytes();
        let k = if class == Class::E1 { 0 } else { 2 };
        PAIRS[k].fetch_add(1, Relaxed);
        PAIRS[k + 1].fetch_add(bytes, Relaxed);
        Pair {
            key,
            a,
            b: OnceLock::new(),
            state: Mutex::new(PairState::default()),
            valid: AtomicU8::new(1),
            class,
            bytes,
            id,
        }
    }

    /// Copy B, made now by `make` if it is not; none once demoted or if the
    /// card refused it. Under the state's lock, so that a demotion and the
    /// pair's end ([`Pair::done`]) see every recording that took B.
    fn b_for(&self, make: impl FnOnce() -> Option<Arc<HostTexture>>) -> Option<Arc<HostTexture>> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.demoted || s.failed {
            return None;
        }
        if let Some(b) = self.b.get() {
            return Some(b.clone());
        }
        match make() {
            Some(b) => {
                B_MADE[0].fetch_add(1, Relaxed);
                B_MADE[1].fetch_add(b.bytes(), Relaxed);
                let _ = self.b.set(b.clone());
                Some(b)
            }
            None => {
                B_MADE[2].fetch_add(1, Relaxed);
                s.failed = true;
                None
            }
        }
    }

    /// Copy B if made (the card ledger touches it with A).
    pub(crate) fn b(&self) -> Option<&Arc<HostTexture>> {
        self.b.get()
    }

    /// Copy `q` (0 A, 1 B), if made.
    fn copy(&self, q: u8) -> Option<Arc<HostTexture>> {
        if q == 0 { Some(self.a.clone()) } else { self.b.get().cloned() }
    }

    /// Demotes it; whether it was not demoted before.
    fn demote(&self) -> bool {
        !std::mem::replace(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()).demoted, true)
    }

    fn demoted(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).demoted
    }

    /// Whether a demoted pair may go now, marked so: A holds the latest
    /// content and nothing but the pair holds B (no recording chose it that
    /// is not reset, no list on the card uses it, no carry reads it). From
    /// the walk.
    fn done(&self) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !s.demoted || s.unpaired || self.valid.load(Relaxed) & 1 == 0 || self.b.get().is_some_and(|b| Arc::strong_count(b) > 1) {
            return false;
        }
        s.unpaired = true;
        true
    }

    /// The title resource's copy A.
    pub(crate) fn a(&self) -> &Arc<HostTexture> {
        &self.a
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        let k = if self.class == Class::E1 { 0 } else { 2 };
        PAIRS[k].fetch_sub(1, Relaxed);
        PAIRS[k + 1].fetch_sub(self.bytes, Relaxed);
    }
}

/// Why a texture got no pair.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Refused {
    /// Released, another texture now, or twinned already.
    Gone,
    /// Used through a heap view, or by a list not the title's.
    Described,
    /// Its copy A is of a kind that is not twinned.
    Kind,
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
    // (With `=1` the first lookup may have taken it already, [`copy_in`].)
    if slot.guessed_at.load(Relaxed) == 0 {
        guess(slot);
    }
    uses.get_or_insert_with(|| Box::new(Uses::new())).texture(resource as usize, read, write, whole, || named(resource, copy));
}

/// Texture `resource`'s identity (no lock taken).
fn ident_of(resource: crate::object::This) -> Option<Ident> {
    let (at, desc) = crate::resource::texture_memory(resource)?;
    let (_, width, height, _, _, format) = desc.shape();
    Some(Ident { at: at as u64, width: width as u32, height, format })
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
    if slot.guessed_at.load(Relaxed) == 0 {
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

/// `=1`: a list using copy `q` of `pair` ([`step`] on the pair's mask): the
/// carry its prelude makes, if any, with its cause and the copy it copies
/// from (the one that held the latest content before the list).
fn carry_step(pair: &Pair, q: u8, first: First, wrote: bool, miss: bool, resubmitted: bool) -> Option<(Cause, Arc<HostTexture>)> {
    let before = pair.valid.load(Relaxed);
    let mut valid = before;
    let cause = step(&mut valid, q, first, wrote, miss, resubmitted);
    pair.valid.store(valid, Relaxed);
    // (`q` was not valid, and the mask is never empty: the other one was.)
    let from = cause.and_then(|_| pair.copy(1 - q).filter(|_| before & (1 << (1 - q)) != 0));
    match (cause, from) {
        (Some(cause), Some(from)) => Some((cause, from)),
        (Some(_), None) => {
            // Not reachable: the other copy is valid only once a list used it.
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::error!("frame twins: a carry without a copy to carry from"));
            None
        }
        _ => None,
    }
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
    /// `=1`: its pair, while it has one.
    pair: Weak<Pair>,
    /// `=1`: used through a heap view or by a list not the title's: never
    /// twinned (again).
    described: bool,
    /// `=1`: refused a pair for its kind.
    refused: bool,
}

impl Tex {
    fn new(id: Ident, bytes: u64, kind: Kind, frame: u64, first_prog: &str) -> Tex {
        Tex {
            id,
            bytes,
            kind,
            valid: 1,
            ring: VecDeque::new(),
            last_frame: frame,
            breaks: 0,
            first_prog: first_prog.into(),
            pair: Weak::new(),
            described: false,
            refused: false,
        }
    }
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
    /// `=1`: the frame pairs were last made in ([`Sim::promote`]).
    promoted_at: u64,
    /// `=1`: the counters of [`SOURCES`], [`OUTSIDE_LOOKUPS`] and
    /// [`DEMOTED`] at the last summary.
    real_at: [u64; 6],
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
            promoted_at: 0,
            real_at: [0; 6],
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

    /// One title list as submitted: its guess, frame and uses; `simulate`:
    /// the carries of virtual copies counted (`=check`), else learned only
    /// (`=1` counts its real ones, [`Sim::real`]).
    fn list(&mut self, guess: u8, guessed_at: u64, frame: u64, resubmitted: bool, uses: Option<&Uses>, simulate: bool) {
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
            let t = self.textures.entry(key).or_insert_with(|| Tex::new(u.id, u.bytes, kind, frame, prog));
            if t.id != u.id {
                // (Another texture at a released one's address.)
                *t = Tex::new(u.id, u.bytes, kind, frame, prog);
            }
            t.kind = kind;
            t.bytes = u.bytes;
            t.last_frame = t.last_frame.max(frame);
            let was = class(&t.ring, t.bytes);
            if t.ring.back().is_none_or(|f| f.frame < frame) && *t.first_prog != *prog {
                t.first_prog = prog.into();
            }
            learn(&mut t.ring, frame, pos, u.first, u.wrote, u.read);
            if kind != Kind::Twinnable || !simulate {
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

    /// `=1`: one title list as submitted, in the card's order: for each
    /// twinned copy it uses (`chosen`) the pair's mask, and the carries its
    /// prelude makes. Breaks (carries of E1 textures) are counted; demoted
    /// pairs whose B nothing holds any more go.
    #[allow(clippy::too_many_arguments)]
    fn real(
        &mut self,
        guess: u8,
        guessed_at: u64,
        frame: u64,
        resubmitted: bool,
        uses: Option<&Uses>,
        chosen: &HashMap<usize, Chosen>,
    ) -> Vec<Carry> {
        let Some(uses) = uses else { return Vec::new() };
        let missed = frame != 0 && miss(guess, guessed_at, frame, resubmitted).is_some();
        let lead = uses.progs.first().map_or("(no pipeline)", |p| p);
        let pos = self.pos.saturating_sub(1);
        let mut out = Vec::new();
        for (&key, u) in &uses.textures {
            let Some(c) = chosen.get(&key) else { continue };
            // (Chosen before the texture was paired: A, of the pair it has
            // now.)
            let Some(pair) = c.pair.clone().or_else(|| c.copy.twin_of.lock().unwrap_or_else(|e| e.into_inner()).upgrade()) else {
                continue;
            };
            let carry = carry_step(&pair, c.q, u.first, u.wrote, missed, resubmitted);
            if let Some((cause, from)) = carry {
                self.window.carries[cause as usize] += 1;
                self.window.carry_bytes[cause as usize] += pair.bytes;
                out.push(Carry { from, to: c.copy.clone() });
                if pair.class == Class::E1 {
                    self.window.breaks += 1;
                    self.breaks += 1;
                    *self.by_lead.entry(lead.into()).or_default() += 1;
                    if self.breaks <= BREAK_LINES {
                        tracing::info!(
                            "frame twins: break {}x{} f{} @{:#x} first use {} list {}/{} lead [{}] carry {:.1}",
                            pair.id.width,
                            pair.id.height,
                            pair.id.format,
                            pair.id.at,
                            u.first.name(),
                            frame,
                            pos,
                            lead,
                            mb(pair.bytes)
                        );
                    }
                }
            }
            if pair.demoted() {
                if let Some(t) = self.textures.get_mut(&key) {
                    t.described = true;
                }
                if pair.done() {
                    crate::resource::unpair(pair.key, &pair);
                }
            }
        }
        out
    }

    /// `=1`: pairs for the textures that qualify now (E1 or E2 over [`W`]
    /// frames, twinnable, never described), the largest first while the
    /// budget holds; every 16 frames.
    fn promote(&mut self, frame: u64) {
        if frame < self.promoted_at + 16 {
            return;
        }
        self.promoted_at = frame;
        let live = PAIRS[1].load(Relaxed) + PAIRS[3].load(Relaxed);
        let mut room = budget_bytes().saturating_sub(live);
        let mut candidates: Vec<(u64, usize, Class)> = self
            .textures
            .iter()
            .filter(|(_, t)| {
                t.kind == Kind::Twinnable && !t.described && !t.refused && t.ring.len() == W && t.last_frame + 2 >= frame && t.pair.strong_count() == 0
            })
            .filter_map(|(&key, t)| match class(&t.ring, t.bytes) {
                Class::Neither => None,
                c => Some((t.bytes, key, c)),
            })
            .collect();
        candidates.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        for (bytes, key, class) in candidates {
            if bytes > room {
                continue;
            }
            let id = self.textures[&key].id;
            let made = crate::resource::make_pair(key, |this, a| {
                // (Under the table's lock: `this` lives. The same texture
                // the learner knows, not another at its address.)
                (ident_of(this) == Some(id)).then(|| Arc::new(Pair::new(key, a.clone(), class, id)))
            });
            let t = self.textures.get_mut(&key).expect("a candidate");
            match made {
                Ok(pair) => {
                    room -= bytes;
                    t.pair = Arc::downgrade(&pair);
                    static MADE: AtomicU64 = AtomicU64::new(0);
                    if MADE.fetch_add(1, Relaxed) < LIST_LINES as u64 {
                        tracing::info!(
                            "frame twins: twinned {:?} {}x{} format {} @{:#x} {:.1} MB",
                            class,
                            id.width,
                            id.height,
                            id.format,
                            id.at,
                            mb(bytes)
                        );
                    }
                }
                Err(Refused::Described) => t.described = true,
                Err(Refused::Kind) => t.refused = true,
                Err(Refused::Gone) => {}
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
        if copies() {
            let now = [
                SOURCES[0].load(Relaxed),
                SOURCES[1].load(Relaxed),
                SOURCES[2].load(Relaxed),
                OUTSIDE_LOOKUPS.load(Relaxed),
                DEMOTED[0].load(Relaxed),
                DEMOTED[1].load(Relaxed),
            ];
            let mut since = [0; 6];
            for (k, v) in now.iter().enumerate() {
                since[k] = v - self.real_at[k];
            }
            self.real_at = now;
            s.on = Some(On {
                pairs: [(PAIRS[0].load(Relaxed), PAIRS[1].load(Relaxed)), (PAIRS[2].load(Relaxed), PAIRS[3].load(Relaxed))],
                b_made: (B_MADE[0].load(Relaxed), B_MADE[1].load(Relaxed)),
                b_refused: B_MADE[2].load(Relaxed),
                sources: [since[0], since[1]],
                flipped: since[2],
                outside: since[3],
                demoted: (since[4], since[5], now[4]),
                described: self.textures.values().filter(|t| t.kind == Kind::Twinnable && t.described).fold((0, 0), |(n, b), t| (n + 1, b + t.bytes)),
            });
        }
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
            // (`=1`: one described is no candidate; its count is its own.)
            if !(copies() && t.described) {
                candidates.push(t.bytes);
            }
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
    /// `=1`: what the real copies did.
    on: Option<On>,
}

/// `=1`: the summary's own part.
#[derive(Default, Clone, PartialEq, Debug)]
struct On {
    /// Pairs alive (E1, E2): count, bytes.
    pairs: [(u64, u64); 2],
    /// Second copies made since the start, and their bytes.
    b_made: (u64, u64),
    b_refused: u64,
    /// Recordings whose parity came from the recording's frame, from the
    /// present count.
    sources: [u64; 2],
    /// Recordings given the other parity (`DARNER_FRAME_TWINS_FLIP`).
    flipped: u64,
    /// Lookups of twinned textures from lists not the title's or with none.
    outside: u64,
    /// Demotions in the window, of them after a recording chose B, since
    /// the start.
    demoted: (u64, u64, u64),
    /// Twinnable textures refused for a heap view or a list not the title's.
    described: (u64, u64),
}

impl Summary {
    fn text(&self) -> String {
        if let Some(on) = &self.on {
            return self.text_on(on);
        }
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

    /// The line of `=1` (the design's section 8).
    fn text_on(&self, on: &On) -> String {
        let per = |n: u64| n as f64 / self.frames.max(1) as f64;
        let misses: u64 = self.misses.iter().sum();
        let carries: u64 = self.carries.iter().sum();
        let carry_bytes: u64 = self.carry_bytes.iter().sum();
        let carry_parts: Vec<String> = CAUSE_NAMES
            .iter()
            .zip(self.carries.iter().zip(self.carry_bytes))
            .map(|(n, (&v, b))| format!("{n} {:.1} {:.1} MB", per(v), mb(b) / self.frames.max(1) as f64))
            .collect();
        let refused: Vec<String> = (1..KINDS)
            .map(|k| format!("{} {} ({:.1} MB)", KIND_NAMES[k], self.refused[k].0, mb(self.refused[k].1)))
            .chain([
                format!("described {} ({:.1} MB)", on.described.0, mb(on.described.1)),
                format!("cap {} ({:.1} MB)", self.cap.0, mb(self.cap.1)),
            ])
            .collect();
        let [(e1, e1_bytes), (e2, e2_bytes)] = on.pairs;
        format!(
            "frame twins (on): twins {} ({:.1} MB; E1 {} {:.1} MB, E2 {} {:.1} MB; second copies made {} {:.1} MB, refused {}); \
             lists A {:.1} B {:.1}/frame; parity from the recording's frame {:.1}, from the present count {:.1}/frame, flipped {:.1}; \
             parity misses {:.1}/frame; carries {:.1}/frame {:.1} MB ({}); breaks {} ({} in all); \
             demotions {} ({} after B was chosen; {} in all); outside lookups {:.1}/frame; refused: {}; learner dropped {}; frames {}",
            e1 + e2,
            mb(e1_bytes + e2_bytes),
            e1,
            mb(e1_bytes),
            e2,
            mb(e2_bytes),
            on.b_made.0,
            mb(on.b_made.1),
            on.b_refused,
            per(self.lists[0]),
            per(self.lists[1]),
            per(on.sources[0]),
            per(on.sources[1]),
            per(on.flipped),
            per(misses),
            per(carries),
            mb(carry_bytes) / self.frames.max(1) as f64,
            carry_parts.join(", "),
            self.breaks,
            self.breaks_total,
            on.demoted.0,
            on.demoted.1,
            on.demoted.2,
            per(on.outside),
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
///
/// `=1`: the order here is the card's (the preludes are prepared in it
/// right after, `crate::host::Host::submit`, and run on one queue right
/// before their lists), and the pairs' masks change here only (I2): each
/// list's carries are queued on its slot for its prelude ([`carries`]),
/// also in a submission with no title frame.
pub(crate) fn walk<'a>(lists: impl Iterator<Item = (&'a Slot, u64)>) {
    if !on() {
        return;
    }
    let frame = FRAME.get();
    let real = copies();
    if frame == 0 && !real {
        return;
    }
    let mut sim = SIM.lock().unwrap_or_else(|e| e.into_inner());
    let sim = sim.get_or_insert_with(Sim::new);
    let lists: Vec<(&Slot, u64)> = lists.collect();
    if real {
        // (Left by a submission that did not reach its preludes; a list met
        // twice below queues twice, in order.)
        for (slot, _) in &lists {
            slot.carries.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }
    for &(slot, recording) in &lists {
        let resubmitted = slot.walked.swap(recording + 1, Relaxed) == recording + 1;
        let uses = slot.uses.lock().unwrap_or_else(|e| e.into_inner());
        let (guess, guessed_at) = (slot.parity.load(Relaxed), slot.guessed_at.load(Relaxed));
        if frame != 0 {
            sim.list(guess, guessed_at, frame, resubmitted, uses.as_deref(), !real);
        }
        if real {
            let carries = {
                let chosen = slot.chosen.lock().unwrap_or_else(|e| e.into_inner());
                sim.real(guess, guessed_at, frame, resubmitted, uses.as_deref(), &chosen)
            };
            slot.carries.lock().unwrap_or_else(|e| e.into_inner()).push_back(carries);
        }
    }
    if real && frame != 0 {
        sim.promote(frame);
    }
    if frame == 0 {
        return;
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

/// What `crate::host::q2::beside` (`DARNER_FRAME_BESIDE=check`) reads of
/// the learner at a submission, right after [`walk`], on the same thread.
pub(crate) struct BesideView {
    /// The submission's frame and the position its next title list would
    /// take: the walk's lists ended just before it.
    pub(crate) frame: u64,
    pub(crate) next: u32,
    /// By slot asked: its lead program, and its twinnable textures (title
    /// resources) of class E1 (`true`) or E2 (`false`).
    pub(crate) slots: Vec<(Option<Box<str>>, Vec<(usize, bool)>)>,
    /// With `frame_wide`: per twinnable E1 texture read later in its frames,
    /// the median position of its first write.
    pub(crate) e1_writes: Option<Vec<u16>>,
}

/// The learner's view for [`BesideView`] of the title lists `slots` just
/// walked (the mutex once); `None` without a frame.
pub(crate) fn beside_view<'a>(slots: impl Iterator<Item = &'a Slot>, frame_wide: bool) -> Option<BesideView> {
    if !on() || FRAME.get() == 0 {
        return None;
    }
    let sim = SIM.lock().unwrap_or_else(|e| e.into_inner());
    let sim = sim.as_ref()?;
    let twinned = |key: usize| -> Option<bool> {
        let t = sim.textures.get(&key).filter(|t| t.kind == Kind::Twinnable)?;
        match class(&t.ring, t.bytes) {
            Class::E1 => Some(true),
            Class::E2 => Some(false),
            Class::Neither => None,
        }
    };
    let slots = slots
        .map(|slot| {
            let uses = slot.uses.lock().unwrap_or_else(|e| e.into_inner());
            match uses.as_deref() {
                Some(u) => (
                    u.progs.first().cloned(),
                    u.textures.keys().filter_map(|&k| twinned(k).map(|e1| (k, e1))).collect(),
                ),
                None => (None, Vec::new()),
            }
        })
        .collect();
    let e1_writes = frame_wide.then(|| {
        sim.textures
            .values()
            .filter(|t| t.kind == Kind::Twinnable && class(&t.ring, t.bytes) == Class::E1)
            .filter_map(|t| {
                let mut at: Vec<u16> = t
                    .ring
                    .iter()
                    .filter(|f| f.first_write != NONE && f.last_read != NONE && f.last_read > f.first_write)
                    .map(|f| f.first_write)
                    .collect();
                at.sort_unstable();
                at.get(at.len() / 2).copied()
            })
            .collect()
    });
    Some(BesideView { frame: sim.frame, next: sim.pos, slots, e1_writes })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u8 = 0;
    const B: u8 = 1;

    #[test]
    fn off_unless_check_or_one() {
        assert_eq!(parse(None), Mode::Off);
        assert_eq!(parse(Some("0")), Mode::Off);
        assert_eq!(parse(Some("check")), Mode::Check);
        assert_eq!(parse(Some("1")), Mode::On);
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
        sim.list(1, 7, 8, false, None, true);
        sim.list(0, 8, 8, false, None, true);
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
            sim.list((frame & 1) as u8, frame, frame, false, Some(&uses_of(7, true, true, true, 1)), true);
        }
        assert_eq!(sim.breaks, 0);
        assert_eq!(class(&sim.textures[&7].ring, 1 << 20), Class::E1);
        // Frame 6: cleared whole into A, then read by a list that took the
        // wrong parity (B, stale since).
        sim.list(0, 6, 6, false, Some(&uses_of(7, true, true, true, 1)), true);
        assert_eq!(sim.breaks, 0);
        sim.list(1, 5, 6, false, Some(&uses_of(7, true, false, false, 1)), true);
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
        sim.list(1, 1, 2, false, Some(&uses_of(3, true, false, false, 6)), true);
        sim.list(1, 1, 2, false, Some(&uses_of(4, true, false, false, 0)), true);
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

    #[test]
    fn the_on_line_reads_as_designed() {
        let s = Summary {
            frames: 10,
            lists: [1590, 1580],
            carries: [70, 0, 10, 0],
            carry_bytes: [52 << 20, 0, 140 << 20, 0],
            breaks: 10,
            breaks_total: 12,
            on: Some(On {
                pairs: [(34, 120 << 20), (7, 5 << 20)],
                b_made: (41, 125 << 20),
                b_refused: 0,
                sources: [1500, 70],
                flipped: 0,
                outside: 20,
                demoted: (1, 0, 2),
                described: (3, 30 << 20),
            }),
            ..Summary::default()
        };
        let text = s.text();
        assert!(
            text.starts_with(
                "frame twins (on): twins 41 (125.0 MB; E1 34 120.0 MB, E2 7 5.0 MB; second copies made 41 125.0 MB, refused 0); \
                 lists A 159.0 B 158.0/frame; parity from the recording's frame 150.0, from the present count 7.0/frame, flipped 0.0; "
            ),
            "{text}"
        );
        assert!(
            text.contains("carries 8.0/frame 19.2 MB (in-place 7.0 5.2 MB, history 0.0 0.0 MB, miss 1.0 14.0 MB, resubmitted 0.0 0.0 MB); breaks 10 (12 in all); "),
            "{text}"
        );
        assert!(text.contains("demotions 1 (0 after B was chosen; 2 in all); outside lookups 2.0/frame; "), "{text}");
        assert!(text.contains("alias 0 (0.0 MB), described 3 (30.0 MB), cap 0 (0.0 MB); learner dropped 0; frames 10"), "{text}");
    }

    #[test]
    fn only_plain_states_keep_a_texture_twinnable() {
        for state in [0, 0x4, 0x10, 0x20, 0x30, 0x400, 0x800, 0x1000, 0x2000] {
            assert!(plain_state(state), "{state:#x}");
        }
        // Shader reads (pixel, non-pixel, with depth read), unordered access.
        for state in [0x40, 0x80, 0xc0, 0xa0, 0x8, 0x8 | 0x4] {
            assert!(!plain_state(state), "{state:#x}");
        }
    }

    // ------------------------------------------------ with the card (if any)

    use crate::object::This;

    /// A title render target, 4x4 RGBA8, in the render target state.
    fn target() -> Option<This> {
        use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
        use windows::core::Interface;
        crate::host::host()?;
        let g = ID3D12Resource::IID;
        let iid = crate::object::guid(g.data1, g.data2, g.data3, g.data4);
        let desc: [u32; 14] = [3, 0, 0, 0, 4, 0, 4, 1 | (1 << 16), 28, 1, 0, 0, 1, 0];
        let props = [1u32, 0, 0, 0, 0];
        let mut texture = std::ptr::null();
        let made = crate::resource::create_committed(
            std::ptr::null(),
            props.as_ptr().cast(),
            0,
            desc.as_ptr().cast(),
            0x4,
            std::ptr::null(),
            &iid,
            &mut texture,
        );
        (made == 0).then_some(texture)
    }

    fn release(this: This) {
        crate::object::slot::<extern "system" fn(This) -> u32>(this, 0x10)(this);
    }

    /// A pair over a title render target, copy B made.
    fn real_pair() -> Option<(This, Arc<Pair>, Arc<HostTexture>)> {
        let this = target()?;
        let a = crate::resource::host_copy(this)?;
        let pair = Arc::new(Pair::new(this as usize, a.clone(), Class::E1, Ident::default()));
        let b = pair.b_for(|| crate::resource::twin_b(this, &a))?;
        Some((this, pair, b))
    }

    #[test]
    fn the_planner_carries_over_real_pairs() {
        let Some((this, pair, b)) = real_pair() else { return };
        let a = pair.a.clone();
        assert_eq!(pair.valid.load(Relaxed), 1 << A);
        // Written whole first into B: no carry, B alone holds it.
        assert!(carry_step(&pair, B, First::Whole, true, false, false).is_none());
        assert_eq!(pair.valid.load(Relaxed), 1 << B);
        // Read first from A (history): A from B, both valid.
        let (cause, from) = carry_step(&pair, A, First::Read, false, false, false).expect("a carry");
        assert_eq!(cause, Cause::History);
        assert!(Arc::ptr_eq(&from, &b));
        assert_eq!(pair.valid.load(Relaxed), 1 << A | 1 << B);
        // A second reader of A: none.
        assert!(carry_step(&pair, A, First::Read, false, false, false).is_none());
        // Written in part first, in B (valid): none; B alone holds it then.
        assert!(carry_step(&pair, B, First::PartialWrite, true, false, false).is_none());
        assert_eq!(pair.valid.load(Relaxed), 1 << B);
        // Written in part first in A (stale): A from B, in place.
        let (cause, from) = carry_step(&pair, A, First::PartialWrite, true, false, false).expect("a carry");
        assert_eq!(cause, Cause::InPlace);
        assert!(Arc::ptr_eq(&from, &b));
        assert_eq!(pair.valid.load(Relaxed), 1 << A);
        // A list of the other parity (a miss, or `DARNER_FRAME_TWINS_FLIP`)
        // reading B: B from A.
        let (cause, from) = carry_step(&pair, B, First::Read, false, true, false).expect("a carry");
        assert_eq!(cause, Cause::Miss);
        assert!(Arc::ptr_eq(&from, &a));
        drop((pair, b, a));
        release(this);
    }

    #[test]
    fn two_lists_reading_a_stale_copy_carry_once_and_a_demoted_pair_goes() {
        let Some((this, pair, b)) = real_pair() else { return };
        let key = this as usize;
        let mut sim = Sim::new();
        let chosen_b: HashMap<usize, Chosen> = [(key, Chosen { copy: b.clone(), pair: Some(pair.clone()), q: B })].into();
        let reads = uses_of(key, true, false, false, 1);
        // Frame 9 (odd, B): both lists read B, which A holds the content of.
        let first = sim.real(B, 9, 9, false, Some(&reads), &chosen_b);
        assert_eq!(first.len(), 1);
        assert!(Arc::ptr_eq(&first[0].from, &pair.a) && Arc::ptr_eq(&first[0].to, &b));
        assert!(sim.real(B, 9, 9, false, Some(&reads), &chosen_b).is_empty());
        assert_eq!(sim.window.carries[Cause::History as usize], 1);
        assert_eq!(sim.window.breaks, 1);
        // B written whole: A stale. Demoted, the pair does not go while
        // anything but the pair holds B, nor before A is valid again.
        sim.real(B, 9, 9, false, Some(&uses_of(key, false, true, true, 1)), &chosen_b);
        assert_eq!(pair.valid.load(Relaxed), 1 << B);
        assert!(pair.demote());
        assert!(!pair.demote());
        drop((chosen_b, first));
        assert!(!pair.done());
        // The next list uses A (demoted): A from B, then the pair may go.
        let chosen_a: HashMap<usize, Chosen> = [(key, Chosen { copy: pair.a.clone(), pair: Some(pair.clone()), q: A })].into();
        let carried = sim.real(A, 10, 10, false, Some(&reads), &chosen_a);
        assert_eq!(carried.len(), 1);
        assert!(Arc::ptr_eq(&carried[0].from, &b));
        assert!(!pair.done(), "a carry still reads B");
        drop(carried);
        drop(b);
        assert!(pair.done());
        assert!(!pair.done(), "once");
        drop((chosen_a, pair));
        release(this);
    }

    #[test]
    fn lookups_give_the_recordings_copy() {
        let Some((this, pair, b)) = real_pair() else { return };
        let key = this as usize;
        let a = pair.a.clone();
        let no_b = |_: &HostTexture| -> Option<Arc<HostTexture>> { panic!("B is made") };
        let odd = Slot::default();
        odd.parity.store(1, Relaxed);
        odd.guessed_at.store(9, Relaxed);
        let got = copy_in(&odd, true, key, a.clone(), || Some(pair.clone()), no_b);
        assert!(Arc::ptr_eq(&got, &b));
        // Fixed for the recording, whatever the pair is later.
        let got = copy_in(&odd, true, key, a.clone(), || None, no_b);
        assert!(Arc::ptr_eq(&got, &b));
        // A part cut from it uses the same.
        let part = Slot::default();
        hand_to_always(&odd, &part);
        assert!(Arc::ptr_eq(&copy_in(&part, true, key, a.clone(), || None, no_b), &b));
        // An even recording, and a list not the title's: A.
        let even = Slot::default();
        even.parity.store(0, Relaxed);
        even.guessed_at.store(10, Relaxed);
        assert!(Arc::ptr_eq(&copy_in(&even, true, key, a.clone(), || Some(pair.clone()), no_b), &a));
        let other = Slot::default();
        other.parity.store(1, Relaxed);
        other.guessed_at.store(9, Relaxed);
        assert!(Arc::ptr_eq(&copy_in(&other, false, key, a.clone(), || Some(pair.clone()), no_b), &a));
        // Demoted: a new odd recording gets A; the one that chose B keeps B.
        assert!(pair.demote());
        let late = Slot::default();
        late.parity.store(1, Relaxed);
        late.guessed_at.store(11, Relaxed);
        assert!(Arc::ptr_eq(&copy_in(&late, true, key, a.clone(), || Some(pair.clone()), no_b), &a));
        assert!(Arc::ptr_eq(&copy_in(&odd, true, key, a.clone(), || Some(pair.clone()), no_b), &b));
        drop((odd, part, even, other, late, pair, a, b));
        release(this);
    }

    /// [`hand_to`] without the switch.
    fn hand_to_always(from: &Slot, to: &Slot) {
        to.parity.store(from.parity.load(Relaxed), Relaxed);
        to.guessed_at.store(from.guessed_at.load(Relaxed), Relaxed);
        let chosen = from.chosen.lock().unwrap();
        let mut next = to.chosen.lock().unwrap();
        for (&key, c) in chosen.iter() {
            next.insert(key, Chosen { copy: c.copy.clone(), pair: c.pair.clone(), q: c.q });
        }
    }

    #[test]
    fn a_described_use_refuses_a_pair() {
        let Some(host) = crate::host::host() else { return };
        let Some(this) = target() else { return };
        let key = this as usize;
        let list = host.new_list().expect("a host list");
        // A render target use in the title's list keeps it twinnable; any
        // use in a list not the title's, as a shader read anywhere, does not.
        let make = |this: This, a: &Arc<HostTexture>| Some(Arc::new(Pair::new(this as usize, a.clone(), Class::E1, Ident::default())));
        assert!(crate::resource::host_copy(this).is_some());
        crate::resource::twin_noted(this, &list, 0x80);
        assert_eq!(crate::resource::make_pair(key, make).err(), Some(Refused::Described));
        list.close();
        drop(list);
        release(this);
        // And a texture no list described is twinned.
        let Some(this) = target() else { return };
        assert!(crate::resource::host_copy(this).is_some());
        let pair = crate::resource::make_pair(this as usize, make).expect("a pair");
        assert!(crate::resource::make_pair(this as usize, make).is_err(), "one pair");
        crate::resource::unpair(this as usize, &pair);
        drop(pair);
        release(this);
    }

    /// The prelude's carry with the real barrier code
    /// (`crate::host::HostList::prepare_prelude`, `record_prelude`): copy A
    /// cleared by one list, copied into B before the next, which reads B
    /// back; both copies' tracked states as the lists leave them.
    #[test]
    fn a_prelude_carry_brings_the_stale_copy_up_to_date() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        const RENDER_TARGET: u32 = 0x4;
        const COPY_SOURCE: u32 = 0x800;
        let Some(host) = crate::host::host() else { return };
        let _ = host.log_messages();
        let Some((this, pair, b)) = real_pair() else { return };
        let a = pair.a.clone();
        // List 1: A cleared.
        let first = host.new_list().expect("a host list");
        first.use_copy_for_test(&a, RENDER_TARGET);
        let rtv = host.rtv(Some(&a.texture), None);
        // SAFETY: an open list; a view of a live texture in the state the list has it in.
        unsafe { first.list.ClearRenderTargetView(rtv, &[0.2, 0.4, 0.6, 1.0], None) };
        first.close();
        host.execute(&[&first]);
        assert_eq!(a.state.load(Relaxed), RENDER_TARGET);
        // List 2 reads B, stale: the walk would give its prelude a carry.
        let (cause, from) = carry_step(&pair, B, First::Read, false, false, false).expect("a carry");
        assert_eq!(cause, Cause::History);
        let second = host.new_list().expect("a host list");
        second.use_copy_for_test(&b, COPY_SOURCE);
        let readback: ID3D12Resource = {
            let mut made = None;
            // SAFETY: plain creation of a read-back buffer.
            unsafe {
                host.device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256 * 4,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut made,
                )
            }
            .expect("a read-back buffer");
            made.expect("a read-back buffer")
        };
        // SAFETY: an open list; B is in the copy source state the list
        // starts with; the buffer is ours and lives past the run.
        unsafe {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: b.texture.GetDesc().Format,
                            Width: 4,
                            Height: 4,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let source = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&b.texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            second.list.CopyTextureRegion(&to, 0, 0, 0, &source, None);
        }
        second.frame_twins.carries.lock().unwrap().push_back(vec![Carry { from, to: b.clone() }]);
        second.close();
        host.execute(&[&second]);
        assert_eq!(host.log_messages(), None);
        // A back in its state, B in the one the list leaves it in.
        assert_eq!(a.state.load(Relaxed), RENDER_TARGET);
        assert_eq!(b.state.load(Relaxed), COPY_SOURCE);
        let mut mapped = std::ptr::null_mut();
        // SAFETY: the submission has run; the buffer holds 4 rows of 256 bytes.
        let rows: Vec<[u8; 16]> = unsafe {
            readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 1024 }), Some(&mut mapped)).expect("mapped");
            let rows = (0..4).map(|r| mapped.cast::<u8>().add(r * 256).cast::<[u8; 16]>().read()).collect();
            readback.Unmap(0, Some(&D3D12_RANGE::default()));
            rows
        };
        for row in rows {
            for texel in row.chunks(4) {
                assert_eq!(texel, [51, 102, 153, 255], "{row:?}");
            }
        }
        drop((first, second, pair, a, b));
        release(this);
    }
}
