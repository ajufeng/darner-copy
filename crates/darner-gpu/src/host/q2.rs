//! A host queue of compute type beside the direct queue, for the title's
//! compute queues (`DARNER_ASYNC_QUEUE=serial`; off by default). The first
//! two slices of the second queue; nothing runs beside anything yet.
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
//! What a router with real overlap (S3) needs beyond this: dropping the
//! direct queue's wait behind compute submissions (then the host fence no
//! longer covers them: every CPU wait on the host fence for a value, and the
//! GPU waiters on it, `card_steps::put_off::send` and `gpu_owned::arm`, must
//! wait for (queue, value)); waits between the queues by hazard instead of
//! always; and [`ORDER`] held only around what touches the compute queue.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

pub(crate) use super::two_queues::Engine;

/// Whether the title's compute queues get a host compute queue whose
/// submissions are made in today's order (`DARNER_ASYNC_QUEUE=serial`; off
/// by default).
pub(crate) fn serial() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DARNER_ASYNC_QUEUE").is_ok_and(|v| v.trim() == "serial"))
}

/// Whether a title compute list's recording goes to a host compute list:
/// with [`serial`], once the compute queue is made, with thin lists (only
/// their translation cuts a recording at a call's start), and without the
/// aliased targets (`DARNER_ALIAS_TARGETS`, whose activations discard render
/// targets in whatever list uses them).
pub(crate) fn compute_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // (The queue first, each time: asked before it is made, nothing is kept.)
    if !serial() || queues().is_none() {
        return false;
    }
    *ON.get_or_init(|| {
        let thin = crate::list::thin::wanted();
        let aliased = crate::alias_rt::on();
        if !thin || aliased {
            tracing::warn!(
                thin,
                aliased,
                "DARNER_ASYNC_QUEUE=serial: the title's compute lists stay direct lists (they need DARNER_THIN=1 and no \
                 DARNER_ALIAS_TARGETS); the compute queue is made and stays unused"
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
            "DARNER_ASYNC_QUEUE=serial: a compute list recorded a barrier to a state it may not name (logged once; counted on \
             the line)"
        );
    }
}

/// The values the card has run, by queue ([`completed_value`]): those of
/// submissions that ended on the compute queue, ascending, as long as they
/// can matter. Every other value ended on the direct queue.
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

/// The compute queue, its fences, and what [`send`] keeps between calls.
pub(crate) struct Queues {
    compute: ID3D12CommandQueue,
    /// Signalled on the compute queue behind its part of a submission where
    /// the direct queue's next part waits for it.
    done: ID3D12Fence,
    /// Signalled on the direct queue where the compute queue's next part
    /// waits for everything sent there.
    mark: ID3D12Fence,
    /// Signalled on the compute queue with a submission's value when the
    /// submission ends there (S2, [`Book`]).
    ended: ID3D12Fence,
    /// The direct queue (its interface pointer), for [`order_for`].
    main: usize,
    state: Mutex<State>,
}

// SAFETY: D3D12 queues and fences are free-threaded.
unsafe impl Send for Queues {}
// SAFETY: as above.
unsafe impl Sync for Queues {}

#[derive(Default)]
struct State {
    /// The last values signalled on `done` and `mark`.
    done: u64,
    marks: u64,
    book: Book,
}

static QUEUES: OnceLock<Option<Queues>> = OnceLock::new();

/// Held while a submission with compute lists is put on the queues, and by
/// every other send of the layer to the direct queue while it is put there
/// ([`order_for`]).
static ORDER: Mutex<()> = Mutex::new(());

fn queues() -> Option<&'static Queues> {
    if !serial() {
        return None;
    }
    QUEUES.get().and_then(Option::as_ref)
}

/// Makes the compute queue beside `main`, with [`serial`] (once). Without
/// it, or if it cannot be made, everything stays on `main` as before.
pub(crate) fn init(device: &ID3D12Device, main: &ID3D12CommandQueue) {
    if !serial() {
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
                    let _ = compute.SetName(windows::core::w!("darner title compute queue (serial)"));
                }
                tracing::info!(
                    "DARNER_ASYNC_QUEUE=serial: the title's compute lists record as host compute lists and run on a compute \
                     queue, in the order of today's one queue (nothing overlaps)"
                );
                Some(Queues {
                    compute,
                    done,
                    mark,
                    ended,
                    main: main.as_raw() as usize,
                    state: Mutex::new(State::default()),
                })
            }
            Err(e) => {
                tracing::warn!(error = %e, "DARNER_ASYNC_QUEUE=serial: no compute queue could be made; everything stays on one queue");
                None
            }
        }
    });
}

/// For a send of the layer to `queue` other than through [`send`]: with a
/// compute queue, [`ORDER`] if `queue` is the direct queue, held until the
/// send is on the queue (`super::compute_queue::to_queue`).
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

/// Sends a submission: `lists`, a call of `ExecuteCommandLists` from each
/// of `cuts` on, and `value` signalled on the host fence `fence` behind
/// them on the direct queue `main`. Without compute lists among them this
/// is what the caller did before. With some ([`serial`]): each run of lists
/// of one type goes to its queue, in order, each behind a wait on the card
/// for everything the other queue was given before it; the direct queue
/// waits for the last compute part, and signals `value` behind it.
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
) -> windows::core::Result<()> {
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

/// The value up to which every submission has run, with the host fence
/// (the direct queue's) at `direct` ([`Book::finished_prefix`]); `direct`
/// itself without a compute queue, and `u64::MAX` (a device removed) as it
/// is.
pub(crate) fn completed_value(direct: u64) -> u64 {
    let Some(q) = queues() else {
        return direct;
    };
    if direct == u64::MAX {
        return direct;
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

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if queues().is_none() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    let cuts: Vec<String> =
        CUT_NAMES.iter().enumerate().filter(|&(i, _)| s[CUT_AT + i] > 0.0).map(|(i, n)| format!("{n} {:.1}", s[CUT_AT + i])).collect();
    tracing::info!(
        "compute queue per frame (DARNER_ASYNC_QUEUE=serial): {:.1} submissions with compute lists ({:.1} ended there), {:.1} \
         lists on the compute queue, {:.1} direct lists in those submissions; waits between the queues: compute for direct {:.1}, \
         direct for compute {:.1}; {:.1} compute lists recorded, recordings cut to direct lists: {}; barriers not legal on a \
         compute list {:.2} (should be 0); sends of the layer held for the order {:.1}",
        s[SUBMISSIONS],
        s[ENDED],
        s[COMPUTE_SENT],
        s[DIRECT_SENT],
        s[WAIT_COMPUTE],
        s[WAIT_DIRECT],
        s[RECORDED],
        if cuts.is_empty() { "none".to_owned() } else { cuts.join(", ") },
        s[ILLEGAL],
        s[ORDERED],
    );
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
}
