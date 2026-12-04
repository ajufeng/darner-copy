//! `DARNER_PAGE_BUFFERS` through the real path of a submission: a copy with
//! two sides whose side for shaders is held page by page (`crate::pagebuf`)
//! is refreshed, read on the card, written on the card and landed.

use super::Shadow;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use windows::Win32::Graphics::Direct3D12::*;
use crate::memcalls::sys::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

const TILE: usize = 64 << 10;
const TILES: usize = 8;
const BYTES: usize = TILES * TILE;

/// The card's side of `shadow`, whole, as a copy out of it reads it after
/// `record` put its commands on the list; the list is submitted the way a
/// title's list is (the sends ahead of it, the compare and the landing
/// behind it) and waited for.
fn submit(host: &crate::host::Host, shadow: &Arc<Shadow>, readback: &ID3D12Resource, record: impl FnOnce(&crate::host::HostList), step: &str) -> Vec<u8> {
    let commands = host.new_list().expect("command list");
    shadow.refresh(&commands, shadow.start, BYTES as u64);
    record(&commands);
    // SAFETY: an open list; live buffers; states put back; everything is held until the list has run.
    unsafe {
        commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        commands.list.CopyBufferRegion(readback, 0, &shadow.buffer, 0, BYTES as u64);
        commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        commands.list.Close().unwrap();
        host.execute_sync_internal(&commands);
        host.device.GetDeviceRemovedReason().unwrap_or_else(|e| panic!("{step}: the device is gone ({e})"));
        assert_eq!(host.log_messages(), None, "{step}");
        let mut mapped = std::ptr::null_mut();
        readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: BYTES }), Some(&mut mapped)).unwrap();
        let out = std::slice::from_raw_parts(mapped.cast::<u8>(), BYTES).to_vec();
        readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        out
    }
}

fn first_difference(a: &[u8], b: &[u8]) -> Option<(usize, u8, u8)> {
    a.iter().zip(b).position(|(x, y)| x != y).map(|at| (at, a[at], b[at]))
}

#[test]
#[ignore = "on the adapter: run it by name with --ignored --nocapture"]
fn a_copy_held_page_by_page_is_title_memory_on_the_card() {
    let host = crate::host::host().expect("D3D12 host required");
    if crate::pagebuf::tier(&host.device) < 2 || !super::cards() || !host.card_ready() {
        eprintln!("no tiled resources of tier 2, or no copies with two sides; skipped");
        return;
    }
    // SAFETY: fresh zeroed pages of the test's own, freed at the end.
    let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert_ne!(base, 0);
    // SAFETY: the test's pages; no list is in the air between the submissions.
    let title = |at: usize, len: usize| unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, len) };
    let (staging, data) = host.shared_buffer(BYTES as u64).expect("the CPU's side");
    let (buffer, paged) = crate::pagebuf::make_on(&host.device, BYTES as u64).expect("a reserved buffer");
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, data, gpu, base as u64, BYTES as u64);
    shadow.card = Some(super::Card {
        staging: super::CardCpu::Shared(staging),
        before: Default::default(),
        before_lock: Default::default(),
        dirty: Default::default(),
        sent: Default::default(),
        touched: Default::default(),
        me: Default::default(),
        nomirror: Default::default(),
        size: BYTES as u64,
        arena: super::Arena::No,
        system: true,
        paged: Some(paged.clone()),
        seen: None,
        onepass: Default::default(),
    });
    let shadow = Arc::new(shadow);
    super::carded(&shadow);
    let readback = host.read_back_buffer(BYTES as u64).expect("readback");
    let given = || paged.bytes().0 / TILE as u64;

    // 1. Title memory of zeros: nothing gets memory, the card reads zeros.
    let card = submit(host, &shadow, &readback, |_| {}, "all zeros");
    assert_eq!(first_difference(&card, title(0, BYTES)), None, "all zeros");
    assert_eq!(given(), 0, "a buffer of zeros takes no memory");

    // 2. The CPU writes into tiles 1 and 5: those two get memory.
    for (i, b) in title(TILE + 100, 3000).iter_mut().enumerate() {
        *b = (i * 7 + 1) as u8;
    }
    title(5 * TILE + TILE - 4, 4).copy_from_slice(&[1, 2, 3, 4]);
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 1 and 5");
    assert_eq!(first_difference(&card, title(0, BYTES)), None, "tiles 1 and 5 written by the CPU");
    assert_eq!(given(), 2);

    // 3. A write across the border of tiles 2 and 3, and a change in tile 1.
    title(3 * TILE - 2, 4).copy_from_slice(&[9, 8, 7, 6]);
    title(TILE + 100, 4).copy_from_slice(&[0, 0, 0, 0]);
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 2 and 3");
    assert_eq!(first_difference(&card, title(0, BYTES)), None, "tiles 2 and 3 written by the CPU");
    assert_eq!(given(), 4);

    // 4. The card writes 256 bytes into tile 6, which has no memory, and
    // into tile 1, which has: both are on the card after the list, and in
    // title memory once it has landed.
    let (upload, upload_data) = host.upload_buffer(512).expect("what the card writes");
    // SAFETY: the mapping of 512 bytes.
    unsafe {
        for i in 0..512 {
            upload_data.add(i).write((i as u8) | 0x80);
        }
    }
    let (in_six, in_one) = (6 * TILE + 4096, TILE + 8192);
    let card = submit(
        host,
        &shadow,
        &readback,
        |commands| {
            shadow.gpu_writes(commands, (base + in_six) as u64, 256);
            shadow.gpu_writes(commands, (base + in_one) as u64, 256);
            // SAFETY: an open list; the ranges lie in the buffers.
            unsafe {
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                commands.list.CopyBufferRegion(&shadow.buffer, in_six as u64, &upload, 0, 256);
                commands.list.CopyBufferRegion(&shadow.buffer, in_one as u64, &upload, 256, 256);
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
        },
        "the card writes tiles 6 and 1",
    );
    let wrote: Vec<u8> = (0..512).map(|i| (i as u8) | 0x80).collect();
    assert_eq!(&card[in_six..in_six + 256], &wrote[..256], "the card's write where there was no memory");
    assert_eq!(&card[in_one..in_one + 256], &wrote[256..], "the card's write where there was memory");
    assert!(card[6 * TILE..in_six].iter().all(|&b| b == 0) && card[in_six + 256..7 * TILE].iter().all(|&b| b == 0), "the rest of the tile given for the write is zeros");
    assert_eq!(given(), 5);
    assert_eq!(title(in_six, 256), &wrote[..256], "landed in title memory, tile 6");
    assert_eq!(title(in_one, 256), &wrote[256..], "landed in title memory, tile 1");
    // (What the card holds is what title memory holds, everywhere.)
    assert_eq!(first_difference(&card, title(0, BYTES)), None, "after the landing");

    // 5. One more round with nothing new: still equal, tiles 0, 4 and 7
    // never got memory.
    let card = submit(host, &shadow, &readback, |_| {}, "the end");
    assert_eq!(first_difference(&card, title(0, BYTES)), None, "the end");
    assert_eq!(given(), 5);
    assert!(paged.written());
    eprintln!("{}", crate::pagebuf::line());
    let live = crate::pagebuf::STATS[0].load(Ordering::Relaxed);
    drop(shadow);
    let _ = live;
    // SAFETY: the test's pages; every list has run.
    unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
}

/// `DARNER_PAGE_BUFFERS=2` through the real path of a submission, for a window of title memory
/// outside buffers whose CPU side is private memory of ours (the sparse mirror): tiles get memory
/// for what the CPU wrote, in the PC's memory while the card is held back; a tile that is zeros
/// again gives its memory back; a tile whose title memory is freed does too; a tile the card was
/// declared to write keeps its memory when it is zeros again; tiles asked to move go to the card
/// once it has room, their bytes with them. After every step the card's side is title memory.
/// Run with `DARNER_PAGE_BUFFERS=2` (else skipped).
#[test]
#[ignore = "on the adapter, with DARNER_PAGE_BUFFERS=2: run it by name with --ignored --nocapture"]
fn a_window_held_page_by_page_round_trip_in_mode_two() {
    use crate::pagebuf::{Class, NO_CARD, STATS};
    use crate::memcalls::sys::MEM_DECOMMIT;
    let host = crate::host::host().expect("D3D12 host required");
    let (adapter, software) = host.adapter_name().unwrap_or_else(|| ("unknown".into(), false));
    assert!(!software, "the host is on a software adapter; this test is for the card");
    eprintln!("adapter {adapter}");
    if !crate::pagebuf::two() || !super::cards() || !host.card_ready() {
        eprintln!("not DARNER_PAGE_BUFFERS=2 on an adapter of tiled resources tier 2, or no copies with two sides; skipped");
        return;
    }
    // SAFETY: fresh zeroed pages of the test's own: title memory and the mirror (which the copy
    // frees when it goes).
    let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    // SAFETY: as above.
    let mirror = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert!(base != 0 && mirror != 0);
    // SAFETY: the test's pages; no list is in the air between the submissions.
    let title = |at: usize, len: usize| unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, len) };
    let (buffer, paged) = crate::pagebuf::make_as(&host.device, BYTES as u64, Class::Windows).expect("a reserved buffer");
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, mirror as *mut u8, gpu, base as u64, BYTES as u64);
    shadow.window = true;
    // (The mirror's `Drop` takes this off again.)
    super::PRIVATE_CPU_BYTES.fetch_add(BYTES as u64, Ordering::Relaxed);
    shadow.card = Some(super::Card {
        staging: super::CardCpu::Private { address: mirror, size: BYTES as u64 },
        before: Default::default(),
        before_lock: Default::default(),
        dirty: Default::default(),
        sent: Default::default(),
        touched: Default::default(),
        me: Default::default(),
        nomirror: Default::default(),
        size: BYTES as u64,
        arena: super::Arena::No,
        system: true,
        paged: Some(paged.clone()),
        seen: None,
        onepass: Default::default(),
    });
    let shadow = Arc::new(shadow);
    super::carded(&shadow);
    assert!(shadow.sparse_mirror(), "a private mirror of a copy held page by page is filled sparsely");
    let readback = host.read_back_buffer(BYTES as u64).expect("readback");
    let given = || paged.bytes().0 / TILE as u64;
    let stat = |i: usize| STATS[i].load(Ordering::Relaxed);
    let equal = |card: &[u8], step: &str| {
        assert_eq!(first_difference(card, title(0, BYTES)), None, "{step}: the card's side is title memory");
    };

    // 1. All zeros: no tile has memory, and the mirror was not written.
    NO_CARD.store(true, Ordering::Relaxed);
    let spared = stat(19);
    let card = submit(host, &shadow, &readback, |_| {}, "all zeros");
    equal(&card, "all zeros");
    assert_eq!(given(), 0);
    eprintln!("mirror bytes left untouched: {} KiB", (stat(19) - spared) >> 10);

    // 2. The CPU writes tiles 1, 3, 5 and 6: they get memory in the PC's memory.
    for tile in [1usize, 3, 5, 6] {
        title(tile * TILE + 64, 8).copy_from_slice(&[tile as u8, 1, 2, 3, 4, 5, 6, 7]);
    }
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 1, 3, 5 and 6");
    equal(&card, "tiles 1, 3, 5 and 6");
    assert_eq!(given(), 4);
    assert_eq!(paged.placed(), (0, 4), "in the PC's memory while the card is held back");

    // 3. Tile 5 is zeros again: it gives its memory back, and the card reads zeros there.
    let unmapped = stat(14);
    title(5 * TILE + 64, 8).fill(0);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 5 zeros again");
    equal(&card, "tile 5 zeros again");
    assert_eq!(given(), 3);
    assert_eq!(stat(14), unmapped + 1);

    // 4. The title frees tile 1's memory: it goes too. Then the title maps it again (zeros).
    let freed = stat(15);
    // SAFETY: the test's own pages.
    unsafe { VirtualFree((base + TILE) as *mut _, TILE, MEM_DECOMMIT) };
    crate::inplace::title_memory_freeing(base + TILE, TILE);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 freed");
    assert!(card[TILE..2 * TILE].iter().all(|&b| b == 0), "tile 1 reads zeros");
    assert_eq!(given(), 2);
    assert_eq!(stat(15), freed + 1);
    // SAFETY: as above; committed again, zeros.
    unsafe { VirtualAlloc((base + TILE) as *const _, TILE, MEM_COMMIT, PAGE_READWRITE) };
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 back");
    equal(&card, "tile 1 back");

    // 5. The card writes 256 bytes into tile 6 (declared): it keeps its memory when the title
    // makes it zeros again.
    let (upload, upload_data) = host.upload_buffer(256).expect("what the card writes");
    // SAFETY: the mapping of 256 bytes.
    unsafe { std::ptr::write_bytes(upload_data, 0x5a, 256) };
    let in_six = 6 * TILE + 4096;
    let card = submit(
        host,
        &shadow,
        &readback,
        |commands| {
            shadow.gpu_writes(commands, (base + in_six) as u64, 256);
            // SAFETY: an open list; the ranges lie in the buffers.
            unsafe {
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                commands.list.CopyBufferRegion(&shadow.buffer, in_six as u64, &upload, 0, 256);
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
        },
        "the card writes tile 6",
    );
    equal(&card, "the card writes tile 6");
    assert_eq!(title(in_six, 4), &[0x5a; 4], "landed in title memory");
    assert!(paged.tile_written(6));
    title(6 * TILE, TILE).fill(0);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 6 zeros, written by the card");
    equal(&card, "tile 6 zeros, written by the card");
    assert_eq!(given(), 2, "a tile the card wrote keeps its memory");

    // 6. The card has room again: tile 3 (in the PC's memory, never written by the card) moves,
    // with its bytes; tile 6 (written by the card) stays.
    NO_CARD.store(false, Ordering::Relaxed);
    let moved = stat(16);
    let (ranges, asked) = paged.want_card(16);
    assert_eq!(asked, 1, "only tile 3 is asked to move");
    shadow.card_changed_runs(ranges.into_iter());
    let card = submit(host, &shadow, &readback, |_| {}, "tile 3 moved to the card");
    equal(&card, "tile 3 moved to the card");
    assert_eq!(stat(16), moved + 1);
    assert_eq!(paged.placed(), (1, 1));
    // And it is read as before after a change.
    title(3 * TILE + 200, 2).copy_from_slice(&[7, 7]);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 3 changed on the card");
    equal(&card, "tile 3 changed on the card");

    eprintln!("{}", crate::pagebuf::line());
    eprintln!("{}", crate::pagebuf::class_line());
    drop(shadow);
    // SAFETY: the test's pages; every list has run. (The mirror went with the copy.)
    unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
}

/// `DARNER_PAGE_BUFFERS=3` through the real path of a submission, on the card `DARNER_ADAPTER`
/// names (not the RTX 5070): a window written straight into its tiles. Its mirror is only
/// reserved; the refreshes write title memory into tiles in the PC's memory through the CPU's
/// mapping of their heaps, and nothing of the window goes up by a send; zeros take no tile; a
/// change in a tile with memory maps nothing; the title freeing memory unmaps nothing (the bytes
/// are counted as kept). A shader write declared for it ends the direct way: the mirror gets its
/// pages and title memory, and from then on it is a copy with two sides (the card's write lands
/// in title memory, later changes are sent). After every step the card's side is title memory.
/// Run with `DARNER_PAGE_BUFFERS=3` (else skipped).
#[test]
#[ignore = "on the card DARNER_ADAPTER names, with DARNER_PAGE_BUFFERS=3: run it by name with --ignored --nocapture"]
fn a_window_written_straight_into_its_tiles_round_trip_in_mode_three() {
    use crate::pagebuf::STATS;
    let Some(host) = crate::pagebuf::test_card() else {
        return;
    };
    if !crate::pagebuf::three() || !super::cards() || !host.card_ready() || crate::pagebuf::tier(&host.device) < 2 {
        eprintln!("not DARNER_PAGE_BUFFERS=3 on an adapter of tiled resources tier 2, or no copies with two sides; skipped");
        return;
    }
    // SAFETY: fresh zeroed pages of the test's own, freed at the end.
    let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert_ne!(base, 0);
    // SAFETY: the test's pages; no list is in the air between the submissions.
    let title = |at: usize, len: usize| unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, len) };
    let (buffer, paged) = crate::pagebuf::make_direct_on(&host.device, BYTES as u64).expect("a reserved buffer written straight in");
    let (staging, mirror) = super::CardCpu::lazy(BYTES as u64).expect("a mirror only reserved");
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, mirror, gpu, base as u64, BYTES as u64);
    shadow.window = true;
    shadow.card = Some(super::Card {
        staging,
        before: Default::default(),
        before_lock: Default::default(),
        dirty: Default::default(),
        sent: Default::default(),
        touched: Default::default(),
        me: Default::default(),
        nomirror: Default::default(),
        size: BYTES as u64,
        arena: super::Arena::No,
        system: true,
        paged: Some(paged.clone()),
        seen: None,
        onepass: Default::default(),
    });
    // (As `made_window` does for such a window.)
    shadow.card.as_ref().unwrap().nomirror.off.store(true, Ordering::SeqCst);
    let shadow = Arc::new(shadow);
    super::carded(&shadow);
    let readback = host.read_back_buffer(BYTES as u64).expect("readback");
    let given = || paged.bytes().0 / TILE as u64;
    let stat = |i: usize| STATS[i].load(Ordering::Relaxed);
    let equal = |card: &[u8], step: &str| {
        assert_eq!(first_difference(card, title(0, BYTES)), None, "{step}: the card's side is title memory");
    };
    let sent = stat(25);

    // 1. All zeros: no tile has memory.
    let card = submit(host, &shadow, &readback, |_| {}, "all zeros");
    equal(&card, "all zeros");
    assert_eq!(given(), 0);

    // 2. The CPU writes tiles 1, 3 and 5: they get memory in the PC's memory, written straight in.
    let straight = stat(21);
    for tile in [1usize, 3, 5] {
        title(tile * TILE + 64, 8).copy_from_slice(&[tile as u8, 1, 2, 3, 4, 5, 6, 7]);
    }
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 1, 3 and 5");
    equal(&card, "tiles 1, 3 and 5");
    assert_eq!(given(), 3);
    assert_eq!(paged.placed(), (0, 3), "in the PC's memory");
    assert!(stat(21) > straight, "written straight in");

    // 3. A change in tile 3, which has memory: nothing is mapped.
    let mapped = stat(22);
    title(3 * TILE + 5000, 3).copy_from_slice(&[9, 9, 9]);
    let card = submit(host, &shadow, &readback, |_| {}, "a change in tile 3");
    equal(&card, "a change in tile 3");
    assert_eq!(stat(22), mapped, "nothing mapped for a tile that has memory");
    assert_eq!(given(), 3);

    // 4. The title frees tile 1's memory (said, not done: title memory stays readable): the tile
    // keeps its memory and its mapping.
    let kept = stat(24);
    crate::inplace::title_memory_freeing(base + TILE, TILE);
    assert_eq!(stat(24), kept + TILE as u64, "the bytes freed under a tile with memory are counted as kept");
    assert_eq!(given(), 3);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 freed");
    equal(&card, "tile 1 freed");
    assert_eq!(stat(25), sent, "nothing of the window went up by a send while it was written straight in");
    assert!(paged.is_direct());

    // 5. The card writes 256 bytes into tile 6 (declared): the window leaves the direct way; the
    // write lands in title memory.
    let left = stat(23);
    let (upload, upload_data) = host.upload_buffer(256).expect("what the card writes");
    // SAFETY: the mapping of 256 bytes.
    unsafe { std::ptr::write_bytes(upload_data, 0x5a, 256) };
    let in_six = 6 * TILE + 4096;
    let card = submit(
        host,
        &shadow,
        &readback,
        |commands| {
            shadow.gpu_writes(commands, (base + in_six) as u64, 256);
            // SAFETY: an open list; the ranges lie in the buffers.
            unsafe {
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                commands.list.CopyBufferRegion(&shadow.buffer, in_six as u64, &upload, 0, 256);
                commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
        },
        "the card writes tile 6",
    );
    assert!(!paged.is_direct(), "a declared shader write ends the direct way");
    assert_eq!(stat(23), left + 1);
    assert_eq!(title(in_six, 4), &[0x5a; 4], "landed in title memory");
    equal(&card, "the card writes tile 6");

    // 6. Now a copy with two sides: a change in tile 0 is sent and read.
    let sent = stat(25);
    title(100, 4).copy_from_slice(&[1, 2, 3, 4]);
    let card = submit(host, &shadow, &readback, |_| {}, "two sides: a change in tile 0");
    equal(&card, "two sides: a change in tile 0");
    assert!(stat(25) > sent, "sent as a copy with two sides");

    eprintln!("{}", crate::pagebuf::line());
    eprintln!("{}", crate::pagebuf::frame_line(0));
    eprintln!("{}", crate::pagebuf::class_line());
    drop(shadow);
    // SAFETY: the test's pages; every list has run.
    unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
}

/// `DARNER_PAGE_DEAD_S` through the real path of a submission, on the card `DARNER_ADAPTER`
/// names: of a window written straight into its tiles, the tiles wholly under
/// memory the title freed that long ago give their memory back at the next send, with nothing
/// written (they read zeros; the pool has their tiles again once the submissions have run). A
/// tile written anything but zeros since its memory was freed stays, a tile freed in part stays,
/// nothing leaves before its time, and a tile that left gets memory again, whole from title
/// memory, when a refresh finds bytes there. Run with `DARNER_PAGE_BUFFERS=3` and
/// `DARNER_PAGE_DEAD_S=1` (else skipped).
#[test]
#[ignore = "on the card DARNER_ADAPTER names, with DARNER_PAGE_BUFFERS=3 and DARNER_PAGE_DEAD_S=1: run it by name with --ignored --nocapture"]
fn tiles_under_freed_title_memory_give_their_memory_back_in_mode_three() {
    use crate::pagebuf::STATS;
    let Some(host) = crate::pagebuf::test_card() else {
        return;
    };
    let Some(after) = crate::pagebuf::dead_after() else {
        eprintln!("not DARNER_PAGE_DEAD_S; skipped");
        return;
    };
    if !crate::pagebuf::three() || !super::cards() || !host.card_ready() || crate::pagebuf::tier(&host.device) < 2 {
        eprintln!("not DARNER_PAGE_BUFFERS=3 on an adapter of tiled resources tier 2, or no copies with two sides; skipped");
        return;
    }
    // SAFETY: fresh zeroed pages of the test's own, freed at the end.
    let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert_ne!(base, 0);
    // SAFETY: the test's pages; no list is in the air between the submissions.
    let title = |at: usize, len: usize| unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, len) };
    let (buffer, paged) = crate::pagebuf::make_direct_on(&host.device, BYTES as u64).expect("a reserved buffer written straight in");
    let (staging, mirror) = super::CardCpu::lazy(BYTES as u64).expect("a mirror only reserved");
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, mirror, gpu, base as u64, BYTES as u64);
    shadow.window = true;
    shadow.card = Some(super::Card {
        staging,
        before: Default::default(),
        before_lock: Default::default(),
        dirty: Default::default(),
        sent: Default::default(),
        touched: Default::default(),
        me: Default::default(),
        nomirror: Default::default(),
        size: BYTES as u64,
        arena: super::Arena::No,
        system: true,
        paged: Some(paged.clone()),
        seen: None,
        onepass: Default::default(),
    });
    // (As `made_window` does for such a window.)
    shadow.card.as_ref().unwrap().nomirror.off.store(true, Ordering::SeqCst);
    let shadow = Arc::new(shadow);
    super::carded(&shadow);
    let readback = host.read_back_buffer(BYTES as u64).expect("readback");
    let given = || paged.bytes().0 / TILE as u64;
    let stat = |i: usize| STATS[i].load(Ordering::Relaxed);
    let equal = |card: &[u8], step: &str| {
        assert_eq!(first_difference(card, title(0, BYTES)), None, "{step}: the card's side is title memory");
    };
    // Whether shaders read tile `tile` of the window through `cpu`, a tile's place in the PC's
    // memory: a byte put there behind the window's back shows on the card or does not.
    let reads = |cpu: usize, tile: usize, step: &str| {
        assert_ne!(cpu, 0, "{step}");
        // SAFETY: a tile of a pool heap the CPU sees, mapped for as long as the heap lives (the
        // window's other tiles hold it); no list is in the air; the byte is put back.
        let was = unsafe { std::ptr::replace((cpu + 777) as *mut u8, 0xee) };
        let card = read_card(host, &shadow, &readback, step);
        // SAFETY: as above.
        unsafe { *((cpu + 777) as *mut u8) = was };
        card[tile * TILE + 777] == 0xee
    };
    let wait = || std::thread::sleep(std::time::Duration::from_millis(u64::from(after) * 100 + 250));
    let sent = stat(25);

    // 1. Tiles 1, 2, 3 and 5 hold bytes.
    for tile in [1usize, 2, 3, 5] {
        title(tile * TILE + 64, 8).copy_from_slice(&[tile as u8, 1, 2, 3, 4, 5, 6, 7]);
    }
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 1, 2, 3 and 5");
    equal(&card, "tiles 1, 2, 3 and 5");
    assert_eq!(given(), 4);
    let leaving = stat(18);
    let (cpu1, cpu2) = (paged.cpu_of(1), paged.cpu_of(2));
    assert!(reads(cpu1, 1, "tile 1 with memory"), "shaders read tile 1 where the CPU writes it");

    // 2. The title frees the memory of tiles 1 to 3 and of half of tile 5; what is there next
    // shows zeros in tiles 1 and 2 (fresh pages), and tile 3 is written again. Nothing leaves
    // before its time.
    crate::inplace::title_memory_freeing(base + TILE, 3 * TILE);
    crate::inplace::title_memory_freeing(base + 5 * TILE, TILE / 2);
    title(TILE, 2 * TILE).fill(0);
    title(3 * TILE + 9000, 4).copy_from_slice(&[7, 7, 7, 7]);
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 1 to 3 freed, 3 written again");
    equal(&card, "tiles 1 to 3 freed, 3 written again");
    assert_eq!(given(), 4, "nothing leaves before its time");
    super::paged_dead_sweep(30);
    let card = submit(host, &shadow, &readback, |_| {}, "a look before the time");
    equal(&card, "a look before the time");
    assert_eq!(given(), 4, "nothing leaves before its time, looked at or not");
    assert!(reads(cpu1, 1, "tile 1 before the time"), "tile 1 still maps its memory");

    // 3. After the time, with nothing written: the look puts the window on the next send's list,
    // and tiles 1 and 2 give their memory back (3 was written again; 5 was freed in part).
    wait();
    let unmapped = stat(6);
    super::paged_dead_sweep(60);
    let card = submit(host, &shadow, &readback, |_| {}, "after the time");
    assert_eq!(given(), 2, "tiles 1 and 2 left");
    equal(&card, "after the time");
    assert_eq!(paged.placed(), (0, 2), "in the PC's memory");
    assert!(stat(6) > unmapped, "their mapping went on the queue");
    assert_eq!((paged.cpu_of(1), paged.cpu_of(2)), (0, 0), "no memory");
    assert_ne!((paged.cpu_of(3), paged.cpu_of(5)), (0, 0), "tiles 3 and 5 stay");
    assert!(!reads(cpu1, 1, "tile 1 after it left"), "shaders no longer read tile 1's old memory");
    assert!(!reads(cpu2, 2, "tile 2 after it left"), "shaders no longer read tile 2's old memory");

    // 4. Later looks take nothing more, and what left is back in the pool after the submissions
    // it waits for.
    wait();
    super::paged_dead_sweep(90);
    let card = submit(host, &shadow, &readback, |_| {}, "a later look");
    equal(&card, "a later look");
    assert_eq!(given(), 2);
    // (Things let go wait some submissions more: `crate::host` `bury_lag`.)
    for _ in 0..200 {
        if stat(18) == leaving {
            break;
        }
        read_card(host, &shadow, &readback, "submissions for what left");
    }
    assert_eq!(stat(18), leaving, "no tile waits for submissions any more");

    // 5. The title writes tile 1 again: it gets memory, the whole tile from title memory, and
    // shaders read it there. Tile 2 stays without.
    title(TILE + 30000, 4).copy_from_slice(&[4, 3, 2, 1]);
    title(2 * TILE - 4, 4).copy_from_slice(&[9, 8, 7, 6]);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 written again");
    equal(&card, "tile 1 written again");
    assert_eq!(given(), 3);
    assert_eq!(paged.cpu_of(2), 0);
    assert!(reads(paged.cpu_of(1), 1, "tile 1 with memory again"), "shaders read tile 1 where the CPU writes it now");

    // 6. The whole window freed and showing zeros: every tile leaves. Then every tile is
    // written: all of them have memory again.
    crate::inplace::title_memory_freeing(base, BYTES);
    title(0, BYTES).fill(0);
    let card = submit(host, &shadow, &readback, |_| {}, "the whole window freed");
    equal(&card, "the whole window freed");
    wait();
    super::paged_dead_sweep(120);
    let card = submit(host, &shadow, &readback, |_| {}, "the whole window freed, after the time");
    equal(&card, "the whole window freed, after the time");
    assert_eq!(given(), 0, "every tile left");
    for tile in 0..TILES {
        title(tile * TILE + 128, 4).copy_from_slice(&[0xa0 + tile as u8, 1, 2, 3]);
    }
    let card = submit(host, &shadow, &readback, |_| {}, "the whole window written");
    equal(&card, "the whole window written");
    assert_eq!(given(), TILES as u64);
    assert_eq!(stat(25), sent, "nothing of the window went up by a send");
    assert!(paged.is_direct());

    eprintln!("{}", crate::pagebuf::line());
    eprintln!("{}", crate::pagebuf::class_line());
    drop(shadow);
    // SAFETY: the test's pages; every list has run.
    unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
}

/// The first `bytes` of the card's side of `shadow` as a copy out of it reads them, after a
/// refresh of them (`refresh`) or with nothing refreshed; submitted as a title's list is.
fn copy_out(host: &crate::host::Host, shadow: &Arc<Shadow>, readback: &ID3D12Resource, bytes: usize, refresh: bool, step: &str) -> Vec<u8> {
    let commands = host.new_list().expect("command list");
    if refresh {
        shadow.refresh(&commands, shadow.start, bytes as u64);
    }
    // SAFETY: an open list; live buffers; states put back; everything is held until the list has run.
    unsafe {
        commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        commands.list.CopyBufferRegion(readback, 0, &shadow.buffer, 0, bytes as u64);
        commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        commands.list.Close().unwrap();
        host.execute_sync_internal(&commands);
        host.device.GetDeviceRemovedReason().unwrap_or_else(|e| panic!("{step}: the device is gone ({e})"));
        assert_eq!(host.log_messages(), None, "{step}");
        let mut mapped = std::ptr::null_mut();
        readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: bytes }), Some(&mut mapped)).unwrap();
        let out = std::slice::from_raw_parts(mapped.cast::<u8>(), bytes).to_vec();
        readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        out
    }
}

/// A window of `bytes` over title memory at `base`, written straight into its tiles (as
/// `made_window` makes one in mode 3).
fn direct_window(host: &crate::host::Host, base: usize, bytes: usize) -> (Arc<Shadow>, Arc<crate::pagebuf::Paged>) {
    let (buffer, paged) = crate::pagebuf::make_direct_on(&host.device, bytes as u64).expect("a reserved buffer written straight in");
    let (staging, mirror) = super::CardCpu::lazy(bytes as u64).expect("a mirror only reserved");
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, mirror, gpu, base as u64, bytes as u64);
    shadow.window = true;
    shadow.card = Some(super::Card {
        staging,
        before: Default::default(),
        before_lock: Default::default(),
        dirty: Default::default(),
        sent: Default::default(),
        touched: Default::default(),
        me: Default::default(),
        nomirror: Default::default(),
        size: bytes as u64,
        arena: super::Arena::No,
        system: true,
        paged: Some(paged.clone()),
        seen: None,
        onepass: Default::default(),
    });
    shadow.card.as_ref().unwrap().nomirror.off.store(true, Ordering::SeqCst);
    let shadow = Arc::new(shadow);
    super::carded(&shadow);
    (shadow, paged)
}

/// `DARNER_PAGE_DRAIN` through the real path of a submission, on the card `DARNER_ADAPTER`
/// names: two windows written straight in fill a heap of the pool and start
/// a second; the first window goes, and the heap it leaves almost empty is chosen: the other
/// window's tiles in it move to the other heap at its next send, with nothing written (the
/// card's side stays title memory, and shaders read the tiles at their new place, no longer at
/// the old), and the heap goes back once the submissions have run. Run with
/// `DARNER_PAGE_BUFFERS=3` and `DARNER_PAGE_DRAIN=1` (else skipped).
#[test]
#[ignore = "on the card DARNER_ADAPTER names, with DARNER_PAGE_BUFFERS=3 and DARNER_PAGE_DRAIN=1: run it by name with --ignored --nocapture"]
fn the_emptiest_heap_of_the_pool_is_emptied_and_goes_back_in_mode_three() {
    use crate::pagebuf::STATS;
    const BIG: usize = 1000 * TILE;
    const SMALL: usize = 100 * TILE;
    let Some(host) = crate::pagebuf::test_card() else {
        return;
    };
    if !crate::pagebuf::drain() || !crate::pagebuf::three() || !super::cards() || !host.card_ready() || crate::pagebuf::tier(&host.device) < 2 {
        eprintln!("not DARNER_PAGE_BUFFERS=3 with DARNER_PAGE_DRAIN=1 on an adapter of tiled resources tier 2, or no copies with two sides; skipped");
        return;
    }
    // SAFETY: fresh zeroed pages of the test's own, freed at the end.
    let base = unsafe { VirtualAlloc(std::ptr::null(), BIG + SMALL, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert_ne!(base, 0);
    // SAFETY: the test's pages; no list is in the air between the submissions.
    let title = |at: usize, len: usize| unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, len) };
    let stat = |i: usize| STATS[i].load(Ordering::Relaxed);
    let heaps = || stat(5) >> 20;
    let (big, big_paged) = direct_window(host, base, BIG);
    let (small, paged) = direct_window(host, base + BIG, SMALL);
    let big_back = host.read_back_buffer(BIG as u64).expect("readback");
    let readback = host.read_back_buffer(SMALL as u64).expect("readback");
    let equal = |card: &[u8], step: &str| {
        assert_eq!(first_difference(card, title(BIG, SMALL)), None, "{step}: the card's side is title memory");
    };

    // 1. Every tile of both windows holds bytes: the first heap is full, the second is begun.
    for tile in 0..1100usize {
        title(tile * TILE + 64, 8).copy_from_slice(&[tile as u8, (tile >> 8) as u8, 2, 3, 4, 5, 6, 7]);
    }
    let card = copy_out(host, &big, &big_back, BIG, true, "the big window");
    assert_eq!(first_difference(&card, title(0, BIG)), None, "the big window: the card's side is title memory");
    let card = copy_out(host, &small, &readback, SMALL, true, "the small window");
    equal(&card, "the small window");
    assert_eq!((big_paged.bytes().0 / TILE as u64, paged.bytes().0 / TILE as u64), (1000, 100));
    assert_eq!(heaps(), 128, "two heaps in the PC's memory");
    let before: Vec<usize> = (0..100).map(|tile| paged.cpu_of(tile)).collect();

    // 2. The big window goes; its tiles are back in the pool after the submissions they wait for.
    drop(big);
    drop(big_paged);
    for _ in 0..200 {
        copy_out(host, &small, &readback, SMALL, false, "submissions for the big window's tiles");
    }
    assert_eq!(heaps(), 128, "a heap with tiles in use stays");
    assert_eq!(crate::pagebuf::draining(), None);

    // 3. A look chooses the heap with the fewest tiles in use and puts the small window on the
    // next send's list; that send moves its tiles of that heap, with nothing written.
    let mapped = stat(22);
    super::paged_dead_sweep(30);
    let place = crate::pagebuf::draining().expect("a heap is being emptied");
    assert!(paged.drain_due(place), "the small window has tiles there");
    let card = copy_out(host, &small, &readback, SMALL, true, "the send that moves the tiles");
    equal(&card, "the send that moves the tiles");
    assert!(!paged.drain_due(place), "no tile of the small window is there any more");
    let after: Vec<usize> = (0..100).map(|tile| paged.cpu_of(tile)).collect();
    let moved: Vec<usize> = (0..100).filter(|&tile| before[tile] != after[tile]).collect();
    assert!(!moved.is_empty() && moved.len() < 100, "some tiles moved, not all ({} did)", moved.len());
    assert_eq!(stat(22) - mapped, moved.len() as u64, "each mapped at its new place");
    assert_eq!(paged.bytes().0 / TILE as u64, 100);
    // Shaders read a moved tile at its new place and no longer at the old.
    let tile = moved[0];
    for (cpu, there) in [(after[tile], true), (before[tile], false)] {
        // SAFETY: a tile of a pool heap the CPU sees (the old one's heap is still there: what
        // left it waits for submissions); no list is in the air; the byte is put back.
        let was = unsafe { std::ptr::replace((cpu + 777) as *mut u8, 0xee) };
        let card = copy_out(host, &small, &readback, SMALL, false, "a byte behind the window's back");
        // SAFETY: as above.
        unsafe { *((cpu + 777) as *mut u8) = was };
        assert_eq!(card[tile * TILE + 777] == 0xee, there, "tile {tile} read at its new place only");
    }

    // 4. The emptied heap goes back once the submissions have run.
    for _ in 0..200 {
        if heaps() == 64 {
            break;
        }
        copy_out(host, &small, &readback, SMALL, false, "submissions for what left");
    }
    assert_eq!(heaps(), 64, "the emptied heap went back");
    assert_eq!(crate::pagebuf::draining(), None);

    // 5. The window is written as before.
    for tile in 0..100usize {
        title(BIG + tile * TILE + 4096, 4).copy_from_slice(&[0xb0, tile as u8, 2, 3]);
    }
    let card = copy_out(host, &small, &readback, SMALL, true, "written after the move");
    equal(&card, "written after the move");
    assert_eq!(paged.bytes().0 / TILE as u64, 100);
    assert!(paged.is_direct());

    eprintln!("{}", crate::pagebuf::line());
    drop(small);
    // SAFETY: the test's pages; every list has run.
    unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
}

/// `DARNER_PAGE_DRAIN`, a heap that cannot get empty, on the card `DARNER_ADAPTER` names: two
/// windows written straight in fill a heap of the pool and start a second; the first window goes
/// and the other leaves the direct way (as when a shader write is declared for it), so its tiles
/// do not move. The heap chosen is given up after its looks with every tile where it was; after
/// the rest it is not chosen again: the other heap is, and is given up in turn; then none is.
/// The window reads title memory throughout. Run with `DARNER_PAGE_BUFFERS=3` and
/// `DARNER_PAGE_DRAIN=1` (else skipped).
#[test]
#[ignore = "on the card DARNER_ADAPTER names, with DARNER_PAGE_BUFFERS=3 and DARNER_PAGE_DRAIN=1: run it by name with --ignored --nocapture"]
fn a_heap_that_cannot_be_emptied_is_given_up_and_not_chosen_again_in_mode_three() {
    use crate::pagebuf::STATS;
    const BIG: usize = 1000 * TILE;
    const SMALL: usize = 100 * TILE;
    let Some(host) = crate::pagebuf::test_card() else {
        return;
    };
    if !crate::pagebuf::drain() || !crate::pagebuf::three() || !super::cards() || !host.card_ready() || crate::pagebuf::tier(&host.device) < 2 {
        eprintln!("not DARNER_PAGE_BUFFERS=3 with DARNER_PAGE_DRAIN=1 on an adapter of tiled resources tier 2, or no copies with two sides; skipped");
        return;
    }
    // SAFETY: fresh zeroed pages of the test's own, freed at the end.
    let base = unsafe { VirtualAlloc(std::ptr::null(), BIG + SMALL, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert_ne!(base, 0);
    // SAFETY: the test's pages; no list is in the air between the submissions.
    let title = |at: usize, len: usize| unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, len) };
    let heaps = || STATS[5].load(Ordering::Relaxed) >> 20;
    let (big, big_paged) = direct_window(host, base, BIG);
    let (small, paged) = direct_window(host, base + BIG, SMALL);
    let big_back = host.read_back_buffer(BIG as u64).expect("readback");
    let readback = host.read_back_buffer(SMALL as u64).expect("readback");
    let equal = |card: &[u8], step: &str| {
        assert_eq!(first_difference(card, title(BIG, SMALL)), None, "{step}: the card's side is title memory");
    };
    // A look, as the frame's: the heap being emptied after it.
    let look = || {
        super::paged_dead_sweep(30);
        crate::pagebuf::draining()
    };
    // Looks until the heap being emptied is given up; how many it took.
    let give_up = |step: &str| {
        let mut looks = 0;
        while look().is_some() {
            looks += 1;
            assert!(looks < 1000, "{step}: never given up");
        }
        looks
    };

    // 1. Both windows hold bytes in every tile: the first heap is full, the second is begun.
    for tile in 0..1100usize {
        title(tile * TILE + 64, 8).copy_from_slice(&[tile as u8, (tile >> 8) as u8, 2, 3, 4, 5, 6, 7]);
    }
    copy_out(host, &big, &big_back, BIG, true, "the big window");
    let card = copy_out(host, &small, &readback, SMALL, true, "the small window");
    equal(&card, "the small window");
    assert_eq!(heaps(), 128, "two heaps in the PC's memory");

    // 2. The big window goes; the small one leaves the direct way: its tiles stay where they are.
    drop(big);
    drop(big_paged);
    for _ in 0..200 {
        copy_out(host, &small, &readback, SMALL, false, "submissions for the big window's tiles");
    }
    small.end_direct();
    assert!(!paged.is_direct());
    let card = copy_out(host, &small, &readback, SMALL, true, "a copy with two sides");
    equal(&card, "a copy with two sides");
    let before: Vec<usize> = (0..100).map(|tile| paged.cpu_of(tile)).collect();
    assert_eq!(crate::pagebuf::draining(), None);

    // 3. A heap is chosen; no tile of it moves; it is given up after its looks.
    let first = look().expect("a heap is being emptied");
    assert!(!paged.drain_due(first), "a window that left the direct way moves no tile");
    let card = copy_out(host, &small, &readback, SMALL, true, "a send while the heap is being emptied");
    equal(&card, "a send while the heap is being emptied");
    let looks = give_up("the first heap");
    assert!(looks > 1, "given up after several looks, not at once ({looks})");
    assert_eq!(heaps(), 128, "both heaps stay");
    assert_eq!((0..100).map(|tile| paged.cpu_of(tile)).collect::<Vec<_>>(), before, "no tile moved");

    // 4. After the rest the heap given up is not chosen again: the other one is, and is given up
    // in turn (the window's tiles there do not move either).
    crate::pagebuf::drain_rest_over();
    let second = look().expect("the other heap is being emptied");
    assert_ne!(second, first, "the heap given up is not chosen again");
    give_up("the second heap");

    // 5. Both were given up: none is chosen, look after look.
    crate::pagebuf::drain_rest_over();
    for _ in 0..5 {
        assert_eq!(look(), None, "no heap is chosen while both were given up lately");
    }
    assert_eq!(heaps(), 128);
    assert_eq!((0..100).map(|tile| paged.cpu_of(tile)).collect::<Vec<_>>(), before, "no tile moved");

    // 6. The window is written and read as before.
    for tile in 0..100usize {
        title(BIG + tile * TILE + 4096, 4).copy_from_slice(&[0xc0, tile as u8, 2, 3]);
    }
    let card = copy_out(host, &small, &readback, SMALL, true, "written after the heaps were given up");
    equal(&card, "written after the heaps were given up");

    eprintln!("{}", crate::pagebuf::line());
    drop(small);
    // SAFETY: the test's pages; every list has run.
    unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
}

/// The card's side of `shadow`, whole, read on the card with nothing refreshed or sent for it
/// (no title byte goes in first): what shaders see through its tile mappings now.
fn read_card(host: &crate::host::Host, shadow: &Arc<Shadow>, readback: &ID3D12Resource, step: &str) -> Vec<u8> {
    let commands = host.new_list().expect("command list");
    // SAFETY: an open list; live buffers; states put back; everything is held until the list has run.
    unsafe {
        commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        commands.list.CopyBufferRegion(readback, 0, &shadow.buffer, 0, BYTES as u64);
        commands.list.ResourceBarrier(&[crate::host::transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        commands.list.Close().unwrap();
        host.execute_sync_internal(&commands);
        host.device.GetDeviceRemovedReason().unwrap_or_else(|e| panic!("{step}: the device is gone ({e})"));
        assert_eq!(host.log_messages(), None, "{step}");
        let mut mapped = std::ptr::null_mut();
        readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: BYTES }), Some(&mut mapped)).unwrap();
        let out = std::slice::from_raw_parts(mapped.cast::<u8>(), BYTES).to_vec();
        readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        out
    }
}

/// `DARNER_PAGE_BUFFERS=4` through the real path of a submission: a window written straight
/// into its tiles in the PC's memory (mode 3) whose tile 1 moves to a tile on the card, is written
/// by the CPU while there (the bytes are sent by the next submission's sends), moves back to its
/// tile in the PC's memory, is written again, and moves to the card once more. After every step
/// the card's side is title memory, byte for byte. Where shaders read the tile is checked too: a
/// byte put into its tile in the PC's memory behind the window's back shows on the card only while
/// the tile is not hot. A tile with no memory is not made hot. Run with `DARNER_PAGE_BUFFERS=4`
/// on the card `DARNER_ADAPTER` names (else skipped).
#[test]
#[ignore = "on the card DARNER_ADAPTER names, with DARNER_PAGE_BUFFERS=4: run it by name with --ignored --nocapture"]
fn a_hot_page_moves_to_the_card_and_back_byte_exact_in_mode_four() {
    use crate::pagebuf::HOT;
    let Some(host) = crate::pagebuf::test_card() else {
        return;
    };
    if !crate::pagebuf::four() || !super::cards() || !host.card_ready() || crate::pagebuf::tier(&host.device) < 2 {
        eprintln!("not DARNER_PAGE_BUFFERS=4 on an adapter of tiled resources tier 2, or no copies with two sides; skipped");
        return;
    }
    // SAFETY: fresh zeroed pages of the test's own, freed at the end.
    let base = unsafe { VirtualAlloc(std::ptr::null(), BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
    assert_ne!(base, 0);
    // SAFETY: the test's pages; no list is in the air between the submissions.
    let title = |at: usize, len: usize| unsafe { std::slice::from_raw_parts_mut((base + at) as *mut u8, len) };
    let (buffer, paged) = crate::pagebuf::make_direct_on(&host.device, BYTES as u64).expect("a reserved buffer written straight in");
    let (staging, mirror) = super::CardCpu::lazy(BYTES as u64).expect("a mirror only reserved");
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, mirror, gpu, base as u64, BYTES as u64);
    shadow.window = true;
    shadow.card = Some(super::Card {
        staging,
        before: Default::default(),
        before_lock: Default::default(),
        dirty: Default::default(),
        sent: Default::default(),
        touched: Default::default(),
        me: Default::default(),
        nomirror: Default::default(),
        size: BYTES as u64,
        arena: super::Arena::No,
        system: true,
        paged: Some(paged.clone()),
        seen: None,
        onepass: Default::default(),
    });
    shadow.card.as_ref().unwrap().nomirror.off.store(true, Ordering::SeqCst);
    let shadow = Arc::new(shadow);
    super::carded(&shadow);
    let readback = host.read_back_buffer(BYTES as u64).expect("readback");
    let hot = |i: usize| HOT[i].load(Ordering::Relaxed);
    let equal = |card: &[u8], step: &str| {
        assert_eq!(first_difference(card, title(0, BYTES)), None, "{step}: the card's side is title memory");
    };
    // A byte put into tile 1's memory in the PC's behind the window's back (not title memory):
    // whether the card reads it there; the byte is put back after.
    const AT: usize = TILE + 1234;
    let read_in_pc = |step: &str| -> bool {
        let cpu = paged.cpu_of(1);
        assert_ne!(cpu, 0, "{step}: tile 1 has memory the CPU writes");
        let pc = (cpu + (AT - TILE)) as *mut u8;
        // SAFETY: inside the tile's 64 KiB, mapped by the CPU; no list is in the air.
        unsafe { pc.write_volatile(!title(AT, 1)[0]) };
        let card = read_card(host, &shadow, &readback, step);
        // SAFETY: as above.
        unsafe { pc.write_volatile(title(AT, 1)[0]) };
        card[AT] != title(AT, 1)[0]
    };
    let fill = |tile: usize, seed: u8| {
        for (i, b) in title(tile * TILE, TILE).iter_mut().enumerate() {
            *b = seed.wrapping_add((i % 251) as u8);
        }
    };

    // 1. The CPU writes tiles 1 and 2: memory in the PC's, written straight in; shaders read it there.
    fill(1, 7);
    fill(2, 90);
    let card = submit(host, &shadow, &readback, |_| {}, "tiles 1 and 2");
    equal(&card, "tiles 1 and 2");
    assert_eq!(paged.placed(), (0, 2), "in the PC's memory");
    assert!(read_in_pc("tile 1 in the PC's memory"), "shaders read tile 1 in the PC's memory");

    // 2. Tile 1 hot (and tile 4, which has no memory: not made hot): moved whole to the card.
    let (moved, whole) = (hot(1), hot(4));
    paged.want_hot(&[1, 4]);
    shadow.hot_touch();
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 to the card");
    equal(&card, "tile 1 to the card");
    assert_eq!(paged.hot_tiles(), 1, "tile 1 hot, tile 4 not");
    assert_eq!(hot(1), moved + 1);
    assert_eq!(hot(4), whole + TILE as u64, "the tile went up whole");
    assert!(!read_in_pc("tile 1 on the card"), "shaders read tile 1 on the card");
    equal(&read_card(host, &shadow, &readback, "tile 1 on the card, read again"), "tile 1 on the card, read again");

    // 3. The CPU writes tile 1 while it is hot (and tile 2, which is not): sent, read on the card.
    let sent = hot(3);
    title(TILE + 100, 5).copy_from_slice(&[1, 2, 3, 4, 5]);
    title(2 * TILE - 3, 3).copy_from_slice(&[9, 8, 7]);
    title(2 * TILE + 10, 2).copy_from_slice(&[6, 6]);
    let card = submit(host, &shadow, &readback, |_| {}, "writes into hot tile 1");
    equal(&card, "writes into hot tile 1");
    assert!(hot(3) > sent, "the CPU's writes into the hot tile were sent");
    assert_eq!(paged.hot_tiles(), 1);

    // 4. Back to the PC's memory: shaders read the tile there again, with the CPU's latest bytes.
    let back = hot(2);
    paged.want_cold(&[1]);
    shadow.hot_touch();
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 back to the PC's memory");
    equal(&card, "tile 1 back to the PC's memory");
    assert_eq!(paged.hot_tiles(), 0);
    assert_eq!(hot(2), back + 1);
    assert!(read_in_pc("tile 1 back in the PC's memory"), "shaders read tile 1 in the PC's memory again");

    // 5. Written again in the PC's memory: straight in, nothing sent for it.
    let sent = hot(3);
    title(TILE + 60_000, 4).copy_from_slice(&[4, 3, 2, 1]);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 written in the PC's memory");
    equal(&card, "tile 1 written in the PC's memory");
    assert_eq!(hot(3), sent, "nothing sent for a tile that is not hot");

    // 6. Hot again, and written in the same submission as it moves; then written on the card.
    paged.want_hot(&[1]);
    shadow.hot_touch();
    title(TILE + 30_000, 3).copy_from_slice(&[0xaa, 0xbb, 0xcc]);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 to the card again, written");
    equal(&card, "tile 1 to the card again, written");
    assert_eq!(paged.hot_tiles(), 1);
    assert!(!read_in_pc("tile 1 on the card again"), "shaders read tile 1 on the card again");
    title(TILE, 8).copy_from_slice(&[8; 8]);
    let card = submit(host, &shadow, &readback, |_| {}, "tile 1 written on the card again");
    equal(&card, "tile 1 written on the card again");

    eprintln!("{}", crate::pagebuf::line());
    eprintln!("hot {:?}", HOT.each_ref().map(|h| h.load(Ordering::Relaxed)));
    drop(shadow);
    // SAFETY: the test's pages; every list has run.
    unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
}
