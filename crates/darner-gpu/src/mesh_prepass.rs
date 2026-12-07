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

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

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
}

#[cfg(test)]
mod tests {
    use super::*;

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
