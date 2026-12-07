//! A host queue of compute type beside the direct queue, for the title's
//! compute queues (`DARNER_ASYNC_QUEUE=serial`, `=1`, `=check`; off by
//! default).
//!
//! Why: at native 1440p the card is mostly idle (SM issue about 24 %, about
//! 10 of 48 warps an SM; `scarlett-results/native-20261207`), and the
//! title's own async compute (kept on with more than five recording
//! threads, `DARNER_TITLE_ASYNC_COMPUTE=1`) could fill the latency-bound
//! drawing stretches, as it does on the console, if it ran on a queue of its
//! own. `super::compute_queue` (`DARNER_COMPUTE_QUEUE=1`) is a second
//! *direct* queue that the direct queue waits for behind every submission:
//! no overlap by construction. `super::two_queues` (`=plan`) only counts.
//!
//! S1, compute lists ([`compute_lists`]): a recording of a title compute
//! queue's list (`crate::list::thin`, `DARNER_THIN=1`) records into a host
//! list of compute type, with allocators of that type
//! (`crate::allocators::COMPUTE`). D3D12 runs a list only on a queue of its
//! own type (`ExecuteCommandLists` with a compute list on a direct queue is
//! refused, the debug layer's EXECUTECOMMANDLISTS_WRONGTYPE), so those lists
//! go to the compute queue made here. A compute list may name only compute
//! states (`super::two_queues::COMPUTE_STATES`) and may not draw, clear
//! targets, set graphics state, run occlusion queries or the upscaler.
//! What the layer records follows from the title's call, so the recording is
//! cut before the first call that may record such a thing, at the call's
//! start, where nothing of it is recorded yet (`crate::list::type_cut`, the
//! cut at waits for memory values without a wait): the part so far stays a
//! compute list, the rest of the recording goes to a direct list. Reads of
//! textures are recorded in the non-pixel read state alone in a compute list
//! (`super::HostList::settle`, `super::HostList::transition`). The preludes
//! that move textures to the states a list assumes are direct lists, run
//! before it. Cuts are counted by cause ([`Cut`]); anything not legal on a
//! compute list that still reaches one is counted too ([`illegal`]), and
//! should stay 0.
//!
//! S2, two fences: a submission whose last list ran on the compute queue
//! signals its value on the compute queue's fence ([`Queues::ended`]); the
//! values that ended there are kept ([`Book`]), and the value every
//! submission up to which has run is [`completed_value`]: the longest run of
//! values whose own queue's fence has reached them. Flights land by it
//! (`super::relay_worker`, `super::Host::fence_reached`).
//!
//! `=serial`: nothing overlaps. Every submission goes to the queues in the
//! order its lists have today, one queue at a time: where the next lists are
//! on the other queue, that queue waits on the card for a value the first
//! one signals behind what it was given ([`send`]). Behind a submission that
//! ends on the compute queue the direct queue waits for it and signals the
//! host fence as before, so the host fence still means "every submission up
//! to this value has run" and every wait, landing, retirement, settle and
//! present that reads it holds as it did. The whole sequence of a
//! submission with compute lists is put on the queues under [`ORDER`], which
//! every other send of the layer to the direct queue takes too
//! (`super::compute_queue::to_queue`): no other work of the layer lands on
//! the direct queue between a submission's parts, so the card runs what it
//! ran before in the order it ran it, only on two engines.
//!
//! S3, `=1` (and `=check`): the two queues overlap, and wait for each other
//! only where something asks ([`Planner`]). Every submission goes through
//! [`send`] under [`ORDER`], in value order, and is planned there:
//!
//! - I1. A part keeps its list type's queue, and each queue the order the
//!   submissions were given in. The parts of one submission run one after
//!   the other: where the queue changes inside it, the next part waits for
//!   the one before (the compute part for everything on the direct queue,
//!   its preludes among it; a direct part for everything on the compute
//!   queue).
//! - I2. A title wait passed on the CPU because a flight in the air writes
//!   what it waits for: a bottom-of-pipe value (`super::late_met_known`) is
//!   that flight's ([`passed`]); a title fence signalled in the line
//!   (`super::late_fence_known`) stands behind every flight put in the line
//!   before it, of whichever title queue, so it is every flight up to the
//!   last one before it ([`passed_through`]), as on one queue. Every later
//!   submission whose first part is on the other queue waits on the card
//!   for the latest such flight that ended there, until it has landed.
//!   (Which title queue passed the wait is not known there, so submissions
//!   of other title queues wait too while it is in the air: more waits than
//!   needed, none missing.) The flight is always sent by then: values are
//!   sent in the order they are given, and the flight's is lower. Waits met
//!   by what has landed need nothing: their submission is held on the CPU
//!   until then, as before.
//! - I3. Work of the layer's own on the direct queue: before every send of
//!   the layer to the direct queue outside [`send`] (lists, tile mappings,
//!   waits; `super::compute_queue::to_queue`, [`order_for`]) the direct
//!   queue waits for everything given to the compute queue so far, and the
//!   next submission whose first part is a compute part waits for
//!   everything on the direct queue. So do submissions with work of the
//!   layer's own in their lists (preludes with uploads, steps on the card,
//!   fills beside or put off, blocks left on the card, copies in the card's
//!   memory and their compare: `super::compute_queue::KEPT_STEPS` and the
//!   rest; not read-backs and depth twins, which touch only textures the
//!   lists name, I4, and which a compute list never holds): a direct one
//!   waits for everything on the compute queue first, and a compute one for
//!   everything on the direct queue. This is CNF-Larp's rule (its
//!   `queues.rs`): the layer's sends stay on the direct queue, each behind
//!   every compute flight the card may still run, and compute lists behind
//!   every send before them.
//! - I4. A texture a submission's lists name that the other queue's last
//!   flight naming it has not finished: the submission's first part waits
//!   for that flight's end (states are moved per texture in submission
//!   order, and one queue at a time may write a resource).
//! - I5. Flights land in the line's order, by [`completed_value`]: the
//!   longest run of values that have run on their own queue. The direct
//!   queue signals the host fence with every value, also of a submission
//!   that ended on the compute queue (with no wait there: the host fence
//!   now means "the direct queue's parts up to this value have run"); the
//!   compute queue signals its fence (`done`, its own count) behind each of
//!   its parts, and the values that ended there are kept with that count
//!   ([`Planner::book`]).
//! - I6. Host objects (lists, allocators, upload memory, retired objects)
//!   come back once their submission has landed, as before: by the same
//!   prefix.
//! - I7. CPU waits for a value wait for both queues ([`wait_compute`] after
//!   the host fence: `super::wait_host_fence`, `super::Host::settle`,
//!   `crate::gpu_owned`, the fills put off to the card's turn). No GPU wait
//!   of the layer's waits on the host fence for a flight.
//! - I8. Submissions of ours (the present's copy, synchronous submissions,
//!   anything sent with no title queue): their first part waits for
//!   everything on the compute queue; a synchronous one's end waits for its
//!   compute part, so the host fence covers all of it.
//!
//! `=check` adds a check on the CPU ([`Check`]): every two flights that may
//! run at once (no chain of waits between their parts) are looked at for a
//! texture both name and for title memory one writes (declared writes) that
//! the other reads (refreshes) or writes; views picked from a heap are not
//! known there and are counted apart. A frame line says how many pairs were
//! found; the first are logged by name. And the parts are timed on the card
//! (`DARNER_ASYNC_QUEUE_STAMPS=0`: not): a timestamp before and after each
//! part, put on each queue's clock by its own calibration, for "the compute
//! queue was busy X ms a frame, Y ms of it beside the direct queue's
//! submissions".

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
use windows::core::Interface;

pub(crate) use super::two_queues::Engine;

/// What `DARNER_ASYNC_QUEUE` asks of the second host queue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Off,
    /// `serial`: today's order, on two engines (S1, S2).
    Serial,
    /// `1`: the two queues overlap, ordered where something asks (S3).
    Overlap,
    /// `check`: as `1`, with the check of what may run at once ([`Check`]).
    Check,
}

pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("DARNER_ASYNC_QUEUE").as_deref().map(str::trim) {
        Ok("serial") => Mode::Serial,
        Ok("1") => Mode::Overlap,
        Ok("check") => Mode::Check,
        _ => Mode::Off,
    })
}

/// Whether the title's compute queues get a host compute queue
/// (`DARNER_ASYNC_QUEUE=serial`, `=1` or `=check`; off by default).
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

/// Whether the two queues overlap (`=1`, `=check`).
pub(crate) fn overlap() -> bool {
    matches!(mode(), Mode::Overlap | Mode::Check)
}

/// Whether what may run at once is checked (`=check`).
pub(crate) fn checking() -> bool {
    mode() == Mode::Check
}

/// The switch as set, for the log.
fn named() -> &'static str {
    match mode() {
        Mode::Serial => "DARNER_ASYNC_QUEUE=serial",
        Mode::Check => "DARNER_ASYNC_QUEUE=check",
        _ => "DARNER_ASYNC_QUEUE=1",
    }
}

/// Whether a title compute list's recording goes to a host compute list:
/// with [`on`], once the compute queue is made, with thin lists (only
/// their translation cuts a recording at a call's start), and without the
/// aliased targets (`DARNER_ALIAS_TARGETS`, whose activations discard render
/// targets in whatever list uses them).
pub(crate) fn compute_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // (The queue first, each time: asked before it is made, nothing is kept.)
    if !on() || queues().is_none() {
        return false;
    }
    *ON.get_or_init(|| {
        let thin = crate::list::thin::wanted();
        let aliased = crate::alias_rt::on();
        if !thin || aliased {
            tracing::warn!(
                thin,
                aliased,
                "{}: the title's compute lists stay direct lists (they need DARNER_THIN=1 and no DARNER_ALIAS_TARGETS); the \
                 compute queue is made and stays unused",
                named()
            );
        }
        thin && !aliased
    })
}

/// The host list type a title list of type `kind` records into.
pub(crate) fn engine_for(kind: u32) -> Engine {
    const TITLE_COMPUTE: u32 = 2;
    if kind == TITLE_COMPUTE && compute_lists() { Engine::Compute } else { Engine::Direct }
}

/// The D3D12 type of host lists of `engine`, and its allocators' kind
/// (`crate::allocators`).
pub(crate) fn list_type(engine: Engine) -> D3D12_COMMAND_LIST_TYPE {
    match engine {
        Engine::Direct => D3D12_COMMAND_LIST_TYPE_DIRECT,
        Engine::Compute => D3D12_COMMAND_LIST_TYPE_COMPUTE,
    }
}

pub(crate) fn allocator_kind(engine: Engine) -> usize {
    match engine {
        Engine::Direct => crate::allocators::DIRECT,
        Engine::Compute => crate::allocators::COMPUTE,
    }
}

/// `state` as a compute list may name it: a read of shaders is the
/// non-pixel one alone (no pixel shader runs in a compute list). Other
/// bits a compute list may not name are left, and counted when recorded
/// ([`illegal`]).
pub(crate) fn compute_state(state: u32) -> u32 {
    const NON_PIXEL: u32 = 0x40;
    const PIXEL: u32 = 0x80;
    if state & PIXEL != 0 { (state & !PIXEL) | NON_PIXEL } else { state }
}

/// Whether a compute list may name `state` in a barrier.
pub(crate) fn compute_legal(state: u32) -> bool {
    state & !super::two_queues::COMPUTE_STATES == 0
}

/// Why a compute recording went on in a direct list ([`cut`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cut {
    /// A draw, a mesh dispatch, a target, a viewport or any other graphics
    /// state, a resolve, a clear of a target or depth.
    Graphics = 0,
    /// A pipeline that is not a compute pipeline.
    Pipeline,
    /// An indirect execution whose signature is not of dispatches.
    Indirect,
    /// A copy of textures (depth and multisampled ones copy only on a
    /// direct queue).
    TextureCopy,
    /// A query (occlusion queries are not allowed on compute lists; the
    /// others are cut too, for now).
    Query,
    /// Work of the layer's own (the upscaler, frame generation's inputs).
    External,
    /// A depth texture with a colour twin used in the list (its copies go
    /// through a drawn pass).
    Twin,
    /// A barrier of the title's to a state a compute list may not name.
    State,
    /// A call not known to be fine on a compute list.
    Other,
}
const CUTS: usize = 9;
const CUT_NAMES: [&str; CUTS] =
    ["graphics", "pipeline", "indirect", "texture copy", "query", "external", "twin", "state", "other"];

/// Counters since the last line, by place.
static STATS: [AtomicU64; 9 + CUTS] = [const { AtomicU64::new(0) }; 9 + CUTS];
/// Submissions that had compute lists, and of them those that ended on
/// the compute queue.
const SUBMISSIONS: usize = 0;
const ENDED: usize = 1;
/// Lists sent to the compute queue and to the direct queue in those
/// submissions.
const COMPUTE_SENT: usize = 2;
const DIRECT_SENT: usize = 3;
/// Waits on the card between the queues: the compute queue for the direct
/// one, the direct one for the compute one (the end's included).
const WAIT_COMPUTE: usize = 4;
const WAIT_DIRECT: usize = 5;
/// Compute host lists recorded (at their reset), and recordings that began
/// in a direct list because their first call was cut.
const RECORDED: usize = 6;
/// Barriers recorded into a compute list naming a state it may not name.
const ILLEGAL: usize = 7;
/// Sends of the layer to the direct queue that waited for [`ORDER`].
const ORDERED: usize = 8;
const CUT_AT: usize = 9;

/// A recording of a compute list was cut for `why` ([`Cut`]).
pub(crate) fn cut(why: Cut) {
    STATS[CUT_AT + why as usize].fetch_add(1, Relaxed);
}

/// A compute host list began a recording.
pub(crate) fn recorded() {
    STATS[RECORDED].fetch_add(1, Relaxed);
}

/// A barrier naming a state not allowed on compute lists was recorded into
/// one (`crate::barstat`): counted, and logged once with the states.
pub(crate) fn illegal(before: u32, after: u32) {
    if STATS[ILLEGAL].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            before = format_args!("{before:#x}"),
            after = format_args!("{after:#x}"),
            "{}: a compute list recorded a barrier to a state it may not name (logged once; counted on the line)",
            named()
        );
    }
}

/// The values the card has run, by queue ([`completed_value`]): those of
/// submissions that ended on the compute queue, ascending, as long as they
/// can matter. Every other value ended on the direct queue. (`=serial`.)
#[derive(Default, Debug)]
pub(crate) struct Book {
    compute: VecDeque<u64>,
}

impl Book {
    /// The submission of `value` ended on the compute queue.
    pub(crate) fn ended_on_compute(&mut self, value: u64) {
        // (Sent in value order; kept sorted if ever not.)
        match self.compute.back() {
            Some(&last) if last >= value => {
                let at = self.compute.partition_point(|&v| v < value);
                if self.compute.get(at) != Some(&value) {
                    self.compute.insert(at, value);
                }
            }
            _ => self.compute.push_back(value),
        }
    }

    /// The highest value up to which every submission has run, with the
    /// direct queue's fence at `direct` and the compute queue's at
    /// `compute`: the run from the start of values whose own queue has
    /// reached them. A value ended on the compute queue counts once the
    /// compute fence is there, whatever the direct fence says, and the other
    /// way round. What can no longer matter is let go.
    pub(crate) fn finished_prefix(&mut self, direct: u64, compute: u64) -> u64 {
        // The first value on the compute queue not reached.
        let waiting = self.compute.iter().copied().find(|&v| v > compute).unwrap_or(u64::MAX);
        // The first value on the direct queue not reached: past `direct`,
        // over the values that are the compute queue's.
        let mut next = direct.saturating_add(1);
        for &v in &self.compute {
            if v < next {
                continue;
            }
            if v == next {
                next = next.saturating_add(1);
            } else {
                break;
            }
        }
        let prefix = waiting.min(next) - 1;
        // Values both fences are past say nothing any more.
        let past = direct.min(compute);
        while self.compute.front().is_some_and(|&v| v <= past) {
            self.compute.pop_front();
        }
        prefix
    }

    #[cfg(test)]
    fn kept(&self) -> usize {
        self.compute.len()
    }
}

/// Why one queue waits for the other on the card (`=1`; [`Planner`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Why {
    /// The next part of the same submission, on the other queue (I1).
    Part = 0,
    /// A send of the layer's own to the direct queue (I3, [`order_for`]).
    Send,
    /// Work of the layer's own in the submission's lists, or on the direct
    /// queue since the compute queue last waited for it (I3).
    Layer,
    /// A submission of ours (I8).
    Ours,
    /// A title wait passed for what a flight in the air writes (I2).
    Value,
    /// A texture both queues name (I4).
    Texture,
    /// The end of a synchronous submission (I8).
    End,
}
const WHYS: usize = 7;
const WHY_NAMES: [&str; WHYS] = ["within a submission", "the layer's sends", "layer work", "ours", "a value or fence", "a texture", "a synchronous end"];

/// Where a flight is done: the queue it ended on, the value of the signal
/// behind it there (the host fence's on the direct queue, the compute
/// fence's on the compute queue), and how many parts that queue had been
/// given at that signal (for [`Check`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct End {
    pub(crate) engine: Engine,
    pub(crate) value: u64,
    pub(crate) at: u64,
}

/// A part of a submission as planned: its queue, its place among that
/// queue's parts (from 1), and the place among the other queue's parts that
/// its queue waits behind when it begins.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Part {
    pub(crate) engine: Engine,
    pub(crate) at: u64,
    pub(crate) behind: u64,
}

/// What [`send`] does, in order.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Op {
    /// The lists of the range, on the queue.
    Run(std::ops::Range<usize>, Engine),
    /// The compute queue signals its fence (`done`) with the value.
    SignalCompute(u64),
    /// The direct queue signals a mark (`mark`).
    Mark(u64),
    /// The direct queue signals the host fence with the submission's value.
    SignalHost(u64),
    /// The direct queue waits for the compute fence.
    DirectWaits(u64, Why),
    /// The compute queue waits for the host fence.
    ComputeWaitsHost(u64, Why),
    /// The compute queue waits for a mark.
    ComputeWaitsMark(u64, Why),
}

/// What the planner is told of a submission.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shape<'a> {
    /// Its number among the submissions started (0: a synchronous one,
    /// not remembered: it is waited for before anything follows it).
    pub(crate) number: u64,
    /// The title queue's list type; `None`: ours.
    pub(crate) title: Option<u32>,
    /// Work of the layer's own in its lists (I3).
    pub(crate) layer: bool,
    /// Waited for on the host fence by the CPU (I8).
    pub(crate) sync: bool,
    /// The host textures its lists name.
    pub(crate) textures: &'a [usize],
}

/// A planned submission.
#[derive(Debug)]
pub(crate) struct Planned {
    pub(crate) ops: Vec<Op>,
    pub(crate) parts: Vec<Part>,
    pub(crate) end: End,
}

/// How many submissions the planner remembers by number (a frame has some
/// thirty; a flight older than this has landed long since).
const REMEMBERED: usize = 4096;

fn other(engine: Engine) -> Engine {
    match engine {
        Engine::Direct => Engine::Compute,
        Engine::Compute => Engine::Direct,
    }
}

/// The order between the two queues with overlap (`=1`): what each
/// submission waits for, and the values that say what has run. Pure: the
/// ops it gives are put on the queues by [`send`]. Its rules are I1-I8 of
/// the module's notes.
#[derive(Default, Debug)]
pub(crate) struct Planner {
    /// The last value signalled on the compute fence, and the compute parts
    /// given by then.
    cseq: u64,
    cseq_at: u64,
    /// Parts given to each queue.
    sent: [u64; 2],
    /// The last mark signalled on the direct queue, the host value and the
    /// direct parts given by then.
    marks: u64,
    mark_host: u64,
    mark_at: u64,
    /// The last value signalled on the host fence.
    host: u64,
    /// Something went to the direct queue since the last mark.
    direct_new: bool,
    /// Work of the layer's own went to the direct queue since the compute
    /// queue last waited for everything there.
    layer_since: bool,
    /// What each queue waits behind already: the direct queue the compute
    /// fence at this value; the compute queue the host fence and the marks.
    d_waited: u64,
    c_waited_host: u64,
    c_waited_mark: u64,
    /// The other queue's parts each queue waits behind (for [`Check`]).
    behind: [u64; 2],
    /// Submissions that ended on the compute queue: value, and the compute
    /// fence's value behind them; ascending in both.
    book: VecDeque<(u64, u64)>,
    /// The submissions lately: number and end.
    recent: VecDeque<(u64, End)>,
    /// The last submission that named each texture, by the queue it ended
    /// on.
    textures: HashMap<usize, [Option<(u64, End)>; 2]>,
    /// Flights a title wait was passed for, until they land (I2); and the
    /// last flight every one up to which a title wait was passed for.
    passed: Vec<u64>,
    passed_through: u64,
}

impl Planner {
    fn all_compute(&self) -> Option<End> {
        (self.cseq > 0).then_some(End { engine: Engine::Compute, value: self.cseq, at: self.cseq_at })
    }

    fn signal_compute(&mut self, ops: &mut Vec<Op>) -> End {
        self.cseq += 1;
        self.cseq_at = self.sent[Engine::Compute as usize];
        ops.push(Op::SignalCompute(self.cseq));
        End { engine: Engine::Compute, value: self.cseq, at: self.cseq_at }
    }

    fn direct_waits(&mut self, ops: &mut Vec<Op>, end: End, why: Why) {
        if end.value > self.d_waited {
            ops.push(Op::DirectWaits(end.value, why));
            self.d_waited = end.value;
        }
        let behind = &mut self.behind[Engine::Direct as usize];
        *behind = (*behind).max(end.at);
    }

    fn compute_waits_host(&mut self, ops: &mut Vec<Op>, end: End, why: Why) {
        if end.value > self.c_waited_host {
            ops.push(Op::ComputeWaitsHost(end.value, why));
            self.c_waited_host = end.value;
        }
        let behind = &mut self.behind[Engine::Compute as usize];
        *behind = (*behind).max(end.at);
    }

    /// The compute queue waits for everything given to the direct queue.
    fn compute_waits_all(&mut self, ops: &mut Vec<Op>, why: Why) {
        if self.direct_new {
            self.marks += 1;
            ops.push(Op::Mark(self.marks));
            self.mark_host = self.host;
            self.mark_at = self.sent[Engine::Direct as usize];
            self.direct_new = false;
        }
        if self.marks > self.c_waited_mark {
            ops.push(Op::ComputeWaitsMark(self.marks, why));
            self.c_waited_mark = self.marks;
            self.c_waited_host = self.c_waited_host.max(self.mark_host);
            let behind = &mut self.behind[Engine::Compute as usize];
            *behind = (*behind).max(self.mark_at);
        }
        self.layer_since = false;
    }

    /// The end of the remembered submission `number`.
    fn end_of(&self, number: u64) -> Option<End> {
        self.recent.iter().rev().find(|r| r.0 == number).map(|r| r.1)
    }

    /// A send of the layer's own to the direct queue (I3): the compute
    /// fence's value the direct queue waits for first, if it has to.
    pub(crate) fn layer_send(&mut self) -> Option<u64> {
        let mut ops = Vec::new();
        if let Some(all) = self.all_compute() {
            self.direct_waits(&mut ops, all, Why::Send);
        }
        self.layer_since = true;
        self.direct_new = true;
        ops.into_iter().find_map(|op| match op {
            Op::DirectWaits(value, _) => Some(value),
            _ => None,
        })
    }

    /// Plans submission `value` of the calls `calls` (each a range of its
    /// lists and its queue, [`calls`]); `finished`: the submissions up to
    /// this number have landed; `passed`: flights a title wait was passed
    /// for since the last submission, and the last flight every one up to
    /// which one was passed for ([`Passed`]).
    pub(crate) fn plan(
        &mut self,
        calls: &[(std::ops::Range<usize>, Engine)],
        value: u64,
        s: &Shape,
        finished: u64,
        passed: &Passed,
    ) -> Planned {
        let mut ops = Vec::new();
        for &n in &passed.flights {
            if n > finished && !self.passed.contains(&n) {
                self.passed.push(n);
            }
        }
        self.passed.retain(|&n| n > finished);
        self.passed_through = self.passed_through.max(passed.through);
        let ours = s.title.is_none();
        let first = calls.first().map_or(Engine::Direct, |c| c.1);
        let away = other(first);
        // What its first part comes behind on the other queue (I2, I4): the
        // latest such end.
        let mut need: Option<(End, Why)> = None;
        let mut behind = |end: End, why: Why| {
            if end.engine == away && need.is_none_or(|(e, _)| end.value > e.value) {
                need = Some((end, why));
            }
        };
        for &n in &self.passed {
            if let Some(end) = self.end_of(n) {
                behind(end, Why::Value);
            }
        }
        if self.passed_through > finished {
            // The latest flight up to it on the other queue: that queue ran
            // the ones before it first.
            let through = self.passed_through;
            let latest = self
                .recent
                .iter()
                .rev()
                .take_while(|r| r.0 > finished)
                .filter(|r| r.0 <= through && r.1.engine == away)
                .map(|r| r.1)
                .max_by_key(|e| e.value);
            if let Some(end) = latest {
                behind(end, Why::Value);
            }
        }
        for t in s.textures {
            if let Some((n, end)) = self.textures.get(t).and_then(|e| e[away as usize])
                && n > finished
            {
                behind(end, Why::Texture);
            }
        }
        match first {
            Engine::Direct => {
                // Everything on the compute queue covers the rest (I3, I8).
                if (ours || s.layer)
                    && let Some(all) = self.all_compute()
                {
                    need = Some((all, if ours { Why::Ours } else { Why::Layer }));
                }
                if let Some((end, why)) = need {
                    self.direct_waits(&mut ops, end, why);
                }
            }
            Engine::Compute => {
                if ours || s.layer || self.layer_since {
                    self.compute_waits_all(&mut ops, if ours { Why::Ours } else { Why::Layer });
                }
                if let Some((end, why)) = need {
                    self.compute_waits_host(&mut ops, end, why);
                }
            }
        }
        // The parts, each behind the one before (I1).
        let mut parts = Vec::with_capacity(calls.len());
        let mut on: Option<Engine> = None;
        for (range, engine) in calls {
            let engine = *engine;
            if on.is_some_and(|prev| prev != engine) {
                match engine {
                    Engine::Compute => self.compute_waits_all(&mut ops, Why::Part),
                    Engine::Direct => {
                        let end = self.signal_compute(&mut ops);
                        self.direct_waits(&mut ops, end, Why::Part);
                    }
                }
            }
            self.sent[engine as usize] += 1;
            if engine == Engine::Direct {
                self.direct_new = true;
            }
            parts.push(Part { engine, at: self.sent[engine as usize], behind: self.behind[engine as usize] });
            ops.push(Op::Run(range.clone(), engine));
            on = Some(engine);
        }
        // Its end (I5): the compute fence behind a compute part, the host
        // fence on the direct queue always.
        let mut end = None;
        if on == Some(Engine::Compute) {
            let ended = self.signal_compute(&mut ops);
            if s.sync {
                self.direct_waits(&mut ops, ended, Why::End);
            } else {
                self.book.push_back((value, ended.value));
                end = Some(ended);
            }
        }
        ops.push(Op::SignalHost(value));
        self.host = value;
        let end = end.unwrap_or(End { engine: Engine::Direct, value, at: self.sent[Engine::Direct as usize] });
        if (ours || s.layer) && on != Some(Engine::Compute) {
            self.layer_since = true;
        }
        if s.number != 0 {
            self.recent.push_back((s.number, end));
            if self.recent.len() > REMEMBERED {
                self.recent.pop_front();
            }
            for &t in s.textures {
                self.textures.entry(t).or_default()[end.engine as usize] = Some((s.number, end));
            }
            if self.textures.len() > 4 * REMEMBERED {
                self.textures.retain(|_, e| e.iter().flatten().any(|(n, _)| *n > finished));
            }
        }
        Planned { ops, parts, end }
    }

    /// The highest value up to which every submission has run, with the
    /// host fence at `host` and the compute fence at `compute` (I5). What
    /// the compute fence is past is let go.
    pub(crate) fn prefix(&mut self, host: u64, compute: u64) -> u64 {
        while self.book.front().is_some_and(|&(_, s)| s <= compute) {
            self.book.pop_front();
        }
        match self.book.front() {
            Some(&(v, _)) => host.min(v.saturating_sub(1)),
            None => host,
        }
    }

    /// The compute fence's value behind every submission up to `value`
    /// that ended on the compute queue (0: none left to wait for).
    pub(crate) fn seq_at(&self, value: u64) -> u64 {
        self.book.iter().take_while(|&&(v, _)| v <= value).last().map_or(0, |&(_, s)| s)
    }
}

/// The compute queue, its fences, and what [`send`] keeps between calls.
pub(crate) struct Queues {
    compute: ID3D12CommandQueue,
    /// Signalled on the compute queue behind its part of a submission where
    /// the direct queue's next part waits for it; with `=1` behind every
    /// part ([`Planner`]).
    done: ID3D12Fence,
    /// Signalled on the direct queue where the compute queue's next part
    /// waits for everything sent there.
    mark: ID3D12Fence,
    /// Signalled on the compute queue with a submission's value when the
    /// submission ends there (S2, [`Book`]; `=serial`).
    ended: ID3D12Fence,
    /// The direct queue (its interface pointer), for [`order_for`].
    main: usize,
    /// The direct queue, for its clock ([`line`]).
    main_queue: ID3D12CommandQueue,
    /// `=1`: the timestamps around the parts ([`Stamps`]).
    stamps: Option<Stamps>,
    state: Mutex<State>,
}

// SAFETY: D3D12 queues, fences, query heaps and closed lists are
// free-threaded; the mapping of the stamps is read under `state`.
unsafe impl Send for Queues {}
// SAFETY: as above.
unsafe impl Sync for Queues {}

#[derive(Default)]
struct State {
    /// The last values signalled on `done` and `mark` (`=serial`).
    done: u64,
    marks: u64,
    book: Book,
    /// `=1`.
    plan: Planner,
    ring: StampRing,
    check: Check,
}

static QUEUES: OnceLock<Option<Queues>> = OnceLock::new();

/// Held while a submission is put on the queues (with compute lists, or
/// any with `=1`), and by every other send of the layer to the direct queue
/// while it is put there ([`order_for`]).
static ORDER: Mutex<()> = Mutex::new(());

fn queues() -> Option<&'static Queues> {
    if !on() {
        return None;
    }
    QUEUES.get().and_then(Option::as_ref)
}

/// Makes the compute queue beside `main`, with [`on`] (once). Without
/// it, or if it cannot be made, everything stays on `main` as before.
pub(crate) fn init(device: &ID3D12Device, main: &ID3D12CommandQueue) {
    if !on() {
        return;
    }
    QUEUES.get_or_init(|| {
        // SAFETY: plain object creation on a live device.
        let made = unsafe {
            (|| -> windows::core::Result<(ID3D12CommandQueue, [ID3D12Fence; 3])> {
                let compute: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    ..Default::default()
                })?;
                let fence = || device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE);
                Ok((compute, [fence()?, fence()?, fence()?]))
            })()
        };
        match made {
            Ok((compute, [done, mark, ended])) => {
                // SAFETY: naming our own object.
                unsafe {
                    let _ = compute.SetName(if overlap() {
                        windows::core::w!("darner title compute queue (overlapping)")
                    } else {
                        windows::core::w!("darner title compute queue (serial)")
                    });
                }
                let stamps = (overlap() && crate::toggled!("DARNER_ASYNC_QUEUE_STAMPS"))
                    .then(|| make_stamps(device).inspect_err(|e| tracing::warn!(error = %e, "{}: the parts are not timed on the card", named())).ok())
                    .flatten();
                if overlap() {
                    tracing::info!(
                        stamps = stamps.is_some(),
                        check = checking(),
                        "{}: the title's compute lists record as host compute lists and run on a compute queue beside the direct \
                         queue; the queues wait for each other only where something asks",
                        named()
                    );
                } else {
                    tracing::info!(
                        "DARNER_ASYNC_QUEUE=serial: the title's compute lists record as host compute lists and run on a compute \
                         queue, in the order of today's one queue (nothing overlaps)"
                    );
                }
                Some(Queues {
                    compute,
                    done,
                    mark,
                    ended,
                    main: main.as_raw() as usize,
                    main_queue: main.clone(),
                    stamps,
                    state: Mutex::new(State::default()),
                })
            }
            Err(e) => {
                tracing::warn!(error = %e, "{}: no compute queue could be made; everything stays on one queue", named());
                None
            }
        }
    });
}

/// Sends of the layer to the direct queue that waited there for the
/// compute queue first (I3), since the last line.
static JOINS: AtomicU64 = AtomicU64::new(0);

/// For a send of the layer to `queue` other than through [`send`]: with a
/// compute queue, [`ORDER`] if `queue` is the direct queue, held until the
/// send is on the queue (`super::compute_queue::to_queue`). With `=1` the
/// direct queue waits for everything given to the compute queue first, and
/// the next compute part for the send (I3).
pub(crate) fn order_for(queue: &ID3D12CommandQueue) -> Option<MutexGuard<'static, ()>> {
    let q = queues()?;
    if queue.as_raw() as usize != q.main {
        return None;
    }
    let order = match ORDER.try_lock() {
        Ok(order) => order,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            STATS[ORDERED].fetch_add(1, Relaxed);
            ORDER.lock().unwrap_or_else(|e| e.into_inner())
        }
    };
    if overlap() {
        let wait = q.state.lock().unwrap_or_else(|e| e.into_inner()).plan.layer_send();
        if let Some(value) = wait {
            JOINS.fetch_add(1, Relaxed);
            WAITS[Engine::Direct as usize][Why::Send as usize].fetch_add(1, Relaxed);
            // SAFETY: our fence, a value given to the compute queue already,
            // and the caller's live direct queue, before its send.
            if let Err(e) = unsafe { queue.Wait(&q.done, value) } {
                super::fail(format_args!("{}: the direct queue could not wait for the compute queue ({e})", named()));
            }
        }
    }
    Some(order)
}

/// The engine each list of a submission runs on, by its type.
fn engines(lists: &[Option<ID3D12CommandList>]) -> Vec<Engine> {
    lists
        .iter()
        .map(|l| {
            // SAFETY: a plain query of a live list.
            let compute = l.as_ref().is_some_and(|l| unsafe { l.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE);
            if compute { Engine::Compute } else { Engine::Direct }
        })
        .collect()
}

/// The calls of `ExecuteCommandLists` a submission is made of, in order:
/// each a range of its lists and the engine it goes to. `cuts` are where
/// the submission's own calls begin (`DARNER_SUBMIT_SPLIT` parts); each is
/// split further where the engine changes.
pub(crate) fn calls(engines: &[Engine], cuts: &[usize]) -> Vec<(std::ops::Range<usize>, Engine)> {
    let mut out = Vec::new();
    let mut from = 0;
    for to in cuts.iter().copied().chain([engines.len()]) {
        let to = to.clamp(from, engines.len());
        let mut start = from;
        for i in from..to {
            if engines[i] != engines[start] {
                out.push((start..i, engines[start]));
                start = i;
            }
        }
        if start < to {
            out.push((start..to, engines[start]));
        } else if from == to {
            // (An empty call, as before: the direct queue's.)
            out.push((from..to, Engine::Direct));
        }
        from = to;
    }
    out
}

/// What [`send`] needs to know of a submission sent ahead with `=1`
/// (`super::Host::submit`, made where its lists are prepared).
pub(crate) struct Ask {
    number: u64,
    title: Option<u32>,
    layer: bool,
    textures: Vec<usize>,
    touches: Option<Arc<Touches>>,
}

impl Ask {
    /// Submission `number` of the lists `runs`: `compute` as
    /// `super::compute_queue::Ask::new` makes it of them (the title queue's
    /// type, the layer's work, the textures), and with `=check` what they
    /// touch.
    pub(crate) fn new(number: u64, compute: super::compute_queue::Ask, touches: Option<Touches>) -> Ask {
        let (title, kept, textures) = compute.into_parts();
        // (Read-backs and depth twins touch textures the lists name, I4.)
        let layer = kept & !(super::compute_queue::KEPT_BACKS | super::compute_queue::KEPT_TWINS) != 0;
        Ask { number, title, layer, textures, touches: touches.map(Arc::new) }
    }
}

/// Flights in the air a title wait was passed for (I2).
#[derive(Default, Debug)]
pub(crate) struct Passed {
    /// The flights themselves.
    pub(crate) flights: Vec<u64>,
    /// The last flight of a run from the first in the air, every one of
    /// which may write it (0: none).
    pub(crate) through: u64,
}

/// What was passed since the next submission took it.
static PASSED: Mutex<Passed> = Mutex::new(Passed { flights: Vec::new(), through: 0 });

/// A title wait was passed on the CPU because flight `number`, in the air,
/// writes the value it waits for (`super::late_met_known`).
pub(crate) fn passed(number: u64) {
    if !overlap() {
        return;
    }
    let mut passed = PASSED.lock().unwrap_or_else(|e| e.into_inner());
    if !passed.flights.contains(&number) {
        passed.flights.push(number);
    }
}

/// A title wait was passed on the CPU because a fence it waits for is
/// signalled behind flight `number` and every flight in the air before it
/// (`super::late_fence_known`): which of them signals it is not known.
pub(crate) fn passed_through(number: u64) {
    if !overlap() {
        return;
    }
    let mut passed = PASSED.lock().unwrap_or_else(|e| e.into_inner());
    passed.through = passed.through.max(number);
}

/// Waits between the queues by queue that waits and [`Why`], since the
/// last line (`=1`).
static WAITS: [[AtomicU64; WHYS]; 2] = [const { [const { AtomicU64::new(0) }; WHYS] }; 2];
/// Submissions sent with `=1`, and the parts sent to each queue.
static SENT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Sends a submission: `lists`, a call of `ExecuteCommandLists` from each
/// of `cuts` on, and `value` signalled on the host fence `fence` behind
/// them on the direct queue `main`. Without compute lists among them this
/// is what the caller did before. With some (`=serial`): each run of lists
/// of one type goes to its queue, in order, each behind a wait on the card
/// for everything the other queue was given before it; the direct queue
/// waits for the last compute part, and signals `value` behind it. With
/// `=1`: as [`Planner::plan`] says; `ask` as [`Ask::new`] made it, `None`
/// for a submission the caller waits for (synchronous: its end is waited
/// for on the direct queue too, I8).
///
/// # Safety
/// Closed lists; `fence` is the host fence and `value` the next value given
/// for it, sent in that order.
pub(crate) unsafe fn send(
    main: &ID3D12CommandQueue,
    fence: &ID3D12Fence,
    value: u64,
    lists: &[Option<ID3D12CommandList>],
    cuts: &[usize],
    ask: Option<&Ask>,
) -> windows::core::Result<()> {
    if overlap()
        && let Some(q) = queues()
    {
        // SAFETY: as the caller says.
        return unsafe { send_overlap(q, main, fence, value, lists, cuts, ask) };
    }
    let plain = |queue: &ID3D12CommandQueue| {
        let mut from = 0;
        for to in cuts.iter().copied().chain([lists.len()]) {
            // Every send through a queue runs the pre-send work first (#190).
            super::before_send(queue);
            // SAFETY: the caller's closed lists.
            unsafe { queue.ExecuteCommandLists(&lists[from..to]) };
            from = to;
        }
        // SAFETY: the caller's fence and value.
        unsafe { queue.Signal(fence, value) }
    };
    let Some(q) = queues() else {
        return plain(main);
    };
    // Nothing else of the layer's goes to the direct queue until the
    // whole submission is on the queues (one with direct lists alone too:
    // nothing of it may land between the parts of another).
    let _order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    let engines = engines(lists);
    if !engines.contains(&Engine::Compute) {
        return plain(main);
    }
    let mut state = q.state.lock().unwrap_or_else(|e| e.into_inner());
    STATS[SUBMISSIONS].fetch_add(1, Relaxed);
    let mut on = Engine::Direct;
    for (range, engine) in calls(&engines, cuts) {
        if engine != on {
            // SAFETY: our fences and queues.
            unsafe {
                match engine {
                    Engine::Compute => {
                        state.marks += 1;
                        main.Signal(&q.mark, state.marks)?;
                        q.compute.Wait(&q.mark, state.marks)?;
                        STATS[WAIT_COMPUTE].fetch_add(1, Relaxed);
                    }
                    Engine::Direct => {
                        state.done += 1;
                        q.compute.Signal(&q.done, state.done)?;
                        main.Wait(&q.done, state.done)?;
                        STATS[WAIT_DIRECT].fetch_add(1, Relaxed);
                    }
                }
            }
            on = engine;
        }
        let queue = match engine {
            Engine::Direct => main,
            Engine::Compute => &q.compute,
        };
        STATS[if engine == Engine::Compute { COMPUTE_SENT } else { DIRECT_SENT }].fetch_add(range.len() as u64, Relaxed);
        super::before_send(queue);
        // SAFETY: the caller's closed lists, each on a queue of its type.
        unsafe { queue.ExecuteCommandLists(&lists[range]) };
    }
    if on == Engine::Compute {
        // It ended on the compute queue: its value there (S2), and the
        // direct queue behind it with the host fence's value, as before.
        STATS[ENDED].fetch_add(1, Relaxed);
        STATS[WAIT_DIRECT].fetch_add(1, Relaxed);
        state.book.ended_on_compute(value);
        // SAFETY: our fence and queues.
        unsafe {
            q.compute.Signal(&q.ended, value)?;
            main.Wait(&q.ended, value)?;
        }
    }
    // SAFETY: the caller's fence and value.
    unsafe { main.Signal(fence, value) }
}

/// [`send`] with `=1`.
///
/// # Safety
/// As [`send`].
unsafe fn send_overlap(
    q: &Queues,
    main: &ID3D12CommandQueue,
    fence: &ID3D12Fence,
    value: u64,
    lists: &[Option<ID3D12CommandList>],
    cuts: &[usize],
    ask: Option<&Ask>,
) -> windows::core::Result<()> {
    // One submission at a time, and no send of the layer's in between
    // ([`order_for`]): the plan is the order on the queues.
    let _order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    let engines = engines(lists);
    let calls = calls(&engines, cuts);
    let finished = super::FINISHED.load(std::sync::atomic::Ordering::Acquire);
    let passed: Passed = std::mem::take(&mut *PASSED.lock().unwrap_or_else(|e| e.into_inner()));
    let shape = match ask {
        Some(a) => Shape { number: a.number, title: a.title, layer: a.layer, sync: false, textures: &a.textures },
        None => Shape { number: 0, title: None, layer: true, sync: true, textures: &[] },
    };
    let mut state = q.state.lock().unwrap_or_else(|e| e.into_inner());
    let planned = state.plan.plan(&calls, value, &shape, finished, &passed);
    let compute = engines.contains(&Engine::Compute);
    SENT[0].fetch_add(1, Relaxed);
    if compute {
        STATS[SUBMISSIONS].fetch_add(1, Relaxed);
        if planned.end.engine == Engine::Compute {
            STATS[ENDED].fetch_add(1, Relaxed);
        }
    }
    if checking()
        && let Some(touches) = ask.and_then(|a| a.touches.clone())
    {
        state.check.add(Seen { number: shape.number, value, parts: planned.parts.clone(), touches }, finished);
    }
    let State { ring, .. } = &mut *state;
    for op in planned.ops {
        // SAFETY: the caller's closed lists, each on a queue of its type;
        // our fences and queues; each wait for a value signalled before it.
        unsafe {
            match op {
                Op::Run(range, engine) => {
                    let queue = match engine {
                        Engine::Direct => main,
                        Engine::Compute => &q.compute,
                    };
                    if compute {
                        STATS[if engine == Engine::Compute { COMPUTE_SENT } else { DIRECT_SENT }]
                            .fetch_add(range.len() as u64, Relaxed);
                    }
                    SENT[1 + engine as usize].fetch_add(1, Relaxed);
                    super::before_send(queue);
                    match q.stamps.as_ref().and_then(|s| ring.take(s, engine, value)) {
                        Some((begin, end)) => {
                            let mut with = Vec::with_capacity(range.len() + 2);
                            with.push(Some(begin));
                            with.extend_from_slice(&lists[range]);
                            with.push(Some(end));
                            queue.ExecuteCommandLists(&with);
                        }
                        None => queue.ExecuteCommandLists(&lists[range]),
                    }
                }
                Op::SignalCompute(s) => q.compute.Signal(&q.done, s)?,
                Op::Mark(m) => main.Signal(&q.mark, m)?,
                Op::SignalHost(v) => main.Signal(fence, v)?,
                Op::DirectWaits(s, why) => {
                    WAITS[Engine::Direct as usize][why as usize].fetch_add(1, Relaxed);
                    main.Wait(&q.done, s)?;
                }
                Op::ComputeWaitsHost(v, why) => {
                    WAITS[Engine::Compute as usize][why as usize].fetch_add(1, Relaxed);
                    q.compute.Wait(fence, v)?;
                }
                Op::ComputeWaitsMark(m, why) => {
                    WAITS[Engine::Compute as usize][why as usize].fetch_add(1, Relaxed);
                    q.compute.Wait(&q.mark, m)?;
                }
            }
        }
    }
    Ok(())
}

/// The highest prefix [`completed_value`] has said with `=1` (the stamps'
/// slots come back by it).
static LANDED: AtomicU64 = AtomicU64::new(0);

/// The value up to which every submission has run, with the host fence
/// (the direct queue's) at `direct` ([`Book::finished_prefix`],
/// [`Planner::prefix`]); `direct` itself without a compute queue, and
/// `u64::MAX` (a device removed) as it is.
pub(crate) fn completed_value(direct: u64) -> u64 {
    let Some(q) = queues() else {
        return direct;
    };
    if direct == u64::MAX {
        return direct;
    }
    if overlap() {
        // SAFETY: a plain query.
        let compute = unsafe { q.done.GetCompletedValue() };
        if compute == u64::MAX {
            return compute;
        }
        // (Not above the host fence: the direct queue signals every value,
        // and with `=1` without waiting for the compute queue.)
        let prefix = q.state.lock().unwrap_or_else(|e| e.into_inner()).plan.prefix(direct, compute);
        LANDED.fetch_max(prefix, Relaxed);
        return prefix;
    }
    // SAFETY: a plain query.
    let compute = unsafe { q.ended.GetCompletedValue() };
    if compute == u64::MAX {
        return compute;
    }
    let prefix = q.state.lock().unwrap_or_else(|e| e.into_inner()).book.finished_prefix(direct, compute);
    // (Never below the host fence: in this mode the direct queue signals
    // every value, the compute queue's after them.)
    prefix.max(direct)
}

/// With `=1`, once the host fence has reached `value` (I7): waits until the
/// compute queue has run every submission up to `value` that ended there,
/// with `event` (none: the call blocks). Nothing to do otherwise.
pub(crate) fn wait_compute(value: u64, event: HANDLE) {
    if !overlap() {
        return;
    }
    let Some(q) = queues() else {
        return;
    };
    let seq = q.state.lock().unwrap_or_else(|e| e.into_inner()).plan.seq_at(value);
    if seq == 0 {
        return;
    }
    // SAFETY: our fence; the caller's event, its own while it waits. (A
    // removed device reads every value as reached; the caller finds out.)
    unsafe {
        if q.done.GetCompletedValue() >= seq {
            return;
        }
        match q.done.SetEventOnCompletion(seq, event) {
            Ok(()) if !event.0.is_null() => {
                WaitForSingleObject(event, INFINITE);
            }
            Ok(()) => {}
            Err(e) => super::fail(format_args!("{}: no wait for the compute queue's value {seq} ({e})", named())),
        }
    }
}

/// The timestamps around each part with `=1` (`DARNER_ASYNC_QUEUE_STAMPS=0`:
/// none): for each queue a ring of slots, each a list that takes a
/// timestamp and one that takes the second and resolves both, recorded
/// once and sent again with each part that takes the slot, in the part's
/// own call. A slot comes back once its submission has landed (the lists
/// have run, and the bytes are in the read-back memory). Each queue
/// resolves into a buffer of its own (one queue writes a resource at a
/// time).
struct Stamps {
    _heap: ID3D12QueryHeap,
    _backs: Vec<ID3D12Resource>,
    /// By queue: the mapping of its read-back buffer, two ticks a slot.
    ticks: [usize; 2],
    lists: [Vec<(ID3D12CommandList, ID3D12CommandList)>; 2],
    _allocators: Vec<ID3D12CommandAllocator>,
}

/// Slots per queue.
const STAMP_SLOTS: usize = 256;

/// The first query of `slot` of `engine`'s ring in the query heap.
fn stamp_place(engine: Engine, slot: usize) -> u32 {
    ((engine as usize * STAMP_SLOTS + slot) * 2) as u32
}

fn make_stamps(device: &ID3D12Device) -> windows::core::Result<Stamps> {
    let bytes = STAMP_SLOTS * 2 * 8;
    // SAFETY: plain object creation and recording of lists of our own; the
    // read-back buffers are mapped once and stay so.
    unsafe {
        let mut heap: Option<ID3D12QueryHeap> = None;
        device.CreateQueryHeap(
            &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: (4 * STAMP_SLOTS) as u32, NodeMask: 0 },
            &mut heap,
        )?;
        let heap = heap.ok_or_else(windows::core::Error::empty)?;
        let mut lists = [Vec::with_capacity(STAMP_SLOTS), Vec::with_capacity(STAMP_SLOTS)];
        let (mut backs, mut ticks, mut allocators) = (Vec::new(), [0usize; 2], Vec::new());
        for engine in [Engine::Direct, Engine::Compute] {
            let mut back: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: bytes as u64,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut back,
            )?;
            let back = back.ok_or_else(windows::core::Error::empty)?;
            let mut mapped = std::ptr::null_mut();
            back.Map(0, None, Some(&mut mapped))?;
            if mapped.is_null() {
                return Err(windows::core::Error::empty());
            }
            std::ptr::write_bytes(mapped.cast::<u8>(), 0, bytes);
            ticks[engine as usize] = mapped as usize;
            let kind = list_type(engine);
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kind)?;
            for slot in 0..STAMP_SLOTS {
                let first = stamp_place(engine, slot);
                let begin: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &allocator, None)?;
                begin.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, first);
                begin.Close()?;
                let end: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &allocator, None)?;
                end.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, first + 1);
                end.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, first, 2, &back, (slot * 2 * 8) as u64);
                end.Close()?;
                lists[engine as usize].push((begin.cast()?, end.cast()?));
            }
            backs.push(back);
            allocators.push(allocator);
        }
        Ok(Stamps { _heap: heap, _backs: backs, ticks, lists, _allocators: allocators })
    }
}

/// Which slots of [`Stamps`] are taken, by whom, and what came back.
#[derive(Default)]
struct StampRing {
    next: [usize; 2],
    /// The value of the submission each slot was taken for (0: free).
    taken: [Vec<u64>; 2],
    /// Parts timed since the last line: queue, first and last tick.
    spans: Vec<(Engine, u64, u64)>,
    /// Parts sent without stamps (their slot not back yet).
    skipped: u64,
}

impl StampRing {
    /// A slot for a part of submission `value` on `engine`: its two lists.
    fn take(&mut self, stamps: &Stamps, engine: Engine, value: u64) -> Option<(ID3D12CommandList, ID3D12CommandList)> {
        let e = engine as usize;
        if self.taken[e].is_empty() {
            self.taken[e] = vec![0; STAMP_SLOTS];
        }
        let slot = self.next[e];
        let was = self.taken[e][slot];
        if was != 0 {
            if was > LANDED.load(Relaxed) {
                self.skipped += 1;
                return None;
            }
            self.read(stamps, engine, slot);
        }
        self.taken[e][slot] = value;
        self.next[e] = (slot + 1) % STAMP_SLOTS;
        stamps.lists[e].get(slot).cloned()
    }

    /// What came back of `slot`, into [`StampRing::spans`]; the slot is free.
    fn read(&mut self, stamps: &Stamps, engine: Engine, slot: usize) {
        // SAFETY: inside the queue's mapping (two ticks a slot); the lists
        // that wrote there have run (their submission has landed).
        let (from, to) = unsafe {
            let ticks = (stamps.ticks[engine as usize] as *const u64).add(slot * 2);
            (ticks.read_volatile(), ticks.add(1).read_volatile())
        };
        if from != 0 && to >= from {
            self.spans.push((engine, from, to));
        }
        self.taken[engine as usize][slot] = 0;
    }

    /// Every slot whose submission has landed.
    fn collect(&mut self, stamps: &Stamps) {
        let landed = LANDED.load(Relaxed);
        for engine in [Engine::Direct, Engine::Compute] {
            for slot in 0..self.taken[engine as usize].len() {
                let was = self.taken[engine as usize][slot];
                if was != 0 && was <= landed {
                    self.read(stamps, engine, slot);
                }
            }
        }
    }
}

/// Spans (from, to) in order and joined where they meet.
fn joined(mut spans: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    spans.retain(|s| s.1 > s.0);
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(spans.len());
    for s in spans {
        match out.last_mut() {
            Some(last) if s.0 <= last.1 => last.1 = last.1.max(s.1),
            _ => out.push(s),
        }
    }
    out
}

/// The time joined spans `a` and `b` (each from [`joined`]) have in common.
fn common(a: &[(f64, f64)], b: &[(f64, f64)]) -> f64 {
    let (mut i, mut j, mut sum) = (0, 0, 0.0);
    while i < a.len() && j < b.len() {
        let from = a[i].0.max(b[j].0);
        let to = a[i].1.min(b[j].1);
        if to > from {
            sum += to - from;
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    sum
}

/// The compute queue's busy time, the part of it the direct queue's parts
/// were busy too, and the direct queue's busy time, from spans in seconds.
fn busy(compute: Vec<(f64, f64)>, direct: Vec<(f64, f64)>) -> (f64, f64, f64) {
    let (c, d) = (joined(compute), joined(direct));
    let length = |s: &[(f64, f64)]| s.iter().map(|s| s.1 - s.0).sum::<f64>();
    (length(&c), common(&c, &d), length(&d))
}

/// What a submission touches, for [`Check`].
pub(crate) struct Touches {
    /// The host textures its lists name, sorted.
    textures: Vec<usize>,
    /// Title memory its shaders write (declared) and its lists refresh
    /// (read): joined spans (from, to).
    writes: Vec<(usize, usize)>,
    reads: Vec<(usize, usize)>,
    /// A list runs a shader that stores through views it picks from a heap
    /// (`crate::picked`, known with `DARNER_PICKED_WRITES`).
    picked: bool,
    /// Pipelines its lists bind (a few), for the log.
    names: String,
}

impl Touches {
    /// Of the lists `runs` of a submission, whose shaders' writes declared
    /// are `declared`.
    pub(crate) fn of(runs: &[&super::HostList], declared: &[super::Declared]) -> Touches {
        let (mut textures, mut writes, mut reads, mut names) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut picked = false;
        for list in runs {
            textures.extend(list.states.lock().unwrap_or_else(|e| e.into_inner()).keys().copied());
            for step in &list.deferred().copies {
                match step {
                    super::Step::Refresh(_, at, len) => reads.push((*at, *at + *len)),
                    super::Step::GpuWrite(_, at, len) | super::Step::GpuOwned(_, at, len) => writes.push((*at, *at + *len)),
                    _ => {}
                }
            }
            picked |= crate::picked::stores_in(list);
            if names.len() < 3 {
                let bound = list.pipelines.lock().unwrap_or_else(|e| e.into_inner());
                names.extend(bound.iter().take(3 - names.len()).cloned());
            }
        }
        for (_, ranges) in declared {
            writes.extend(ranges.iter().copied());
        }
        textures.sort_unstable();
        textures.dedup();
        let (mut w, mut r) = (Vec::new(), Vec::new());
        super::join_ranges(&mut w, writes);
        super::join_ranges(&mut r, reads);
        Touches { textures, writes: w, reads: r, picked, names: names.join(", ") }
    }
}

/// The first span of title memory in both joined span lists.
fn meets(a: &[(usize, usize)], b: &[(usize, usize)]) -> Option<(usize, usize)> {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let from = a[i].0.max(b[j].0);
        let to = a[i].1.min(b[j].1);
        if to > from {
            return Some((from, to));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    None
}

/// What two flights that may run at once both touch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hazard {
    /// A host texture both name.
    Texture(usize),
    /// Title memory one writes and the other reads or writes.
    Memory(usize, usize),
}

fn hazard(a: &Touches, b: &Touches) -> Option<Hazard> {
    let (mut i, mut j) = (0, 0);
    while i < a.textures.len() && j < b.textures.len() {
        match a.textures[i].cmp(&b.textures[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => return Some(Hazard::Texture(a.textures[i])),
        }
    }
    meets(&a.writes, &b.writes)
        .or_else(|| meets(&a.writes, &b.reads))
        .or_else(|| meets(&b.writes, &a.reads))
        .map(|(from, to)| Hazard::Memory(from, to))
}

/// Whether parts `new` of a later flight may run at the same time as parts
/// `old` of an earlier one: a part on the other queue that the new part's
/// queue does not wait behind.
fn unordered(old: &[Part], new: &[Part]) -> bool {
    new.iter().any(|n| old.iter().any(|o| o.engine != n.engine && o.at > n.behind))
}

/// A flight as [`Check`] keeps it.
struct Seen {
    number: u64,
    value: u64,
    parts: Vec<Part>,
    touches: Arc<Touches>,
}

/// `=check`: flights not landed, and what was found since the last line.
#[derive(Default)]
struct Check {
    flights: VecDeque<Seen>,
    /// Pairs that may run at once; of them with a texture both name, with
    /// title memory one writes; with views picked from a heap.
    counts: [u64; 4],
    logged: u32,
}

/// Hazards logged by name over a run.
const LOGGED: u32 = 24;

impl Check {
    fn add(&mut self, seen: Seen, finished: u64) {
        self.flights.retain(|f| f.number > finished);
        while self.flights.len() >= REMEMBERED {
            self.flights.pop_front();
        }
        for old in &self.flights {
            if !unordered(&old.parts, &seen.parts) {
                continue;
            }
            self.counts[0] += 1;
            if old.touches.picked || seen.touches.picked {
                self.counts[3] += 1;
            }
            let Some(found) = hazard(&old.touches, &seen.touches) else {
                continue;
            };
            self.counts[match found {
                Hazard::Texture(_) => 1,
                Hazard::Memory(..) => 2,
            }] += 1;
            if self.logged < LOGGED {
                self.logged += 1;
                let what = match found {
                    Hazard::Texture(t) => format!("both name host texture {t:#x}"),
                    Hazard::Memory(from, to) => format!("touch title memory {from:#x}..{to:#x}, one writing it"),
                };
                let queues = |parts: &[Part]| {
                    let on = |e| parts.iter().any(|p| p.engine == e);
                    match (on(Engine::Direct), on(Engine::Compute)) {
                        (true, true) => "both queues",
                        (false, true) => "the compute queue",
                        _ => "the direct queue",
                    }
                };
                tracing::warn!(
                    "{}: submissions {} (value {}, on {}, pipelines {}) and {} (value {}, on {}, pipelines {}) may run at once and \
                     {what} (logged {} of {LOGGED})",
                    named(),
                    old.number,
                    old.value,
                    queues(&old.parts),
                    old.touches.names,
                    seen.number,
                    seen.value,
                    queues(&seen.parts),
                    seen.touches.names,
                    self.logged
                );
            }
        }
        self.flights.push_back(seen);
    }
}

/// The PC's counter's ticks a second.
fn pc_frequency() -> f64 {
    let mut ticks = 0i64;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut ticks) };
    ticks.max(1) as f64
}

/// The spans of `engine`'s queue in seconds of the PC's counter, by the
/// queue's own calibration.
fn on_pc_clock(queue: &ID3D12CommandQueue, spans: &[(Engine, u64, u64)], engine: Engine, pc: f64) -> Vec<(f64, f64)> {
    let (mut card, mut cpu) = (0u64, 0u64);
    // SAFETY: plain queries of a live queue.
    let frequency = unsafe {
        if queue.GetClockCalibration(&mut card, &mut cpu).is_err() {
            return Vec::new();
        }
        queue.GetTimestampFrequency().unwrap_or(0)
    };
    if frequency == 0 {
        return Vec::new();
    }
    let at = |ticks: u64| cpu as f64 / pc + (i128::from(ticks) - i128::from(card)) as f64 / frequency as f64;
    spans.iter().filter(|s| s.0 == engine).map(|s| (at(s.1), at(s.2))).collect()
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    let Some(q) = queues() else {
        return;
    };
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    let cuts: Vec<String> =
        CUT_NAMES.iter().enumerate().filter(|&(i, _)| s[CUT_AT + i] > 0.0).map(|(i, n)| format!("{n} {:.1}", s[CUT_AT + i])).collect();
    let cuts = if cuts.is_empty() { "none".to_owned() } else { cuts.join(", ") };
    if !overlap() {
        tracing::info!(
            "compute queue per frame (DARNER_ASYNC_QUEUE=serial): {:.1} submissions with compute lists ({:.1} ended there), {:.1} \
             lists on the compute queue, {:.1} direct lists in those submissions; waits between the queues: compute for direct \
             {:.1}, direct for compute {:.1}; {:.1} compute lists recorded, recordings cut to direct lists: {cuts}; barriers not \
             legal on a compute list {:.2} (should be 0); sends of the layer held for the order {:.1}",
            s[SUBMISSIONS],
            s[ENDED],
            s[COMPUTE_SENT],
            s[DIRECT_SENT],
            s[WAIT_COMPUTE],
            s[WAIT_DIRECT],
            s[RECORDED],
            s[ILLEGAL],
            s[ORDERED],
        );
        return;
    }
    let waits = |engine: Engine| -> (f64, String) {
        let w: Vec<f64> = WAITS[engine as usize].iter().map(|w| w.swap(0, Relaxed) as f64 / frames).collect();
        let named: Vec<String> =
            WHY_NAMES.iter().zip(&w).filter(|(_, n)| **n > 0.0).map(|(name, n)| format!("{name} {n:.1}")).collect();
        (w.iter().sum(), if named.is_empty() { "none".to_owned() } else { named.join(", ") })
    };
    let (compute_waits, compute_why) = waits(Engine::Compute);
    let (direct_waits, direct_why) = waits(Engine::Direct);
    let sent: Vec<f64> = SENT.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    let joins = JOINS.swap(0, Relaxed) as f64 / frames;
    tracing::info!(
        "compute queue per frame ({}, overlapping): {:.1} submissions, {:.1} with compute lists ({:.1} ended there), parts \
         {:.1} on the direct queue and {:.1} on the compute queue, {:.1} lists on the compute queue, {:.1} direct lists in those \
         submissions; the compute queue waited for the direct queue {compute_waits:.1} times ({compute_why}), the direct queue \
         for the compute queue {direct_waits:.1} times ({direct_why}; {joins:.1} of them before the layer's own sends); {:.1} \
         compute lists recorded, recordings cut to direct lists: {cuts}; barriers not legal on a compute list {:.2} (should be \
         0); sends of the layer held for the order {:.1}",
        named(),
        sent[0],
        s[SUBMISSIONS],
        s[ENDED],
        sent[1 + Engine::Direct as usize],
        sent[1 + Engine::Compute as usize],
        s[COMPUTE_SENT],
        s[DIRECT_SENT],
        s[RECORDED],
        s[ILLEGAL],
        s[ORDERED],
    );
    // (What has landed, for the stamps' slots: the relay asks often, but
    // not every run has one.)
    if let Some(host) = super::host() {
        // SAFETY: a plain query.
        completed_value(unsafe { host.fence.GetCompletedValue() });
    }
    let mut state = q.state.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(stamps) = &q.stamps {
        state.ring.collect(stamps);
        let spans = std::mem::take(&mut state.ring.spans);
        let skipped = std::mem::take(&mut state.ring.skipped);
        let pc = pc_frequency();
        let compute = on_pc_clock(&q.compute, &spans, Engine::Compute, pc);
        let direct = on_pc_clock(&q.main_queue, &spans, Engine::Direct, pc);
        let (busy, beside, direct_busy) = busy(compute, direct);
        let ms = |seconds: f64| seconds * 1e3 / frames;
        tracing::info!(
            "compute queue on the card per frame ({}, timestamps around each part): busy {:.2} ms, {:.2} ms of it beside the \
             direct queue's submissions (those busy {:.2} ms); {:.1} parts timed, {:.1} not (their slot not back yet)",
            named(),
            ms(busy),
            ms(beside),
            ms(direct_busy),
            spans.len() as f64 / frames,
            skipped as f64 / frames,
        );
    }
    if checking() {
        let c = std::mem::take(&mut state.check.counts);
        tracing::info!(
            "flights that may run at once per frame (DARNER_ASYNC_QUEUE=check): {:.1} pairs, {:.2} of them name a texture both \
             (should be 0), {:.2} touch title memory one of them writes (declared writes against refreshes or writes), {:.1} \
             have views picked from a heap (not known here; counted with DARNER_PICKED_WRITES=1)",
            c[0] as f64 / frames,
            c[1] as f64 / frames,
            c[2] as f64 / frames,
            c[3] as f64 / frames,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use Engine::{Compute as C, Direct as D};

    #[test]
    fn calls_keep_the_order_and_split_where_the_queue_changes() {
        assert_eq!(calls(&[D, D, D], &[]), vec![(0..3, D)]);
        assert_eq!(calls(&[D, C, C, D], &[]), vec![(0..1, D), (1..3, C), (3..4, D)]);
        // The submission's own cuts stay calls of their own.
        assert_eq!(calls(&[C, C, C], &[1]), vec![(0..1, C), (1..3, C)]);
        assert_eq!(calls(&[D, C, D, C], &[2]), vec![(0..1, D), (1..2, C), (2..3, D), (3..4, C)]);
        // An empty submission is one empty call, as before.
        assert_eq!(calls(&[], &[]), vec![(0..0, D)]);
    }

    /// Every list comes once, in its place.
    #[test]
    fn calls_cover_every_list_once() {
        let engines = [D, C, C, D, D, C, D];
        for cuts in [&[][..], &[1][..], &[3, 5][..], &[2, 3, 6][..]] {
            let all: Vec<usize> = calls(&engines, cuts).into_iter().flat_map(|(r, e)| {
                assert!(r.clone().all(|i| engines[i] == e));
                r
            }).collect();
            assert_eq!(all, (0..engines.len()).collect::<Vec<_>>(), "{cuts:?}");
        }
    }

    /// In `=serial` the direct queue signals every value: the prefix is the
    /// host fence's value, or past it where the compute fence is ahead.
    #[test]
    fn serial_values_finish_by_the_host_fence() {
        let mut book = Book::default();
        for v in [3, 4, 7] {
            book.ended_on_compute(v);
        }
        assert_eq!(book.finished_prefix(0, 0), 0);
        assert_eq!(book.finished_prefix(2, 0), 2);
        // 3 and 4 ran on the compute queue; the direct queue has not
        // signalled them yet.
        assert_eq!(book.finished_prefix(2, 4), 4);
        assert_eq!(book.finished_prefix(6, 4), 6);
        assert_eq!(book.finished_prefix(6, 7), 7);
        assert_eq!(book.finished_prefix(9, 7), 9);
        assert_eq!(book.kept(), 0, "both fences are past them all");
    }

    /// With overlap (S3) a value finishes when its own queue has run it,
    /// and the prefix stops at the first that has not.
    #[test]
    fn the_prefix_stops_at_the_first_value_not_run_on_its_queue() {
        let mut book = Book::default();
        for v in [2, 3, 6] {
            book.ended_on_compute(v);
        }
        // Direct at 5 (1, 4, 5 ran), compute at 0: 2 is waited for.
        assert_eq!(book.finished_prefix(5, 0), 1);
        // Compute ran 2 and 3: up to 5.
        assert_eq!(book.finished_prefix(5, 3), 5);
        // Compute ran 6 as well, the direct queue not yet 7.
        assert_eq!(book.finished_prefix(5, 6), 6);
        // Direct at 1, compute at 6: 4 and 5 are the direct queue's.
        let mut book = Book::default();
        for v in [2, 3, 6] {
            book.ended_on_compute(v);
        }
        assert_eq!(book.finished_prefix(1, 6), 3);
        // A value the book kept for being past the compute fence only is
        // still known as the compute queue's later.
        assert_eq!(book.finished_prefix(4, 6), 4);
        assert_eq!(book.finished_prefix(5, 6), 6);
    }

    #[test]
    fn values_sent_out_of_order_are_kept_sorted_once() {
        let mut book = Book::default();
        for v in [5, 3, 9, 5] {
            book.ended_on_compute(v);
        }
        assert_eq!(book.compute, [3, 5, 9]);
    }

    #[test]
    fn compute_lists_read_with_the_non_pixel_state() {
        assert_eq!(compute_state(0x40 | 0x80), 0x40);
        assert_eq!(compute_state(0x80), 0x40);
        assert_eq!(compute_state(0x8), 0x8);
        assert_eq!(compute_state(0), 0);
        assert!(compute_legal(compute_state(0x40 | 0x80)));
        assert!(compute_legal(0x8 | 0x200));
        assert!(!compute_legal(0x4));
        assert!(!compute_legal(0x10));
        assert!(!compute_legal(0x2));
    }

    // The planner (`=1`).

    const TITLE_DIRECT: Option<u32> = Some(0);
    const TITLE_COMPUTE: Option<u32> = Some(2);

    fn shape(number: u64, title: Option<u32>) -> Shape<'static> {
        Shape { number, title, layer: false, sync: false, textures: &[] }
    }

    /// The waits a plan holds, in order.
    fn waits(p: &Planned) -> Vec<Op> {
        p.ops
            .iter()
            .filter(|op| matches!(op, Op::DirectWaits(..) | Op::ComputeWaitsHost(..) | Op::ComputeWaitsMark(..)))
            .cloned()
            .collect()
    }

    /// A plan for a submission of one call on `engine`.
    fn one(p: &mut Planner, engine: Engine, value: u64, s: Shape, finished: u64) -> Planned {
        p.plan(&[(0..1, engine)], value, &s, finished, &Passed::default())
    }

    /// Flights passed for.
    fn flights(flights: &[u64]) -> Passed {
        Passed { flights: flights.to_vec(), through: 0 }
    }

    /// Title submissions that share nothing: no wait either way, the host
    /// fence signalled with every value, the compute fence behind each
    /// compute part, and the values that ended there booked.
    #[test]
    fn plain_submissions_of_the_two_queues_overlap() {
        let mut p = Planner::default();
        let a = one(&mut p, D, 1, shape(1, TITLE_DIRECT), 0);
        let b = one(&mut p, C, 2, shape(2, TITLE_COMPUTE), 0);
        let c = one(&mut p, D, 3, shape(3, TITLE_DIRECT), 0);
        assert!(waits(&a).is_empty() && waits(&b).is_empty() && waits(&c).is_empty());
        assert_eq!(b.ops, vec![Op::Run(0..1, C), Op::SignalCompute(1), Op::SignalHost(2)]);
        assert_eq!(b.end, End { engine: C, value: 1, at: 1 });
        assert_eq!(c.ops, vec![Op::Run(0..1, D), Op::SignalHost(3)]);
        assert_eq!(p.book, [(2, 1)]);
        // 2 is not done until the compute fence says so, whatever the host fence.
        assert_eq!(p.prefix(3, 0), 1);
        assert_eq!(p.seq_at(3), 1);
        assert_eq!(p.seq_at(1), 0);
        assert_eq!(p.prefix(3, 1), 3);
        assert_eq!(p.seq_at(3), 0, "let go once run");
    }

    /// A submission's parts run one after the other: a compute part behind
    /// the direct parts before it, a direct part behind the compute part
    /// before it (I1).
    #[test]
    fn the_parts_of_a_submission_follow_each_other() {
        let mut p = Planner::default();
        let s = p.plan(&[(0..1, D), (1..3, C), (3..4, D)], 1, &shape(1, TITLE_COMPUTE), 0, &Passed::default());
        assert_eq!(
            s.ops,
            vec![
                Op::Run(0..1, D),
                Op::Mark(1),
                Op::ComputeWaitsMark(1, Why::Part),
                Op::Run(1..3, C),
                Op::SignalCompute(1),
                Op::DirectWaits(1, Why::Part),
                Op::Run(3..4, D),
                Op::SignalHost(1),
            ]
        );
        assert_eq!(s.end.engine, D, "ended on the direct queue: the host fence covers it");
        assert!(p.book.is_empty());
        assert_eq!(
            s.parts,
            vec![Part { engine: D, at: 1, behind: 0 }, Part { engine: C, at: 1, behind: 1 }, Part { engine: D, at: 2, behind: 1 }]
        );
    }

    /// A texture named on both queues: the later submission's first part
    /// waits for the other queue's last flight that named it, until that
    /// one has landed (I4).
    #[test]
    fn a_texture_named_by_both_queues_orders_them() {
        let t = [0x1000usize];
        let mut p = Planner::default();
        let a = one(&mut p, C, 1, Shape { textures: &t, ..shape(1, TITLE_COMPUTE) }, 0);
        let b = one(&mut p, D, 2, Shape { textures: &t, ..shape(2, TITLE_DIRECT) }, 0);
        assert_eq!(waits(&b), vec![Op::DirectWaits(a.end.value, Why::Texture)]);
        // Back on the compute queue: behind the direct flight that named it.
        let c = one(&mut p, C, 3, Shape { textures: &t, ..shape(3, TITLE_COMPUTE) }, 0);
        assert_eq!(waits(&c), vec![Op::ComputeWaitsHost(2, Why::Texture)]);
        // Named last on the same queue: nothing.
        let d = one(&mut p, C, 4, Shape { textures: &t, ..shape(4, TITLE_COMPUTE) }, 0);
        assert!(waits(&d).is_empty());
        // Landed: nothing either.
        let e = one(&mut p, D, 5, Shape { textures: &t, ..shape(5, TITLE_DIRECT) }, 4);
        assert!(waits(&e).is_empty());
        // Another texture: nothing.
        let u = [0x2000usize];
        let f = one(&mut p, C, 6, Shape { textures: &u, ..shape(6, TITLE_COMPUTE) }, 0);
        assert!(waits(&f).is_empty());
    }

    /// A title wait passed for what a flight in the air writes: later
    /// submissions on the other queue wait for that flight's end, until it
    /// lands; those on its own queue need nothing (I2).
    #[test]
    fn a_wait_passed_for_a_flight_waits_for_it_on_the_card() {
        let mut p = Planner::default();
        let a = one(&mut p, C, 1, shape(1, TITLE_COMPUTE), 0);
        let b = p.plan(&[(0..1, D)], 2, &shape(2, TITLE_DIRECT), 0, &flights(&[1]));
        assert_eq!(waits(&b), vec![Op::DirectWaits(a.end.value, Why::Value)]);
        // Behind it already: no second wait.
        let c = one(&mut p, D, 3, shape(3, TITLE_DIRECT), 0);
        assert!(waits(&c).is_empty());
        // A direct flight passed: the compute queue waits for its value.
        let d = p.plan(&[(0..1, C)], 4, &shape(4, TITLE_COMPUTE), 0, &flights(&[3]));
        assert_eq!(waits(&d), vec![Op::ComputeWaitsHost(3, Why::Value)]);
        // Landed flights are let go.
        let mut p = Planner::default();
        one(&mut p, C, 1, shape(1, TITLE_COMPUTE), 0);
        let e = p.plan(&[(0..1, D)], 2, &shape(2, TITLE_DIRECT), 1, &flights(&[1]));
        assert!(waits(&e).is_empty());
        assert!(p.passed.is_empty());
    }

    /// A title fence signalled in the line stands behind every flight there
    /// before it, of whichever queue: a wait passed for it comes behind the
    /// latest of them on the other queue, though the last before the
    /// signal is on its own queue (I2).
    #[test]
    fn a_fence_passed_for_waits_for_every_flight_before_its_signal() {
        let mut p = Planner::default();
        one(&mut p, C, 1, shape(1, TITLE_COMPUTE), 0);
        one(&mut p, C, 2, shape(2, TITLE_COMPUTE), 0);
        let c = one(&mut p, C, 3, shape(3, TITLE_COMPUTE), 0);
        one(&mut p, D, 4, shape(4, TITLE_DIRECT), 0);
        // The signal stood behind 4 (direct): exactly 4 would ask nothing of
        // a direct part; through 4 it is behind compute flight 3.
        let w = p.plan(&[(0..1, D)], 5, &shape(5, TITLE_DIRECT), 0, &Passed { flights: Vec::new(), through: 4 });
        assert_eq!(waits(&w), vec![Op::DirectWaits(c.end.value, Why::Value)]);
        // Through 2: behind 2, which 3's wait covers already.
        let mut q = Planner::default();
        one(&mut q, C, 1, shape(1, TITLE_COMPUTE), 0);
        let b = one(&mut q, C, 2, shape(2, TITLE_COMPUTE), 0);
        one(&mut q, C, 3, shape(3, TITLE_COMPUTE), 0);
        let x = q.plan(&[(0..1, D)], 4, &shape(4, TITLE_DIRECT), 0, &Passed { flights: Vec::new(), through: 2 });
        assert_eq!(waits(&x), vec![Op::DirectWaits(b.end.value, Why::Value)]);
        // Landed by then: nothing.
        let y = q.plan(&[(0..1, D)], 5, &shape(5, TITLE_DIRECT), 3, &Passed::default());
        assert!(waits(&y).is_empty());
    }

    /// The layer's own sends to the direct queue wait for everything on the
    /// compute queue, and the next compute part for them (I3); so do
    /// submissions with work of the layer's in their lists.
    #[test]
    fn the_layers_own_work_waits_for_both_queues() {
        let mut p = Planner::default();
        assert_eq!(p.layer_send(), None, "nothing on the compute queue yet");
        let a = one(&mut p, C, 1, shape(1, TITLE_COMPUTE), 0);
        // (The send before it went to the direct queue: behind it.)
        assert_eq!(waits(&a), vec![Op::ComputeWaitsMark(1, Why::Layer)]);
        assert_eq!(p.layer_send(), Some(a.end.value));
        assert_eq!(p.layer_send(), None, "behind it already");
        let b = one(&mut p, C, 2, shape(2, TITLE_COMPUTE), 0);
        assert_eq!(waits(&b), vec![Op::ComputeWaitsMark(2, Why::Layer)]);
        let c = one(&mut p, C, 3, shape(3, TITLE_COMPUTE), 0);
        assert!(waits(&c).is_empty(), "nothing of the layer's since");
        // A direct submission with work of the layer's: behind the compute
        // queue first, and the next compute part behind it.
        let d = one(&mut p, D, 4, Shape { layer: true, ..shape(4, TITLE_DIRECT) }, 0);
        assert_eq!(waits(&d), vec![Op::DirectWaits(c.end.value, Why::Layer)]);
        let e = one(&mut p, C, 5, shape(5, TITLE_COMPUTE), 0);
        assert_eq!(waits(&e), vec![Op::ComputeWaitsMark(3, Why::Layer)]);
        // A plain direct one after it does not wait.
        let f = one(&mut p, D, 6, shape(6, TITLE_DIRECT), 0);
        assert!(waits(&f).is_empty());
    }

    /// Submissions of ours wait for everything on the compute queue; a
    /// synchronous one's end waits for its own compute part, so that the
    /// host fence covers it (I8).
    #[test]
    fn ours_and_synchronous_submissions_wait_for_both_queues() {
        let mut p = Planner::default();
        let a = one(&mut p, C, 1, shape(1, TITLE_COMPUTE), 0);
        let ours = one(&mut p, D, 2, shape(2, None), 0);
        assert_eq!(waits(&ours), vec![Op::DirectWaits(a.end.value, Why::Ours)]);
        let sync = Shape { number: 0, title: None, layer: true, sync: true, textures: &[] };
        let s = p.plan(&[(0..1, C)], 3, &sync, 0, &Passed::default());
        assert_eq!(s.end.engine, D);
        assert!(s.ops.ends_with(&[Op::SignalCompute(2), Op::DirectWaits(2, Why::End), Op::SignalHost(3)]));
        assert_eq!(p.book, [(1, 1)], "the synchronous one is not booked: the host fence covers it");
        assert!(p.recent.iter().all(|r| r.0 != 0), "not remembered");
    }

    /// The prefix and the CPU's waits: every value up to one counts once
    /// both fences are past what it needs (I5, I7).
    #[test]
    fn values_land_in_order_by_both_fences() {
        let mut p = Planner::default();
        one(&mut p, D, 1, shape(1, TITLE_DIRECT), 0);
        one(&mut p, C, 2, shape(2, TITLE_COMPUTE), 0);
        one(&mut p, D, 3, shape(3, TITLE_DIRECT), 0);
        one(&mut p, C, 4, shape(4, TITLE_COMPUTE), 0);
        one(&mut p, D, 5, shape(5, TITLE_DIRECT), 0);
        assert_eq!(p.seq_at(5), 2);
        assert_eq!(p.seq_at(3), 1);
        assert_eq!(p.prefix(5, 0), 1);
        assert_eq!(p.prefix(2, 1), 2);
        assert_eq!(p.prefix(5, 1), 3);
        assert_eq!(p.prefix(5, 2), 5);
        // A removed device's value is passed through by the caller; a host
        // fence behind the compute fence holds the prefix.
        let mut p = Planner::default();
        one(&mut p, C, 1, shape(1, TITLE_COMPUTE), 0);
        assert_eq!(p.prefix(0, 1), 0);
    }

    /// Waits are put only where they are new, on each fence.
    #[test]
    fn waits_are_not_repeated() {
        let t = [1usize];
        let mut p = Planner::default();
        one(&mut p, D, 1, Shape { textures: &t, ..shape(1, TITLE_DIRECT) }, 0);
        let b = one(&mut p, C, 2, Shape { textures: &t, ..shape(2, TITLE_COMPUTE) }, 0);
        assert_eq!(waits(&b), vec![Op::ComputeWaitsHost(1, Why::Texture)]);
        let c = one(&mut p, C, 3, Shape { textures: &t, ..shape(3, TITLE_COMPUTE) }, 0);
        assert!(waits(&c).is_empty());
        // A mark covers the host values signalled before it.
        let mut p = Planner::default();
        one(&mut p, D, 1, Shape { textures: &t, ..shape(1, TITLE_DIRECT) }, 0);
        p.layer_send();
        one(&mut p, C, 2, shape(2, TITLE_COMPUTE), 0);
        let d = one(&mut p, C, 3, Shape { textures: &t, ..shape(3, TITLE_COMPUTE) }, 0);
        assert!(waits(&d).is_empty(), "behind the mark, which is behind value 1");
    }

    /// Every wait the planner gives is for a value signalled before it, on
    /// the fence it names: nothing waits for what is not on the queues yet.
    #[test]
    fn every_wait_is_for_a_value_already_given() {
        let t = [7usize];
        let mut p = Planner::default();
        let (mut compute, mut marks, mut host) = (0, 0, 0);
        let mut check = |ops: &[Op]| {
            for op in ops {
                match *op {
                    Op::SignalCompute(s) => compute = s,
                    Op::Mark(m) => marks = m,
                    Op::SignalHost(v) => host = v,
                    Op::DirectWaits(s, _) => assert!(s <= compute, "{op:?}"),
                    Op::ComputeWaitsHost(v, _) => assert!(v <= host, "{op:?}"),
                    Op::ComputeWaitsMark(m, _) => assert!(m <= marks, "{op:?}"),
                    Op::Run(..) => {}
                }
            }
        };
        let shapes: [(&[(std::ops::Range<usize>, Engine)], Shape); 6] = [
            (&[(0..1, D), (1..2, C)], Shape { textures: &t, ..shape(0, TITLE_COMPUTE) }),
            (&[(0..1, D)], Shape { textures: &t, ..shape(0, TITLE_DIRECT) }),
            (&[(0..1, C), (1..2, D)], Shape { layer: true, ..shape(0, TITLE_COMPUTE) }),
            (&[(0..1, C)], shape(0, TITLE_COMPUTE)),
            (&[(0..1, D)], shape(0, None)),
            (&[(0..2, C)], Shape { textures: &t, ..shape(0, TITLE_COMPUTE) }),
        ];
        for round in 0..40u64 {
            let (calls, s) = shapes[(round * 7 % 6) as usize];
            let number = round + 1;
            let passed = match round % 5 {
                4 => flights(&[round]),
                2 => Passed { flights: Vec::new(), through: round },
                _ => Passed::default(),
            };
            let mut ops = Vec::new();
            if round % 3 == 0
                && let Some(w) = p.layer_send()
            {
                ops.push(Op::DirectWaits(w, Why::Send));
            }
            ops.extend(p.plan(calls, number, &Shape { number, ..s }, 0, &passed).ops);
            check(&ops);
        }
    }

    /// The check: flights whose parts no wait orders, and what they share.
    #[test]
    fn the_check_finds_what_flights_running_at_once_share() {
        let touches = |textures: Vec<usize>, writes: Vec<(usize, usize)>, reads: Vec<(usize, usize)>| {
            Arc::new(Touches { textures, writes, reads, picked: false, names: String::new() })
        };
        let mut p = Planner::default();
        let mut check = Check::default();
        let mut add = |p: &mut Planner, number, engine, t: Arc<Touches>, s: Shape| {
            let planned = one(p, engine, number, Shape { number, ..s }, 0);
            check.add(Seen { number, value: number, parts: planned.parts, touches: t }, 0);
        };
        // Compute 1 writes 0x100..0x200; direct 2 reads 0x180..0x190 with no wait between them.
        add(&mut p, 1, C, touches(vec![], vec![(0x100, 0x200)], vec![]), shape(1, TITLE_COMPUTE));
        add(&mut p, 2, D, touches(vec![], vec![], vec![(0x180, 0x190)]), shape(2, TITLE_DIRECT));
        // Direct 3 names texture 5, which compute 1 does not: nothing.
        add(&mut p, 3, D, touches(vec![5], vec![], vec![]), Shape { textures: &[5], ..shape(3, TITLE_DIRECT) });
        // Compute 4 names texture 5 too: the planner orders it behind 3.
        add(&mut p, 4, C, touches(vec![5], vec![], vec![]), Shape { textures: &[5], ..shape(4, TITLE_COMPUTE) });
        assert_eq!(check.counts[1], 0, "the texture is ordered");
        assert_eq!(check.counts[2], 1, "the memory is not");
        assert!(check.counts[0] >= 2);
        assert_eq!(hazard(&touches(vec![1, 3], vec![], vec![]), &touches(vec![2, 3], vec![], vec![])), Some(Hazard::Texture(3)));
        assert_eq!(hazard(&touches(vec![], vec![], vec![(0, 10)]), &touches(vec![], vec![], vec![(5, 6)])), None, "two reads");
    }

    #[test]
    fn parts_ordered_by_a_wait_are_not_looked_at() {
        let a = [Part { engine: C, at: 3, behind: 0 }];
        assert!(unordered(&a, &[Part { engine: D, at: 9, behind: 2 }]));
        assert!(!unordered(&a, &[Part { engine: D, at: 9, behind: 3 }]));
        assert!(!unordered(&a, &[Part { engine: C, at: 4, behind: 0 }]), "the same queue");
    }

    #[test]
    fn busy_time_and_time_beside_the_other_queue() {
        assert_eq!(busy(Vec::new(), Vec::new()), (0.0, 0.0, 0.0));
        let (compute, beside, direct) = busy(vec![(0.0, 2.0), (1.0, 3.0), (5.0, 6.0)], vec![(2.5, 5.5), (0.0, 0.5)]);
        assert!((compute - 4.0).abs() < 1e-9);
        assert!((beside - 1.5).abs() < 1e-9, "{beside}");
        assert!((direct - 3.5).abs() < 1e-9);
    }
}
