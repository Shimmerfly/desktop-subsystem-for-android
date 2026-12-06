//! The PDFs apps print, in memory the host shares with the guest, instead of in messages.
//!
//! Before, a printed document went from the app's pipe into the agent's buffer, into protobuf
//! pieces, through the control channel, into the session's assembly, into the local API's
//! pieces and into the window manager's buffer: about seven copies for each layout the dialog
//! asked for. When the guest sees a region of host memory as physical memory of its own (on
//! Windows an HCS shared memory region backed by a named section, on Linux a crosvm file-backed
//! mapping of a file in `/dev/shm`, on macOS 27 a virtio shared memory region), the session
//! lends each layout a slot of it ([`DocumentSlots::lend`], named in the layout's message), the
//! agent reads the app's PDF straight into the slot, and the window manager reads it where it
//! lies, in its own view of the same memory. The document is written once and copied nowhere.
//!
//! A slot has one owner at a time:
//! - lent: the guest's to write, from the layout's message until the agent answers that layout
//!   ([`DocumentSlots::returned`]), ends its job ([`DocumentSlots::returned_job`]) or its
//!   connection ends ([`DocumentSlots::clear_lent`]);
//! - held: once the agent says the PDF lies in it ([`DocumentSlots::keep`]), the host's to read,
//!   trimmed to the document, until the window manager says it reads it no more
//!   ([`DocumentSlots::release`]), the job is answered ([`DocumentSlots::release_job`]), or the
//!   watch it was given to ends;
//! - free, its pages given back ([`SharedRegion::discard`]).
//!
//! A slot is committed before it is lent ([`SharedRegion::commit`]), since the guest may write
//! any byte of it: on Windows the section only reserves its size, and a committed page stays
//! committed until the section closes, so the commit is the high-water mark of the slots lent.
//! A slot's pages are given back as soon as it is free, so the region costs physical memory only
//! while a document is being printed.
//!
//! The region starts with a header the host writes when it makes the region ([`write_header`]):
//! the magic [`MAGIC`], an id new for each region, and the region's length, each eight bytes,
//! little endian. The layout names the id; the agent writes the slot only when its own mapping
//! carries the same id, and the window manager reads it only when its view does, so all three
//! are known to see the same memory. Slots start at [`SLOTS_START`].
//!
//! Nothing here names a host operating system API. The platform supplies the region.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::video_slots::SharedRegion;

/// The name the region goes by in [`GuestSharedMemory`](dsa_protocol::control::GuestSharedMemory).
pub const REGION_NAME: &str = "print_documents";

/// The first eight bytes of the region's header.
pub const MAGIC: [u8; 8] = *b"DSAPDOC1";

/// Where the slots start: the header has the first 64 KiB to itself.
pub const SLOTS_START: usize = 64 * 1024;

/// Each slot starts on, and is a whole number of, 64 KiB: the largest page a host or guest
/// maps such memory in.
pub const SLOT_ALIGNMENT: usize = 64 * 1024;

/// The region's size unless the user's settings give another: a print preview's document of a
/// few hundred pages, and the next layout's beside it.
pub const DEFAULT_REGION_BYTES: u64 = 64 * 1024 * 1024;

/// The smallest region worth making: the header and one slot of [`MIN_SLOT_BYTES`].
pub const MIN_REGION_BYTES: u64 = (SLOTS_START + MIN_SLOT_BYTES) as u64;

/// The smallest slot lent: room for a document of a few pages with pictures.
pub const MIN_SLOT_BYTES: usize = 4 * 1024 * 1024;

/// Writes the region's header into its first bytes: [`MAGIC`], `id` and `len`.
pub fn write_header(bytes: &mut [u8], id: u64, len: u64) -> bool {
    if bytes.len() < 24 {
        return false;
    }
    bytes[..8].copy_from_slice(&MAGIC);
    bytes[8..16].copy_from_slice(&id.to_le_bytes());
    bytes[16..24].copy_from_slice(&len.to_le_bytes());
    true
}

/// The id and the length a region's header gives, or `None` when it has no print documents'
/// header.
pub fn read_header(bytes: &[u8]) -> Option<(u64, u64)> {
    if bytes.len() < 24 || bytes[..8] != MAGIC {
        return None;
    }
    let id = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let len = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
    Some((id, len))
}

/// Reads the header of `region`, a view whose first page is committed, and checks it against the
/// view: the region's id, or why the view is not a print documents' region.
pub fn region_id(region: &dyn SharedRegion) -> Result<u64, String> {
    let len = region.len();
    if (len as u64) < MIN_REGION_BYTES {
        return Err(format!(
            "the shared print document region of {len} bytes is smaller than {MIN_REGION_BYTES}"
        ));
    }
    // SAFETY: the view is `len` bytes long, at least 24, and outlives this read; its first page
    // is committed by whoever made the region.
    let header = unsafe { std::slice::from_raw_parts(region.as_ptr(), 24) };
    let (id, said) = read_header(header).ok_or_else(|| {
        "the shared print document region has no header; the service did not make it".to_string()
    })?;
    if said > len as u64 || id == 0 {
        return Err(format!(
            "the shared print document region's header says {said} bytes and id {id:x}, but the \
             view has {len}"
        ));
    }
    Ok(id)
}

/// A slot lent to the guest for one layout: where it is in the region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentSlot {
    pub region_id: u64,
    pub offset: u64,
    pub len: u64,
}

/// Who a slot is for now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// The guest's to write, for its job and layout.
    Lent { guest_job: u32, layout_id: u32 },
    /// The host's to read, for its job and layout.
    Held { job_id: u32, layout_id: u32 },
}

#[derive(Debug, Clone, Copy)]
struct Taken {
    /// The bytes the slot covers, a whole number of [`SLOT_ALIGNMENT`].
    span: usize,
    owner: Owner,
}

/// The slots of the print documents' region, as the session lends and holds them.
pub struct DocumentSlots {
    region: Arc<dyn SharedRegion>,
    id: u64,
    /// The slots taken now, by offset.
    taken: BTreeMap<usize, Taken>,
    /// Which [`SLOT_ALIGNMENT`] granules are committed, by index from the region's start.
    committed: Vec<bool>,
    /// Why a commit was first refused, once one was: the reason is logged that once.
    commit_refused: Option<String>,
}

impl DocumentSlots {
    /// The slots of `region`, whose header the host wrote. An error says why the region cannot
    /// carry documents.
    pub fn open(region: Arc<dyn SharedRegion>) -> Result<DocumentSlots, String> {
        region.commit(0, SLOTS_START).map_err(|why| {
            format!("the shared print document region's header could not be committed ({why})")
        })?;
        let id = region_id(region.as_ref())?;
        Ok(DocumentSlots {
            region,
            id,
            taken: BTreeMap::new(),
            committed: vec![true; SLOTS_START / SLOT_ALIGNMENT],
            commit_refused: None,
        })
    }

    /// The id in the region's header.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The region, as this process sees it.
    pub fn region(&self) -> &Arc<dyn SharedRegion> {
        &self.region
    }

    /// The bytes the slots may use, after the header.
    pub fn capacity(&self) -> usize {
        self.region.len().saturating_sub(SLOTS_START) / SLOT_ALIGNMENT * SLOT_ALIGNMENT
    }

    /// How many slots are lent or held now.
    pub fn taken(&self) -> usize {
        self.taken.len()
    }

    /// Why the region first refused to commit a slot's pages, if it ever did.
    pub fn commit_refused(&self) -> Option<&str> {
        self.commit_refused.as_deref()
    }

    /// The size to lend a layout, from the size of the job's last document when there was one:
    /// twice it, so a layout that grows a little still fits, and never less than
    /// [`MIN_SLOT_BYTES`]; the job's first layout gets half the region. At most `max`.
    pub fn slot_size(&self, last_document: Option<u64>, max: u64) -> usize {
        let wanted = match last_document {
            Some(size) => (size.saturating_mul(2) as usize).max(MIN_SLOT_BYTES),
            None => (self.capacity() / 2).max(MIN_SLOT_BYTES),
        };
        let wanted = wanted.min(max as usize);
        wanted.next_multiple_of(SLOT_ALIGNMENT)
    }

    /// The largest free gap and where it starts.
    fn largest_gap(&self) -> (usize, usize) {
        let end = SLOTS_START + self.capacity();
        let mut best = (SLOTS_START, 0);
        let mut at = SLOTS_START;
        for (&offset, taken) in &self.taken {
            if offset > at && offset - at > best.1 {
                best = (at, offset - at);
            }
            at = at.max(offset + taken.span);
        }
        if end > at && end - at > best.1 {
            best = (at, end - at);
        }
        best
    }

    /// Lends the guest's job `guest_job` a slot of up to `want` bytes for its layout
    /// `layout_id`: the largest free gap, cut to `want`. `None` when no slot of
    /// [`SLOT_ALIGNMENT`] is free or its pages could not be committed; the document then comes
    /// in pieces.
    pub fn lend(&mut self, guest_job: u32, layout_id: u32, want: usize) -> Option<DocumentSlot> {
        let (at, room) = self.largest_gap();
        let span = want.min(room) / SLOT_ALIGNMENT * SLOT_ALIGNMENT;
        if span == 0 {
            return None;
        }
        if !self.commit(at, span) {
            return None;
        }
        self.taken.insert(
            at,
            Taken {
                span,
                owner: Owner::Lent {
                    guest_job,
                    layout_id,
                },
            },
        );
        Some(DocumentSlot {
            region_id: self.id,
            offset: at as u64,
            len: span as u64,
        })
    }

    /// Commits the granules of `span` bytes from `offset` that are not committed yet, a run at a
    /// time. False at the first run the region refuses.
    fn commit(&mut self, offset: usize, span: usize) -> bool {
        let first = offset / SLOT_ALIGNMENT;
        let end = (offset + span).div_ceil(SLOT_ALIGNMENT);
        if self.committed.len() < end {
            self.committed.resize(end, false);
        }
        let mut at = first;
        while at < end {
            if self.committed[at] {
                at += 1;
                continue;
            }
            let run_end = (at..end).find(|&i| self.committed[i]).unwrap_or(end);
            match self
                .region
                .commit(at * SLOT_ALIGNMENT, (run_end - at) * SLOT_ALIGNMENT)
            {
                Ok(()) => self.committed[at..run_end].fill(true),
                Err(why) => {
                    if self.commit_refused.is_none() {
                        eprintln!(
                            "print: a document goes to the host in pieces: the shared print \
                             document memory for its slot could not be committed ({why})"
                        );
                        self.commit_refused = Some(why);
                    }
                    return false;
                }
            }
            at = run_end;
        }
        true
    }

    /// The slot lent for the guest's layout, if it still is.
    pub fn lent(&self, guest_job: u32, layout_id: u32) -> Option<DocumentSlot> {
        self.find(Owner::Lent {
            guest_job,
            layout_id,
        })
        .map(|(offset, taken)| DocumentSlot {
            region_id: self.id,
            offset: offset as u64,
            len: taken.span as u64,
        })
    }

    fn find(&self, owner: Owner) -> Option<(usize, Taken)> {
        self.taken
            .iter()
            .find(|(_, taken)| taken.owner == owner)
            .map(|(&offset, &taken)| (offset, taken))
    }

    /// Frees the slot at `offset`, and gives its pages back.
    fn free(&mut self, offset: usize) {
        if let Some(taken) = self.taken.remove(&offset) {
            self.region.discard(offset, taken.span);
        }
    }

    /// The guest answered its layout without a document in the slot (it failed, a newer layout
    /// replaced it, or the document came in pieces): the slot is free again.
    pub fn returned(&mut self, guest_job: u32, layout_id: u32) -> bool {
        match self.find(Owner::Lent {
            guest_job,
            layout_id,
        }) {
            Some((offset, _)) => {
                self.free(offset);
                true
            }
            None => false,
        }
    }

    /// The guest writes no slot of its job `guest_job` any more: every slot lent for it is free.
    pub fn returned_job(&mut self, guest_job: u32) -> usize {
        let gone: Vec<usize> = self
            .taken
            .iter()
            .filter(|(_, taken)| {
                matches!(taken.owner, Owner::Lent { guest_job: job, .. } if job == guest_job)
            })
            .map(|(&offset, _)| offset)
            .collect();
        for &offset in &gone {
            self.free(offset);
        }
        gone.len()
    }

    /// The guest's connection ended: it writes nothing any more, and every slot lent is free.
    /// The slots the host holds stay held until their readers let them go.
    pub fn clear_lent(&mut self) -> usize {
        let gone: Vec<usize> = self
            .taken
            .iter()
            .filter(|(_, taken)| matches!(taken.owner, Owner::Lent { .. }))
            .map(|(&offset, _)| offset)
            .collect();
        for &offset in &gone {
            self.free(offset);
        }
        gone.len()
    }

    /// The guest says its document for the layout lies in the slot, `size` bytes: the slot is the
    /// host's job `job_id`'s to read, cut to the document, and the rest of it is free again.
    /// `None`, with the slot free, when no slot was lent for the layout or the document does not
    /// fit it.
    pub fn keep(
        &mut self,
        guest_job: u32,
        layout_id: u32,
        job_id: u32,
        size: u64,
    ) -> Option<DocumentSlot> {
        let (offset, taken) = self.find(Owner::Lent {
            guest_job,
            layout_id,
        })?;
        if size == 0 || size > taken.span as u64 {
            self.free(offset);
            return None;
        }
        let kept = (size as usize).next_multiple_of(SLOT_ALIGNMENT);
        if kept < taken.span {
            self.region.discard(offset + kept, taken.span - kept);
        }
        self.taken.insert(
            offset,
            Taken {
                span: kept,
                owner: Owner::Held { job_id, layout_id },
            },
        );
        Some(DocumentSlot {
            region_id: self.id,
            offset: offset as u64,
            len: size,
        })
    }

    /// The first `len` bytes of the slot the host holds for the job's layout, read where they lie;
    /// `None` when it holds none or `len` passes the slot.
    pub fn held_bytes(&self, job_id: u32, layout_id: u32, len: usize) -> Option<&[u8]> {
        let (offset, taken) = self.find(Owner::Held { job_id, layout_id })?;
        if len > taken.span {
            return None;
        }
        // SAFETY: inside the view and committed (the slot was committed before it was lent);
        // borrowed from `self`, which frees nothing while the borrow lasts.
        Some(unsafe { std::slice::from_raw_parts(self.region.as_ptr().add(offset), len) })
    }

    /// Whoever read the job's document for the layout reads it no more: the slot is free.
    pub fn release(&mut self, job_id: u32, layout_id: u32) -> bool {
        match self.find(Owner::Held { job_id, layout_id }) {
            Some((offset, _)) => {
                self.free(offset);
                true
            }
            None => false,
        }
    }

    /// The job `job_id` is over: every slot held for it is free.
    pub fn release_job(&mut self, job_id: u32) -> usize {
        let gone: Vec<usize> = self
            .taken
            .iter()
            .filter(|(_, taken)| matches!(taken.owner, Owner::Held { job_id: job, .. } if job == job_id))
            .map(|(&offset, _)| offset)
            .collect();
        for &offset in &gone {
            self.free(offset);
        }
        gone.len()
    }
}

/// A document the window manager reads where it lies, in its own view of the region. Dropping
/// the last reference gives its pages in this view back and runs the release, which tells the
/// service it may lend the slot again.
pub struct RegionPdf {
    region: Arc<dyn SharedRegion>,
    offset: usize,
    len: usize,
    release: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl RegionPdf {
    /// The `len` bytes from `offset` of `region`, whose header carries `region_id`. An error says
    /// why they cannot be read here (another region, a place outside it); `release` runs then
    /// too, since nothing will read them.
    pub fn new(
        region: Arc<dyn SharedRegion>,
        region_id: u64,
        offset: u64,
        len: u64,
        release: Box<dyn FnOnce() + Send>,
    ) -> Result<RegionPdf, String> {
        let check = || -> Result<(usize, usize), String> {
            let id = self::region_id(region.as_ref())?;
            if id != region_id {
                return Err(format!(
                    "the document lies in shared memory {region_id:x}, but this desktop session \
                     sees {id:x}"
                ));
            }
            let (offset, len) = (offset as usize, len as usize);
            if offset < SLOTS_START || len == 0 || offset.saturating_add(len) > region.len() {
                return Err(format!(
                    "the document's {len} bytes at {offset} lie outside the shared memory"
                ));
            }
            Ok((offset, len))
        };
        match check() {
            Ok((offset, len)) => Ok(RegionPdf {
                region,
                offset,
                len,
                release: std::sync::Mutex::new(Some(release)),
            }),
            Err(why) => {
                release();
                Err(why)
            }
        }
    }

    /// Where the document starts in this process's memory, for a host API that reads it there.
    pub fn as_ptr(&self) -> *const u8 {
        // SAFETY: inside the view (checked in `new`).
        unsafe { self.region.as_ptr().add(self.offset) }
    }
}

impl std::ops::Deref for RegionPdf {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: inside the view and committed (the service committed the slot before it lent
        // it); the service lends it to no one else until this is dropped.
        unsafe { std::slice::from_raw_parts(self.as_ptr(), self.len) }
    }
}

impl Drop for RegionPdf {
    fn drop(&mut self) {
        // This view's pages go first: once released, the slot may be lent and written again.
        self.region.discard(self.offset, self.len);
        let release = self
            .release
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(release) = release {
            release();
        }
    }
}

impl std::fmt::Debug for RegionPdf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegionPdf")
            .field("offset", &self.offset)
            .field("len", &self.len)
            .finish()
    }
}

/// A print documents' region in this process's own memory, for tests and for hosts that share
/// none: what the platform's region would be, without a guest to see it.
pub fn memory_region(len: usize, id: u64) -> Arc<crate::video_slots::MemoryRegion> {
    let region = Arc::new(crate::video_slots::MemoryRegion::new(len, id));
    // SAFETY: the region is new, nothing else refers to it, and it is at least 24 bytes.
    let header = unsafe { std::slice::from_raw_parts_mut(region.as_ptr(), 24.min(len)) };
    write_header(header, id, len as u64);
    region
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1024 * 1024;

    fn slots(len: usize) -> (Arc<crate::video_slots::MemoryRegion>, DocumentSlots) {
        let region = memory_region(len, 0x5150);
        let slots = DocumentSlots::open(region.clone()).expect("the region opens");
        (region, slots)
    }

    #[test]
    fn fr26_a_slot_is_lent_then_held_cut_to_its_document_then_freed() {
        let (region, mut slots) = slots(64 * MIB);
        assert_eq!(slots.id(), 0x5150);
        let slot = slots
            .lend(7, 1, slots.slot_size(None, 128 * MIB as u64))
            .unwrap();
        assert_eq!(slot.offset, SLOTS_START as u64);
        assert_eq!(slots.lent(7, 1), Some(slot));
        let held = slots.keep(7, 1, 3, 100_000).unwrap();
        assert_eq!((held.offset, held.len), (slot.offset, 100_000));
        // The rest of the slot was given back at once.
        assert!(region.discarded().contains(&(
            SLOTS_START + 2 * SLOT_ALIGNMENT,
            slot.len as usize - 2 * SLOT_ALIGNMENT
        )));
        assert!(slots.lent(7, 1).is_none());
        assert!(slots.release(3, 1));
        assert_eq!(slots.taken(), 0);
        assert!(!slots.release(3, 1), "a second release changes nothing");
    }

    #[test]
    fn fr26_a_slot_the_guest_still_writes_is_never_lent_again() {
        let (_region, mut slots) = slots(64 * MIB);
        let first = slots.lend(7, 1, 16 * MIB).unwrap();
        let second = slots.lend(7, 2, 16 * MIB).unwrap();
        assert!(second.offset >= first.offset + first.len);
        // The job ends on the host; its lent slots stay the guest's until it says it is done.
        assert_eq!(slots.release_job(3), 0);
        assert!(slots.lent(7, 1).is_some());
        assert_eq!(slots.returned_job(7), 2);
        assert_eq!(slots.taken(), 0);
    }

    #[test]
    fn fr26_a_document_larger_than_its_slot_frees_it() {
        let (_region, mut slots) = slots(64 * MIB);
        let slot = slots.lend(7, 1, 4 * MIB).unwrap();
        assert!(slots.keep(7, 1, 3, slot.len + 1).is_none());
        assert_eq!(slots.taken(), 0);
        assert!(
            slots.keep(7, 2, 3, 10).is_none(),
            "no slot was lent for that layout"
        );
    }

    #[test]
    fn fr26_the_connection_ending_frees_what_was_lent_but_not_what_is_read() {
        let (_region, mut slots) = slots(64 * MIB);
        slots.lend(7, 1, 4 * MIB).unwrap();
        slots.lend(8, 1, 4 * MIB).unwrap();
        slots.keep(8, 1, 4, 1000).unwrap();
        assert_eq!(slots.clear_lent(), 1);
        assert_eq!(slots.taken(), 1);
        assert!(slots.held_bytes(4, 1, 1000).is_some());
    }

    #[test]
    fn fr26_a_full_region_lends_nothing_and_the_document_comes_in_pieces() {
        let (_region, mut slots) = slots(MIN_REGION_BYTES as usize);
        assert!(slots.lend(1, 1, 64 * MIB).is_some());
        assert!(slots.lend(2, 1, 64 * MIB).is_none());
    }

    #[test]
    fn nfr3_the_next_layout_gets_twice_the_last_document() {
        let (_region, slots) = slots(64 * MIB);
        assert_eq!(
            slots.slot_size(Some(3 * MIB as u64), 128 * MIB as u64),
            6 * MIB
        );
        assert_eq!(slots.slot_size(Some(10), 128 * MIB as u64), MIN_SLOT_BYTES);
        // Half the room after the header, rounded up to whole 64 KiB.
        assert_eq!(slots.slot_size(None, 128 * MIB as u64), 32 * MIB);
    }

    #[test]
    fn fr26_a_view_of_another_region_does_not_read_the_document() {
        let region = memory_region(8 * MIB, 0x5150);
        let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&released);
        let other = RegionPdf::new(
            region.clone(),
            0x9999,
            SLOTS_START as u64,
            10,
            Box::new(move || flag.store(true, std::sync::atomic::Ordering::SeqCst)),
        );
        assert!(other.is_err());
        assert!(released.load(std::sync::atomic::Ordering::SeqCst));
    }
}
