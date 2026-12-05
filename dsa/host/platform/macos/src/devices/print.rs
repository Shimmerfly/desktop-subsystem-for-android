//! Printing from the apps in the user's Android as a Mac app prints: the system's print panel
//! (`NSPrintOperation`) opens at once, where the user picks the printer, copies, pages, paper
//! and orientation and sees the preview. The panel paginates a view of this module's own
//! ([`view_class`]): each time it does with a paper or orientation the app has not laid out for,
//! the app lays its document out again for it, and the view draws the app's PDF pages with
//! PDFKit (`-[PDFPage drawWithBox:toContext:]`) into the panel's preview and the printer's
//! context, as vector. The panel prints the pages the user picked from the app's whole document.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::channel;
use std::sync::{Arc, OnceLock};

use dsa_host_core::print::{PrintLayout, PrintOutcome};
use dsa_host_core::print_follower::{LinkError, PrintJobLink};
use objc2::encode::{Encoding, RefEncode};
use objc2::rc::{autoreleasepool, Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel};

use super::print_jobs::layout_for_paper;
use crate::objc::{class, ns_data, ns_string, on_main, CGPoint, CGRect, CGSize, NSRange};

#[link(name = "PDFKit", kind = "framework")]
extern "C" {}

/// Core Graphics' drawing context, only ever behind a pointer.
#[repr(C)]
struct CGContext {
    _private: [u8; 0],
}

// SAFETY: `CGContextRef` is a pointer to the opaque `struct CGContext`, as AppKit's
// `-[NSGraphicsContext CGContext]` declares it.
unsafe impl RefEncode for CGContext {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGContext", &[]));
}

type CGContextRef = *mut CGContext;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGContextSaveGState(c: CGContextRef);
    fn CGContextRestoreGState(c: CGContextRef);
    fn CGContextScaleCTM(c: CGContextRef, sx: f64, sy: f64);
    fn CGContextTranslateCTM(c: CGContextRef, tx: f64, ty: f64);
}

/// `kPDFDisplayBoxMediaBox`: the whole page.
const MEDIA_BOX: isize = 0;
/// `NSPaperOrientationLandscape`.
const LANDSCAPE: isize = 1;
/// The print panel's options: copies, page range, paper size, orientation, preview
/// (`NSPrintPanelShowsCopies | ShowsPageRange | ShowsPaperSize | ShowsOrientation |
/// ShowsPreview`).
const PANEL_OPTIONS: usize = 1 | 2 | 4 | 8 | (1 << 17);

/// The app's document as the panel shows it: the layout it was made for, the PDF, its pages
/// and the size of a page, in points.
struct Shown {
    layout: PrintLayout,
    document: Retained<AnyObject>,
    pages: usize,
    page: CGSize,
    /// The app's document the PDF is read from: PDFKit reads a document in the shared memory
    /// where it lies, so it is held for as long as PDFKit's is shown. Dropped after it.
    _source: Arc<dsa_host_core::print::PrintDocument>,
}

/// One open print panel: its job and what it shows.
struct Panel {
    link: Arc<PrintJobLink>,
    shown: Option<Shown>,
    /// Why the app could not lay the document out, if it could not.
    failure: Option<String>,
}

thread_local! {
    /// The open print panels, by the address of their view. Only the main thread has any.
    static PANELS: RefCell<HashMap<usize, Panel>> = RefCell::new(HashMap::new());
}

fn key(view: &AnyObject) -> usize {
    view as *const AnyObject as usize
}

/// The view the print panel paginates and draws: flipped, its pages one under the other.
fn view_class() -> Result<&'static AnyClass, String> {
    static CLASS: OnceLock<Result<&'static AnyClass, String>> = OnceLock::new();
    CLASS
        .get_or_init(|| unsafe {
            let mut builder = ClassBuilder::new(c"DSAPrintView", class(c"NSView")?)
                .ok_or("the print view class is already defined")?;
            builder.add_method(
                sel!(isFlipped),
                is_flipped as unsafe extern "C-unwind" fn(_, _) -> _,
            );
            builder.add_method(
                sel!(knowsPageRange:),
                knows_page_range as unsafe extern "C-unwind" fn(_, _, _) -> _,
            );
            builder.add_method(
                sel!(rectForPage:),
                rect_for_page as unsafe extern "C-unwind" fn(_, _, _) -> _,
            );
            builder.add_method(
                sel!(drawRect:),
                draw_rect as unsafe extern "C-unwind" fn(_, _, _),
            );
            Ok(builder.register())
        })
        .clone()
}

unsafe extern "C-unwind" fn is_flipped(_this: &AnyObject, _: Sel) -> Bool {
    Bool::YES
}

/// The print operation running now, or null.
unsafe fn current_operation() -> *mut AnyObject {
    match class(c"NSPrintOperation") {
        Ok(operation) => msg_send![operation, currentOperation],
        Err(_) => std::ptr::null_mut(),
    }
}

/// Makes sure the panel shows the app's document laid out for `layout`, asking the app for it
/// when it does not yet. The panel waits while the app lays it out.
unsafe fn show(view: usize, layout: PrintLayout) {
    let asked = PANELS.with(|panels| {
        let panels = panels.borrow();
        let panel = panels.get(&view)?;
        let same = panel
            .shown
            .as_ref()
            .is_some_and(|shown| shown.layout == layout);
        (!same).then(|| Arc::clone(&panel.link))
    });
    let Some(link) = asked else {
        return;
    };
    let result = match link.lay_out_and_wait(&layout) {
        Ok(source) => open(&source).map(|(document, pages, page)| Shown {
            layout,
            document,
            pages,
            page,
            _source: source,
        }),
        Err(LinkError::Failed(why)) => Err(why),
        // The job is gone, or a newer layout took this one's place.
        Err(_) => return,
    };
    PANELS.with(|panels| {
        if let Some(panel) = panels.borrow_mut().get_mut(&view) {
            match result {
                Ok(shown) => {
                    panel.shown = Some(shown);
                    panel.failure = None;
                }
                Err(why) => {
                    panel.shown = None;
                    panel.failure = Some(why);
                }
            }
        }
    });
}

/// Opens the app's PDF with PDFKit: the document, its pages, and the size of its first page. A
/// document in the memory shared for print documents is read where it lies, without a copy: that
/// memory stays mapped while the device lender runs, and the caller holds the document while
/// PDFKit's is shown. A document that came in pieces is copied into the `NSData`, since its bytes
/// go with the last reference to it.
unsafe fn open(
    source: &dsa_host_core::print::PrintDocument,
) -> Result<(Retained<AnyObject>, usize, CGSize), String> {
    let data = match &source.pdf {
        dsa_host_core::print::PrintPdf::Mapped(_) => crate::objc::ns_data_in_place(&source.pdf)?,
        _ => ns_data(&source.pdf)?,
    };
    let document: Allocated<AnyObject> = msg_send![class(c"PDFDocument")?, alloc];
    let document: Option<Retained<AnyObject>> = msg_send![document, initWithData: &*data];
    let document = document.ok_or("the app's document is not a PDF the Mac can read")?;
    let pages: usize = msg_send![&*document, pageCount];
    if pages == 0 {
        return Err("the app's document has no pages".into());
    }
    let first: *mut AnyObject = msg_send![&*document, pageAtIndex: 0usize];
    let bounds: CGRect = msg_send![first, boundsForBox: MEDIA_BOX];
    Ok((document, pages, bounds.size))
}

/// The panel asks how many pages there are: as many as the app's document has, laid out for
/// the panel's paper and orientation.
unsafe extern "C-unwind" fn knows_page_range(
    this: &AnyObject,
    _: Sel,
    range: *mut NSRange,
) -> Bool {
    let operation = current_operation();
    if !operation.is_null() {
        let info: *mut AnyObject = msg_send![operation, printInfo];
        let paper: CGSize = msg_send![info, paperSize];
        let orientation: isize = msg_send![info, orientation];
        show(
            key(this),
            layout_for_paper(paper.width, paper.height, orientation == LANDSCAPE),
        );
    }
    let shown = PANELS.with(|panels| {
        let panels = panels.borrow();
        let shown = panels.get(&key(this))?.shown.as_ref()?;
        Some((shown.pages, shown.page))
    });
    let Some((pages, page)) = shown else {
        return Bool::NO;
    };
    if !range.is_null() {
        *range = NSRange {
            location: 1,
            length: pages,
        };
    }
    let frame = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: page.width,
            height: page.height * pages as f64,
        },
    };
    let _: () = msg_send![this, setFrame: frame];
    Bool::YES
}

/// Where page `number`, from 1, is in the view: the pages stand one under the other.
unsafe extern "C-unwind" fn rect_for_page(this: &AnyObject, _: Sel, number: isize) -> CGRect {
    let page = PANELS.with(|panels| Some(panels.borrow().get(&key(this))?.shown.as_ref()?.page));
    let page = page.unwrap_or_default();
    CGRect {
        origin: CGPoint {
            x: 0.0,
            y: page.height * (number.max(1) - 1) as f64,
        },
        size: page,
    }
}

/// Draws the page the operation is on with PDFKit, as vector into the panel's preview or the
/// printer's context.
unsafe extern "C-unwind" fn draw_rect(this: &AnyObject, _: Sel, _dirty: CGRect) {
    let operation = current_operation();
    let number: isize = if operation.is_null() {
        1
    } else {
        msg_send![operation, currentPage]
    };
    let shown = PANELS.with(|panels| {
        let panels = panels.borrow();
        let shown = panels.get(&key(this))?.shown.as_ref()?;
        Some((shown.document.clone(), shown.pages, shown.page))
    });
    let Some((document, pages, size)) = shown else {
        return;
    };
    if number < 1 || number as usize > pages {
        return;
    }
    let Ok(graphics) = class(c"NSGraphicsContext") else {
        return;
    };
    let context: *mut AnyObject = msg_send![graphics, currentContext];
    if context.is_null() {
        return;
    }
    let cg: CGContextRef = msg_send![context, CGContext];
    let page: *mut AnyObject = msg_send![&*document, pageAtIndex: (number - 1) as usize];
    if cg.is_null() || page.is_null() {
        return;
    }
    CGContextSaveGState(cg);
    // The view runs down; a PDF page runs up from its bottom edge.
    CGContextTranslateCTM(cg, 0.0, size.height * number as f64);
    CGContextScaleCTM(cg, 1.0, -1.0);
    let _: () = msg_send![page, drawWithBox: MEDIA_BOX, toContext: cg];
    CGContextRestoreGState(cg);
}

unsafe fn print_on_main(link: Arc<PrintJobLink>) -> PrintOutcome {
    let run = || -> Result<(bool, usize), String> {
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 612.0,
                height: 792.0,
            },
        };
        let view: Allocated<AnyObject> = msg_send![view_class()?, alloc];
        let view: Option<Retained<AnyObject>> = msg_send![view, initWithFrame: frame];
        let view = view.ok_or("the print view could not be made")?;
        let panel = key(&view);
        PANELS.with(|panels| {
            panels.borrow_mut().insert(
                panel,
                Panel {
                    link: Arc::clone(&link),
                    shown: None,
                    failure: None,
                },
            )
        });
        // Android ending the job closes this job's panel, if it is still open.
        link.on_withdrawn(move || {
            on_main(move || {
                let open = PANELS.with(|panels| panels.borrow().contains_key(&panel));
                if open {
                    if let Ok(app) = class(c"NSApplication") {
                        let app: *mut AnyObject = msg_send![app, sharedApplication];
                        let _: () = msg_send![app, abortModal];
                    }
                }
            })
        });

        let shared: *mut AnyObject = msg_send![class(c"NSPrintInfo")?, sharedPrintInfo];
        let info: Option<Retained<AnyObject>> = msg_send![shared, copy];
        let info = info.ok_or("no print settings could be made")?;
        // The app lays its pages out for the whole paper; the printer keeps to what it can
        // reach.
        let _: () = msg_send![&*info, setTopMargin: 0.0f64];
        let _: () = msg_send![&*info, setBottomMargin: 0.0f64];
        let _: () = msg_send![&*info, setLeftMargin: 0.0f64];
        let _: () = msg_send![&*info, setRightMargin: 0.0f64];
        let operation: *mut AnyObject = msg_send![
            class(c"NSPrintOperation")?,
            printOperationWithView: &*view,
            printInfo: &*info
        ];
        if operation.is_null() {
            return Err("the document could not be prepared for printing".into());
        }
        let _: () = msg_send![operation, setJobTitle: &*ns_string(&link.request().title())];
        let _: () = msg_send![operation, setShowsPrintPanel: true];
        let _: () = msg_send![operation, setShowsProgressPanel: true];
        let print_panel: *mut AnyObject = msg_send![operation, printPanel];
        if !print_panel.is_null() {
            let _: () = msg_send![print_panel, setOptions: PANEL_OPTIONS];
        }
        // The device lender runs in the background; its panel comes to the front.
        let app: *mut AnyObject = msg_send![class(c"NSApplication")?, sharedApplication];
        crate::objc::activate_as_accessory(app);
        let printed: bool = msg_send![operation, runOperation];
        Ok((printed, panel))
    };
    let result = run();
    let (printed, failure) = match &result {
        Ok((printed, panel)) => {
            let panel = PANELS.with(|panels| panels.borrow_mut().remove(panel));
            (*printed, panel.and_then(|panel| panel.failure))
        }
        Err(_) => (false, None),
    };
    match result {
        Err(why) => PrintOutcome::Failed(why),
        Ok(_) if link.is_withdrawn() => PrintOutcome::Canceled,
        Ok(_) if printed => PrintOutcome::Printed,
        Ok(_) => match failure {
            Some(why) => PrintOutcome::Failed(why),
            None => PrintOutcome::Canceled,
        },
    }
}

/// Shows the print panel for the job of `link`, and waits for the user's answer. Runs the
/// panel on the main thread; call it from any other thread.
pub fn print(link: Arc<PrintJobLink>) -> PrintOutcome {
    let (done, outcome) = channel();
    on_main(move || {
        let result = autoreleasepool(|_| unsafe { print_on_main(link) });
        let _ = done.send(result);
    });
    outcome
        .recv()
        .unwrap_or_else(|_| PrintOutcome::Failed("the print panel closed unexpectedly".into()))
}
