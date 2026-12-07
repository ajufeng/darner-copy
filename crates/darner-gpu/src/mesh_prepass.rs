//! The host side of the mesh pre-pass (`DARNER_MESH_PREPASS=1`, off by default): the mesh draws
//! of the heaviest mesh programs run as a compute twin, which writes each group's vertices,
//! primitives and indices to a record, and a thin mesh program, which copies its group's record
//! to its outputs (the translator's side, `darner_shader::emit::mesh_prepass`).
//!
//! Why: those programs are 128 lanes of 4,000-6,000 console instructions on about 255 host
//! registers, and the mesh stage keeps about one group per SM in flight (its output memory): a
//! group lives 40-73 us with the cores 4-5 % busy. On an RTX 5080 (`mesh-study-20261207`,
//! `bench-1.txt`, 1,000 draws of such a program into 256x256, the same pixels each way): the
//! mesh program alone 0.70-4.67 ms; all the twins, one barrier, then all the thin draws
//! 0.25-1.63 ms (2.5-3.6 times faster); each draw's twin, a barrier and its thin draw in turn
//! 19.6-47 ms (7-40 times slower). So a barrier is never recorded per draw: a list's draws of
//! programs the pre-pass takes are held back as a run (`crate::draw`'s `prepass`) and recorded
//! together when the run ends.
//!
//! Which programs ([`selected`]): with `DARNER_MESH_PREPASS_ONLY=<hash>[,<hash>...]` those alone;
//! else the ones the study measured ([`START`]) and every mesh program of at least
//! `DARNER_MESH_PREPASS_MIN` console instructions (decoded from its code; 1,000 when unset).
//! Only programs the translator takes (no group memory: all of the game's) and pipelines whose
//! two host pipelines are made; a draw the pre-pass does not take runs its pipeline as it is,
//! after the run it ends.
//!
//! A run ([`Plan`]) puts its draws' records one after the other in one buffer of its own (from
//! the card's scratch pool, given back once the list has run), at most `DARNER_MESH_PREPASS_MB`
//! megabytes (16 when unset, the pool's largest kept size; a run that would pass it ends there
//! and the draw starts the next) and [`RUN_DRAWS`] draws.
//!
//! shortcut: indirect mesh executions are not taken (counted): their group counts are on the
//! card, and their record bases would need the clamp pass to write a prefix sum into each
//! record and a signature with a root constant per pipeline.
//!
//! The counters ([`line`]) are on the frame-rate line with the switch on.
//!
//! The meshlet census (`DARNER_MESH_CENSUS=1`, with the pre-pass on: off by default): every
//! `DARNER_MESH_CENSUS_EVERY`-th run with twins (64 when unset) copies its draws' group 0
//! headers to a read-back, read a couple of seconds later, when its list has long run. A twin
//! writes the console's own output request there (`GS_ALLOC_REQ`: the vertices and primitives
//! the meshlet really has, not the declared maxima the host draws), so the census gives, by
//! program, the groups a draw and the vertices and primitives a group (weighted by groups:
//! [`Row`]). Why: it decides between drawing such programs as a classic vertex program and the
//! pre-pass, whose thin program pays for every vertex and primitive slot of the maxima.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// `DARNER_MESH_PREPASS=1` (off by default).
pub(crate) fn on() -> bool {
    darner_shader::emit::mesh_prepass()
}

/// The programs the study measured (`mesh-study-20261207`), taken whatever their size:
/// `MS_VS_TransformTerrainNormalTint` and its twin program, `MSNC_VS_PropFoliageSkinDeferred`
/// and its three twin programs, `MS_VS_CascadeShadows_drawTexture`.
pub(crate) const START: [&str; 7] = [
    "df4b2c7798c14c90",
    "fbe31916e0abe6e7",
    "89a622617919c92a",
    "2261729d62078bd2",
    "0ac2fafd42617ea0",
    "adc5c689b0552cc2",
    "fee9ff4dc2e5a1ff",
];

/// Console instructions from which a mesh program is taken when no list is given.
const MIN_INSTRUCTIONS: usize = 1000;

/// Draws in a run at most.
pub(crate) const RUN_DRAWS: usize = 512;

/// `DARNER_MESH_PREPASS_ONLY`: the hashes given, if any.
fn only() -> Option<&'static [String]> {
    static ONLY: OnceLock<Option<Vec<String>>> = OnceLock::new();
    ONLY.get_or_init(|| hashes(&std::env::var("DARNER_MESH_PREPASS_ONLY").ok()?)).as_deref()
}

/// The 16-digit hashes of a list, lower case; `None` for a list without one.
fn hashes(value: &str) -> Option<Vec<String>> {
    let listed: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .collect();
    (!listed.is_empty()).then_some(listed)
}

/// `DARNER_MESH_PREPASS_MIN`, else [`MIN_INSTRUCTIONS`].
fn min_instructions() -> usize {
    static MIN: OnceLock<usize> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("DARNER_MESH_PREPASS_MIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(MIN_INSTRUCTIONS)
    })
}

/// `DARNER_MESH_PREPASS_MB` in bytes (1 to 1,024 megabytes; 16 when unset).
pub(crate) fn run_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let mb = std::env::var("DARNER_MESH_PREPASS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        mb.unwrap_or(16).clamp(1, 1024) << 20
    })
}

/// Whether the pre-pass takes the mesh program `hash` of `instructions` console instructions
/// (asked only without a list of hashes).
pub(crate) fn selected(hash: &str, instructions: impl FnOnce() -> usize) -> bool {
    choose(only(), hash, instructions, min_instructions())
}

/// [`selected`]'s rule.
fn choose(only: Option<&[String]>, hash: &str, instructions: impl FnOnce() -> usize, min: usize) -> bool {
    match only {
        Some(listed) => listed.iter().any(|h| h == hash),
        None => START.contains(&hash) || instructions() >= min,
    }
}

/// Where a run puts its draws' records: in one buffer, each draw's after the last's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The records' bytes so far: the next draw's base.
    pub(crate) bytes: u64,
    pub(crate) draws: usize,
}

/// What a run does with a draw ([`Plan::admit`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admit {
    /// Taken: its group 0's record starts at this byte of the run's buffer.
    At(u32),
    /// The run ends first: a run of its own takes it.
    Ends(End),
    /// No run takes it.
    Never(Not),
}

impl Plan {
    /// A draw of `groups` groups of records of `record_bytes` bytes, in a run of at most `room`
    /// bytes and `cap` draws. Its records follow the run's last draw's, so every base is the
    /// sum of the earlier draws' groups times their record bytes (a multiple of 16, as every
    /// record's bytes are).
    pub(crate) fn admit(&mut self, groups: u32, record_bytes: u32, room: u64, cap: usize) -> Admit {
        let need = u64::from(groups) * u64::from(record_bytes);
        if need == 0 || need > room || room > u64::from(u32::MAX) {
            return Admit::Never(Not::TooBig);
        }
        if self.draws >= cap {
            return Admit::Ends(End::Cap);
        }
        if self.bytes + need > room {
            return Admit::Ends(End::Full);
        }
        let base = self.bytes as u32;
        self.bytes += need;
        self.draws += 1;
        Admit::At(base)
    }
}

/// Why a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    /// A title call that records into the list (a draw, dispatch, barrier, copy, clear, query,
    /// the list's close or its reset).
    Recorded,
    /// State set straight onto the list (targets, viewports, scissors, blend factor, stencil
    /// reference, depth bounds, topology): the thin draws keep the state they were made under.
    State,
    /// An indirect execution.
    Indirect,
    /// A mesh draw the pre-pass does not take.
    Mesh,
    /// Its buffer's room: the run is split.
    Full,
    /// Its draws: [`RUN_DRAWS`].
    Cap,
}

/// Why a mesh draw of a pipeline the pre-pass takes ran as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Not {
    /// An indirect execution ([`self`]'s shortcut).
    Indirect,
    /// Its thin pipeline or twin pipeline is not made yet (or was refused).
    Unmade,
    /// Under a sample mask (its masked pixel program is not the thin pipeline's).
    Masked,
    /// Groups in y or z, none, or more in x than a dispatch takes.
    Grid,
    /// More records than a run's buffer holds.
    TooBig,
    /// `DARNER_TABLEFILL`: a table's fill version is the list's latest at the run's end, not
    /// the draw's.
    Tables,
    /// `DARNER_MESH_TEST`.
    Test,
    /// At the run's end: no buffer for its records.
    Buffer,
    /// At the run's end: its twin could not be bound.
    Bind,
}

/// Since the last [`line`]: runs, their draws, twins dispatched, record bytes, runs ended by
/// [`End`], draws not taken by [`Not`]; and pipelines taken since the start.
static RUNS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static ENDS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static NOTS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
static PIPELINES: AtomicU64 = AtomicU64::new(0);

/// A title pipeline the pre-pass takes was first drawn with.
pub(crate) fn pipeline_taken() {
    PIPELINES.fetch_add(1, Relaxed);
}

/// A run of `draws` draws and `bytes` bytes of records ended for `end`.
pub(crate) fn ended(end: End, draws: usize, bytes: u64) {
    RUNS[0].fetch_add(1, Relaxed);
    RUNS[1].fetch_add(draws as u64, Relaxed);
    RUNS[3].fetch_add(bytes, Relaxed);
    ENDS[end as usize].fetch_add(1, Relaxed);
}

/// A twin was dispatched.
pub(crate) fn twin_dispatched() {
    RUNS[2].fetch_add(1, Relaxed);
}

/// A mesh draw of a pipeline the pre-pass takes ran as it is, for `not`.
pub(crate) fn not_taken(not: Not) {
    NOTS[not as usize].fetch_add(1, Relaxed);
}

/// The counters per frame of the last `frames`, with the switch on.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let [runs, draws, twins, bytes] = RUNS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let [recorded, state, indirect, mesh, full, cap] = ENDS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let [not_indirect, not_made, masked, grid, too_big, tables, test, buffer, bind] =
        NOTS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let per_run = if runs > 0.0 { draws / runs } else { 0.0 };
    tracing::info!(
        "mesh pre-pass per frame (DARNER_MESH_PREPASS=1): {} pipelines taken so far; {runs:.1} runs, {draws:.1} draws \
         ({per_run:.1} a run), {twins:.1} twins dispatched, {:.1} MB of records; runs ended by a call that records \
         {recorded:.1}, state set on the list {state:.1}, an indirect execution {indirect:.1}, a mesh draw not taken \
         {mesh:.1}, room (split) {full:.1}, the draw cap {cap:.1}; draws of taken pipelines run as they are: indirect \
         {not_indirect:.1}, pipelines not made {not_made:.1}, sample mask {masked:.1}, grid {grid:.1}, too big \
         {too_big:.1}, DARNER_TABLEFILL {tables:.1}, DARNER_MESH_TEST {test:.1}, no record buffer {buffer:.1}, twin \
         not bound {bind:.1}",
        PIPELINES.load(Relaxed),
        bytes / 1e6,
    );
    census_read(frames).log();
}

// ---- `DARNER_MESH_CENSUS=1` ----

/// `DARNER_MESH_CENSUS=1` (with the pre-pass; off by default).
pub(crate) fn census() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| on() && std::env::var("DARNER_MESH_CENSUS").is_ok_and(|v| v == "1"))
}

/// `DARNER_MESH_CENSUS_EVERY` (64 when unset, at least 1).
fn census_every() -> u64 {
    static EVERY: OnceLock<u64> = OnceLock::new();
    *EVERY.get_or_init(|| {
        std::env::var("DARNER_MESH_CENSUS_EVERY").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(64u64).max(1)
    })
}

/// Whether this run with twins is one the census samples: every [`census_every`]-th.
pub(crate) fn census_due() -> bool {
    static RUNS: AtomicU64 = AtomicU64::new(0);
    census() && RUNS.fetch_add(1, Relaxed) % census_every() == 0
}

/// Bytes of a sampled draw in the census's read-back: its group 0's header, then (an indirect
/// draw's, when those are taken) its clamped record.
pub(crate) const SAMPLE_BYTES: u64 = 32;

/// A taken draw of a sampled run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sample {
    /// Its mesh program's hash.
    pub(crate) program: String,
    /// Its records' base in the run's buffer.
    pub(crate) base: u32,
    /// The groups that have a record: a direct draw's groups.
    pub(crate) slots: u32,
    /// An indirect draw: its groups are in its clamped record (none taken yet).
    pub(crate) indirect: bool,
}

/// What the census knows of a program, from its sampled draws.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Row {
    pub(crate) draws: u64,
    pub(crate) groups: u64,
    /// Groups past an indirect draw's slot.
    pub(crate) overflow: u64,
    /// Draws whose group 0's record carried the draw's mark and the console's request, the
    /// groups they weigh, and their vertices and primitives times those groups.
    pub(crate) requests: u64,
    pub(crate) weight: u64,
    pub(crate) vertices: u64,
    pub(crate) primitives: u64,
}

impl Row {
    /// A sampled draw: `header` its group 0's header as read back, `clamped` an indirect
    /// draw's clamped record (x, y, z).
    pub(crate) fn add(&mut self, s: &Sample, header: [u32; 4], clamped: [u32; 3]) {
        let groups = if s.indirect {
            if clamped[1] == 1 && clamped[2] == 1 { clamped[0] } else { 0 }
        } else {
            s.slots
        };
        self.draws += 1;
        self.groups += u64::from(groups);
        if s.indirect {
            self.overflow += u64::from(groups.saturating_sub(s.slots));
        }
        // (A record of this draw's twin: its mark; one of an earlier draw at that place is
        // another base's, or the same program's.)
        if groups > 0 && header[3] == (s.base | 1) && header[2] >> 31 != 0 {
            let w = u64::from(groups);
            self.requests += 1;
            self.weight += w;
            self.vertices += u64::from(header[2] & 0xFFF) * w;
            self.primitives += u64::from(header[2] >> 12 & 0xFFF) * w;
        }
    }
}

/// A sampled run's read-back and its draws, and when it was recorded.
struct Taken {
    buffer: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    samples: Vec<Sample>,
    at: std::time::Instant,
}

// SAFETY: a host buffer (free-threaded), read only behind the lock.
unsafe impl Send for Taken {}

/// Sampled runs not read yet, and the rows since the last line.
type Rows = std::collections::HashMap<String, Row>;
static CENSUS: Mutex<(Vec<Taken>, Option<Rows>)> = Mutex::new((Vec::new(), None));
static SAMPLED: AtomicU64 = AtomicU64::new(0);

/// A sampled run's read-back `buffer` (copies of [`SAMPLE_BYTES`] a draw, in `samples`' order,
/// recorded into a list), read once its list has long run.
pub(crate) fn census_taken(buffer: windows::Win32::Graphics::Direct3D12::ID3D12Resource, samples: Vec<Sample>) {
    CENSUS.lock().unwrap_or_else(|e| e.into_inner()).0.push(Taken { buffer, samples, at: std::time::Instant::now() });
    SAMPLED.fetch_add(1, Relaxed);
}

/// What [`line`] says of the census.
#[derive(Default)]
struct Census {
    frames: f64,
    sampled: u64,
    rows: Vec<(String, Row)>,
}

impl Census {
    fn log(&self) {
        if !census() {
            return;
        }
        tracing::info!(
            "mesh census (DARNER_MESH_CENSUS=1, every {}th run with twins): {:.2} runs sampled a frame, {} programs read",
            census_every(),
            self.sampled as f64 / self.frames.max(1.0),
            self.rows.len()
        );
        for (program, r) in self.rows.iter().take(24) {
            let per = |x: u64| if r.weight > 0 { x as f64 / r.weight as f64 } else { 0.0 };
            tracing::info!(
                "  mesh census {program}: {} draws sampled, {:.1} groups a draw, {:.1} vertices and {:.1} primitives a \
                 group (the console's request, weighted by groups; {} of the draws told it), {} groups past the slot",
                r.draws,
                r.groups as f64 / r.draws.max(1) as f64,
                per(r.vertices),
                per(r.primitives),
                r.requests,
                r.overflow,
            );
        }
    }
}

/// Reads the sampled runs recorded more than two seconds ago (their lists have run), and gives
/// the rows since the last call, the most groups first.
fn census_read(frames: f64) -> Census {
    use windows::Win32::Graphics::Direct3D12::D3D12_RANGE;
    if !census() {
        return Census::default();
    }
    let mut c = CENSUS.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let (old, young): (Vec<Taken>, Vec<Taken>) =
        std::mem::take(&mut c.0).into_iter().partition(|t| now.duration_since(t.at) >= std::time::Duration::from_secs(2));
    c.0 = young;
    let rows = c.1.get_or_insert_with(Default::default);
    for t in old {
        let len = t.samples.len() * SAMPLE_BYTES as usize;
        let mut at = std::ptr::null_mut();
        let (range, none) = (D3D12_RANGE { Begin: 0, End: len }, D3D12_RANGE::default());
        // SAFETY: a read-back buffer of at least `len` bytes, its copies long done.
        if unsafe { t.buffer.Map(0, Some(&raw const range), Some(&mut at)) }.is_err() || at.is_null() {
            continue;
        }
        for (i, s) in t.samples.iter().enumerate() {
            // SAFETY: inside the mapped range, read as words.
            let word = |k: usize| unsafe { at.cast::<u32>().add(i * SAMPLE_BYTES as usize / 4 + k).read_volatile() };
            let header = [word(0), word(1), word(2), word(3)];
            let clamped = [word(4), word(5), word(6)];
            rows.entry(s.program.clone()).or_default().add(s, header, clamped);
        }
        // SAFETY: mapped above; nothing written.
        unsafe { t.buffer.Unmap(0, Some(&raw const none)) };
    }
    let mut rows: Vec<(String, Row)> = std::mem::take(rows).into_iter().collect();
    rows.sort_by_key(|(_, r)| std::cmp::Reverse(r.groups));
    Census { frames, sampled: SAMPLED.swap(0, Relaxed), rows }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The census: a direct draw's own groups, an indirect draw's from its clamped record
    /// (past its slot counted); the console's request from a marked header, weighted by groups.
    #[test]
    fn census_accounting() {
        let mut row = Row::default();
        let dir = Sample { program: "p".into(), base: 0x2000, slots: 5, indirect: false };
        // 5 groups; 32 vertices, 10 primitives.
        row.add(&dir, [128, 128, 1 << 31 | 10 << 12 | 32, 0x2001], [0; 3]);
        assert_eq!((row.draws, row.groups, row.overflow, row.requests, row.weight), (1, 5, 0, 1, 5));
        assert_eq!((row.vertices, row.primitives), (32 * 5, 10 * 5));
        let ind = Sample { program: "p".into(), base: 0x100, slots: 16, indirect: true };
        // 20 groups clamped, 4 past the slot; 64 vertices, 30 primitives.
        row.add(&ind, [128, 128, 1 << 31 | 30 << 12 | 64, 0x101], [20, 1, 1]);
        assert_eq!((row.draws, row.groups, row.overflow, row.weight), (2, 25, 4, 25));
        assert_eq!(row.vertices, 32 * 5 + 64 * 20);
        // Another draw's record (the mark of another base), or no request: counted, not told.
        row.add(&dir, [128, 128, 1 << 31 | 10 << 12 | 32, 0x3001], [0; 3]);
        row.add(&dir, [128, 128, 0, 0x2001], [0; 3]);
        assert_eq!((row.draws, row.requests, row.weight), (4, 2, 25));
        // An empty indirect draw (its record over the budget is all zeros): no groups, no request.
        row.add(&ind, [0; 4], [0; 3]);
        assert_eq!((row.draws, row.groups, row.requests), (5, 35, 2));
    }

    const ROOM: u64 = 16 << 20;

    #[test]
    fn records_follow_each_other_from_the_run_start() {
        let mut plan = Plan::default();
        // Records of 16,912 bytes (the bench's), then of 4,096.
        assert_eq!(plan.admit(1, 16_912, ROOM, RUN_DRAWS), Admit::At(0));
        assert_eq!(plan.admit(3, 16_912, ROOM, RUN_DRAWS), Admit::At(16_912));
        assert_eq!(plan.admit(2, 4_096, ROOM, RUN_DRAWS), Admit::At(4 * 16_912));
        assert_eq!(plan.admit(1, 4_096, ROOM, RUN_DRAWS), Admit::At(4 * 16_912 + 2 * 4_096));
        assert_eq!(plan, Plan { bytes: 4 * 16_912 + 3 * 4_096, draws: 4 });
    }

    #[test]
    fn every_base_is_the_sum_of_the_draws_before_and_on_16_bytes() {
        let mut plan = Plan::default();
        let draws: Vec<(u32, u32)> = (0..200).map(|i| (1 + i % 4, 16 * (1 + (i * 37) % 1100))).collect();
        let mut sum = 0u64;
        for &(groups, bytes) in &draws {
            match plan.admit(groups, bytes, ROOM, RUN_DRAWS) {
                Admit::At(base) => {
                    assert_eq!(u64::from(base), sum);
                    assert_eq!(base % 16, 0);
                    sum += u64::from(groups) * u64::from(bytes);
                }
                other => panic!("{other:?} at {sum}"),
            }
        }
    }

    #[test]
    fn a_full_run_ends_and_the_next_takes_the_draw() {
        let mut plan = Plan::default();
        let room = 3 * 16_912;
        assert_eq!(plan.admit(2, 16_912, room, RUN_DRAWS), Admit::At(0));
        // Two more groups do not fit: the run ends, and is not changed.
        assert_eq!(plan.admit(2, 16_912, room, RUN_DRAWS), Admit::Ends(End::Full));
        assert_eq!(plan, Plan { bytes: 2 * 16_912, draws: 1 });
        // One does.
        assert_eq!(plan.admit(1, 16_912, room, RUN_DRAWS), Admit::At(2 * 16_912));
        // A new run takes the two from its start.
        let mut next = Plan::default();
        assert_eq!(next.admit(2, 16_912, room, RUN_DRAWS), Admit::At(0));
    }

    #[test]
    fn the_draw_cap_ends_a_run() {
        let mut plan = Plan::default();
        for i in 0..3 {
            assert_eq!(plan.admit(1, 16, ROOM, 3), Admit::At(16 * i));
        }
        assert_eq!(plan.admit(1, 16, ROOM, 3), Admit::Ends(End::Cap));
        assert_eq!(plan.draws, 3);
    }

    #[test]
    fn a_draw_no_run_holds_is_never_taken() {
        let mut plan = Plan::default();
        assert_eq!(plan.admit(1000, 16_912, ROOM, RUN_DRAWS), Admit::Never(Not::TooBig));
        assert_eq!(plan.admit(0, 16_912, ROOM, RUN_DRAWS), Admit::Never(Not::TooBig));
        // (Nor in a run of more room than a base can name.)
        assert_eq!(plan.admit(1, 16, 8 << 30, RUN_DRAWS), Admit::Never(Not::TooBig));
        assert_eq!(plan, Plan::default());
    }

    #[test]
    fn the_programs_taken() {
        let listed = hashes("DF4B2C7798C14C90, nonsense,89a622617919c92a").expect("two hashes");
        assert_eq!(listed, ["df4b2c7798c14c90", "89a622617919c92a"]);
        assert_eq!(hashes(" , x"), None);
        // A list: those alone, whatever their size.
        assert!(choose(Some(&listed), "89a622617919c92a", || 0, 1000));
        assert!(!choose(Some(&listed), "fee9ff4dc2e5a1ff", || 9000, 1000));
        // None: the measured ones, and the big ones.
        assert!(choose(None, "fee9ff4dc2e5a1ff", || 500, 1000));
        assert!(choose(None, "0123456789abcdef", || 1000, 1000));
        assert!(!choose(None, "0123456789abcdef", || 999, 1000));
    }
}
