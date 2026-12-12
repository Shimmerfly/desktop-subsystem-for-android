//! Printing from the apps in the user's Android as a Windows app prints.
//!
//! The window manager watches the print jobs of the user's Android over the local API
//! ([`serve`]). When an app starts printing, Windows' print dialog opens at once
//! ([`WindowsPrinter`]): the user picks the printer, copies, pages, paper and orientation there
//! and sees the preview. Nothing of Android's own print screen shows. Each time the dialog
//! paginates (it opened, or the user changed the paper, its orientation, colour or duplex), the
//! app lays its document out again for those settings, through the job's link
//! ([`PrintJobLink`]); the preview shows the app's PDF. When the user prints, the app writes the
//! pages the user picked for the printer, and the PDF goes to the printer as vector: each page is
//! recorded as Direct2D drawing commands by Windows' PDF renderer and handed to Direct2D's print
//! control, which writes them into the print job's XPS document as glyphs and paths. Text and
//! lines print at the printer's resolution, and no page becomes a bitmap.
//!
//! What became of the job goes back to Android: printed, canceled in the dialog, or failed with
//! the reason. A job Android withdraws (the app or the user ended it there, or Android stopped)
//! closes the dialog, or stops the print job. Nothing about a job ends the window manager.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_host_core::print::{Duplex, PageRange, PrintLayout, PrintOutcome};
use dsa_host_core::print_follower::{
    follow_print_jobs, PrintConnect, PrintFollowing, PrintJobLink, PrintLog, PrintRegions, PrintRun,
};
use dsa_transport::{Connector, Stop};

use crate::compositor::log::{note, CompositorLogger};

/// How the follower talks to the service.
static FOLLOWING: PrintFollowing = PrintFollowing {
    build: "dsa-wm print",
    answer: Duration::from_secs(5),
    thread_name: "dsa-wm-print",
};

/// Device-independent pixels in an inch, the unit of Windows' page sizes.
const DIPS_PER_INCH: f32 = 96.0;

/// Shows the print dialog for one job and prints it. The window manager's is Windows' print
/// dialog ([`WindowsPrinter`]); a test's is a fake.
pub trait Printer: Send + Sync {
    /// Shows the dialog for the job of `link`, asks for the app's document through it, prints,
    /// and says what became of the job. It closes when the job is withdrawn.
    fn print(&self, link: Arc<PrintJobLink>) -> PrintOutcome;
}

/// Shows the print dialog for the jobs of the user's Android until `stop`, reconnecting to the
/// service whenever the connection ends. Each dialog runs on a thread of its own. A document
/// that lies in the memory the VM shares for print documents is read in this process's view of
/// the service's section (`crate::print_section`), where the agent wrote it.
pub fn serve(
    connector: Box<dyn Connector>,
    printer: Arc<dyn Printer>,
    stop: Stop,
    logger: Option<Arc<CompositorLogger>>,
) {
    let run: PrintRun = Arc::new(move |link| printer.print(link));
    let log: PrintLog = Arc::new(move |line| note(logger.as_deref(), line));
    let connect: PrintConnect = Arc::new(Mutex::new(connector));
    follow_print_jobs(
        connect,
        &mut crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME),
        &FOLLOWING,
        &run,
        &stop,
        &log,
        print_regions(),
    );
}

/// This user's view of the section the service made for print documents, opened by its name.
/// Off Windows (where this crate is only checked) there is none, so every document comes in
/// pieces.
fn print_regions() -> PrintRegions {
    #[cfg(windows)]
    {
        PrintRegions::new(Arc::new(|| {
            let sid = crate::account::current_user_sid()
                .map_err(|e| format!("this user's SID is unknown ({e})"))?;
            let view =
                crate::picture_region::SectionView::open(&crate::print_section::section_name(&sid))
                    .map_err(|e| format!("the service made no memory for print documents ({e})"))?;
            Ok(view as Arc<dyn dsa_host_core::video_slots::SharedRegion>)
        }))
    }
    #[cfg(not(windows))]
    {
        PrintRegions::none()
    }
}

/// The layout the app is asked for when the dialog's page is `width` by `height`
/// device-independent pixels (96 to an inch), as the dialog's settings turn it, on a printer of
/// `dpi` dots per inch.
pub fn layout_for_page(
    width: f32,
    height: f32,
    dpi: u32,
    color: bool,
    duplex: Duplex,
    preview: bool,
    pages: Vec<PageRange>,
) -> PrintLayout {
    let mils = |dips: f32| ((dips.max(0.0) / DIPS_PER_INCH) * 1000.0).round() as u32;
    let (narrow, long) = (mils(width.min(height)), mils(width.max(height)));
    PrintLayout {
        media_width_mils: narrow,
        media_height_mils: long,
        landscape: width > height,
        color,
        duplex,
        dpi,
        preview,
        pages,
    }
}

/// The pages the user picked in the dialog, as its ranges of page numbers from 1, numbered from
/// 0; none for every page. Ranges that name no page are left out.
pub fn picked_pages(ranges: &[(i32, i32)]) -> Vec<PageRange> {
    ranges
        .iter()
        .filter_map(|&(first, last)| {
            let (first, last) = (first.min(last), first.max(last));
            (last >= 1).then(|| PageRange::new((first.max(1) - 1) as u32, (last - 1) as u32))
        })
        .take(dsa_host_core::print::MAX_RANGES)
        .collect()
}

/// Prints through Windows' print dialog, and the printer the user picks there.
#[cfg(windows)]
pub struct WindowsPrinter;

#[cfg(windows)]
impl Printer for WindowsPrinter {
    fn print(&self, link: Arc<PrintJobLink>) -> PrintOutcome {
        // The dialog, the PDF renderer and Direct2D are COM objects, which need COM on this
        // thread; the dialog's window needs its messages, which this thread pumps.
        let _com = crate::start_menu::ComApartment::enter();
        match dialog::run(link) {
            Ok(outcome) => outcome,
            Err(why) => PrintOutcome::Failed(why),
        }
    }
}

/// Windows' PDF renderer and Direct2D: a page of a PDF as drawing commands, for the printer,
/// or as a picture, for the preview.
#[cfg(windows)]
pub mod vector {
    use std::sync::atomic::{AtomicU64, Ordering};
    use windows::core::{IUnknown, Interface, Result};
    use windows::Data::Pdf::PdfDocument;
    use windows::Storage::Streams::IRandomAccessStream;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_COLOR_F, D2D_RECT_F,
        D2D_SIZE_F,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1CreateFactory, ID2D1Bitmap1, ID2D1CommandList, ID2D1Device, ID2D1DeviceContext,
        ID2D1Factory1, ID2D1Image, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET,
        D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
        D2D1_FACTORY_TYPE_MULTI_THREADED,
    };
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET,
        D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
    use windows::Win32::System::WinRT::Pdf::{
        IPdfRendererNative, PdfCreateRenderer, PDF_RENDER_PARAMS,
    };

    use dsa_host_core::print::PrintPdf;
    use windows::core::{implement, Ref, HRESULT};
    use windows::Win32::Foundation::{
        E_INVALIDARG, E_NOTIMPL, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION, S_FALSE, S_OK,
    };
    use windows::Win32::System::Com::{
        ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC,
        STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
    };
    use windows::Win32::System::WinRT::{CreateRandomAccessStreamOverStream, BSOS_DEFAULT};

    /// White, for the page under what the PDF draws.
    const WHITE: D2D_COLOR_F = D2D_COLOR_F {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    const CLEAR: D2D1_COLOR_F = D2D1_COLOR_F {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };

    /// Opens a PDF with Windows' PDF renderer, which reads it where it lies: in the memory the VM
    /// shares for print documents, where the agent wrote it, or in this process's memory when it
    /// came in pieces. No copy of it is made and no file is written. The stream holds the
    /// document, so it stays readable for as long as the renderer reads it.
    pub fn load_pdf(pdf: PrintPdf) -> Result<PdfDocument> {
        let stream: IStream = PdfStream {
            pdf,
            position: AtomicU64::new(0),
        }
        .into();
        // SAFETY: a stream made here; the call takes a reference of its own.
        let stream: IRandomAccessStream =
            unsafe { CreateRandomAccessStreamOverStream(&stream, BSOS_DEFAULT)? };
        PdfDocument::LoadFromStreamAsync(&stream)?.join()
    }

    /// A PDF as a stream the renderer reads, over the document's own bytes.
    #[implement(IStream)]
    struct PdfStream {
        pdf: PrintPdf,
        position: AtomicU64,
    }

    impl ISequentialStream_Impl for PdfStream_Impl {
        fn Read(&self, out: *mut core::ffi::c_void, wanted: u32, read: *mut u32) -> HRESULT {
            if out.is_null() {
                return STG_E_INVALIDFUNCTION;
            }
            let bytes: &[u8] = &self.pdf;
            let at = (self.position.load(Ordering::Acquire) as usize).min(bytes.len());
            let n = (wanted as usize).min(bytes.len() - at);
            // SAFETY: `out` holds `wanted` bytes, and `n` is at most that; the source is the
            // document's `n` bytes from `at`.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().add(at), out as *mut u8, n) };
            self.position.store((at + n) as u64, Ordering::Release);
            if !read.is_null() {
                // SAFETY: the caller's count to write.
                unsafe { *read = n as u32 };
            }
            if n < wanted as usize {
                S_FALSE
            } else {
                S_OK
            }
        }

        fn Write(&self, _data: *const core::ffi::c_void, _len: u32, _written: *mut u32) -> HRESULT {
            STG_E_ACCESSDENIED
        }
    }

    impl IStream_Impl for PdfStream_Impl {
        fn Seek(&self, moved: i64, origin: STREAM_SEEK, new_position: *mut u64) -> Result<()> {
            let base = if origin == STREAM_SEEK_SET {
                0i128
            } else if origin == STREAM_SEEK_CUR {
                i128::from(self.position.load(Ordering::Acquire))
            } else if origin == STREAM_SEEK_END {
                self.pdf.len() as i128
            } else {
                return Err(STG_E_INVALIDFUNCTION.into());
            };
            let target = base + i128::from(moved);
            if target < 0 {
                return Err(STG_E_INVALIDFUNCTION.into());
            }
            self.position.store(target as u64, Ordering::Release);
            if !new_position.is_null() {
                // SAFETY: the caller's position to write.
                unsafe { *new_position = target as u64 };
            }
            Ok(())
        }

        fn SetSize(&self, _size: u64) -> Result<()> {
            Err(STG_E_ACCESSDENIED.into())
        }

        fn CopyTo(
            &self,
            _to: Ref<'_, IStream>,
            _len: u64,
            _read: *mut u64,
            _written: *mut u64,
        ) -> Result<()> {
            Err(E_NOTIMPL.into())
        }

        fn Commit(&self, _flags: &STGC) -> Result<()> {
            Ok(())
        }

        fn Revert(&self) -> Result<()> {
            Ok(())
        }

        fn LockRegion(&self, _offset: u64, _len: u64, _kind: &LOCKTYPE) -> Result<()> {
            Err(STG_E_INVALIDFUNCTION.into())
        }

        fn UnlockRegion(&self, _offset: u64, _len: u64, _kind: u32) -> Result<()> {
            Err(STG_E_INVALIDFUNCTION.into())
        }

        fn Stat(&self, stat: *mut STATSTG, _flags: &STATFLAG) -> Result<()> {
            if stat.is_null() {
                return Err(E_INVALIDARG.into());
            }
            // SAFETY: the caller's STATSTG to fill; zeroed is a valid STATSTG with no name.
            unsafe {
                *stat = std::mem::zeroed();
                (*stat).r#type = STGTY_STREAM.0 as u32;
                (*stat).cbSize = self.pdf.len() as u64;
            }
            Ok(())
        }

        fn Clone(&self) -> Result<IStream> {
            Ok(PdfStream {
                pdf: self.pdf.clone(),
                position: AtomicU64::new(self.position.load(Ordering::Acquire)),
            }
            .into())
        }
    }

    /// A Direct3D device (the GPU, else WARP), Direct2D on it, and Windows' PDF renderer.
    pub struct Renderer {
        d3d: ID3D11Device,
        pub device: ID2D1Device,
        context: ID2D1DeviceContext,
        pdf: IPdfRendererNative,
    }

    impl Renderer {
        pub fn new() -> Result<Renderer> {
            let mut last = None;
            for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
                let mut d3d = None;
                // SAFETY: a plain device creation with out-pointers that outlive the call.
                let made = unsafe {
                    D3D11CreateDevice(
                        None,
                        driver,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut d3d),
                        None,
                        None,
                    )
                };
                match (made, d3d) {
                    (Ok(()), Some(d3d)) => return Renderer::on(d3d),
                    (Err(error), _) => last = Some(error),
                    (Ok(()), None) => {}
                }
            }
            Err(last.unwrap_or_else(windows::core::Error::empty))
        }

        fn on(d3d: ID3D11Device) -> Result<Renderer> {
            let dxgi: IDXGIDevice = d3d.cast()?;
            // SAFETY: COM calls on interfaces made here. The factory is multithreaded because
            // the print dialog calls the preview and the printing on threads of its own.
            unsafe {
                let factory: ID2D1Factory1 =
                    D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None)?;
                let device = factory.CreateDevice(&dxgi)?;
                let context = device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
                let pdf = PdfCreateRenderer(&dxgi)?;
                Ok(Renderer {
                    d3d,
                    device,
                    context,
                    pdf,
                })
            }
        }

        /// Records page `index` of `pdf` as Direct2D drawing commands at the page's own size,
        /// in device-independent pixels: its text as glyph runs, its lines and shapes as
        /// geometry, its images as images.
        pub fn record(
            &self,
            pdf: &PdfDocument,
            index: u32,
        ) -> Result<(ID2D1CommandList, D2D_SIZE_F)> {
            let page = pdf.GetPage(index)?;
            let size = page.Size()?;
            let page: IUnknown = page.cast()?;
            let params = PDF_RENDER_PARAMS {
                SourceRect: D2D_RECT_F::default(),
                DestinationWidth: 0,
                DestinationHeight: 0,
                BackgroundColor: WHITE,
                IgnoreHighContrast: true,
            };
            // SAFETY: COM calls on interfaces this renderer made; the target is set back to
            // none before the command list is used.
            unsafe {
                let list = self.context.CreateCommandList()?;
                self.context.SetTarget(&list);
                self.context.BeginDraw();
                let drawn = self
                    .pdf
                    .RenderPageToDeviceContext(&page, &self.context, Some(&params));
                let ended = self.context.EndDraw(None, None);
                self.context.SetTarget(None::<&ID2D1Image>);
                drawn?;
                ended?;
                list.Close()?;
                Ok((
                    list,
                    D2D_SIZE_F {
                        width: size.Width,
                        height: size.Height,
                    },
                ))
            }
        }

        /// Draws page `index` of `pdf` into a new picture of `width` by `height` pixels, for
        /// the preview.
        pub fn picture(
            &self,
            pdf: &PdfDocument,
            index: u32,
            width: u32,
            height: u32,
        ) -> Result<IDXGISurface> {
            let page = pdf.GetPage(index)?;
            let page: IUnknown = page.cast()?;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width.max(1),
                Height: height.max(1),
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let params = PDF_RENDER_PARAMS {
                SourceRect: D2D_RECT_F::default(),
                DestinationWidth: width.max(1),
                DestinationHeight: height.max(1),
                BackgroundColor: WHITE,
                IgnoreHighContrast: true,
            };
            // SAFETY: COM calls on interfaces this renderer made, with descriptions that
            // outlive them; the target is set back to none before the picture is used.
            unsafe {
                let mut texture: Option<ID3D11Texture2D> = None;
                self.d3d.CreateTexture2D(&desc, None, Some(&mut texture))?;
                let texture = texture.ok_or_else(windows::core::Error::empty)?;
                let surface: IDXGISurface = texture.cast()?;
                let properties = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: super::DIPS_PER_INCH,
                    dpiY: super::DIPS_PER_INCH,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                    colorContext: std::mem::ManuallyDrop::new(None),
                };
                let bitmap: ID2D1Bitmap1 = self
                    .context
                    .CreateBitmapFromDxgiSurface(&surface, Some(&properties))?;
                self.context.SetTarget(&bitmap);
                self.context.BeginDraw();
                self.context.Clear(Some(&CLEAR));
                let drawn = self
                    .pdf
                    .RenderPageToDeviceContext(&page, &self.context, Some(&params));
                let ended = self.context.EndDraw(None, None);
                self.context.SetTarget(None::<&ID2D1Image>);
                drawn?;
                ended?;
                Ok(surface)
            }
        }
    }
}

/// Windows' print dialog, its preview and its print job.
#[cfg(windows)]
mod dialog {
    use std::sync::{Arc, Mutex};

    use dsa_host_core::print::{Duplex, PageRange, PrintDocument, PrintLayout, PrintOutcome};
    use dsa_host_core::print_follower::{LinkError, PrintJobLink};
    use windows::core::{implement, IInspectable, Interface, Ref, Result, GUID, HSTRING};
    use windows::Data::Pdf::PdfDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::Graphics::Printing::{
        IPrintDocumentSource, IPrintDocumentSource_Impl, PrintColorMode, PrintDuplex, PrintManager,
        PrintTask, PrintTaskCompletedEventArgs, PrintTaskCompletion, PrintTaskOptions,
        PrintTaskRequestedEventArgs, PrintTaskSourceRequestedHandler, StandardPrintTaskOptions,
    };
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::Graphics::Direct2D::{
        D2D1_COLOR_SPACE_SRGB, D2D1_PRINT_CONTROL_PROPERTIES, D2D1_PRINT_FONT_SUBSET_MODE_DEFAULT,
    };
    use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory};
    use windows::Win32::Graphics::Printing::{FinalPageCount, IPrintPreviewDxgiPackageTarget};
    use windows::Win32::Storage::Xps::Printing::IPrintDocumentPackageTarget;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoTaskMemFree, IStream, CLSCTX_INPROC_SERVER,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::System::WinRT::Printing::{
        IPrintDocumentPageSource, IPrintDocumentPageSource_Impl, IPrintManagerInterop,
        IPrintPreviewPageCollection, IPrintPreviewPageCollection_Impl,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, GetSystemMetrics,
        PostThreadMessageW, SetForegroundWindow, ShowWindow, TranslateMessage, MSG, SM_CXSCREEN,
        SM_CYSCREEN, SW_SHOWNA, WM_APP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    use windows_core::IUnknownImpl;
    use windows_future::{AsyncOperationCompletedHandler, AsyncStatus, IAsyncOperation};

    use super::vector::{load_pdf, Renderer};
    use super::{layout_for_page, picked_pages};

    /// The job was withdrawn in Android.
    const WM_WITHDRAWN: u32 = WM_APP + 1;
    /// The print task ended; the message's value is its completion.
    const WM_TASK_ENDED: u32 = WM_APP + 2;
    /// The dialog closed; the value is 1 when the user went on to print, else 0.
    const WM_DIALOG_CLOSED: u32 = WM_APP + 3;

    /// The page number the preview asks for when it lets the app choose the page.
    const JOB_PAGE_APPLICATION_DEFINED: u32 = u32::MAX;

    /// A value that may cross to the threads the print system calls back on: the COM objects
    /// here are this module's own, which keep their state behind a lock, or the system's
    /// free-threaded print objects.
    struct Shared<T>(T);
    // SAFETY: see above; nothing in them is tied to the thread that made them.
    unsafe impl<T> Send for Shared<T> {}
    // SAFETY: as above.
    unsafe impl<T> Sync for Shared<T> {}

    impl<T> Shared<T> {
        /// The value; a closure that uses it takes the whole [`Shared`], which may cross.
        fn get(&self) -> &T {
            &self.0
        }
    }

    /// An invisible window in the middle of the screen, above the others, that owns the print
    /// dialog, so the dialog comes up in front of the app's window.
    struct Owner(HWND);

    impl Owner {
        fn new() -> Result<Owner> {
            // SAFETY: plain calls with strings that outlive them.
            unsafe {
                let x = GetSystemMetrics(SM_CXSCREEN) / 2;
                let y = GetSystemMetrics(SM_CYSCREEN) / 3;
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                    windows::core::w!("STATIC"),
                    windows::core::w!("Print"),
                    WS_POPUP,
                    x,
                    y,
                    1,
                    1,
                    None,
                    None,
                    None,
                    None,
                )?;
                let _ = ShowWindow(hwnd, SW_SHOWNA);
                let _ = SetForegroundWindow(hwnd);
                Ok(Owner(hwnd))
            }
        }
    }

    impl Drop for Owner {
        fn drop(&mut self) {
            // SAFETY: the window this value made, on this thread.
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    /// What the source keeps between the dialog's calls.
    #[derive(Default)]
    struct State {
        renderer: Option<Renderer>,
        preview: Option<IPrintPreviewDxgiPackageTarget>,
        /// The layout the preview's document was made for, and the document.
        shown: Option<(PrintLayout, Arc<PrintDocument>, PdfDocument)>,
    }

    /// The document the print dialog previews and prints: the app's own, laid out for the
    /// dialog's settings each time it paginates.
    #[implement(
        IPrintDocumentSource,
        IPrintDocumentPageSource,
        IPrintPreviewPageCollection
    )]
    struct Source {
        link: Arc<PrintJobLink>,
        imaging: IWICImagingFactory,
        state: Mutex<State>,
        /// Why the job cannot print, when the app or the printer failed it.
        failure: Arc<Mutex<Option<String>>>,
        /// The print job being written, so a withdrawal cancels it.
        printing: Printing,
    }

    /// The print job being written, shared with the dialog's thread.
    type Printing = Arc<Mutex<Option<Shared<IPrintDocumentPackageTarget>>>>;

    impl Source {
        fn state(&self) -> std::sync::MutexGuard<'_, State> {
            self.state.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn fail(&self, why: String) {
            *self.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
        }

        /// The renderer, made the first time it is needed.
        fn renderer<'a>(&self, state: &'a mut State) -> Result<&'a Renderer> {
            if state.renderer.is_none() {
                state.renderer = Some(Renderer::new()?);
            }
            state
                .renderer
                .as_ref()
                .ok_or_else(windows::core::Error::empty)
        }
    }

    /// The layout the dialog's settings ask the app for.
    fn layout_of(
        options: &PrintTaskOptions,
        preview: bool,
        pages: Vec<PageRange>,
    ) -> Result<PrintLayout> {
        let page = options.GetPageDescription(1)?;
        let color = !matches!(
            options.ColorMode()?,
            PrintColorMode::Grayscale | PrintColorMode::Monochrome
        );
        let duplex = match options.Duplex()? {
            PrintDuplex::TwoSidedLongEdge => Duplex::LongEdge,
            PrintDuplex::TwoSidedShortEdge => Duplex::ShortEdge,
            _ => Duplex::None,
        };
        Ok(layout_for_page(
            page.PageSize.Width,
            page.PageSize.Height,
            page.DpiX.max(page.DpiY),
            color,
            duplex,
            preview,
            pages,
        ))
    }

    /// The pages the user picked in the dialog; none for every page.
    fn picked(options: &PrintTaskOptions) -> Vec<PageRange> {
        let Ok(ranges) = options.CustomPageRanges() else {
            return Vec::new();
        };
        let count = ranges.Size().unwrap_or(0);
        let ranges: Vec<(i32, i32)> = (0..count)
            .filter_map(|i| ranges.GetAt(i).ok())
            .filter_map(|range| Some((range.FirstPageNumber().ok()?, range.LastPageNumber().ok()?)))
            .collect();
        picked_pages(&ranges)
    }

    impl IPrintDocumentSource_Impl for Source_Impl {}

    impl IPrintDocumentPageSource_Impl for Source_Impl {
        fn GetPreviewPageCollection(
            &self,
            target: Ref<IPrintDocumentPackageTarget>,
        ) -> Result<IPrintPreviewPageCollection> {
            let target = target.ok()?;
            // The preview's target is the one of the target's types that is a DXGI preview.
            let mut count = 0u32;
            let mut types: *mut GUID = std::ptr::null_mut();
            // SAFETY: the system fills the count and an array it allocated, freed below.
            let preview = unsafe {
                target.GetPackageTargetTypes(&mut count, &mut types)?;
                let found = (0..count as usize).find_map(|i| {
                    target
                        .GetPackageTarget::<IPrintPreviewDxgiPackageTarget>(types.add(i))
                        .ok()
                });
                CoTaskMemFree(Some(types as *const _));
                found
            };
            self.state().preview = preview;
            Ok(self.to_interface())
        }

        fn MakeDocument(
            &self,
            options: Ref<IInspectable>,
            target: Ref<IPrintDocumentPackageTarget>,
        ) -> Result<()> {
            let target = target.ok()?;
            let options: PrintTaskOptions = options.ok()?.cast()?;
            let wanted = picked(&options);
            let layout = layout_of(&options, false, wanted.clone())?;
            *self.printing.lock().unwrap_or_else(|e| e.into_inner()) = Some(Shared(target.clone()));
            // The app writes the pages the user picked, laid out for the printer.
            let document = match self.link.lay_out_and_wait(&layout) {
                Ok(document) => document,
                Err(error) => {
                    if let LinkError::Failed(why) = error {
                        self.fail(why);
                    }
                    // SAFETY: cancels the job this call was given.
                    unsafe {
                        let _ = target.Cancel();
                    }
                    return Ok(());
                }
            };
            let result = (|| -> std::result::Result<(), String> {
                let pdf = load_pdf(document.pdf.clone())
                    .map_err(|e| format!("reading the app's PDF: {e}"))?;
                let count = pdf
                    .PageCount()
                    .map_err(|e| format!("reading the app's PDF: {e}"))?;
                let pages = document.pdf_pages(&wanted, count);
                if pages.is_empty() {
                    return Err("the app's document has none of the pages picked".into());
                }
                let mut state = self.state();
                let renderer = self
                    .renderer(&mut state)
                    .map_err(|e| format!("Direct2D: {e}"))?;
                let properties = D2D1_PRINT_CONTROL_PROPERTIES {
                    fontSubset: D2D1_PRINT_FONT_SUBSET_MODE_DEFAULT,
                    // Only what XPS cannot hold as vector (some effects) is rasterised, here.
                    rasterDPI: 300.0,
                    colorSpace: D2D1_COLOR_SPACE_SRGB,
                };
                // SAFETY: COM calls on interfaces made here and the target the system gave.
                unsafe {
                    let control = renderer
                        .device
                        .CreatePrintControl(&self.imaging, target, Some(&properties))
                        .map_err(|e| format!("the print job could not start: {e}"))?;
                    for page in pages {
                        if self.link.is_withdrawn() {
                            let _ = target.Cancel();
                            return Ok(());
                        }
                        let (commands, size) = renderer
                            .record(&pdf, page)
                            .map_err(|e| format!("page {}: {e}", page + 1))?;
                        control
                            .AddPage(&commands, size, None::<&IStream>, None, None)
                            .map_err(|e| {
                                format!("the printer did not take page {}: {e}", page + 1)
                            })?;
                    }
                    control
                        .Close()
                        .map_err(|e| format!("the printer did not finish the document: {e}"))?;
                }
                Ok(())
            })();
            if let Err(why) = result {
                self.fail(why);
                // SAFETY: cancels the job this call was given.
                unsafe {
                    let _ = target.Cancel();
                }
            }
            *self.printing.lock().unwrap_or_else(|e| e.into_inner()) = None;
            Ok(())
        }
    }

    impl IPrintPreviewPageCollection_Impl for Source_Impl {
        fn Paginate(&self, _current: u32, options: Ref<IInspectable>) -> Result<()> {
            let options: PrintTaskOptions = options.ok()?.cast()?;
            let layout = layout_of(&options, true, Vec::new())?;
            let same = self
                .state()
                .shown
                .as_ref()
                .is_some_and(|(shown, _, _)| *shown == layout);
            if !same {
                // The app lays its document out again for the dialog's new settings.
                match self.link.lay_out_and_wait(&layout) {
                    Ok(document) => {
                        let pdf = load_pdf(document.pdf.clone())?;
                        self.state().shown = Some((layout, document, pdf));
                    }
                    Err(LinkError::Failed(why)) => {
                        self.fail(why);
                        self.state().shown = None;
                    }
                    // A newer pagination, or the job is gone.
                    Err(_) => return Ok(()),
                }
            }
            let state = self.state();
            let Some(preview) = state.preview.clone() else {
                return Ok(());
            };
            let pages = match &state.shown {
                Some((_, _, pdf)) => pdf.PageCount()?,
                None => 0,
            };
            drop(state);
            // SAFETY: COM calls on the preview target the system gave.
            unsafe {
                preview.SetJobPageCount(FinalPageCount, pages)?;
                preview.InvalidatePreview()
            }
        }

        fn MakePage(&self, page: u32, width: f32, height: f32) -> Result<()> {
            let page = if page == JOB_PAGE_APPLICATION_DEFINED {
                1
            } else {
                page
            };
            let mut state = self.state();
            let Some(preview) = state.preview.clone() else {
                return Ok(());
            };
            let Some((_, _, pdf)) = state.shown.clone() else {
                return Ok(());
            };
            if page == 0 || page > pdf.PageCount()? {
                return Ok(());
            }
            let renderer = self.renderer(&mut state)?;
            let surface = renderer.picture(
                &pdf,
                page - 1,
                width.ceil().max(1.0) as u32,
                height.ceil().max(1.0) as u32,
            )?;
            drop(state);
            // SAFETY: COM calls on the preview target the system gave, with a surface made here.
            unsafe { preview.DrawPage(page, &surface, super::DIPS_PER_INCH, super::DIPS_PER_INCH) }
        }
    }

    /// Posts `message` to the dialog's thread.
    fn post(thread: u32, message: u32, value: usize) {
        // SAFETY: a plain post to a thread id; a thread that has ended drops it.
        unsafe {
            let _ = PostThreadMessageW(thread, message, WPARAM(value), LPARAM(0));
        }
    }

    /// Shows the dialog for the job of `link`, and pumps this thread's messages until the job
    /// is over.
    pub(super) fn run(link: Arc<PrintJobLink>) -> std::result::Result<PrintOutcome, String> {
        if link.is_withdrawn() {
            return Ok(PrintOutcome::Canceled);
        }
        let opening = |e: windows::core::Error| format!("the print dialog did not open: {e}");
        // SAFETY: COM is entered on this thread.
        let imaging: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("the imaging component is missing: {e}"))?;
        let failure = Arc::new(Mutex::new(None));
        let printing: Printing = Arc::new(Mutex::new(None));
        let source: IPrintDocumentSource = Source {
            link: Arc::clone(&link),
            imaging,
            state: Mutex::new(State::default()),
            failure: Arc::clone(&failure),
            printing: Arc::clone(&printing),
        }
        .into();
        let owner = Owner::new().map_err(opening)?;
        // SAFETY: a plain call.
        let thread = unsafe { GetCurrentThreadId() };
        link.on_withdrawn(move || post(thread, WM_WITHDRAWN, 0));

        let interop =
            windows::core::factory::<PrintManager, IPrintManagerInterop>().map_err(opening)?;
        // SAFETY: the owner window lives on this thread for as long as the dialog.
        let manager: PrintManager = unsafe { interop.GetForWindow(owner.0) }.map_err(opening)?;
        let title = HSTRING::from(link.request().title());
        let task_slot: Arc<Mutex<Option<Shared<PrintTask>>>> = Arc::new(Mutex::new(None));
        let requested = {
            let source = Shared(source.clone());
            let task_slot = Arc::clone(&task_slot);
            TypedEventHandler::<PrintManager, PrintTaskRequestedEventArgs>::new(move |_, args| {
                let Some(args) = args.as_ref() else {
                    return Ok(());
                };
                let source = Shared(source.get().clone());
                let task = args.Request()?.CreatePrintTask(
                    &title,
                    &PrintTaskSourceRequestedHandler::new(move |args| {
                        if let Some(args) = args.as_ref() {
                            args.SetSource(source.get())?;
                        }
                        Ok(())
                    }),
                )?;
                let options = task.Options()?;
                let shown = options.DisplayedOptions()?;
                shown.Clear()?;
                for option in [
                    StandardPrintTaskOptions::Copies()?,
                    StandardPrintTaskOptions::CustomPageRanges()?,
                    StandardPrintTaskOptions::MediaSize()?,
                    StandardPrintTaskOptions::Orientation()?,
                    StandardPrintTaskOptions::ColorMode()?,
                    StandardPrintTaskOptions::Duplex()?,
                    StandardPrintTaskOptions::Collation()?,
                ] {
                    shown.Append(&option)?;
                }
                let ranges = options.PageRangeOptions()?;
                ranges.SetAllowAllPages(true)?;
                ranges.SetAllowCustomSetOfPages(true)?;
                task.Completed(
                    &TypedEventHandler::<PrintTask, PrintTaskCompletedEventArgs>::new(
                        move |_, args| {
                            let completion = match args.as_ref() {
                                Some(args) => args.Completion()?,
                                None => PrintTaskCompletion::Abandoned,
                            };
                            post(thread, WM_TASK_ENDED, completion.0 as usize);
                            Ok(())
                        },
                    ),
                )?;
                *task_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Shared(task));
                Ok(())
            })
        };
        let token = manager.PrintTaskRequested(&requested).map_err(opening)?;
        // SAFETY: the owner window lives on this thread for as long as the dialog.
        let shown: std::result::Result<IAsyncOperation<bool>, _> =
            unsafe { interop.ShowPrintUIForWindowAsync(owner.0) };
        let shown = match shown {
            Ok(shown) => shown,
            Err(e) => {
                let _ = manager.RemovePrintTaskRequested(token);
                return Err(opening(e));
            }
        };
        let _ = shown.SetCompleted(&AsyncOperationCompletedHandler::new(
            move |operation: Ref<IAsyncOperation<bool>>, status| {
                let printing = status == AsyncStatus::Completed
                    && operation.as_ref().and_then(|o| o.GetResults().ok()) == Some(true);
                post(thread, WM_DIALOG_CLOSED, usize::from(printing));
                Ok(())
            },
        ));

        let outcome = pump(&shown, &task_slot, &printing, &failure);
        let _ = manager.RemovePrintTaskRequested(token);
        drop(owner);
        Ok(outcome)
    }

    /// Pumps the thread's messages until the job is over, and says what became of it.
    fn pump(
        shown: &IAsyncOperation<bool>,
        task: &Mutex<Option<Shared<PrintTask>>>,
        printing: &Mutex<Option<Shared<IPrintDocumentPackageTarget>>>,
        failure: &Mutex<Option<String>>,
    ) -> PrintOutcome {
        let failed = || {
            PrintOutcome::Failed(
                failure
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .unwrap_or_else(|| "the printer could not take the document".into()),
            )
        };
        let mut message = MSG::default();
        loop {
            // SAFETY: a plain message loop on this thread.
            let got = unsafe { GetMessageW(&mut message, None, 0, 0) };
            if got.0 <= 0 {
                return PrintOutcome::Canceled;
            }
            match message.message {
                WM_WITHDRAWN => {
                    // Android ended the job: the dialog closes, and a job being written stops.
                    let _ = shown.Cancel();
                    let writing = printing.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(writing) = writing {
                        // SAFETY: cancels the job the system gave the source.
                        unsafe {
                            let _ = writing.0.Cancel();
                        }
                    }
                    return PrintOutcome::Canceled;
                }
                WM_TASK_ENDED => {
                    return match PrintTaskCompletion(message.wParam.0 as i32) {
                        PrintTaskCompletion::Submitted => PrintOutcome::Printed,
                        PrintTaskCompletion::Canceled => PrintOutcome::Canceled,
                        PrintTaskCompletion::Failed => failed(),
                        _ => PrintOutcome::Failed("printing was abandoned".into()),
                    };
                }
                WM_DIALOG_CLOSED => {
                    // The user went on to print: the print task says how it ended. Else the
                    // dialog was closed without printing.
                    let has_task = task.lock().unwrap_or_else(|e| e.into_inner()).is_some();
                    if message.wParam.0 == 0 || !has_task {
                        return PrintOutcome::Canceled;
                    }
                }
                _ => {
                    // SAFETY: the message this loop just took.
                    unsafe {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr26_the_dialogs_paper_reaches_the_app_upright_with_its_orientation() {
        // A4 in landscape, as the dialog describes the page: 297 by 210 mm.
        let layout = layout_for_page(1122.52, 793.7, 600, true, Duplex::LongEdge, true, vec![]);
        assert_eq!(layout.media_width_mils, 8268);
        assert_eq!(layout.media_height_mils, 11693);
        assert!(layout.landscape);
        assert_eq!(layout.dpi, 600);
        assert_eq!(layout.duplex, Duplex::LongEdge);
        assert!(layout.preview);
        // US Letter upright.
        let letter = layout_for_page(816.0, 1056.0, 300, false, Duplex::None, false, vec![]);
        assert_eq!(
            (letter.media_width_mils, letter.media_height_mils),
            (8500, 11000)
        );
        assert!(!letter.landscape && !letter.color && !letter.preview);
    }

    #[test]
    fn fr26_the_pages_picked_in_the_dialog_are_numbered_from_zero_for_the_app() {
        assert_eq!(picked_pages(&[]), vec![]);
        assert_eq!(
            picked_pages(&[(1, 2), (5, 5), (9, 7)]),
            vec![
                PageRange::new(0, 1),
                PageRange::new(4, 4),
                PageRange::new(6, 8)
            ]
        );
        assert_eq!(picked_pages(&[(0, 0), (-3, 2)]), vec![PageRange::new(0, 1)]);
    }
}
