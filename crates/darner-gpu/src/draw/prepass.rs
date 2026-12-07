//! The mesh pre-pass's runs (`DARNER_MESH_PREPASS=1`, `crate::mesh_prepass`): a list's mesh
//! draws of pipelines the pre-pass takes are held back, each with the binding the title gave
//! it, until the run ends; then every draw's compute twin is recorded, one barrier, and every
//! draw's thin mesh program, in the title's order.
//!
//! When a run ends (`crate::mesh_prepass::End`): before anything else is recorded into the list.
//! Every title call that records goes through `crate::list::host_list`, which records the run
//! first; so do the calls that set state straight onto the list (`crate::list`'s
//! `with_set_state`: targets, viewports, scissors, blend factor, stencil reference, depth
//! bounds, topology), so a run's thin draws all draw under the state the title had set for
//! them, which is the list's at the run's end. Indirect executions and mesh draws the pre-pass
//! does not take end it here. Calls that only change what the next draw binds (pipeline, heaps,
//! root constants, tables and views, buffers, the sample mask) record nothing: they do not end
//! it, and each held draw keeps what it had of them ([`Held`]).
//!
//! What a held draw reads: its twin and its thin draw are bound at the run's end from the
//! binding it had, so the descriptors, constants and title memory they read are as they are
//! then, not at the draw. Nothing that records came between (it would have ended the run), and
//! on the console the card reads them when the list runs, later still: the title cannot change
//! them before that and keep its own picture (as `crate::indirect::merge` holds executions).
//!
//! shortcut: under `DARNER_TABLEFILL` a table's fill version is the list's latest, not the
//! draw's, so no draw is taken.

use super::*;
use crate::mesh_prepass::{Admit, End, Not, Plan};

/// A mesh draw held back: what the title had bound for it, its groups, its records' base in
/// the run's buffer, and the pipelines it runs.
pub(super) struct Held {
    pipeline: usize,
    sample_mask: Option<u64>,
    heaps: [usize; 2],
    graphics: Vec<Root>,
    groups: u32,
    base: u32,
    prepass: crate::pipeline::HostPrepass,
}

/// A list's run.
pub(super) struct Run {
    /// The host list it is recorded into (its address and recording).
    list: (usize, u64),
    plan: Plan,
    draws: Vec<Held>,
}

impl Run {
    fn new(list: (usize, u64)) -> Run {
        Run { list, plan: Plan::default(), draws: Vec::new() }
    }
}

/// The title's binding a run's draw restores, and the one the run's end gives back.
struct Binding {
    pipeline: usize,
    sample_mask: Option<u64>,
    heaps: [usize; 2],
}

impl State {
    /// Whether the list holds a run back.
    pub(crate) fn mesh_run_held(&self) -> bool {
        self.mesh_run.is_some()
    }

    /// Whether the mesh draw of `groups` is held back in the list's run; false for a draw to
    /// record as the title gave it, after the run, which was recorded.
    pub(super) fn mesh_join(&mut self, list: &HostList, groups: [u32; 3]) -> bool {
        let pipeline = self.pipeline as This;
        if !crate::pipeline::prepass_taken(pipeline) {
            self.flush_mesh_run(list, End::Mesh);
            return false;
        }
        let not = if crate::tablefill::active() {
            Some(Not::Tables)
        } else if mesh_test() != 0 || !mesh_kept(self.pipeline) {
            Some(Not::Test)
        } else if sample_mask_on() && self.pixel_mask().is_some() {
            Some(Not::Masked)
        } else if groups[1] != 1 || groups[2] != 1 || !(1..=D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION).contains(&groups[0]) {
            Some(Not::Grid)
        } else {
            None
        };
        let prepass = match not {
            Some(not) => Err(not),
            None => crate::pipeline::host_prepass(pipeline).ok_or(Not::Unmade),
        };
        let prepass = match prepass {
            Ok(prepass) => prepass,
            Err(not) => {
                crate::mesh_prepass::not_taken(not);
                self.flush_mesh_run(list, End::Mesh);
                return false;
            }
        };
        let here = (std::ptr::from_ref(list) as usize, list.recording());
        if self.mesh_run.as_ref().is_some_and(|run| run.list != here) {
            // (Every call that leaves a recording records the run first: not met.)
            once!("a mesh pre-pass run outlived its recording: recorded into the next");
            self.flush_mesh_run(list, End::Recorded);
        }
        let (room, cap) = (crate::mesh_prepass::run_bytes(), crate::mesh_prepass::RUN_DRAWS);
        let admitted = self.mesh_run.get_or_insert_with(|| Run::new(here)).plan.admit(groups[0], prepass.record_bytes, room, cap);
        let base = match admitted {
            Admit::At(base) => base,
            Admit::Ends(end) => {
                self.flush_mesh_run(list, end);
                match self.mesh_run.insert(Run::new(here)).plan.admit(groups[0], prepass.record_bytes, room, cap) {
                    Admit::At(base) => base,
                    // (A new run takes what fits a run: not met.)
                    _ => {
                        self.mesh_run = None;
                        crate::mesh_prepass::not_taken(Not::TooBig);
                        return false;
                    }
                }
            }
            Admit::Never(not) => {
                crate::mesh_prepass::not_taken(not);
                self.flush_mesh_run(list, End::Mesh);
                return false;
            }
        };
        // (It may write the arguments a window holds clamped, as any mesh draw.)
        self.window = None;
        let held = Held {
            pipeline: self.pipeline,
            sample_mask: self.sample_mask,
            heaps: self.heaps,
            graphics: self.graphics.clone(),
            groups: groups[0],
            base,
            prepass,
        };
        if let Some(run) = &mut self.mesh_run {
            run.draws.push(held);
        }
        true
    }

    /// Records the list's run, if one is held: every draw's twin, one barrier, every draw's thin
    /// draw; a draw whose twin could not be recorded is drawn as the title gave it, in its
    /// place. The title's binding is as it was afterwards.
    pub(crate) fn flush_mesh_run(&mut self, list: &HostList, end: End) {
        let Some(run) = self.mesh_run.take() else {
            return;
        };
        if run.draws.is_empty() {
            return;
        }
        crate::mesh_prepass::ended(end, run.draws.len(), run.plan.bytes);
        let now = self.binding();
        // The run's records: a buffer of its own from the card's scratch pool, common when taken
        // (the twins' writes promote it), given back once the list has run, when no thin draw
        // reads it any more. It is left readable at the list's end and decays to common when the
        // submission finishes, as a buffer does (as `DARNER_CLOSE_LEAN=2` leaves the clamp ring's).
        let buffer = list.copy_scratch(run.plan.bytes);
        // SAFETY: a live buffer.
        let gpu = buffer.as_ref().map(|b| unsafe { b.GetGPUVirtualAddress() });
        // What each draw got: its twin recorded (or both left out, `DARNER_GPU_SKIP`), else drawn
        // as it is.
        #[derive(Clone, Copy, PartialEq)]
        enum Twin {
            Written,
            Skipped,
            None,
        }
        let mut twins = vec![Twin::None; run.draws.len()];
        if let Some(gpu) = gpu {
            // The twins bind each draw's graphics roots on the compute side.
            let compute = std::mem::take(&mut self.compute);
            for (d, twin) in run.draws.iter().zip(&mut twins) {
                let Some((_, p)) = d.prepass.pipelines() else {
                    continue;
                };
                self.restore(&Binding { pipeline: d.pipeline, sample_mask: d.sample_mask, heaps: d.heaps });
                if crate::gpuskip::skip_pipeline(self.pipeline as This, false) {
                    *twin = Twin::Skipped;
                    continue;
                }
                self.compute.clone_from(&d.graphics);
                self.prepass_bind = Some((gpu, d.base));
                // Our barriers for it wait for it (`DARNER_BARRIER_BATCH`).
                let _queue = crate::barstat::queue_here();
                if !self.bind(list, p, true) {
                    continue;
                }
                crate::barstat::work(&list.list, crate::barstat::Work::Dispatch);
                // SAFETY: an open list with the twin's pipeline and binding set; a group count
                // within a dispatch's (`mesh_join`).
                unsafe { list.list.Dispatch(d.groups, 1, 1) };
                *twin = Twin::Written;
                crate::mesh_prepass::twin_dispatched();
            }
            self.compute = compute;
            // The compute side holds the twins' root signature and arguments, not the title's:
            // the next dispatch sets its own.
            self.host_roots[1] = 0;
            self.host_pipeline = 0;
            self.root_args.clear_compute();
        } else {
            crate::mesh_prepass::not_taken(Not::Buffer);
        }
        if let Some(buffer) = &buffer
            && twins.contains(&Twin::Written)
        {
            // The one barrier: the twins' writes, before any thin draw reads them.
            // SAFETY: an open list; the list holds the buffer (`copy_scratch`), which the twins
            // left in unordered access.
            unsafe {
                crate::barstat::rb(
                    &list.list,
                    &[crate::host::transition(
                        buffer,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    )],
                )
            };
        }
        // `DARNER_MESH_CENSUS=1`: this run's draws with twins, if it is one the census samples.
        let mut samples = (twins.contains(&Twin::Written) && crate::mesh_prepass::census_due()).then(Vec::new);
        for (d, twin) in run.draws.into_iter().zip(twins) {
            self.restore(&Binding { pipeline: d.pipeline, sample_mask: d.sample_mask, heaps: d.heaps });
            self.graphics = d.graphics;
            match (twin, gpu, d.prepass.pipelines()) {
                (Twin::Written, Some(gpu), Some((thin, _))) => {
                    self.prepass_bind = Some((gpu, d.base));
                    self.thin_draw(list, d.groups, thin);
                    if let Some(samples) = &mut samples
                        && let Some(program) = crate::pipeline::mesh_program(d.pipeline as This)
                    {
                        samples.push(crate::mesh_prepass::Sample { program, base: d.base, slots: d.groups, indirect: false });
                    }
                }
                (Twin::Skipped, ..) => {}
                _ => {
                    if gpu.is_some() {
                        crate::mesh_prepass::not_taken(Not::Bind);
                    }
                    self.prepass_bind = None;
                    self.dispatch_mesh_plain(list, [d.groups, 1, 1]);
                }
            }
        }
        self.prepass_bind = None;
        if let (Some(samples), Some(buffer)) = (samples, &buffer)
            && !samples.is_empty()
        {
            census_copy(list, buffer, samples);
        }
        self.restore(&now.0);
        self.graphics = now.1;
    }

    /// The title's binding now: what [`State::restore`] gives back, and its graphics roots.
    fn binding(&self) -> (Binding, Vec<Root>) {
        (
            Binding { pipeline: self.pipeline, sample_mask: self.sample_mask, heaps: self.heaps },
            self.graphics.clone(),
        )
    }

    /// The title's pipeline, sample mask and heaps as `b` has them (the graphics roots are the
    /// caller's to set).
    fn restore(&mut self, b: &Binding) {
        self.pipeline = b.pipeline;
        self.sample_mask = b.sample_mask;
        if self.heaps != b.heaps {
            self.heaps = b.heaps;
            self.heap_memo = Default::default();
        }
    }

    /// A held draw of `groups` groups with the thin pipeline `thin`, its binding restored, as
    /// [`State::dispatch_mesh_plain`] draws with the title's.
    fn thin_draw(&mut self, list: &HostList, groups: u32, thin: &HostPipeline) {
        // Our barriers for the draw wait for it (`DARNER_BARRIER_BATCH`).
        let _queue = crate::barstat::queue_here();
        let ran = self.prepare_pipeline(list, thin, false, true)
            && match list.list.cast::<ID3D12GraphicsCommandList6>() {
                Ok(l6) => {
                    crate::barstat::work(&list.list, crate::barstat::Work::Other);
                    // SAFETY: an open list with the thin pipeline and its binding set; a group
                    // count within a dispatch's.
                    unsafe { l6.DispatchMesh(groups, 1, 1) };
                    self.drew(Some(thin));
                    self.finish_depth_writes(list);
                    crate::tally::add(&DRAWN, 1);
                    true
                }
                Err(_) => false,
            };
        if !ran {
            list.taint_queries();
            not_run(self.pipeline as This);
        }
    }
}

/// `DARNER_MESH_CENSUS=1`: after a sampled run's thin draws, its draws' group 0 headers from
/// the run's records' buffer (left readable by the run) to a read-back of
/// [`crate::mesh_prepass::SAMPLE_BYTES`] a draw, read when its list has long run
/// (`crate::mesh_prepass::census_taken`). The buffer is moved to be copied from and back, which
/// waits for the thin draws: only in the census, one run in many.
fn census_copy(list: &HostList, buffer: &ID3D12Resource, samples: Vec<crate::mesh_prepass::Sample>) {
    use crate::mesh_prepass::SAMPLE_BYTES;
    let Some(host) = crate::host::host() else {
        return;
    };
    let Some(back) = host.read_back_buffer(samples.len() as u64 * SAMPLE_BYTES) else {
        return;
    };
    list.keep(&back);
    let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    // SAFETY: an open list; the list holds both buffers; the records' buffer is in the state
    // the run's barrier left it in, the read-back in the copy destination's.
    unsafe {
        crate::barstat::rb(&list.list, &[crate::host::transition(buffer, read, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        crate::barstat::work(&list.list, crate::barstat::Work::Other);
        for (i, s) in samples.iter().enumerate() {
            list.list.CopyBufferRegion(&back, i as u64 * SAMPLE_BYTES, buffer, u64::from(s.base), 16);
        }
        crate::barstat::rb(&list.list, &[crate::host::transition(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, read)]);
    }
    crate::mesh_prepass::census_taken(back, samples);
}
