//! Printing from a user's Android on the host's printers, as a desktop app prints.
//!
//! When an app in the guest starts printing, the agent takes the job before Android's own print
//! screen shows and tells the host ([`Assembler::start`]). The host opens its print dialog at
//! once, in the user's session, where the user picks the printer, copies, pages and paper and
//! sees the preview. Each time the user's choices change what the app lays out (the paper, its
//! orientation, colour, duplex, the pages, or the preview turning into the printed copy), the
//! dialog asks the app for its document again ([`PrintLayout`]), and the app's own layout and
//! write calls make it. The document comes back as a PDF ([`PrintDocument`]), which the host
//! prints as it is: the text and lines stay vector all the way to the printer.
//!
//! What became of the job (printed, canceled, failed) goes back to the guest, which ends it with
//! the app. A job the app or the user cancels in the guest is withdrawn on the host, and its
//! dialog closes.
//!
//! What the guest sends is checked as it comes: a document larger than [`MAX_PRINT_BYTES`],
//! pieces out of order or past the size, too many jobs at once, or a document that is not a PDF
//! fail the job, and the host holds no more than the limits here. Nothing a guest sends ends the
//! session.
//!
//! When the guest shares memory with the host for print documents ([`crate::print_region`]),
//! each layout names a slot of it, the agent reads the app's PDF straight into the slot, and the
//! document reaches the window manager as its place in that memory ([`PrintPdf::InRegion`]),
//! which reads it there. Otherwise, or for a document larger than its slot, it comes in pieces.

use std::collections::HashMap;
use std::sync::Arc;

use dsa_protocol::control;

use crate::print_region::{DocumentSlots, RegionPdf};
use crate::video_slots::SharedRegion;

/// The largest document the host takes, in bytes. A printed PDF of a few hundred pages with
/// photos stays well under it; the document is held in memory while its dialog is open.
pub const MAX_PRINT_BYTES: u64 = 128 * 1024 * 1024;

/// How many jobs may be open at once.
pub const MAX_OPEN_JOBS: usize = 4;

/// The longest document name, app name or package the host keeps, in characters.
pub const MAX_NAME_CHARS: usize = 256;

/// The most copies the host asks a printer for.
pub const MAX_COPIES: u32 = 999;

/// How large each piece is on the local API, in bytes.
pub const PIECE_BYTES: usize = 1024 * 1024;

/// The most page ranges a layout asks for.
pub const MAX_RANGES: usize = 64;

/// How the printer prints on both sides of the paper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Duplex {
    #[default]
    None,
    /// Turned on the long edge.
    LongEdge,
    /// Turned on the short edge.
    ShortEdge,
}

impl Duplex {
    pub fn to_control(self) -> control::PrintDuplex {
        match self {
            Duplex::None => control::PrintDuplex::None,
            Duplex::LongEdge => control::PrintDuplex::LongEdge,
            Duplex::ShortEdge => control::PrintDuplex::ShortEdge,
        }
    }

    /// The duplex a wire value names; an unknown one prints on one side.
    pub fn from_wire(value: i32) -> Duplex {
        match value {
            1 => Duplex::LongEdge,
            2 => Duplex::ShortEdge,
            _ => Duplex::None,
        }
    }
}

/// A run of pages, numbered from 0, both ends included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageRange {
    pub first: u32,
    pub last: u32,
}

impl PageRange {
    pub fn new(first: u32, last: u32) -> PageRange {
        PageRange {
            first: first.min(last),
            last: first.max(last),
        }
    }

    fn contains(&self, page: u32) -> bool {
        (self.first..=self.last).contains(&page)
    }
}

/// What the dialog asks the app to lay out: the settings the user chose, the pages, and
/// whether the document is for the preview or for the printer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrintLayout {
    /// The paper's size as it stands upright, in thousandths of an inch.
    pub media_width_mils: u32,
    pub media_height_mils: u32,
    /// The paper is turned on its side.
    pub landscape: bool,
    pub color: bool,
    pub duplex: Duplex,
    /// The printer's resolution in dots per inch; 0 when unknown.
    pub dpi: u32,
    /// True while the user looks at the preview.
    pub preview: bool,
    /// The pages to write; empty for every page.
    pub pages: Vec<PageRange>,
}

impl PrintLayout {
    /// The guest's message for this layout of the guest's job `guest_id`, whose document goes in
    /// `slot` when there is one.
    pub fn to_control(
        &self,
        guest_id: u32,
        layout_id: u32,
        slot: Option<crate::print_region::DocumentSlot>,
    ) -> control::PrintLayout {
        control::PrintLayout {
            job_id: guest_id,
            layout_id,
            media_width_mils: self.media_width_mils,
            media_height_mils: self.media_height_mils,
            landscape: self.landscape,
            color: self.color,
            duplex: self.duplex.to_control() as i32,
            dpi: self.dpi,
            preview: self.preview,
            pages: self
                .pages
                .iter()
                .take(MAX_RANGES)
                .map(|range| control::PrintPageRange {
                    first: range.first,
                    last: range.last,
                })
                .collect(),
            region_id: slot.map_or(0, |slot| slot.region_id),
            slot_offset: slot.map_or(0, |slot| slot.offset),
            slot_length: slot.map_or(0, |slot| slot.len),
        }
    }
}

/// An app started printing: the job a dialog opens for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintRequest {
    /// The host's number for the job, unique while the service runs.
    pub job_id: u32,
    pub package_name: String,
    pub app_label: String,
    pub document_name: String,
}

impl PrintRequest {
    /// The name to show for the job: the document's, else the app's, else a plain one.
    pub fn title(&self) -> String {
        [&self.document_name, &self.app_label, &self.package_name]
            .into_iter()
            .find(|name| !name.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| "Android document".into())
    }
}

/// A document's PDF, as it travels from the guest to the printer.
#[derive(Clone)]
pub enum PrintPdf {
    /// Its bytes, in this process's memory: it came in pieces.
    Bytes(Arc<Vec<u8>>),
    /// It lies in the memory the guest shares with the host for print documents: `size` bytes
    /// from `offset` of the region whose header carries `region_id`. The service passes this on;
    /// the window manager reads the document there, in its own view ([`PrintPdf::Mapped`]).
    InRegion {
        region_id: u64,
        offset: u64,
        size: u64,
    },
    /// It lies in this process's view of that memory, and is read there.
    Mapped(Arc<RegionPdf>),
}

impl PrintPdf {
    /// The document's size in bytes.
    pub fn size(&self) -> u64 {
        match self {
            PrintPdf::Bytes(bytes) => bytes.len() as u64,
            PrintPdf::InRegion { size, .. } => *size,
            PrintPdf::Mapped(pdf) => pdf.len() as u64,
        }
    }

    /// Whether the document lies in the memory shared for print documents.
    pub fn is_shared(&self) -> bool {
        !matches!(self, PrintPdf::Bytes(_))
    }
}

impl From<Arc<Vec<u8>>> for PrintPdf {
    fn from(bytes: Arc<Vec<u8>>) -> PrintPdf {
        PrintPdf::Bytes(bytes)
    }
}

/// The document's bytes, where it can be read in this process: none for a document whose place
/// in the shared memory is not mapped here ([`PrintPdf::InRegion`]).
impl std::ops::Deref for PrintPdf {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            PrintPdf::Bytes(bytes) => bytes,
            PrintPdf::InRegion { .. } => &[],
            PrintPdf::Mapped(pdf) => pdf,
        }
    }
}

impl PartialEq for PrintPdf {
    fn eq(&self, other: &PrintPdf) -> bool {
        match (self, other) {
            (
                PrintPdf::InRegion {
                    region_id,
                    offset,
                    size,
                },
                PrintPdf::InRegion {
                    region_id: other_id,
                    offset: other_offset,
                    size: other_size,
                },
            ) => (region_id, offset, size) == (other_id, other_offset, other_size),
            (PrintPdf::InRegion { .. }, _) | (_, PrintPdf::InRegion { .. }) => false,
            (a, b) => **a == **b,
        }
    }
}

impl Eq for PrintPdf {}

impl std::fmt::Debug for PrintPdf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PrintPdf::Bytes(bytes) => write!(f, "Bytes({} bytes)", bytes.len()),
            PrintPdf::InRegion {
                region_id,
                offset,
                size,
            } => write!(f, "InRegion({region_id:x}, {size} bytes at {offset})"),
            PrintPdf::Mapped(pdf) => write!(f, "Mapped({} bytes)", pdf.len()),
        }
    }
}

/// A document the app wrote for one layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintDocument {
    pub job_id: u32,
    pub layout_id: u32,
    /// How many pages the whole document has, as the app's layout said; 0 when it did not say.
    pub page_count: u32,
    /// The pages of the whole document the PDF holds, in order; empty when it holds every page.
    pub written: Vec<PageRange>,
    /// The document, a PDF.
    pub pdf: PrintPdf,
}

impl PrintDocument {
    /// The pages of the PDF to print, numbered from 0, for the pages of the whole document the
    /// user wants (`wanted`, empty for every page), when the PDF has `pdf_pages` pages.
    ///
    /// An app may write more pages than it was asked for, as Android allows; only the wanted
    /// ones print. A PDF that says nothing of its pages (`written` empty) holds the whole
    /// document from its first page.
    pub fn pdf_pages(&self, wanted: &[PageRange], pdf_pages: u32) -> Vec<u32> {
        let is_wanted = |page: u32| wanted.is_empty() || wanted.iter().any(|r| r.contains(page));
        let mut out = Vec::new();
        if self.written.is_empty() {
            out.extend((0..pdf_pages).filter(|page| is_wanted(*page)));
            return out;
        }
        let mut index = 0u32;
        for range in &self.written {
            for page in range.first..=range.last {
                if index >= pdf_pages {
                    return out;
                }
                if is_wanted(page) {
                    out.push(index);
                }
                index += 1;
            }
        }
        out
    }
}

/// A change to the guest's print jobs, as a watcher hears it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintEvent {
    /// An app started printing; only this watcher was given the job.
    Job(PrintRequest),
    /// The document the app wrote for one of the watcher's layouts.
    Document(PrintDocument),
    /// The app could not lay out or write the document for that layout.
    LayoutFailed {
        job_id: u32,
        layout_id: u32,
        why: String,
    },
    /// The job is gone from the guest: canceled there, or the guest stopped. It is not to be
    /// printed, and its outcome is not wanted.
    Withdrawn { job_id: u32 },
}

impl PrintEvent {
    /// The job the event is about.
    pub fn job_id(&self) -> u32 {
        match self {
            PrintEvent::Job(request) => request.job_id,
            PrintEvent::Document(document) => document.job_id,
            PrintEvent::LayoutFailed { job_id, .. } | PrintEvent::Withdrawn { job_id } => *job_id,
        }
    }
}

/// What became of a print job on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintOutcome {
    Printed,
    /// The user canceled the host's print dialog.
    Canceled,
    /// It could not be printed, for this reason.
    Failed(String),
}

impl PrintOutcome {
    /// The guest's message for this outcome.
    pub fn to_control(&self, job_id: u32) -> control::PrintJobResult {
        let (outcome, message) = match self {
            PrintOutcome::Printed => (control::PrintOutcome::Printed, String::new()),
            PrintOutcome::Canceled => (control::PrintOutcome::Canceled, String::new()),
            PrintOutcome::Failed(why) => (control::PrintOutcome::Failed, cut(why, 1024)),
        };
        control::PrintJobResult {
            job_id,
            outcome: outcome as i32,
            message,
        }
    }
}

/// What the session does after the assembler took a message from the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing yet: more pieces are to come, or the message changed nothing.
    Wait,
    /// An app started printing: hand the job to a watcher, which opens its dialog.
    Open(PrintRequest),
    /// A document is whole: pass it to the watcher that has the job.
    Document(PrintDocument),
    /// The app could not make the document for a layout: tell the watcher that has the job.
    LayoutFailed {
        job_id: u32,
        layout_id: u32,
        why: String,
    },
    /// The guest's job `guest_id` fails, for this reason: tell the guest, and withdraw the job
    /// from the watcher when it has it (`job_id`).
    Fail {
        guest_id: u32,
        job_id: Option<u32>,
        why: String,
    },
    /// The job the watcher has was canceled in the guest: withdraw it.
    Withdraw { job_id: u32 },
}

/// A document whose pieces are still arriving.
struct Incoming {
    layout_id: u32,
    size: u64,
    page_count: u32,
    written: Vec<PageRange>,
    pdf: Vec<u8>,
}

/// One open job: the guest's number for it, and the document arriving for it, if any.
struct Open {
    guest_id: u32,
    incoming: Option<Incoming>,
}

/// Follows the guest's print jobs from the moment an app starts printing until the host
/// answers them, puts their documents together from the guest's pieces, and remembers which
/// guest job each host job is, so layouts and the outcome reach the right one. When the guest
/// shares memory for print documents, it lends each layout a slot of it and keeps the slots'
/// owners ([`DocumentSlots`]). Platform neutral; the session owns one and clears it when the
/// guest's connection ends.
#[derive(Default)]
pub struct Assembler {
    /// The open jobs, by the host's number.
    open: HashMap<u32, Open>,
    last_id: u32,
    /// The slots of the memory the guest shares for print documents, while it shares some.
    slots: Option<DocumentSlots>,
    /// The size of each open job's last document, which its next slot is sized from.
    last_size: HashMap<u32, u64>,
}

/// Cuts `text` to at most `max` characters.
fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn ranges_from_control(ranges: &[control::PrintPageRange]) -> Vec<PageRange> {
    ranges
        .iter()
        .take(MAX_RANGES)
        .map(|range| PageRange::new(range.first, range.last))
        .collect()
}

impl Assembler {
    pub fn new() -> Assembler {
        Assembler::default()
    }

    /// The memory this boot's guest shares for print documents, or `None` when it shares none
    /// (and when the guest stops, so the memory goes with it). Slots of the boot before are
    /// forgotten: that guest writes nothing any more, and a document a window manager still
    /// reads lies in its own view, which keeps the memory. The same
    /// region again (the control daemon connected again within a boot) keeps its slots, since
    /// the window manager may still read some.
    pub fn set_region(&mut self, region: Option<Arc<dyn SharedRegion>>) {
        if let (Some(slots), Some(region)) = (&self.slots, &region) {
            if crate::print_region::region_id(region.as_ref()).ok() == Some(slots.id()) {
                return;
            }
        }
        self.slots = match region.map(DocumentSlots::open) {
            Some(Ok(slots)) => {
                eprintln!(
                    "print: documents go through {} MiB of memory shared with Android",
                    slots.capacity() >> 20
                );
                Some(slots)
            }
            Some(Err(why)) => {
                eprintln!("print: documents go in pieces: {why}");
                None
            }
            None => None,
        };
    }

    /// The slots of the shared memory, while the guest shares some.
    pub fn slots(&self) -> Option<&DocumentSlots> {
        self.slots.as_ref()
    }

    /// The host's number for the guest's job `guest_id`.
    fn job_of(&self, guest_id: u32) -> Option<u32> {
        self.open
            .iter()
            .find(|(_, open)| open.guest_id == guest_id)
            .map(|(job_id, _)| *job_id)
    }

    /// An app in the guest started printing.
    pub fn start(&mut self, job: control::PrintJob) -> Step {
        let fail = |why: String| Step::Fail {
            guest_id: job.job_id,
            job_id: None,
            why,
        };
        if self.job_of(job.job_id).is_some() {
            return fail(format!("print job {} is already under way", job.job_id));
        }
        if self.open.len() >= MAX_OPEN_JOBS {
            return fail(format!(
                "{MAX_OPEN_JOBS} print dialogs are already open on the host"
            ));
        }
        self.last_id = self.last_id.wrapping_add(1).max(1);
        let job_id = self.last_id;
        self.open.insert(
            job_id,
            Open {
                guest_id: job.job_id,
                incoming: None,
            },
        );
        Step::Open(PrintRequest {
            job_id,
            package_name: cut(&job.package_name, MAX_NAME_CHARS),
            app_label: cut(&job.app_label, MAX_NAME_CHARS),
            document_name: cut(&job.document_name, MAX_NAME_CHARS),
        })
    }

    /// The host's message asking the guest for a layout of the host's job `job_id`, or `None`
    /// when the guest no longer has the job. The layout names a slot of the shared memory for the
    /// document when one is free.
    pub fn lay_out(
        &mut self,
        job_id: u32,
        layout_id: u32,
        layout: &PrintLayout,
    ) -> Option<control::PrintLayout> {
        let guest_id = self.open.get(&job_id)?.guest_id;
        let last = self.last_size.get(&job_id).copied();
        let slot = self.slots.as_mut().and_then(|slots| {
            let want = slots.slot_size(last, MAX_PRINT_BYTES);
            slots.lend(guest_id, layout_id, want)
        });
        Some(layout.to_control(guest_id, layout_id, slot))
    }

    /// Fails the open job `job_id` for `why`: it is no longer followed.
    fn fail_open(&mut self, job_id: u32, why: String) -> Step {
        self.last_size.remove(&job_id);
        if let Some(slots) = self.slots.as_mut() {
            slots.release_job(job_id);
        }
        let guest_id = self.open.remove(&job_id).map(|open| open.guest_id);
        match guest_id {
            Some(guest_id) => Step::Fail {
                guest_id,
                job_id: Some(job_id),
                why,
            },
            None => Step::Wait,
        }
    }

    /// The guest announced a document for a layout: in the layout's slot, or in pieces to come.
    pub fn document(&mut self, document: control::PrintDocument) -> Step {
        let Some(job_id) = self.job_of(document.job_id) else {
            // The job is gone; the guest wrote its slot for nothing.
            if let Some(slots) = self.slots.as_mut() {
                slots.returned(document.job_id, document.layout_id);
            }
            return Step::Wait;
        };
        if document.in_slot {
            return self.document_in_slot(job_id, document);
        }
        // Pieces follow: the slot, if the layout had one, is the host's again.
        if let Some(slots) = self.slots.as_mut() {
            slots.returned(document.job_id, document.layout_id);
        }
        if document.size == 0 {
            return self.fail_open(job_id, "the app wrote an empty document".into());
        }
        if document.size > MAX_PRINT_BYTES {
            return self.fail_open(
                job_id,
                format!(
                    "the document is {} MiB; the host prints documents of at most {} MiB",
                    document.size.div_ceil(1024 * 1024),
                    MAX_PRINT_BYTES / (1024 * 1024)
                ),
            );
        }
        if let Some(open) = self.open.get_mut(&job_id) {
            // A document still arriving for an older layout is replaced: the guest only
            // writes the newest.
            open.incoming = Some(Incoming {
                layout_id: document.layout_id,
                size: document.size,
                page_count: document.page_count,
                written: ranges_from_control(&document.written),
                pdf: Vec::new(),
            });
        }
        Step::Wait
    }

    /// The guest says the document lies in the layout's slot: the host keeps the slot, cut to
    /// the document, and the window manager reads it there.
    fn document_in_slot(&mut self, job_id: u32, document: control::PrintDocument) -> Step {
        let Some(slots) = self.slots.as_mut() else {
            return self.fail_open(
                job_id,
                "the app's document lies in shared memory the host did not lend".into(),
            );
        };
        let size = document.size;
        if size == 0 || size > MAX_PRINT_BYTES {
            slots.returned(document.job_id, document.layout_id);
            return self.fail_open(job_id, format!("the app wrote a document of {size} bytes"));
        }
        let Some(slot) = slots.keep(document.job_id, document.layout_id, job_id, size) else {
            return self.fail_open(
                job_id,
                format!(
                    "the app's document of {size} bytes is not in a slot the host lent its layout"
                ),
            );
        };
        let is_pdf = slots
            .held_bytes(job_id, document.layout_id, 5)
            .is_some_and(|start| start == b"%PDF-");
        if !is_pdf {
            slots.release(job_id, document.layout_id);
            return self.fail_open(job_id, "the app's document is not a PDF".into());
        }
        if let Some(open) = self.open.get_mut(&job_id) {
            // A document still arriving in pieces for an older layout is replaced.
            open.incoming = None;
        }
        self.last_size.insert(job_id, size);
        Step::Document(PrintDocument {
            job_id,
            layout_id: document.layout_id,
            page_count: document.page_count,
            written: ranges_from_control(&document.written),
            pdf: PrintPdf::InRegion {
                region_id: slot.region_id,
                offset: slot.offset,
                size,
            },
        })
    }

    /// One piece of a document came.
    pub fn chunk(&mut self, chunk: control::PrintJobChunk) -> Step {
        let Some(job_id) = self.job_of(chunk.job_id) else {
            return Step::Wait;
        };
        let Some(open) = self.open.get_mut(&job_id) else {
            return Step::Wait;
        };
        let fault = match open.incoming.as_ref() {
            None => Some("a piece of a document that was not announced".to_string()),
            Some(incoming) if incoming.layout_id != chunk.layout_id => {
                Some("a piece of another layout's document".to_string())
            }
            Some(incoming) => {
                let received = incoming.pdf.len() as u64;
                if chunk.offset != received {
                    Some(format!(
                        "a piece came at byte {} where byte {received} was due",
                        chunk.offset
                    ))
                } else if received + chunk.data.len() as u64 > incoming.size {
                    Some(format!(
                        "the document is longer than the {} bytes it was announced at",
                        incoming.size
                    ))
                } else {
                    None
                }
            }
        };
        if let Some(why) = fault {
            return self.fail_open(job_id, why);
        }
        let Some(incoming) = open.incoming.as_mut() else {
            return Step::Wait;
        };
        incoming.pdf.extend_from_slice(&chunk.data);
        if (incoming.pdf.len() as u64) < incoming.size {
            return Step::Wait;
        }
        let Some(done) = open.incoming.take() else {
            return Step::Wait;
        };
        if !done.pdf.starts_with(b"%PDF-") {
            return self.fail_open(job_id, "the app's document is not a PDF".into());
        }
        self.last_size.insert(job_id, done.size);
        Step::Document(PrintDocument {
            job_id,
            layout_id: done.layout_id,
            page_count: done.page_count,
            written: done.written,
            pdf: PrintPdf::Bytes(Arc::new(done.pdf)),
        })
    }

    /// The app could not make the document for a layout, or a newer layout replaced it. Either
    /// way the guest writes the layout's slot no more.
    pub fn layout_failed(&mut self, failed: control::PrintLayoutFailed) -> Step {
        if let Some(slots) = self.slots.as_mut() {
            slots.returned(failed.job_id, failed.layout_id);
        }
        let Some(job_id) = self.job_of(failed.job_id) else {
            return Step::Wait;
        };
        if let Some(open) = self.open.get_mut(&job_id) {
            if open
                .incoming
                .as_ref()
                .is_some_and(|incoming| incoming.layout_id == failed.layout_id)
            {
                open.incoming = None;
            }
        }
        let why = if failed.message.trim().is_empty() {
            "the app could not lay out the document".to_string()
        } else {
            cut(&failed.message, 1024)
        };
        Step::LayoutFailed {
            job_id,
            layout_id: failed.layout_id,
            why,
        }
    }

    /// The guest canceled a job, or ended one the host answered. Either way it writes no slot of
    /// the job any more.
    pub fn cancel(&mut self, guest_id: u32) -> Step {
        if let Some(slots) = self.slots.as_mut() {
            slots.returned_job(guest_id);
        }
        match self.job_of(guest_id) {
            Some(job_id) => {
                self.open.remove(&job_id);
                self.last_size.remove(&job_id);
                Step::Withdraw { job_id }
            }
            None => Step::Wait,
        }
    }

    /// The watcher answered the job: the guest's number for it, or `None` for a job the guest
    /// no longer has. Its documents in the shared memory are read no more.
    pub fn answered(&mut self, job_id: u32) -> Option<u32> {
        if let Some(slots) = self.slots.as_mut() {
            slots.release_job(job_id);
        }
        self.last_size.remove(&job_id);
        self.open.remove(&job_id).map(|open| open.guest_id)
    }

    /// The window manager reads the job's document for the layout no more: its slot is free.
    pub fn release(&mut self, job_id: u32, layout_id: u32) -> bool {
        self.slots
            .as_mut()
            .is_some_and(|slots| slots.release(job_id, layout_id))
    }

    /// The guest's connection ended: returns the open jobs, which are to be withdrawn. The slots
    /// lent to the guest are free; those the window manager reads stay held until it lets them go.
    pub fn clear(&mut self) -> Vec<u32> {
        if let Some(slots) = self.slots.as_mut() {
            slots.clear_lent();
        }
        self.last_size.clear();
        let mut gone: Vec<u32> = self.open.drain().map(|(job, _)| job).collect();
        gone.sort_unstable();
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(guest_id: u32) -> control::PrintJob {
        control::PrintJob {
            job_id: guest_id,
            package_name: "com.example.docs".into(),
            app_label: "Docs".into(),
            document_name: "Report".into(),
        }
    }

    fn announce(guest_id: u32, layout_id: u32, size: u64) -> control::PrintDocument {
        control::PrintDocument {
            job_id: guest_id,
            layout_id,
            size,
            page_count: 2,
            written: Vec::new(),
            in_slot: false,
        }
    }

    fn piece(guest_id: u32, layout_id: u32, offset: u64, data: &[u8]) -> control::PrintJobChunk {
        control::PrintJobChunk {
            job_id: guest_id,
            offset,
            data: data.to_vec(),
            layout_id,
        }
    }

    fn opened(assembler: &mut Assembler, guest_id: u32) -> u32 {
        match assembler.start(job(guest_id)) {
            Step::Open(request) => request.job_id,
            other => panic!("the job opens a dialog, not {other:?}"),
        }
    }

    fn failed(step: Step) -> Option<(u32, Option<u32>)> {
        match step {
            Step::Fail {
                guest_id, job_id, ..
            } => Some((guest_id, job_id)),
            _ => None,
        }
    }

    const PDF: &[u8] = b"%PDF-1.7 a small document";

    #[test]
    fn fr26_an_app_that_starts_printing_opens_the_host_dialog_at_once() {
        let mut assembler = Assembler::new();
        let Step::Open(request) = assembler.start(job(7)) else {
            panic!("the dialog opens before any document is written");
        };
        assert_eq!(request.title(), "Report");
        assert_eq!(assembler.answered(request.job_id), Some(7));
        assert_eq!(assembler.answered(request.job_id), None, "answered once");
    }

    #[test]
    fn fr26_the_dialogs_layout_reaches_the_guests_job() {
        let mut assembler = Assembler::new();
        let job_id = opened(&mut assembler, 7);
        let layout = PrintLayout {
            media_width_mils: 8268,
            media_height_mils: 11693,
            landscape: true,
            color: false,
            duplex: Duplex::ShortEdge,
            dpi: 600,
            preview: false,
            pages: vec![PageRange::new(2, 0)],
        };
        let message = assembler.lay_out(job_id, 3, &layout).unwrap();
        assert_eq!(message.job_id, 7);
        assert_eq!(message.layout_id, 3);
        assert_eq!(message.media_width_mils, 8268);
        assert!(message.landscape && !message.preview);
        assert_eq!(message.duplex, control::PrintDuplex::ShortEdge as i32);
        assert_eq!(message.pages[0].first, 0);
        assert_eq!(message.pages[0].last, 2);
        assert_eq!(assembler.lay_out(job_id + 1, 3, &layout), None);
    }

    #[test]
    fn fr26_a_document_in_pieces_reaches_its_job() {
        let mut assembler = Assembler::new();
        let job_id = opened(&mut assembler, 7);
        assert_eq!(
            assembler.document(announce(7, 1, PDF.len() as u64)),
            Step::Wait
        );
        assert_eq!(assembler.chunk(piece(7, 1, 0, &PDF[..5])), Step::Wait);
        let Step::Document(done) = assembler.chunk(piece(7, 1, 5, &PDF[5..])) else {
            panic!("the document is whole");
        };
        assert_eq!(&*done.pdf, PDF);
        assert_eq!(
            (done.job_id, done.layout_id, done.page_count),
            (job_id, 1, 2)
        );
        // The job stays open for more layouts.
        assert!(assembler
            .lay_out(job_id, 2, &PrintLayout::default())
            .is_some());
    }

    #[test]
    fn fr26_a_newer_layouts_document_replaces_one_still_arriving() {
        let mut assembler = Assembler::new();
        opened(&mut assembler, 7);
        assembler.document(announce(7, 1, 100));
        assembler.chunk(piece(7, 1, 0, b"%PDF-"));
        assembler.document(announce(7, 2, PDF.len() as u64));
        let Step::Document(done) = assembler.chunk(piece(7, 2, 0, PDF)) else {
            panic!("the newer document is whole");
        };
        assert_eq!(done.layout_id, 2);
    }

    #[test]
    fn fr26_a_document_past_the_limit_fails_the_job() {
        let mut assembler = Assembler::new();
        let job_id = opened(&mut assembler, 1);
        assert_eq!(
            failed(assembler.document(announce(1, 1, MAX_PRINT_BYTES + 1))),
            Some((1, Some(job_id)))
        );
        let job_id = opened(&mut assembler, 2);
        assert_eq!(
            failed(assembler.document(announce(2, 1, 0))),
            Some((2, Some(job_id)))
        );
    }

    #[test]
    fn fr26_pieces_out_of_order_or_past_the_size_fail_the_job() {
        let mut assembler = Assembler::new();
        let first = opened(&mut assembler, 1);
        assembler.document(announce(1, 1, 10));
        assert_eq!(
            failed(assembler.chunk(piece(1, 1, 4, b"abcd"))),
            Some((1, Some(first)))
        );
        let second = opened(&mut assembler, 2);
        assembler.document(announce(2, 1, 4));
        assert_eq!(
            failed(assembler.chunk(piece(2, 1, 0, b"%PDF-"))),
            Some((2, Some(second)))
        );
        let third = opened(&mut assembler, 3);
        assert_eq!(
            failed(assembler.chunk(piece(3, 1, 0, b"x"))),
            Some((3, Some(third))),
            "a piece of a document never announced"
        );
        // A piece for a job the host does not have changes nothing.
        assert_eq!(assembler.chunk(piece(9, 1, 0, b"x")), Step::Wait);
    }

    #[test]
    fn fr26_a_document_that_is_not_a_pdf_fails_the_job() {
        let mut assembler = Assembler::new();
        opened(&mut assembler, 1);
        assembler.document(announce(1, 1, 4));
        assert!(failed(assembler.chunk(piece(1, 1, 0, b"MZ\0\0"))).is_some());
    }

    #[test]
    fn fr26_too_many_jobs_at_once_are_refused() {
        let mut assembler = Assembler::new();
        for id in 0..MAX_OPEN_JOBS as u32 {
            opened(&mut assembler, id);
        }
        assert_eq!(failed(assembler.start(job(99))), Some((99, None)));
        assert_eq!(failed(assembler.start(job(0))), Some((0, None)), "twice");
    }

    #[test]
    fn fr26_a_layout_the_app_cannot_make_reaches_the_dialog() {
        let mut assembler = Assembler::new();
        let job_id = opened(&mut assembler, 4);
        let step = assembler.layout_failed(control::PrintLayoutFailed {
            job_id: 4,
            layout_id: 3,
            message: String::new(),
        });
        assert_eq!(
            step,
            Step::LayoutFailed {
                job_id,
                layout_id: 3,
                why: "the app could not lay out the document".into()
            }
        );
        // The job stays open: the user may pick other settings.
        assert!(assembler
            .lay_out(job_id, 4, &PrintLayout::default())
            .is_some());
    }

    #[test]
    fn fr26_a_job_canceled_in_the_guest_is_withdrawn() {
        let mut assembler = Assembler::new();
        let job_id = opened(&mut assembler, 4);
        assert_eq!(assembler.cancel(4), Step::Withdraw { job_id });
        assert_eq!(assembler.cancel(4), Step::Wait);
        assert_eq!(assembler.answered(job_id), None);
    }

    #[test]
    fn fr26_the_guest_going_away_withdraws_every_open_job() {
        let mut assembler = Assembler::new();
        let first = opened(&mut assembler, 4);
        let second = opened(&mut assembler, 5);
        assert_eq!(assembler.clear(), vec![first, second]);
        assert!(assembler
            .lay_out(first, 1, &PrintLayout::default())
            .is_none());
    }

    #[test]
    fn fr26_each_outcome_reaches_the_guest_as_its_result() {
        let printed = PrintOutcome::Printed.to_control(3);
        assert_eq!(printed.job_id, 3);
        assert_eq!(printed.outcome, control::PrintOutcome::Printed as i32);
        assert_eq!(
            PrintOutcome::Canceled.to_control(3).outcome,
            control::PrintOutcome::Canceled as i32
        );
        let failed = PrintOutcome::Failed("out of paper".into()).to_control(3);
        assert_eq!(failed.outcome, control::PrintOutcome::Failed as i32);
        assert_eq!(failed.message, "out of paper");
    }

    fn document(written: Vec<PageRange>) -> PrintDocument {
        PrintDocument {
            job_id: 1,
            layout_id: 1,
            page_count: 6,
            written,
            pdf: Arc::new(PDF.to_vec()).into(),
        }
    }

    #[test]
    fn fr26_the_pages_the_user_picked_are_the_ones_printed() {
        let whole = document(Vec::new());
        assert_eq!(whole.pdf_pages(&[], 3), vec![0, 1, 2]);
        assert_eq!(
            whole.pdf_pages(&[PageRange::new(1, 2), PageRange::new(4, 9)], 6),
            vec![1, 2, 4, 5]
        );
    }

    #[test]
    fn fr26_an_app_that_writes_more_pages_than_asked_prints_only_the_wanted_ones() {
        // The app wrote pages 2 to 4 and page 6 of the whole document; the user wants 3 and 6.
        let part = document(vec![PageRange::new(2, 4), PageRange::new(6, 6)]);
        assert_eq!(
            part.pdf_pages(&[PageRange::new(3, 3), PageRange::new(6, 6)], 4),
            vec![1, 3]
        );
        // A PDF shorter than the app said prints what it has.
        assert_eq!(part.pdf_pages(&[], 2), vec![0, 1]);
    }
}
