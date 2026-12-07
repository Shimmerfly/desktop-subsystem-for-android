//! The window manager's side of printing: each job an app starts opens one print dialog, the
//! dialog asks the app for its document laid out for the dialog's settings, the document goes
//! to the printer as vector, and what became of the job goes back to the service. The service
//! runs over the in-memory local transport, with a fake Android; the dialog and the printer are
//! fakes too, but the document is recorded for the printer by the window manager's own PDF
//! renderer and Direct2D, exactly as a print job is.
#![cfg(windows)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::host_api_conformance::{
    sample_print_request, FakeAndroid, FakeAndroids, RunningService,
};
use dsa_host_core::print::{Duplex, PageRange, PrintDocument, PrintEvent, PrintOutcome};
use dsa_host_core::print_follower::{LinkError, PrintJobLink};
use dsa_host_windows::compositor::print::vector::{load_pdf, Renderer};
use dsa_host_windows::compositor::print::{layout_for_page, serve, Printer};
use dsa_host_windows::start_menu::ComApartment;
use dsa_transport::{local, Stop};
use windows::core::{implement, Interface, Ref, Result};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D1_COMPOSITE_MODE, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1Brush, ID2D1CommandList, ID2D1CommandSink, ID2D1CommandSink_Impl,
    ID2D1GdiMetafile, ID2D1Geometry, ID2D1Image, ID2D1Layer, ID2D1Mesh, ID2D1StrokeStyle,
    D2D1_ANTIALIAS_MODE, D2D1_INTERPOLATION_MODE, D2D1_LAYER_PARAMETERS1, D2D1_PRIMITIVE_BLEND,
    D2D1_TEXT_ANTIALIAS_MODE, D2D1_UNIT_MODE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteRenderingParams, DWRITE_GLYPH_RUN, DWRITE_GLYPH_RUN_DESCRIPTION, DWRITE_MEASURING_MODE,
};

const WAIT: Duration = Duration::from_secs(20);

/// A one-page PDF whose text is a font's glyphs, as an app's print layout writes it.
fn text_pdf() -> Vec<u8> {
    let content = "BT /F1 24 Tf 72 720 Td (Printed from Android) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] \
         /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>"
            .to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
    ];
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

/// What a page turned into for the printer.
#[derive(Default, Debug)]
struct Drawn {
    glyph_runs: AtomicUsize,
    geometry: AtomicUsize,
    bitmaps: AtomicUsize,
    /// Images that are an effect's output, which the print control rasterises.
    effects: AtomicUsize,
    /// Command lists drawn as images; what they hold is counted above.
    nested_lists: AtomicUsize,
}

/// A fake printer's input: it takes the drawing commands of a page, as Direct2D's print
/// control does, and counts what kind they are.
#[implement(ID2D1CommandSink)]
struct FakePrinterInput(Arc<Drawn>);

impl ID2D1CommandSink_Impl for FakePrinterInput_Impl {
    fn BeginDraw(&self) -> Result<()> {
        Ok(())
    }
    fn EndDraw(&self) -> Result<()> {
        Ok(())
    }
    fn SetAntialiasMode(&self, _: D2D1_ANTIALIAS_MODE) -> Result<()> {
        Ok(())
    }
    fn SetTags(&self, _: u64, _: u64) -> Result<()> {
        Ok(())
    }
    fn SetTextAntialiasMode(&self, _: D2D1_TEXT_ANTIALIAS_MODE) -> Result<()> {
        Ok(())
    }
    fn SetTextRenderingParams(&self, _: Ref<IDWriteRenderingParams>) -> Result<()> {
        Ok(())
    }
    fn SetTransform(&self, _: *const windows_numerics::Matrix3x2) -> Result<()> {
        Ok(())
    }
    fn SetPrimitiveBlend(&self, _: D2D1_PRIMITIVE_BLEND) -> Result<()> {
        Ok(())
    }
    fn SetUnitMode(&self, _: D2D1_UNIT_MODE) -> Result<()> {
        Ok(())
    }
    fn Clear(&self, _: *const D2D1_COLOR_F) -> Result<()> {
        Ok(())
    }
    fn DrawGlyphRun(
        &self,
        _: &windows_numerics::Vector2,
        _: *const DWRITE_GLYPH_RUN,
        _: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _: Ref<ID2D1Brush>,
        _: DWRITE_MEASURING_MODE,
    ) -> Result<()> {
        self.0.glyph_runs.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn DrawLine(
        &self,
        _: &windows_numerics::Vector2,
        _: &windows_numerics::Vector2,
        _: Ref<ID2D1Brush>,
        _: f32,
        _: Ref<ID2D1StrokeStyle>,
    ) -> Result<()> {
        self.0.geometry.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn DrawGeometry(
        &self,
        _: Ref<ID2D1Geometry>,
        _: Ref<ID2D1Brush>,
        _: f32,
        _: Ref<ID2D1StrokeStyle>,
    ) -> Result<()> {
        self.0.geometry.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn DrawRectangle(
        &self,
        _: *const D2D_RECT_F,
        _: Ref<ID2D1Brush>,
        _: f32,
        _: Ref<ID2D1StrokeStyle>,
    ) -> Result<()> {
        self.0.geometry.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn DrawBitmap(
        &self,
        _: Ref<ID2D1Bitmap>,
        _: *const D2D_RECT_F,
        _: f32,
        _: D2D1_INTERPOLATION_MODE,
        _: *const D2D_RECT_F,
        _: *const windows_numerics::Matrix4x4,
    ) -> Result<()> {
        self.0.bitmaps.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn DrawImage(
        &self,
        image: Ref<ID2D1Image>,
        _: *const windows_numerics::Vector2,
        _: *const D2D_RECT_F,
        _: D2D1_INTERPOLATION_MODE,
        _: D2D1_COMPOSITE_MODE,
    ) -> Result<()> {
        let image = image.ok()?;
        // A command list drawn as an image is more drawing commands, not pixels: what reaches
        // the printer is what the list holds, so that is what is counted. A bitmap is a bitmap,
        // and an effect's output is rasterised by the print control.
        if let Ok(nested) = image.cast::<ID2D1CommandList>() {
            self.0.nested_lists.fetch_add(1, Ordering::Relaxed);
            let input: ID2D1CommandSink = FakePrinterInput(Arc::clone(&self.0)).into();
            // SAFETY: streams a closed command list the page drew into this fake printer.
            return unsafe { nested.Stream(&input) };
        }
        if image.cast::<ID2D1Bitmap>().is_ok() {
            self.0.bitmaps.fetch_add(1, Ordering::Relaxed);
        } else {
            self.0.effects.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
    fn DrawGdiMetafile(
        &self,
        _: Ref<ID2D1GdiMetafile>,
        _: *const windows_numerics::Vector2,
    ) -> Result<()> {
        self.0.bitmaps.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn FillMesh(&self, _: Ref<ID2D1Mesh>, _: Ref<ID2D1Brush>) -> Result<()> {
        self.0.geometry.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn FillOpacityMask(
        &self,
        _: Ref<ID2D1Bitmap>,
        _: Ref<ID2D1Brush>,
        _: *const D2D_RECT_F,
        _: *const D2D_RECT_F,
    ) -> Result<()> {
        self.0.bitmaps.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn FillGeometry(
        &self,
        _: Ref<ID2D1Geometry>,
        _: Ref<ID2D1Brush>,
        _: Ref<ID2D1Brush>,
    ) -> Result<()> {
        self.0.geometry.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn FillRectangle(&self, _: *const D2D_RECT_F, _: Ref<ID2D1Brush>) -> Result<()> {
        // The page's white background.
        Ok(())
    }
    fn PushAxisAlignedClip(&self, _: *const D2D_RECT_F, _: D2D1_ANTIALIAS_MODE) -> Result<()> {
        Ok(())
    }
    fn PushLayer(&self, _: *const D2D1_LAYER_PARAMETERS1, _: Ref<ID2D1Layer>) -> Result<()> {
        Ok(())
    }
    fn PopAxisAlignedClip(&self) -> Result<()> {
        Ok(())
    }
    fn PopLayer(&self) -> Result<()> {
        Ok(())
    }
}

/// Records each page of `pdf` for the printer, as the print job does, into a fake printer.
fn print_to_fake_printer(pdf: &[u8]) -> Arc<Drawn> {
    let drawn = Arc::new(Drawn::default());
    let renderer = Renderer::new().expect("Direct2D and the PDF renderer");
    let document = load_pdf(dsa_host_core::print::PrintPdf::Bytes(Arc::new(
        pdf.to_vec(),
    )))
    .expect("the PDF opens");
    let input: ID2D1CommandSink = FakePrinterInput(Arc::clone(&drawn)).into();
    for page in 0..document.PageCount().unwrap() {
        let (commands, size) = renderer
            .record(&document, page)
            .expect("the page is recorded");
        assert!(
            size.width > 500.0 && size.height > 700.0,
            "A4 in DIPs: {size:?}"
        );
        // SAFETY: streams a command list made here into the fake printer's input.
        unsafe { commands.Stream(&input) }.expect("the page reaches the printer");
    }
    drawn
}

/// A fake print dialog: it asks the app for the preview, then for the printed copy of the
/// pages the user picked, prints that to a fake printer, and answers with `outcome`. With
/// `hold`, it stays open until the job is withdrawn, as a dialog the user leaves open does.
struct FakeDialog {
    opened: AtomicUsize,
    asked: Mutex<Sender<u32>>,
    closed: Mutex<Sender<PrintOutcome>>,
    printed: Mutex<Vec<Arc<Drawn>>>,
    outcome: PrintOutcome,
    hold: bool,
}

impl FakeDialog {
    fn new(outcome: PrintOutcome, hold: bool) -> (Arc<FakeDialog>, Receiver<u32>) {
        let (dialog, layouts, _) = FakeDialog::watched(outcome, hold);
        (dialog, layouts)
    }

    /// The dialog, the layouts it asks for, and what it ends with as it closes.
    fn watched(
        outcome: PrintOutcome,
        hold: bool,
    ) -> (Arc<FakeDialog>, Receiver<u32>, Receiver<PrintOutcome>) {
        let (asked, layouts) = channel();
        let (closed, ended) = channel();
        let dialog = Arc::new(FakeDialog {
            opened: AtomicUsize::new(0),
            asked: Mutex::new(asked),
            closed: Mutex::new(closed),
            printed: Mutex::new(Vec::new()),
            outcome,
            hold,
        });
        (dialog, layouts, ended)
    }

    fn document(
        &self,
        link: &PrintJobLink,
        preview: bool,
        pages: Vec<PageRange>,
    ) -> std::result::Result<Arc<PrintDocument>, LinkError> {
        // A4 upright on a 600 dpi printer, as Windows describes the dialog's page.
        let layout = layout_for_page(793.7, 1122.52, 600, true, Duplex::None, preview, pages);
        let id = link.lay_out(&layout)?;
        let _ = self.asked.lock().unwrap().send(id);
        link.document(id)
    }
}

impl Printer for FakeDialog {
    fn print(&self, link: Arc<PrintJobLink>) -> PrintOutcome {
        // As Windows' print dialog does on the job's thread: the PDF renderer and Direct2D are
        // COM objects, which need COM on this thread.
        let _com = ComApartment::enter();
        let outcome = self.show(link);
        let _ = self.closed.lock().unwrap().send(outcome.clone());
        outcome
    }
}

impl FakeDialog {
    fn show(&self, link: Arc<PrintJobLink>) -> PrintOutcome {
        self.opened.fetch_add(1, Ordering::SeqCst);
        if self.hold {
            return match self.document(&link, true, Vec::new()) {
                Err(LinkError::Withdrawn) => PrintOutcome::Canceled,
                other => panic!("the dialog was not closed: {other:?}"),
            };
        }
        if let Err(error) = self.document(&link, true, Vec::new()) {
            return error.outcome();
        }
        let copy = match self.document(&link, false, vec![PageRange::new(0, 0)]) {
            Ok(copy) => copy,
            Err(error) => return error.outcome(),
        };
        self.printed
            .lock()
            .unwrap()
            .push(print_to_fake_printer(&copy.pdf));
        self.outcome.clone()
    }
}

/// Runs the window manager's printing against a fake Android, and returns it.
fn printing(
    dialog: Arc<FakeDialog>,
) -> (
    Arc<FakeAndroid>,
    Stop,
    thread::JoinHandle<()>,
    RunningService,
) {
    let (listener, connector) = local::pair();
    let androids = Arc::new(FakeAndroids::default());
    let service = RunningService::start(Box::new(listener), androids.clone());
    let stop = Stop::new();
    let serving = {
        let stop = stop.clone();
        thread::spawn(move || serve(Box::new(connector), dialog, stop, None))
    };
    let deadline = Instant::now() + WAIT;
    let android = loop {
        if let Some(android) = androids.androids.lock().unwrap().values().next().cloned() {
            break android;
        }
        assert!(
            Instant::now() < deadline,
            "the print jobs were never watched"
        );
        thread::sleep(Duration::from_millis(10));
    };
    (android, stop, serving, service)
}

/// Starts the job `job_id` in the fake Android once the window manager watches print jobs.
fn start(android: &FakeAndroid, job_id: u32) {
    let deadline = Instant::now() + WAIT;
    while !android.print(PrintEvent::Job(sample_print_request(job_id))) {
        assert!(Instant::now() < deadline, "nobody took the print job");
        thread::sleep(Duration::from_millis(10));
    }
}

/// The app answers the next layout the dialog asks for with `pdf`.
fn answer(android: &FakeAndroid, layouts: &Receiver<u32>, job_id: u32, pdf: &[u8]) {
    let layout_id = layouts
        .recv_timeout(WAIT)
        .expect("the dialog asked for a layout");
    android.print(PrintEvent::Document(PrintDocument {
        job_id,
        layout_id,
        page_count: 1,
        written: Vec::new(),
        pdf: Arc::new(pdf.to_vec()).into(),
    }));
}

fn wait_for_result(android: &FakeAndroid) -> (u32, PrintOutcome) {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(result) = android.print_results.lock().unwrap().first().cloned() {
            return result;
        }
        assert!(Instant::now() < deadline, "no outcome reached Android");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn fr26_printing_opens_one_host_dialog_and_stays_vector() {
    let (dialog, layouts) = FakeDialog::new(PrintOutcome::Printed, false);
    let (android, stop, serving, _service) = printing(Arc::clone(&dialog));
    start(&android, 4);
    let pdf = text_pdf();
    answer(&android, &layouts, 4, &pdf);
    answer(&android, &layouts, 4, &pdf);
    assert_eq!(wait_for_result(&android), (4, PrintOutcome::Printed));
    assert_eq!(
        dialog.opened.load(Ordering::SeqCst),
        1,
        "one dialog for the job"
    );
    // The app laid out for the dialog's paper: the preview first, then the printed pages.
    let asked = android.print_layouts.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|(job, _, layout)| *job == 4
        && (layout.media_width_mils, layout.media_height_mils) == (8268, 11693)));
    assert!(asked[0].2.preview && !asked[1].2.preview);
    assert_eq!(asked[1].2.pages, vec![PageRange::new(0, 0)]);
    // The text reached the printer as glyphs or outlines, and no page became a bitmap.
    let printed = dialog.printed.lock().unwrap();
    let drawn = &printed[0];
    assert!(
        drawn.glyph_runs.load(Ordering::Relaxed) + drawn.geometry.load(Ordering::Relaxed) > 0,
        "the page's text reached the printer: {drawn:?}"
    );
    assert_eq!(
        drawn.bitmaps.load(Ordering::Relaxed) + drawn.effects.load(Ordering::Relaxed),
        0,
        "no bitmap: {drawn:?}"
    );
    drop(printed);
    stop.stop();
    serving.join().unwrap();
}

#[test]
fn fr26_canceling_the_dialog_cancels_the_job_in_android() {
    let (dialog, layouts) = FakeDialog::new(PrintOutcome::Canceled, false);
    let (android, stop, serving, _service) = printing(dialog);
    start(&android, 2);
    let pdf = text_pdf();
    answer(&android, &layouts, 2, &pdf);
    answer(&android, &layouts, 2, &pdf);
    assert_eq!(wait_for_result(&android), (2, PrintOutcome::Canceled));
    stop.stop();
    serving.join().unwrap();
}

#[test]
fn fr26_a_layout_the_app_cannot_make_fails_the_job_with_its_reason() {
    let (dialog, layouts) = FakeDialog::new(PrintOutcome::Printed, false);
    let (android, stop, serving, _service) = printing(dialog);
    start(&android, 3);
    let layout_id = layouts.recv_timeout(WAIT).unwrap();
    android.print(PrintEvent::LayoutFailed {
        job_id: 3,
        layout_id,
        why: "the app has nothing to print".into(),
    });
    assert_eq!(
        wait_for_result(&android),
        (
            3,
            PrintOutcome::Failed("the app has nothing to print".into())
        )
    );
    stop.stop();
    serving.join().unwrap();
}

#[test]
fn fr26_a_job_withdrawn_in_android_closes_its_dialog_without_an_answer() {
    let (dialog, layouts, ended) = FakeDialog::watched(PrintOutcome::Printed, true);
    let (android, stop, serving, _service) = printing(dialog);
    start(&android, 6);
    layouts.recv_timeout(WAIT).expect("the dialog is open");
    android.print(PrintEvent::Withdrawn { job_id: 6 });
    // The dialog closes; a withdrawn job's outcome is not wanted.
    assert_eq!(ended.recv_timeout(WAIT), Ok(PrintOutcome::Canceled));
    stop.stop();
    serving.join().unwrap();
    assert!(android.print_results.lock().unwrap().is_empty());
}

/// Panics, as a broken printer driver might take the printing code down.
struct Panicking;

impl Printer for Panicking {
    fn print(&self, _: Arc<PrintJobLink>) -> PrintOutcome {
        panic!("a broken driver");
    }
}

#[test]
fn nfr5_a_printer_that_fails_badly_fails_the_job_and_nothing_else() {
    let (listener, connector) = local::pair();
    let androids = Arc::new(FakeAndroids::default());
    let _service = RunningService::start(Box::new(listener), androids.clone());
    let stop = Stop::new();
    let serving = {
        let stop = stop.clone();
        thread::spawn(move || serve(Box::new(connector), Arc::new(Panicking), stop, None))
    };
    let deadline = Instant::now() + WAIT;
    let android = loop {
        if let Some(android) = androids.androids.lock().unwrap().values().next().cloned() {
            break android;
        }
        assert!(
            Instant::now() < deadline,
            "the print jobs were never watched"
        );
        thread::sleep(Duration::from_millis(10));
    };
    start(&android, 1);
    assert!(matches!(
        wait_for_result(&android),
        (1, PrintOutcome::Failed(_))
    ));
    // The watch goes on: the next job reaches the printer too.
    android.print_results.lock().unwrap().clear();
    start(&android, 2);
    assert!(matches!(
        wait_for_result(&android),
        (2, PrintOutcome::Failed(_))
    ));
    stop.stop();
    serving.join().unwrap();
}
