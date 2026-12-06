//! Integration adapter point for the native gfxstream host renderer backend.
//!
//! The gfxstream host renderer (`gfxstream_backend.dll`) remotes guest Vulkan and
//! OpenGL ES calls onto the host Vulkan driver. This adapter implements [`GraphicsRenderer`]
//! and serves as the integration point between accepted Hyper-V socket streams and the native
//! graphics backend. It is loaded only in the renderer process, `dsa-gfx.exe` (see
//! `crate::renderer`), so a crash in it leaves the window manager and the app windows running.
//!
//! It also hands each display's frames to a [`DisplaySink`]: the renderer asks the sink for
//! a Direct3D 11 texture to copy a display's newest frame into, copies it on the GPU, and
//! tells the sink when it is there.
//!
//! Before the renderer starts, the adapter asks it for the GPU to run on (see
//! [`crate::render_gpu`]), and afterwards reports which GPU it runs on.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dsa_host_core::compositor::{GraphicsRenderer, GraphicsStreamKind};
use dsa_host_core::memory::RendererMemory;
use dsa_host_core::renderer::{
    device_resets, Allocations, GuestDevice, RendererOwners, RendererProcessMemory,
};
use dsa_protocol::renderer::types::DeviceState;
use dsa_transport::{Closer, Connection, FrameSender};

use crate::render_gpu::{GpuRequest, Luid, RendererGpu};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

#[link(name = "kernel32")]
extern "system" {
    fn FreeLibrary(hLibModule: HMODULE) -> i32;
}

/// Default filename of the native gfxstream host renderer DLL.
pub const GFXSTREAM_BACKEND_DLL: &str = "gfxstream_backend.dll";

/// Function pointer type for reading from a stream callback.
pub type StreamReadFn =
    unsafe extern "C" fn(user_data: *mut c_void, buf: *mut c_void, count: usize) -> c_int;

/// Function pointer type for writing to a stream callback.
pub type StreamWriteFn =
    unsafe extern "C" fn(user_data: *mut c_void, buf: *const c_void, count: usize) -> c_int;

/// What the renderer reports about its GPU, as `dsa_gfx_gpu_info` lays it out.
#[repr(C)]
struct GpuInfo {
    name: [u8; 256],
    device_type: u32,
    luid: [u8; 8],
    luid_valid: i32,
    preference_matched: i32,
}

/// The backend's rules for choosing a GPU (`DSA_GFX_GPU_*`).
const GPU_LUID: u32 = 1;
const GPU_INTEGRATED: u32 = 2;
const GPU_DISCRETE: u32 = 3;
const GPU_NAME: u32 = 4;

type SelectGpuFn = unsafe extern "C" fn(u32, *const u8, *const c_char) -> c_int;
type GetGpuInfoFn = unsafe extern "C" fn(*mut GpuInfo) -> c_int;

/// What the renderer counts of its memory, as `dsa_gfx_memory_stats` lays it out.
#[repr(C)]
#[derive(Default)]
struct MemoryStats {
    device_local_bytes: u64,
    host_visible_bytes: u64,
    imported_bytes: u64,
    largest_bytes: u64,
    device_local_count: u32,
    host_visible_count: u32,
    imported_count: u32,
    guest_processes: i32,
}

type GetMemoryStatsFn = unsafe extern "C" fn(*mut MemoryStats) -> c_int;

/// The renderer's allocations by owner, as `dsa_gfx_memory_owners` lays it out: by kind
/// (GPU-only, CPU-mapped, imported), on its own device and on the guests' devices.
#[repr(C)]
#[derive(Default)]
struct MemoryOwners {
    renderer_bytes: [u64; 3],
    guest_bytes: [u64; 3],
    largest_guest_device_bytes: [u64; 4],
    renderer_count: [u32; 3],
    guest_count: [u32; 3],
    guest_devices: u32,
    /// Keeps the layout of the backend's struct; never read.
    _reserved: u32,
}

type GetMemoryOwnersFn = unsafe extern "C" fn(*mut MemoryOwners) -> c_int;

/// One guest device's allocations, as `dsa_gfx_guest_device` lays it out.
#[repr(C)]
#[derive(Clone, Copy)]
struct GuestDeviceRaw {
    bytes: [u64; 3],
    color_buffer_import_bytes: u64,
    grant_bytes: u64,
    /// The renderer's number for the guest process; the name says more.
    _process: u64,
    count: [u32; 3],
    color_buffer_imports: u32,
    grants: u32,
    pid: u32,
    name: [u8; 56],
}

impl Default for GuestDeviceRaw {
    fn default() -> Self {
        GuestDeviceRaw {
            bytes: [0; 3],
            color_buffer_import_bytes: 0,
            grant_bytes: 0,
            _process: 0,
            count: [0; 3],
            color_buffer_imports: 0,
            grants: 0,
            pid: 0,
            name: [0; 56],
        }
    }
}

type GetGuestDevicesFn = unsafe extern "C" fn(*mut GuestDeviceRaw, u32, *mut u32) -> c_int;
type DescribeColorBuffersFn = unsafe extern "C" fn(*mut c_char, usize) -> usize;
/// `dsa_gfx_give_back_spare`.
type GiveBackSpareFn = unsafe extern "C" fn(*mut u64, *mut u64) -> c_int;

/// The text one of the backend's `dsa_gfx_describe_*` calls writes, or `None` when the
/// renderer is not running.
fn describe_text(describe: DescribeColorBuffersFn) -> Option<String> {
    // SAFETY: a null buffer of no bytes only asks for the size.
    let mut needed = unsafe { describe(std::ptr::null_mut(), 0) };
    // What it lists may grow between the two calls: room for a few more lines.
    for _ in 0..3 {
        if needed == 0 {
            return None;
        }
        let mut text = vec![0u8; needed + 4096];
        // SAFETY: `text` has the length the call is given.
        needed = unsafe { describe(text.as_mut_ptr().cast(), text.len()) };
        if needed <= text.len() {
            text.truncate(needed.saturating_sub(1));
            return Some(String::from_utf8_lossy(&text).into_owned());
        }
    }
    None
}

/// The renderer's list of ColorBuffers, followed by each allocation on the guests' devices
/// and why it is not shared, when the backend lists them: the memory snapshot takes the one
/// file.
fn color_buffers_with_allocations(colors: String, allocations: Option<String>) -> String {
    match allocations {
        Some(allocations) => {
            format!("{colors}\n# The guest devices' Vulkan allocations.\n{allocations}")
        }
        None => colors,
    }
}

fn guest_device(raw: &GuestDeviceRaw) -> GuestDevice {
    let end = raw
        .name
        .iter()
        .position(|b| *b == 0)
        .unwrap_or(raw.name.len());
    GuestDevice {
        name: String::from_utf8_lossy(&raw.name[..end]).into_owned(),
        pid: raw.pid,
        kb: raw.bytes.iter().sum::<u64>() / 1024,
        color_buffers: Allocations {
            kb: raw.color_buffer_import_bytes / 1024,
            count: raw.color_buffer_imports,
        },
        grants: Allocations {
            kb: raw.grant_bytes / 1024,
            count: raw.grants,
        },
    }
}

fn renderer_owners(owners: &MemoryOwners) -> RendererOwners {
    let kinds = |bytes: &[u64; 3], counts: &[u32; 3]| {
        std::array::from_fn(|kind| Allocations {
            kb: bytes[kind] / 1024,
            count: counts[kind],
        })
    };
    RendererOwners {
        renderer: kinds(&owners.renderer_bytes, &owners.renderer_count),
        guests: kinds(&owners.guest_bytes, &owners.guest_count),
        guest_devices: owners.guest_devices,
        largest_guest_devices_kb: owners
            .largest_guest_device_bytes
            .iter()
            .map(|bytes| bytes / 1024)
            .collect(),
        largest_guest_devices: Vec::new(),
    }
}

fn renderer_memory(stats: &MemoryStats) -> RendererMemory {
    RendererMemory {
        device_local_kb: stats.device_local_bytes / 1024,
        device_local_count: stats.device_local_count,
        host_visible_kb: stats.host_visible_bytes / 1024,
        host_visible_count: stats.host_visible_count,
        imported_kb: stats.imported_bytes / 1024,
        imported_count: stats.imported_count,
        largest_kb: stats.largest_bytes / 1024,
        guest_processes: stats.guest_processes,
    }
}

/// Function pointer type for framebuffer post notifications.
pub type PostCallbackFn = unsafe extern "C" fn(
    context: *mut c_void,
    display_id: u32,
    width: c_int,
    height: c_int,
    ydir: c_int,
    format: c_int,
    pixel_type: c_int,
    pixels: *mut u8,
);

/// Function pointer type for color buffer post notifications.
pub type ColorBufferPostFn = unsafe extern "C" fn(context: *mut c_void, color_buffer_id: u32);

/// Asks where to copy a display's new frame: returns a Direct3D 11 texture's shared NT
/// handle, or null to drop the frame.
pub type DisplayTargetFn = unsafe extern "C" fn(
    context: *mut c_void,
    display_id: u32,
    width: u32,
    height: u32,
) -> *mut c_void;

/// Says that a display's frame is in the texture [`DisplayTargetFn`] named, filling its
/// top-left `width` x `height` pixels.
pub type DisplayFrameFn =
    unsafe extern "C" fn(context: *mut c_void, display_id: u32, width: u32, height: u32);

/// Where each display's frames go.
///
/// Both calls come from the renderer's presentation thread, one display at a time: first
/// [`DisplaySink::target`] for a frame, then, once the frame has been copied,
/// [`DisplaySink::frame`].
pub trait DisplaySink: Send + Sync {
    /// The shared NT handle of a Direct3D 11 texture of exactly `width` x `height` pixels in
    /// `DXGI_FORMAT_R8G8B8A8_UNORM` to copy the display's new frame into, or `None` to drop
    /// the frame. The size is the guest's buffer's, which stays at the largest size the task
    /// can have while its window is resized. The handle must stay open until a later call
    /// for the same display returns something else.
    fn target(&self, display_id: u32, width: u32, height: u32) -> Option<isize>;

    /// The frame is in the texture, filling its top-left `content` pixels, and the GPU has
    /// finished copying it. The texture is not written again for this display until this
    /// returns.
    fn frame(&self, display_id: u32, content: (u32, u32));
}

/// What can hand display frames to a [`DisplaySink`].
pub trait DisplayPresenter: Send + Sync {
    /// Starts handing every display's frames to `sink`, or stops with `None`.
    fn present_displays(&self, sink: Option<Arc<dyn DisplaySink>>) -> Result<(), String>;

    /// The LUID of the GPU the frames are on, so the sink's textures are made on the same one.
    fn adapter_luid(&self) -> Option<[u8; 8]>;

    /// `display_id` lost its window: the renderer lets go of the texture it copies that
    /// display's frames into now, instead of keeping it until a frame that never comes.
    fn forget_display(&self, display_id: u32) {
        let _ = display_id;
    }

    /// A count that goes up the moment the renderer finds its Vulkan device lost (a GPU
    /// reset) and again once it has made it again; 0 when it cannot say. A change is a GPU
    /// reset.
    fn device_generation(&self) -> u64 {
        0
    }

    /// Calls `changed` each time [`device_generation`](Self::device_generation) changes, as
    /// the renderer says so, so the window manager looks then. A presenter that cannot say
    /// keeps the default, which calls nothing: its count is read at the window manager's
    /// looks, which its own device's removal and every event bring.
    fn on_device_change(&self, changed: Arc<dyn Fn() + Send + Sync>) {
        let _ = changed;
    }

    /// What the renderer's process holds in memory, with the renderer's own count; `None`
    /// when it cannot say.
    fn memory(&self) -> Option<RendererProcessMemory> {
        None
    }

    /// No task window is shown: the renderer gives back the memory it is not using, and says
    /// what it holds after.
    fn give_back(&self) -> Option<RendererProcessMemory> {
        self.memory()
    }
}

/// The sink registered with the native backend, kept alive while it is registered.
type SinkBox = Box<Arc<dyn DisplaySink>>;

unsafe extern "C" fn display_target_trampoline(
    context: *mut c_void,
    display_id: u32,
    width: u32,
    height: u32,
) -> *mut c_void {
    if context.is_null() {
        return std::ptr::null_mut();
    }
    let sink = &*(context as *const Arc<dyn DisplaySink>);
    // This is the renderer's presentation thread, which only this callback reaches.
    thread_local!(static RAISED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if !RAISED.with(|raised| raised.replace(true)) {
        crate::scheduling::raise_this_thread();
    }
    // A panic must not cross into the renderer; the frame is dropped instead.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sink.target(display_id, width, height)
    }))
    .ok()
    .flatten()
    .map_or(std::ptr::null_mut(), |handle| handle as *mut c_void)
}

unsafe extern "C" fn display_frame_trampoline(
    context: *mut c_void,
    display_id: u32,
    width: u32,
    height: u32,
) {
    if context.is_null() {
        return;
    }
    let sink = &*(context as *const Arc<dyn DisplaySink>);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sink.frame(display_id, (width, height))
    }));
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Abstract backend interface to support real native and fake testing backends.
pub trait GfxBackend: Send + Sync {
    /// Serves an accepted command stream (port 5566).
    ///
    /// # Safety
    /// `user_data` must remain valid for the duration of the call.
    unsafe fn serve_stream(
        &self,
        read_cb: StreamReadFn,
        write_cb: StreamWriteFn,
        user_data: *mut c_void,
    ) -> Result<(), String>;

    /// Serves a process pipe connection (port 5567).
    ///
    /// # Safety
    /// `user_data` must remain valid for the duration of the call.
    unsafe fn process_pipe(
        &self,
        read_cb: StreamReadFn,
        write_cb: StreamWriteFn,
        user_data: *mut c_void,
    ) -> Result<(), String>;

    /// Generates a unique process identifier and notifies the backend.
    fn on_process_create(&self) -> u64;

    /// Cleans up graphics objects for the given process identifier.
    fn on_process_destroy(&self, puid: u64);

    /// Registers the per-display presentation callbacks, or stops presenting with `None`.
    ///
    /// # Safety
    /// `context` must stay valid until the callbacks are replaced or removed.
    unsafe fn set_display_callbacks(
        &self,
        callbacks: Option<(DisplayTargetFn, DisplayFrameFn)>,
        context: *mut c_void,
    ) -> Result<(), String> {
        let _ = (callbacks, context);
        Err("this graphics backend does not present displays".into())
    }

    /// The LUID of the GPU the renderer runs on.
    fn adapter_luid(&self) -> Option<[u8; 8]> {
        None
    }

    /// The GPU the renderer runs on, and whether it is the one asked for.
    fn gpu(&self) -> Option<RendererGpu> {
        None
    }

    /// Lets go of the texture the renderer copies `display_id`'s frames into.
    fn forget_display(&self, display_id: u32) {
        let _ = display_id;
    }

    /// What the renderer holds in memory, as it counts it.
    fn memory(&self) -> Option<RendererMemory> {
        None
    }

    /// The same memory by whose device it is on. `None` from a backend that cannot say.
    fn memory_owners(&self) -> Option<RendererOwners> {
        None
    }

    /// Every live color buffer as tab-separated text, one moment's. `None` from a backend
    /// that cannot say.
    fn color_buffers(&self) -> Option<String> {
        None
    }

    /// What each guest process's Vulkan device cost the renderer beside its allocations, as
    /// tab-separated text (`dsa_host_core::renderer::parse_device_costs`). `None` from a backend
    /// that cannot say.
    fn device_costs(&self) -> Option<String> {
        None
    }

    /// Trims the renderer's command pool and gives back the free memory of every heap, and
    /// returns its private bytes before and after. `None` from a backend that cannot.
    fn give_back_spare(&self) -> Option<(u64, u64)> {
        None
    }

    /// Makes every Vulkan device of the renderer act lost, as a GPU reset leaves them, for a
    /// test. Returns whether the backend could.
    fn simulate_device_loss(&self) -> bool {
        false
    }

    /// How many times the renderer has made its own Vulkan device again after losing it.
    fn device_generation(&self) -> u64 {
        0
    }

    /// How many times the renderer found its own Vulkan device lost: it counts up the moment
    /// it does, before the device is made again.
    fn device_losses(&self) -> u64 {
        0
    }
}

/// The renderer's log callback: `dsa_gfx_log_fn`.
type LogFn = unsafe extern "C" fn(*mut c_void, c_char, *const c_char);

/// Writes one of the renderer's lines to the window manager's log. Runs on any renderer
/// thread, and must not unwind into the renderer.
unsafe extern "C" fn renderer_log_trampoline(
    _context: *mut c_void,
    severity: c_char,
    message: *const c_char,
) {
    if message.is_null() {
        return;
    }
    // The renderer passes a NUL-terminated line that lives for the call.
    let message = CStr::from_ptr(message).to_string_lossy();
    let _ = std::panic::catch_unwind(|| {
        super::log::renderer_log(severity as u8, &message);
    });
}

/// Native backend loaded from `gfxstream_backend.dll`.
pub struct NativeBackend {
    handle: HMODULE,
    #[allow(dead_code)]
    fn_init: unsafe extern "C" fn(u32, u32) -> c_int,
    fn_teardown: unsafe extern "C" fn(),
    fn_serve_stream: unsafe extern "C" fn(StreamReadFn, StreamWriteFn, *mut c_void) -> c_int,
    fn_process_pipe: unsafe extern "C" fn(StreamReadFn, StreamWriteFn, *mut c_void) -> c_int,
    fn_on_process_create: unsafe extern "C" fn() -> u64,
    fn_on_process_destroy: unsafe extern "C" fn(u64),
    /// Absent from a backend built before frames carried their content size: it still
    /// serves streams, and the windows stay empty.
    fn_set_display_callbacks: Option<
        unsafe extern "C" fn(Option<DisplayTargetFn>, Option<DisplayFrameFn>, *mut c_void) -> c_int,
    >,
    fn_get_adapter_luid: Option<unsafe extern "C" fn(*mut u8) -> c_int>,
    /// Absent from a backend built before the render GPU could be chosen.
    fn_get_gpu_info: Option<GetGpuInfoFn>,
    /// Absent from a backend built before a closed display's texture was let go at once: it
    /// keeps the texture until the next frame for the display, as before.
    fn_forget_display: Option<unsafe extern "C" fn(u32)>,
    /// Absent from a backend built before the renderer counted its memory.
    fn_get_memory_stats: Option<GetMemoryStatsFn>,
    /// Absent from a backend built before the renderer said whose its memory is.
    fn_get_memory_owners: Option<GetMemoryOwnersFn>,
    fn_get_guest_devices: Option<GetGuestDevicesFn>,
    fn_describe_color_buffers: Option<DescribeColorBuffersFn>,
    /// Absent from a backend built before it listed each guest allocation and why it was not
    /// shared: the color buffer list then comes alone.
    fn_describe_guest_allocations: Option<DescribeColorBuffersFn>,
    /// Absent from a backend built before it said what each guest device cost beside its
    /// allocations, and before it gave back its command pool and every heap on request.
    fn_describe_device_costs: Option<DescribeColorBuffersFn>,
    fn_give_back_spare: Option<GiveBackSpareFn>,
    /// Absent from a backend built before it survived a GPU reset.
    fn_simulate_device_loss: Option<unsafe extern "C" fn() -> c_int>,
    fn_device_generation: Option<unsafe extern "C" fn() -> u64>,
    /// Absent from a backend built before it made a lost device again on a thread of its own.
    fn_device_losses: Option<unsafe extern "C" fn() -> u64>,
    /// Absent from a backend built before it shared graphics memory with the guest: every
    /// host-visible byte then goes through the stream.
    fn_set_shared_graphics_memory: Option<SetSharedGraphicsMemoryFn>,
    /// The renderer's views of the graphics memory the VM shares, and the boot's id they were
    /// handed over with (see `crate::graphics_region`).
    shared_graphics: Mutex<SharedGraphics>,
}

/// `dsa_gfx_set_shared_graphics_memory3`: the grants table's and the release slots'
/// reservations, how many units of them are backed now, the window's reservation, the pieces
/// backed now (offsets and lengths), how to back and drop a piece, and how to back and drop a
/// unit of the table.
type SetSharedGraphicsMemoryFn = unsafe extern "C" fn(
    *mut u8,
    u64,
    *mut u8,
    u64,
    u64,
    *mut u8,
    u64,
    *const u64,
    *const u64,
    u32,
    Option<GrowPieceFn>,
    Option<ShrinkPieceFn>,
    Option<GrowTableFn>,
    Option<ShrinkTableFn>,
    *mut c_void,
) -> c_int;

/// Backs the unit of the table: 0 once it is mapped where the table's and the slots'
/// reservations have it, otherwise why not, as [`GrowPieceFn`] answers (see [`grow_table`]).
type GrowTableFn = unsafe extern "C" fn(*mut c_void, u64) -> c_int;
/// Drops the unit of the table, none of whose entries is in use; the last argument is 0 when
/// only this process's views go.
type ShrinkTableFn = unsafe extern "C" fn(*mut c_void, u64, c_int);

/// Backs the piece at (offset, length) of the window: 0 once it is mapped where the window's
/// reservation has that offset, otherwise why not (see [`grow_piece`]).
type GrowPieceFn = unsafe extern "C" fn(*mut c_void, u64, u64) -> c_int;
/// Drops the piece at offset, whose grant the guest has let go of; the last argument is 0 when
/// only this process's view goes (the VM the piece was backed for has gone).
type ShrinkPieceFn = unsafe extern "C" fn(*mut c_void, u64, c_int);

/// What `grow_piece` answers, as the renderer's allocator reads it.
const GROW_DONE: c_int = 0;
const GROW_CAP_REACHED: c_int = 1;
const GROW_COMMIT_REFUSED: c_int = 2;
const GROW_FAILED: c_int = 3;

/// The service's local API, which backs and drops the pieces of the window.
fn service_api() -> crate::pipe::NamedPipeConnector {
    crate::pipe::NamedPipeConnector {
        name: crate::host_config::DEFAULT_PIPE_NAME.into(),
    }
}

/// Asks the service to back the piece at `offset` and maps it into the window. Called by the
/// renderer's allocator, on the thread of the allocation that needs it, with no lock of the
/// allocator held.
///
/// # Safety
/// `context` is the `RendererGraphicsMemory` handed over with this function.
unsafe extern "C" fn grow_piece(context: *mut c_void, offset: u64, length: u64) -> c_int {
    // SAFETY: as the caller promises; the views outlive every call (they are retired, never
    // dropped, while the backend lives).
    let views = unsafe { &*(context as *const crate::graphics_region::RendererGraphicsMemory) };
    let mut api = service_api();
    let answer = dsa_host_core::host_api::HostApiClient::connect(
        &mut api,
        "dsa-gfx graphics memory",
        std::time::Duration::from_secs(5),
    )
    .and_then(|mut client| client.grow_graphics_memory(offset, length));
    let piece = match answer {
        Ok(Ok(piece)) => piece,
        Ok(Err(refusal)) => {
            return if refusal.cap_reached {
                GROW_CAP_REACHED
            } else if refusal.commit_refused {
                GROW_COMMIT_REFUSED
            } else {
                super::log::renderer_log(
                    b'W',
                    &format!(
                        "graphics memory: the service did not back a piece: {}",
                        refusal.detail
                    ),
                );
                GROW_FAILED
            };
        }
        Err(why) => {
            super::log::renderer_log(
                b'W',
                &format!("graphics memory: the service could not be asked for a piece: {why}"),
            );
            return GROW_FAILED;
        }
    };
    match views.map_piece(&piece.section_name, offset, length) {
        Ok(_) => GROW_DONE,
        Err(why) => {
            super::log::renderer_log(
                b'W',
                &format!("graphics memory: a piece could not be mapped here: {why}"),
            );
            // SAFETY: as above.
            unsafe { shrink_piece(context, offset, 1) };
            GROW_FAILED
        }
    }
}

/// Unmaps the piece at `offset` from the window and, when `tell` is not 0, asks the service to
/// drop it, which gives its pages and its commit back to the host. A window of a VM that has
/// gone only unmaps: the service dropped its pieces with the VM, and the offset may be another
/// piece's in the VM that runs now.
///
/// # Safety
/// `context` is the `RendererGraphicsMemory` handed over with this function.
unsafe extern "C" fn shrink_piece(context: *mut c_void, offset: u64, tell: c_int) {
    // SAFETY: as the caller promises.
    let views = unsafe { &*(context as *const crate::graphics_region::RendererGraphicsMemory) };
    views.unmap_piece(offset);
    if tell == 0 {
        return;
    }
    let mut api = service_api();
    let told = dsa_host_core::host_api::HostApiClient::connect(
        &mut api,
        "dsa-gfx graphics memory",
        std::time::Duration::from_secs(5),
    )
    .and_then(|mut client| client.shrink_graphics_memory(offset));
    if let Err(why) = told {
        super::log::renderer_log(
            b'W',
            &format!(
                "graphics memory: the service was not told to drop the piece at {offset:#x}: \
                 {why}; it goes with the VM"
            ),
        );
    }
}

/// Asks the service to back the unit `unit` of the grants table and maps it into the table's
/// and the slots' reservations. Called by the renderer's allocator when every entry is in use,
/// with no lock of the allocator held.
///
/// # Safety
/// `context` is the `RendererGraphicsMemory` handed over with this function.
unsafe extern "C" fn grow_table(context: *mut c_void, unit: u64) -> c_int {
    // SAFETY: as the caller promises; the views outlive every call.
    let views = unsafe { &*(context as *const crate::graphics_region::RendererGraphicsMemory) };
    let mut api = service_api();
    let answer = dsa_host_core::host_api::HostApiClient::connect(
        &mut api,
        "dsa-gfx graphics memory",
        std::time::Duration::from_secs(5),
    )
    .and_then(|mut client| client.grow_graphics_table(unit));
    let piece = match answer {
        Ok(Ok(piece)) => piece,
        Ok(Err(refusal)) => {
            return if refusal.commit_refused {
                GROW_COMMIT_REFUSED
            } else {
                super::log::renderer_log(
                    b'W',
                    &format!(
                        "graphics memory: the service did not back a unit of the grants table: \
                         {}",
                        refusal.detail
                    ),
                );
                GROW_FAILED
            };
        }
        Err(why) => {
            super::log::renderer_log(
                b'W',
                &format!(
                    "graphics memory: the service could not be asked for a unit of the grants \
                     table: {why}"
                ),
            );
            return GROW_FAILED;
        }
    };
    match views.map_table_unit(&piece.section_name, unit) {
        Ok(()) => GROW_DONE,
        Err(why) => {
            super::log::renderer_log(
                b'W',
                &format!(
                    "graphics memory: a unit of the grants table could not be mapped here: {why}"
                ),
            );
            // SAFETY: as above.
            unsafe { shrink_table(context, unit, 1) };
            GROW_FAILED
        }
    }
}

/// Unmaps the unit `unit` of the grants table here and, when `tell` is not 0, asks the service
/// to drop it, which gives its pages and its commit back to the host.
///
/// # Safety
/// `context` is the `RendererGraphicsMemory` handed over with this function.
unsafe extern "C" fn shrink_table(context: *mut c_void, unit: u64, tell: c_int) {
    // SAFETY: as the caller promises.
    let views = unsafe { &*(context as *const crate::graphics_region::RendererGraphicsMemory) };
    views.unmap_table_unit(unit);
    if tell == 0 {
        return;
    }
    let mut api = service_api();
    let told = dsa_host_core::host_api::HostApiClient::connect(
        &mut api,
        "dsa-gfx graphics memory",
        std::time::Duration::from_secs(5),
    )
    .and_then(|mut client| client.shrink_graphics_table(unit));
    if let Err(why) = told {
        super::log::renderer_log(
            b'W',
            &format!(
                "graphics memory: the service was not told to drop unit {unit} of the grants \
                 table: {why}; it goes with the VM"
            ),
        );
    }
}

/// What the renderer holds of the graphics memory the VM shares.
#[derive(Default)]
struct SharedGraphics {
    views: Option<Arc<crate::graphics_region::RendererGraphicsMemory>>,
    region_id: Option<u64>,
    /// Views of the boots before, kept (see `share_graphics_memory`).
    retired: Vec<Arc<crate::graphics_region::RendererGraphicsMemory>>,
    /// The last reason it is not shared, said once until it changes.
    said: Option<String>,
}

// SAFETY: HMODULE is owned and accessed across threads safely through the loaded function pointers.
unsafe impl Send for NativeBackend {}
unsafe impl Sync for NativeBackend {}

impl NativeBackend {
    /// Attempts to load the native backend from the specified DLL path, letting the
    /// renderer rank the GPUs itself.
    pub fn load(path: &Path) -> Result<NativeBackend, String> {
        Self::load_on(path, &GpuRequest::Ranking).map(|(backend, _)| backend)
    }

    /// Loads the native backend from `path` and starts the renderer on the GPU `request`
    /// asks for. Also returns why the request could not be passed on, when it could not.
    pub fn load_on(
        path: &Path,
        request: &GpuRequest,
    ) -> Result<(NativeBackend, Option<String>), String> {
        Self::load_with(path, request, &[])
    }

    /// [`load_on`](Self::load_on), with gfxstream renderer features to turn on or off
    /// (`Name:enabled` or `Name:disabled`) beside the backend's own.
    pub fn load_with(
        path: &Path,
        request: &GpuRequest,
        features: &[String],
    ) -> Result<(NativeBackend, Option<String>), String> {
        let wide_path = wide(&path.to_string_lossy());
        // SAFETY: LoadLibraryW with null-terminated UTF-16 path.
        let handle = unsafe { LoadLibraryW(wide_path.as_ptr()) };
        if handle.is_null() {
            return Err(format!(
                "could not load graphics backend library {}: os error {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }

        unsafe {
            let fn_init: unsafe extern "C" fn(u32, u32) -> c_int =
                Self::get_symbol(handle, b"dsa_gfx_init\0")?;
            let fn_teardown = Self::get_symbol(handle, b"dsa_gfx_teardown\0")?;
            let fn_serve_stream = Self::get_symbol(handle, b"dsa_gfx_serve_stream\0")?;
            let fn_process_pipe = Self::get_symbol(handle, b"dsa_gfx_process_pipe\0")?;
            let fn_on_process_create = Self::get_symbol(handle, b"dsa_gfx_on_process_create\0")?;
            let fn_on_process_destroy = Self::get_symbol(handle, b"dsa_gfx_on_process_destroy\0")?;
            let fn_set_display_callbacks =
                Self::get_symbol(handle, b"dsa_gfx_set_display_callbacks2\0").ok();
            let fn_get_adapter_luid = Self::get_symbol(handle, b"dsa_gfx_get_adapter_luid\0").ok();
            let fn_select_gpu: Option<SelectGpuFn> =
                Self::get_symbol(handle, b"dsa_gfx_select_gpu\0").ok();
            let fn_get_gpu_info: Option<GetGpuInfoFn> =
                Self::get_symbol(handle, b"dsa_gfx_get_gpu_info\0").ok();
            let fn_forget_display = Self::get_symbol(handle, b"dsa_gfx_forget_display\0").ok();
            let fn_get_memory_stats: Option<GetMemoryStatsFn> =
                Self::get_symbol(handle, b"dsa_gfx_get_memory_stats\0").ok();
            let fn_get_memory_owners: Option<GetMemoryOwnersFn> =
                Self::get_symbol(handle, b"dsa_gfx_get_memory_owners\0").ok();
            let fn_get_guest_devices: Option<GetGuestDevicesFn> =
                Self::get_symbol(handle, b"dsa_gfx_get_guest_devices\0").ok();
            let fn_describe_color_buffers: Option<DescribeColorBuffersFn> =
                Self::get_symbol(handle, b"dsa_gfx_describe_color_buffers\0").ok();
            let fn_describe_guest_allocations: Option<DescribeColorBuffersFn> =
                Self::get_symbol(handle, b"dsa_gfx_describe_guest_allocations\0").ok();
            let fn_describe_device_costs: Option<DescribeColorBuffersFn> =
                Self::get_symbol(handle, b"dsa_gfx_describe_device_costs\0").ok();
            let fn_give_back_spare: Option<GiveBackSpareFn> =
                Self::get_symbol(handle, b"dsa_gfx_give_back_spare\0").ok();
            let fn_simulate_device_loss =
                Self::get_symbol(handle, b"dsa_gfx_simulate_device_loss\0").ok();
            let fn_device_generation =
                Self::get_symbol(handle, b"dsa_gfx_device_generation\0").ok();
            let fn_device_losses = Self::get_symbol(handle, b"dsa_gfx_device_losses\0").ok();
            let fn_set_shared_graphics_memory: Option<SetSharedGraphicsMemoryFn> =
                Self::get_symbol(handle, b"dsa_gfx_set_shared_graphics_memory3\0").ok();

            // Before the start, so what the start says reaches the log too.
            let set_log: Option<unsafe extern "C" fn(Option<LogFn>, *mut c_void)> =
                Self::get_symbol(handle, b"dsa_gfx_set_log_callback\0").ok();
            if let Some(set_log) = set_log {
                set_log(Some(renderer_log_trampoline), std::ptr::null_mut());
            }

            let mut note = select_gpu(fn_select_gpu, request);
            if !features.is_empty() {
                let set_features: Option<unsafe extern "C" fn(*const c_char) -> c_int> =
                    Self::get_symbol(handle, b"dsa_gfx_set_renderer_features\0").ok();
                let joined = features.join(",");
                match (set_features, CString::new(joined.as_str())) {
                    (Some(set), Ok(text)) if set(text.as_ptr()) == 0 => {}
                    _ => {
                        let why = format!(
                            "this graphics backend cannot be given the renderer features {joined}"
                        );
                        note = Some(match note {
                            Some(before) => format!("{before}; {why}"),
                            None => why,
                        });
                    }
                }
            }

            let ret = (fn_init)(1280, 720);
            if ret != 0 {
                FreeLibrary(handle);
                return Err(format!("dsa_gfx_init failed with code {ret}"));
            }

            let backend = NativeBackend {
                handle,
                fn_init,
                fn_teardown,
                fn_serve_stream,
                fn_process_pipe,
                fn_on_process_create,
                fn_on_process_destroy,
                fn_set_display_callbacks,
                fn_get_adapter_luid,
                fn_get_gpu_info,
                fn_forget_display,
                fn_get_memory_stats,
                fn_get_memory_owners,
                fn_get_guest_devices,
                fn_describe_color_buffers,
                fn_describe_guest_allocations,
                fn_describe_device_costs,
                fn_give_back_spare,
                fn_simulate_device_loss,
                fn_device_generation,
                fn_device_losses,
                fn_set_shared_graphics_memory,
                shared_graphics: Mutex::new(SharedGraphics::default()),
            };
            backend.share_graphics_memory();
            Ok((backend, note))
        }
    }

    /// Hands the renderer the graphics memory the VM shares, when the service made it and it is
    /// not the one already handed over: at the start, and as each guest process starts, since
    /// the renderer may start before the VM and outlive a boot (each boot's table has a new id).
    /// Why it is not shared is logged once until the reason changes.
    fn share_graphics_memory(&self) {
        let Some(set) = self.fn_set_shared_graphics_memory else {
            return;
        };
        let mut shared = self
            .shared_graphics
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let current = shared.views.as_ref().and_then(|views| views.region_id());
        if current.is_some() && current == shared.region_id {
            return;
        }
        let opened = crate::account::current_user_sid()
            .map_err(|e| format!("this user's SID is unknown ({e})"))
            .and_then(|sid| {
                crate::graphics_region::RendererGraphicsMemory::open(&sid)
                    .map_err(|e| format!("the service made no graphics memory for this VM ({e})"))
            });
        let views = match opened {
            Ok(views) => views,
            Err(why) => {
                if shared.said.as_deref() != Some(why.as_str()) {
                    super::log::renderer_log(
                        b'W',
                        &format!(
                            "graphics memory: host-visible memory goes through the stream: {why}"
                        ),
                    );
                    shared.said = Some(why);
                }
                return;
            }
        };
        let views = Arc::new(views);
        let region_id = views.region_id();
        // The pieces the service backs now, and the units of the table: those a renderer before
        // this one granted, which this one takes back as the guest lets go of them.
        let mut api = service_api();
        let list = dsa_host_core::host_api::HostApiClient::connect(
            &mut api,
            "dsa-gfx graphics memory",
            std::time::Duration::from_secs(5),
        )
        .and_then(|mut client| client.list_graphics_memory())
        .unwrap_or_default();
        // The units past the first are mapped here as they are there; one that cannot be
        // mapped ends the table before it, and the allocator lets go of the ones after.
        let mut table_units = 1;
        for unit in &list.table_units {
            if unit.offset != table_units
                || views
                    .map_table_unit(&unit.section_name, unit.offset)
                    .is_err()
            {
                break;
            }
            table_units += 1;
        }
        let offsets: Vec<u64> = list.pieces.iter().map(|piece| piece.offset).collect();
        let lengths: Vec<u64> = list.pieces.iter().map(|piece| piece.length).collect();
        let (window, window_len) = views.window();
        let (table, table_len) = views.table();
        let (slots, slots_len) = views.slots();
        // SAFETY: the views stay while `shared` holds them (retired, never dropped), and the
        // callbacks take them as their context.
        let code = unsafe {
            set(
                table,
                table_len,
                slots,
                slots_len,
                table_units,
                window,
                window_len,
                offsets.as_ptr(),
                lengths.as_ptr(),
                offsets.len() as u32,
                Some(grow_piece),
                Some(shrink_piece),
                Some(grow_table),
                Some(shrink_table),
                Arc::as_ptr(&views) as *mut c_void,
            )
        };
        if code != 0 {
            let why = format!("the renderer refused the memory the service shares ({code})");
            if shared.said.as_deref() != Some(why.as_str()) {
                super::log::renderer_log(
                    b'W',
                    &format!("graphics memory: host-visible memory goes through the stream: {why}"),
                );
                shared.said = Some(why);
            }
            return;
        }
        super::log::renderer_log(
            b'W',
            &format!(
                "graphics memory: a window of {} MiB shared with the guest, backed piece by \
                 piece as apps allocate; host-visible memory goes there where the driver takes \
                 it, and is copied through the stream elsewhere",
                window_len >> 20
            ),
        );
        shared.said = None;
        shared.region_id = region_id;
        // The views handed over before stay: Vulkan memory the renderer imported from them may
        // outlive the boot by the moment its guest process takes to be cleaned up. Their pieces
        // went with the VM's device; what a retired window still maps is let go of as the
        // renderer's allocator drops it.
        if let Some(old) = shared.views.replace(views) {
            shared.retired.push(old);
        }
    }

    unsafe fn get_symbol<T>(handle: HMODULE, symbol: &[u8]) -> Result<T, String> {
        let proc = GetProcAddress(handle, symbol.as_ptr());
        if proc.is_none() {
            let name = CStr::from_bytes_with_nul_unchecked(symbol).to_string_lossy();
            return Err(format!("missing exported symbol {name}"));
        }
        Ok(std::mem::transmute_copy(&proc))
    }
}

/// Passes `request` to the backend before it starts. Returns why it could not, if it could
/// not; the renderer then ranks the GPUs itself.
///
/// # Safety
/// `select` must be the backend's `dsa_gfx_select_gpu`, called before `dsa_gfx_init`.
unsafe fn select_gpu(select: Option<SelectGpuFn>, request: &GpuRequest) -> Option<String> {
    let (no_luid, no_name) = (std::ptr::null(), std::ptr::null());
    let name;
    let (rule, luid, name_ptr) = match request {
        GpuRequest::Ranking => return None,
        GpuRequest::Luid(Luid(bytes)) => (GPU_LUID, bytes.as_ptr(), no_name),
        GpuRequest::Integrated => (GPU_INTEGRATED, no_luid, no_name),
        GpuRequest::Discrete => (GPU_DISCRETE, no_luid, no_name),
        GpuRequest::Named(text) => match CString::new(text.as_str()) {
            Ok(text) => {
                name = text;
                (GPU_NAME, no_luid, name.as_ptr())
            }
            Err(_) => return Some(format!("the GPU name {text:?} holds a NUL character")),
        },
    };
    let Some(select) = select else {
        return Some(
            "this graphics backend cannot be asked for a GPU (no dsa_gfx_select_gpu); the \
             renderer ranks the GPUs itself"
                .into(),
        );
    };
    match select(rule, luid, name_ptr) {
        0 => None,
        code => Some(format!(
            "the graphics backend refused the GPU request (dsa_gfx_select_gpu returned \
             {code}); the renderer ranks the GPUs itself"
        )),
    }
}

impl Drop for NativeBackend {
    fn drop(&mut self) {
        unsafe {
            (self.fn_teardown)();
            FreeLibrary(self.handle);
        }
    }
}

impl GfxBackend for NativeBackend {
    unsafe fn serve_stream(
        &self,
        read_cb: StreamReadFn,
        write_cb: StreamWriteFn,
        user_data: *mut c_void,
    ) -> Result<(), String> {
        let ret = (self.fn_serve_stream)(read_cb, write_cb, user_data);
        if ret == 0 {
            Ok(())
        } else {
            Err(format!("dsa_gfx_serve_stream returned code {ret}"))
        }
    }

    unsafe fn process_pipe(
        &self,
        read_cb: StreamReadFn,
        write_cb: StreamWriteFn,
        user_data: *mut c_void,
    ) -> Result<(), String> {
        // A guest process is starting: the VM, and so its graphics memory, may be newer than
        // what the renderer was handed.
        self.share_graphics_memory();
        let ret = (self.fn_process_pipe)(read_cb, write_cb, user_data);
        if ret == 0 {
            Ok(())
        } else {
            Err(format!("dsa_gfx_process_pipe returned code {ret}"))
        }
    }

    fn on_process_create(&self) -> u64 {
        unsafe { (self.fn_on_process_create)() }
    }

    fn on_process_destroy(&self, puid: u64) {
        unsafe { (self.fn_on_process_destroy)(puid) }
    }

    unsafe fn set_display_callbacks(
        &self,
        callbacks: Option<(DisplayTargetFn, DisplayFrameFn)>,
        context: *mut c_void,
    ) -> Result<(), String> {
        let (target, frame) = match callbacks {
            Some((target, frame)) => (Some(target), Some(frame)),
            None => (None, None),
        };
        let Some(set_display_callbacks) = self.fn_set_display_callbacks else {
            return Err(
                "this graphics backend predates the current task window frames (no \
                 dsa_gfx_set_display_callbacks2); task windows stay empty"
                    .into(),
            );
        };
        match set_display_callbacks(target, frame, context) {
            0 => Ok(()),
            code => Err(format!(
                "the graphics backend cannot present displays (dsa_gfx_set_display_callbacks2 \
                 returned {code}); task windows stay empty"
            )),
        }
    }

    fn adapter_luid(&self) -> Option<[u8; 8]> {
        let get_adapter_luid = self.fn_get_adapter_luid?;
        let mut luid = [0u8; 8];
        // SAFETY: the backend writes at most 8 bytes into `luid`.
        (unsafe { get_adapter_luid(luid.as_mut_ptr()) } == 0).then_some(luid)
    }

    fn gpu(&self) -> Option<RendererGpu> {
        let get_gpu_info = self.fn_get_gpu_info?;
        let mut info = GpuInfo {
            name: [0; 256],
            device_type: 0,
            luid: [0; 8],
            luid_valid: 0,
            preference_matched: -1,
        };
        // SAFETY: `info` has the layout the backend fills.
        if unsafe { get_gpu_info(&mut info) } != 0 {
            return None;
        }
        Some(renderer_gpu(&info))
    }

    fn forget_display(&self, display_id: u32) {
        if let Some(forget_display) = self.fn_forget_display {
            // SAFETY: the backend takes any display ID; one it does not know is ignored.
            unsafe { forget_display(display_id) }
        }
    }

    fn memory(&self) -> Option<RendererMemory> {
        let get_memory_stats = self.fn_get_memory_stats?;
        let mut stats = MemoryStats::default();
        // SAFETY: `stats` has the layout the backend fills.
        if unsafe { get_memory_stats(&mut stats) } != 0 {
            return None;
        }
        Some(renderer_memory(&stats))
    }

    fn memory_owners(&self) -> Option<RendererOwners> {
        let get_memory_owners = self.fn_get_memory_owners?;
        let mut owners = MemoryOwners::default();
        // SAFETY: `owners` has the layout the backend fills.
        if unsafe { get_memory_owners(&mut owners) } != 0 {
            return None;
        }
        let mut read = renderer_owners(&owners);
        if let Some(get_guest_devices) = self.fn_get_guest_devices {
            let mut devices = [GuestDeviceRaw::default(); 4];
            let mut total = 0u32;
            // SAFETY: `devices` holds the 4 entries the call is told it may fill.
            if unsafe { get_guest_devices(devices.as_mut_ptr(), 4, &mut total) } == 0 {
                read.largest_guest_devices = devices
                    .iter()
                    .take(total.min(4) as usize)
                    .map(guest_device)
                    .collect();
            }
        }
        Some(read)
    }

    fn color_buffers(&self) -> Option<String> {
        let colors = describe_text(self.fn_describe_color_buffers?)?;
        let allocations = self.fn_describe_guest_allocations.and_then(describe_text);
        Some(color_buffers_with_allocations(colors, allocations))
    }

    fn device_costs(&self) -> Option<String> {
        describe_text(self.fn_describe_device_costs?)
    }

    fn give_back_spare(&self) -> Option<(u64, u64)> {
        let give_back = self.fn_give_back_spare?;
        let (mut before, mut after) = (0u64, 0u64);
        // SAFETY: two integers the call writes; the renderer is running while the backend is
        // loaded.
        (unsafe { give_back(&mut before, &mut after) } == 0).then_some((before, after))
    }

    fn simulate_device_loss(&self) -> bool {
        // SAFETY: takes nothing; the renderer is running while the backend is loaded.
        self.fn_simulate_device_loss
            .is_some_and(|simulate| unsafe { simulate() } == 0)
    }

    fn device_generation(&self) -> u64 {
        // SAFETY: takes nothing.
        self.fn_device_generation
            .map_or(0, |generation| unsafe { generation() })
    }

    fn device_losses(&self) -> u64 {
        // SAFETY: takes nothing.
        self.fn_device_losses
            .map_or(0, |losses| unsafe { losses() })
    }
}

fn renderer_gpu(info: &GpuInfo) -> RendererGpu {
    let len = info
        .name
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.name.len());
    RendererGpu {
        name: String::from_utf8_lossy(&info.name[..len]).into_owned(),
        luid: (info.luid_valid == 1).then_some(Luid(info.luid)),
        matched: match info.preference_matched {
            1 => Some(true),
            0 => Some(false),
            _ => None,
        },
    }
}

/// What a guest stream's read and write callbacks get as their `user_data`.
///
/// The reader waits for the guest with no time limit, holding `connection`, so an idle stream
/// wakes nothing. A command stream's replies go out on another thread meanwhile, so they go
/// through `sender`, a second handle on the connection; and the renderer ends a stream itself
/// (a write of nothing) through `closer`, which ends the reader's wait.
struct StreamContext<'a> {
    connection: Mutex<&'a mut dyn Connection>,
    sender: Option<Mutex<Box<dyn FrameSender>>>,
    closer: Option<Closer>,
    pending: Mutex<Vec<u8>>,
}

impl<'a> StreamContext<'a> {
    fn new(connection: &'a mut dyn Connection) -> Self {
        let sender = connection.try_clone_sender().map(Mutex::new);
        let closer = connection.closer().ok();
        StreamContext {
            connection: Mutex::new(connection),
            sender,
            closer,
            pending: Mutex::new(Vec::new()),
        }
    }

    /// Why a command stream cannot be served, whose replies come from another thread than
    /// the one that waits for the guest: without a second handle the replies would wait for
    /// the guest's next bytes, and without a closer the renderer could not end the stream.
    fn cannot_serve_replies(&self) -> Option<&'static str> {
        if self.sender.is_none() {
            Some("the connection gives no second handle to send the renderer's replies on")
        } else if self.closer.is_none() {
            Some("the connection cannot be closed from the renderer's reply thread")
        } else {
            None
        }
    }
}

unsafe extern "C" fn stream_read_trampoline(
    user_data: *mut c_void,
    buf: *mut c_void,
    count: usize,
) -> c_int {
    if user_data.is_null() || buf.is_null() || count == 0 {
        return 0;
    }
    let ctx = &*(user_data as *const StreamContext);
    let mut pending = match ctx.pending.lock() {
        Ok(guard) => guard,
        Err(_) => return -1,
    };

    if !pending.is_empty() {
        let n = pending.len().min(count);
        std::ptr::copy_nonoverlapping(pending.as_ptr(), buf as *mut u8, n);
        pending.drain(..n);
        return n as c_int;
    }

    let mut conn = match ctx.connection.lock() {
        Ok(guard) => guard,
        Err(_) => return -1,
    };

    // With no time limit: the thread sleeps until the guest sends, closes the stream, or the
    // renderer closes it (a write of nothing, below). Straight into the renderer's buffer where
    // the transport reads raw bytes: no allocation and no second copy for each read.
    let target = std::slice::from_raw_parts_mut(buf as *mut u8, count);
    if let Some(read) = conn.recv_into(target) {
        return match read {
            Ok(n) if n > 0 => n.min(c_int::MAX as usize) as c_int,
            _ => -1,
        };
    }
    match conn.recv(None) {
        Ok(bytes) => {
            if bytes.is_empty() {
                return -1;
            }
            let n = bytes.len().min(count);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, n);
            if bytes.len() > n {
                pending.extend_from_slice(&bytes[n..]);
            }
            n as c_int
        }
        Err(_) => -1,
    }
}

unsafe extern "C" fn stream_write_trampoline(
    user_data: *mut c_void,
    buf: *const c_void,
    count: usize,
) -> c_int {
    if user_data.is_null() {
        return -1;
    }
    let ctx = &*(user_data as *const StreamContext);
    if buf.is_null() && count == 0 {
        // The renderer ends the stream: a read waiting on it ends at once.
        if let Some(closer) = &ctx.closer {
            closer.close();
        }
        return 0;
    }
    if buf.is_null() || count == 0 {
        return 0;
    }
    let slice = std::slice::from_raw_parts(buf as *const u8, count);
    let sent = if let Some(sender) = &ctx.sender {
        match sender.lock() {
            Ok(mut sender) => sender.send(slice),
            Err(_) => return -1,
        }
    } else {
        match ctx.connection.lock() {
            Ok(mut conn) => conn.send(slice),
            Err(_) => return -1,
        }
    };
    match sent {
        Ok(()) => count as c_int,
        Err(_) => -1,
    }
}

/// Adapter connecting guest graphics streams to the native gfxstream host renderer.
pub struct GfxstreamAdapter {
    dll_path: Option<PathBuf>,
    backend: Option<Arc<dyn GfxBackend>>,
    /// The sink the backend presents to, boxed so its address stays put while registered.
    sink: Mutex<Option<SinkBox>>,
    /// Why the backend could not be loaded, or the GPU request not passed on.
    notes: Vec<String>,
}

impl GfxstreamAdapter {
    /// Creates a new adapter, searching for `gfxstream_backend.dll` at `custom_path`, beside
    /// the current executable, or in the current directory.
    /// The renderer ranks the GPUs itself.
    pub fn new(custom_path: Option<PathBuf>) -> GfxstreamAdapter {
        Self::on_gpu(custom_path, &GpuRequest::Ranking)
    }

    /// Like [`new`](Self::new), starting the renderer on the GPU `request` asks for.
    pub fn on_gpu(custom_path: Option<PathBuf>, request: &GpuRequest) -> GfxstreamAdapter {
        Self::on_gpu_with(custom_path, request, &[])
    }

    /// An adapter with no backend, for a renderer with nothing to run on: `note` says why.
    pub fn without_backend(note: String) -> GfxstreamAdapter {
        GfxstreamAdapter {
            dll_path: None,
            backend: None,
            sink: Mutex::new(None),
            notes: vec![note],
        }
    }

    /// Like [`on_gpu`](Self::on_gpu), with gfxstream renderer `features` (`Name:disabled`).
    pub fn on_gpu_with(
        custom_path: Option<PathBuf>,
        request: &GpuRequest,
        features: &[String],
    ) -> GfxstreamAdapter {
        let dll_path = custom_path.or_else(Self::find_backend_dll);
        let mut notes = Vec::new();
        let backend = if let Some(path) = &dll_path {
            match NativeBackend::load_with(path, request, features) {
                Ok((b, note)) => {
                    notes.extend(note);
                    Some(Arc::new(b) as Arc<dyn GfxBackend>)
                }
                Err(err) => {
                    notes.push(format!("failed to load gfxstream backend library: {err}"));
                    None
                }
            }
        } else {
            notes.push(format!("{GFXSTREAM_BACKEND_DLL} was not found"));
            None
        };

        GfxstreamAdapter {
            dll_path,
            backend,
            sink: Mutex::new(None),
            notes,
        }
    }

    /// Creates an adapter configured with a custom or fake backend for testing.
    pub fn with_backend(backend: Arc<dyn GfxBackend>) -> GfxstreamAdapter {
        GfxstreamAdapter {
            dll_path: None,
            backend: Some(backend),
            sink: Mutex::new(None),
            notes: Vec::new(),
        }
    }

    /// Why the backend could not be loaded, or the GPU request not passed on, for the log.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// The GPU the renderer runs on, and whether it is the one asked for.
    pub fn renderer_gpu(&self) -> Option<RendererGpu> {
        self.backend.as_ref().and_then(|backend| backend.gpu())
    }

    /// Returns the resolved path to `gfxstream_backend.dll` if found.
    pub fn backend_path(&self) -> Option<&Path> {
        self.dll_path.as_deref()
    }

    /// Makes every Vulkan device of the renderer act lost, as a GPU reset leaves them: the
    /// renderer's tests use it. Returns whether the backend could.
    pub fn simulate_device_loss(&self) -> bool {
        self.backend
            .as_ref()
            .is_some_and(|backend| backend.simulate_device_loss())
    }

    /// How many times the renderer has made its own Vulkan device again after losing it.
    pub fn device_generation(&self) -> u64 {
        self.backend
            .as_ref()
            .map_or(0, |backend| backend.device_generation())
    }

    /// How many times the renderer found its own Vulkan device lost.
    pub fn device_losses(&self) -> u64 {
        self.backend
            .as_ref()
            .map_or(0, |backend| backend.device_losses())
    }

    /// What the renderer holds in memory, as it counts it; `None` when it cannot say.
    pub fn counted_memory(&self) -> Option<RendererMemory> {
        self.backend.as_ref().and_then(|backend| backend.memory())
    }

    /// The same memory by whose device it is on; `None` when it cannot say.
    pub fn counted_owners(&self) -> Option<RendererOwners> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.memory_owners())
    }

    /// Every live color buffer as text; `None` when it cannot say.
    pub fn color_buffer_list(&self) -> Option<String> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.color_buffers())
    }

    /// What each guest process's Vulkan device cost beside its allocations, as the backend
    /// lists it; `None` when it cannot say.
    pub fn device_costs(&self) -> Option<String> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.device_costs())
    }

    /// Trims the renderer's command pool and gives back the free memory of every heap; its
    /// private bytes before and after, or `None` when the backend cannot.
    pub fn give_back_spare(&self) -> Option<(u64, u64)> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.give_back_spare())
    }

    /// Whether the graphics backend is available and ready to serve streams.
    pub fn is_available(&self) -> bool {
        self.backend.is_some()
    }

    fn find_backend_dll() -> Option<PathBuf> {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let candidate = dir.join(GFXSTREAM_BACKEND_DLL);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        let local_candidate = PathBuf::from(GFXSTREAM_BACKEND_DLL);
        if local_candidate.is_file() {
            Some(local_candidate)
        } else {
            None
        }
    }
}

impl DisplayPresenter for GfxstreamAdapter {
    fn present_displays(&self, sink: Option<Arc<dyn DisplaySink>>) -> Result<(), String> {
        let Some(backend) = &self.backend else {
            return Err("the graphics backend is not loaded; task windows stay empty".into());
        };
        let mut registered = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        // The old sink stays alive until the backend has stopped calling it.
        // SAFETY: a null context with no callbacks is always valid.
        let stopped = unsafe { backend.set_display_callbacks(None, std::ptr::null_mut()) };
        *registered = None;
        let Some(sink) = sink else {
            return stopped;
        };
        let boxed: SinkBox = Box::new(sink);
        let context = &*boxed as *const Arc<dyn DisplaySink> as *mut c_void;
        // SAFETY: `context` points into `boxed`, which `self.sink` keeps until the callbacks
        // are replaced or removed.
        unsafe {
            backend.set_display_callbacks(
                Some((display_target_trampoline, display_frame_trampoline)),
                context,
            )?;
        }
        *registered = Some(boxed);
        Ok(())
    }

    fn adapter_luid(&self) -> Option<[u8; 8]> {
        self.backend
            .as_ref()
            .and_then(|backend| backend.adapter_luid())
    }

    fn forget_display(&self, display_id: u32) {
        if let Some(backend) = &self.backend {
            backend.forget_display(display_id);
        }
    }

    fn device_generation(&self) -> u64 {
        // The loss counts at once, the new device again once it is made.
        device_resets(&DeviceState {
            losses: self.device_losses(),
            generation: GfxstreamAdapter::device_generation(self),
        })
    }

    fn memory(&self) -> Option<RendererProcessMemory> {
        Some(RendererProcessMemory {
            process_id: std::process::id(),
            held: Default::default(),
            counted: self.counted_memory(),
        })
    }
}

impl Drop for GfxstreamAdapter {
    fn drop(&mut self) {
        if let Some(backend) = &self.backend {
            // SAFETY: removing the callbacks is always valid.
            let _ = unsafe { backend.set_display_callbacks(None, std::ptr::null_mut()) };
        }
    }
}

/// The IDs a renderer without a backend hands out; never 0, which the guest takes as none.
static NEXT_PUID_WITHOUT_BACKEND: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

/// Reads the guest's 4-byte confirmation (100) on a process pipe and answers with a process
/// ID, as gfxstream does, for a renderer that has no backend.
fn answer_process_pipe_without_backend(connection: &mut dyn Connection) -> Result<(), String> {
    let mut confirm = Vec::with_capacity(4);
    while confirm.len() < 4 {
        match connection.recv(None) {
            Ok(bytes) if bytes.is_empty() => {
                return Err("the guest closed its process pipe before confirming".into())
            }
            Ok(bytes) => confirm.extend_from_slice(&bytes),
            Err(error) => return Err(format!("the guest's process pipe failed: {error}")),
        }
    }
    let value = i32::from_le_bytes([confirm[0], confirm[1], confirm[2], confirm[3]]);
    if value != 100 {
        return Err(format!(
            "the guest's process pipe began with {value}, not the confirmation 100"
        ));
    }
    let puid = NEXT_PUID_WITHOUT_BACKEND.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    connection
        .send(&puid.to_le_bytes())
        .map_err(|error| format!("the process ID cannot be sent to the guest: {error}"))
}

impl GraphicsRenderer for GfxstreamAdapter {
    fn serve_stream(
        &self,
        kind: GraphicsStreamKind,
        mut connection: Box<dyn Connection>,
    ) -> Result<(), String> {
        if let Some(backend) = &self.backend {
            match kind {
                GraphicsStreamKind::ProcessPipe => {
                    let mut ctx = StreamContext::new(&mut *connection);
                    let user_data = &mut ctx as *mut StreamContext as *mut c_void;
                    // SAFETY: user_data points to a valid StreamContext on the current stack frame.
                    unsafe {
                        backend.process_pipe(
                            stream_read_trampoline,
                            stream_write_trampoline,
                            user_data,
                        )
                    }
                }
                GraphicsStreamKind::Command => {
                    let mut ctx = StreamContext::new(&mut *connection);
                    if let Some(why) = ctx.cannot_serve_replies() {
                        return Err(format!("a guest's command stream cannot be served: {why}"));
                    }
                    let user_data = &mut ctx as *mut StreamContext as *mut c_void;
                    // SAFETY: user_data points to a valid StreamContext on the current stack frame.
                    unsafe {
                        backend.serve_stream(
                            stream_read_trampoline,
                            stream_write_trampoline,
                            user_data,
                        )
                    }
                }
            }
        } else {
            // No backend (no Vulkan device, or no gfxstream library): a guest process still
            // gets its ID at once, as the guest's driver waits for it with nothing else to go
            // on. Its streams are then kept open and drained; nothing is drawn.
            if kind == GraphicsStreamKind::ProcessPipe {
                answer_process_pipe_without_backend(&mut *connection)?;
            }
            while let Ok(n) = connection.recv(None) {
                if n.is_empty() {
                    break;
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsa_transport::memory;
    use dsa_transport::{Connector, Listener};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// A backend's `dsa_gfx_describe_*` that writes one allocation line, as the C side does:
    /// at most `capacity` bytes ended with a 0, and the bytes the whole text needs.
    unsafe extern "C" fn fake_describe_allocations(out: *mut c_char, capacity: usize) -> usize {
        let text = b"device\tprocess\tkind\tbytes\n0x1\tcom.android.settings (pid 981)\t\
                     CPU-mapped\t6684672\n";
        if !out.is_null() && capacity > 0 {
            let n = text.len().min(capacity - 1);
            // SAFETY: `out` holds `capacity` bytes, and at most `capacity` are written.
            unsafe {
                std::ptr::copy_nonoverlapping(text.as_ptr(), out.cast::<u8>(), n);
                *out.add(n) = 0;
            }
        }
        text.len() + 1
    }

    unsafe extern "C" fn fake_describe_nothing(_out: *mut c_char, _capacity: usize) -> usize {
        0
    }

    #[test]
    fn nfr1_the_guest_allocations_follow_the_color_buffers_in_the_snapshot_file() {
        let allocations = describe_text(fake_describe_allocations).expect("a list");
        assert!(allocations.ends_with("CPU-mapped\t6684672\n"));
        assert_eq!(describe_text(fake_describe_nothing), None);
        let file = color_buffers_with_allocations("# 3 ColorBuffers\n".into(), Some(allocations));
        assert!(file.starts_with("# 3 ColorBuffers\n\n# The guest devices' Vulkan allocations.\n"));
        assert!(file.contains("com.android.settings (pid 981)"));
        // A backend that does not list them leaves the ColorBuffers as they were.
        assert_eq!(
            color_buffers_with_allocations("# 3 ColorBuffers\n".into(), None),
            "# 3 ColorBuffers\n"
        );
    }

    struct TestFakeBackend {
        process_created: AtomicU64,
        process_destroyed: AtomicU64,
        serve_stream_calls: AtomicUsize,
    }

    impl TestFakeBackend {
        fn new() -> Self {
            TestFakeBackend {
                process_created: AtomicU64::new(0),
                process_destroyed: AtomicU64::new(0),
                serve_stream_calls: AtomicUsize::new(0),
            }
        }
    }

    impl GfxBackend for TestFakeBackend {
        unsafe fn serve_stream(
            &self,
            read_cb: StreamReadFn,
            write_cb: StreamWriteFn,
            user_data: *mut c_void,
        ) -> Result<(), String> {
            self.serve_stream_calls.fetch_add(1, Ordering::Relaxed);
            let mut buf = [0u8; 64];
            let n = read_cb(user_data, buf.as_mut_ptr() as *mut c_void, buf.len());
            if n > 0 {
                let resp = b"pong";
                write_cb(user_data, resp.as_ptr() as *const c_void, resp.len());
            }
            Ok(())
        }

        unsafe fn process_pipe(
            &self,
            read_cb: StreamReadFn,
            write_cb: StreamWriteFn,
            user_data: *mut c_void,
        ) -> Result<(), String> {
            let mut confirm = 0i32;
            let n = unsafe {
                read_cb(
                    user_data,
                    &mut confirm as *mut i32 as *mut c_void,
                    std::mem::size_of::<i32>(),
                )
            };
            if n != std::mem::size_of::<i32>() as c_int || confirm != 100 {
                return Err("invalid confirm code".into());
            }

            let puid = self.on_process_create();
            let sent = unsafe {
                write_cb(
                    user_data,
                    &puid as *const u64 as *const c_void,
                    std::mem::size_of::<u64>(),
                )
            };
            if sent != std::mem::size_of::<u64>() as c_int {
                self.on_process_destroy(puid);
                return Err("failed to send puid".into());
            }

            let mut dummy = [0u8; 8];
            loop {
                let n =
                    unsafe { read_cb(user_data, dummy.as_mut_ptr() as *mut c_void, dummy.len()) };
                if n < 0 {
                    break;
                }
            }

            self.on_process_destroy(puid);
            Ok(())
        }

        fn on_process_create(&self) -> u64 {
            self.process_created.fetch_add(1, Ordering::Relaxed);
            42
        }

        fn on_process_destroy(&self, _puid: u64) {
            self.process_destroyed.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A backend that presents one frame for each display it is told to, as the native
    /// backend does when the guest sets a display's color buffer.
    #[derive(Default)]
    struct PresentingBackend {
        callbacks: Mutex<Option<(DisplayTargetFn, DisplayFrameFn, usize)>>,
        forgotten: Mutex<Vec<u32>>,
    }

    impl PresentingBackend {
        fn post(&self, display_id: u32, width: u32, height: u32) -> Option<isize> {
            self.post_content(display_id, (width, height), (width, height))
        }

        /// A frame of `content` pixels in a ColorBuffer of `buffer` pixels.
        fn post_content(
            &self,
            display_id: u32,
            buffer: (u32, u32),
            content: (u32, u32),
        ) -> Option<isize> {
            let (target, frame, context) = (*self.callbacks.lock().unwrap())?;
            let context = context as *mut c_void;
            let handle = unsafe { target(context, display_id, buffer.0, buffer.1) };
            if handle.is_null() {
                return None;
            }
            unsafe { frame(context, display_id, content.0, content.1) };
            Some(handle as isize)
        }
    }

    impl GfxBackend for PresentingBackend {
        unsafe fn serve_stream(
            &self,
            _: StreamReadFn,
            _: StreamWriteFn,
            _: *mut c_void,
        ) -> Result<(), String> {
            Ok(())
        }
        unsafe fn process_pipe(
            &self,
            _: StreamReadFn,
            _: StreamWriteFn,
            _: *mut c_void,
        ) -> Result<(), String> {
            Ok(())
        }
        fn on_process_create(&self) -> u64 {
            1
        }
        fn on_process_destroy(&self, _: u64) {}
        unsafe fn set_display_callbacks(
            &self,
            callbacks: Option<(DisplayTargetFn, DisplayFrameFn)>,
            context: *mut c_void,
        ) -> Result<(), String> {
            *self.callbacks.lock().unwrap() =
                callbacks.map(|(target, frame)| (target, frame, context as usize));
            Ok(())
        }
        fn adapter_luid(&self) -> Option<[u8; 8]> {
            Some([1, 2, 3, 4, 5, 6, 7, 8])
        }
        fn forget_display(&self, display_id: u32) {
            self.forgotten.lock().unwrap().push(display_id);
        }
    }

    #[test]
    fn nfr2_a_display_that_lost_its_window_is_forgotten_by_the_renderer() {
        let backend = Arc::new(PresentingBackend::default());
        let adapter = GfxstreamAdapter::with_backend(backend.clone());
        DisplayPresenter::forget_display(&adapter, 7);
        assert_eq!(*backend.forgotten.lock().unwrap(), vec![7]);
        // Without a backend there is nothing to forget, and nothing goes wrong.
        let none = GfxstreamAdapter::new(Some(PathBuf::from("nonexistent_path_to_dll.dll")));
        DisplayPresenter::forget_display(&none, 7);
    }

    /// A sink that shows display 3 only, and records what it was shown.
    #[derive(Default)]
    struct RecordingSink {
        shown: Mutex<Vec<(u32, u32, u32)>>,
        framed: Mutex<Vec<(u32, (u32, u32))>>,
        panic_on: Option<u32>,
    }

    impl DisplaySink for RecordingSink {
        fn target(&self, display_id: u32, width: u32, height: u32) -> Option<isize> {
            if Some(display_id) == self.panic_on {
                panic!("a broken sink");
            }
            self.shown.lock().unwrap().push((display_id, width, height));
            (display_id == 3).then_some(0x1234)
        }
        fn frame(&self, display_id: u32, content: (u32, u32)) {
            self.framed.lock().unwrap().push((display_id, content));
        }
    }

    #[test]
    fn fr3_display_frames_reach_the_sink_and_unrouted_ones_are_dropped() {
        let backend = Arc::new(PresentingBackend::default());
        let adapter = GfxstreamAdapter::with_backend(backend.clone());
        let sink = Arc::new(RecordingSink::default());
        adapter
            .present_displays(Some(sink.clone() as Arc<dyn DisplaySink>))
            .unwrap();
        assert_eq!(
            DisplayPresenter::adapter_luid(&adapter),
            Some([1, 2, 3, 4, 5, 6, 7, 8])
        );

        assert_eq!(backend.post(3, 720, 1280), Some(0x1234));
        assert_eq!(backend.post(0, 1920, 1080), None);
        assert_eq!(
            *sink.shown.lock().unwrap(),
            vec![(3, 720, 1280), (0, 1920, 1080)]
        );
        assert_eq!(*sink.framed.lock().unwrap(), vec![(3, (720, 1280))]);

        adapter.present_displays(None).unwrap();
        assert_eq!(backend.post(3, 720, 1280), None);
    }

    #[test]
    fn fr4_a_frame_reaches_the_sink_with_its_content_size() {
        let backend = Arc::new(PresentingBackend::default());
        let adapter = GfxstreamAdapter::with_backend(backend.clone());
        let sink = Arc::new(RecordingSink::default());
        adapter
            .present_displays(Some(sink.clone() as Arc<dyn DisplaySink>))
            .unwrap();
        // The ColorBuffer stays at the display's size while the task is resized.
        assert_eq!(
            backend.post_content(3, (1920, 1080), (800, 600)),
            Some(0x1234)
        );
        assert_eq!(
            backend.post_content(3, (1920, 1080), (820, 610)),
            Some(0x1234)
        );
        assert_eq!(
            *sink.shown.lock().unwrap(),
            vec![(3, 1920, 1080), (3, 1920, 1080)]
        );
        assert_eq!(
            *sink.framed.lock().unwrap(),
            vec![(3, (800, 600)), (3, (820, 610))]
        );
    }

    #[test]
    fn nfr5_a_panicking_sink_drops_the_frame_instead_of_crossing_into_the_renderer() {
        let backend = Arc::new(PresentingBackend::default());
        let adapter = GfxstreamAdapter::with_backend(backend.clone());
        let sink = Arc::new(RecordingSink {
            panic_on: Some(3),
            ..RecordingSink::default()
        });
        adapter
            .present_displays(Some(sink.clone() as Arc<dyn DisplaySink>))
            .unwrap();
        assert_eq!(backend.post(3, 10, 10), None);
        assert!(sink.framed.lock().unwrap().is_empty());
    }

    #[test]
    fn fr3_without_a_backend_there_is_nothing_to_present() {
        let adapter = GfxstreamAdapter::new(Some(PathBuf::from("nonexistent_path_to_dll.dll")));
        let sink = Arc::new(RecordingSink::default());
        assert!(adapter
            .present_displays(Some(sink as Arc<dyn DisplaySink>))
            .is_err());
    }

    #[test]
    fn fr3_missing_backend_dll_logs_and_does_not_panic() {
        let adapter = GfxstreamAdapter::new(Some(PathBuf::from("nonexistent_path_to_dll.dll")));
        assert!(!adapter.is_available());

        let (mut server, mut client) = memory::pair();
        std::thread::spawn(move || {
            let mut conn = client.connect(Duration::from_secs(1)).expect("connect");
            let _ = conn.send(b"hello");
            conn.close();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        let result = adapter.serve_stream(GraphicsStreamKind::Command, conn);
        assert!(result.is_ok());
    }

    #[test]
    fn pr3_fake_backend_serves_process_pipe() {
        let fake = Arc::new(TestFakeBackend::new());
        let adapter = GfxstreamAdapter::with_backend(fake.clone());
        assert!(adapter.is_available());

        let (mut server, mut client) = memory::pair();
        let client_thread = std::thread::spawn(move || {
            let mut conn = client.connect(Duration::from_secs(1)).expect("connect");
            conn.send(&100i32.to_le_bytes()).expect("send confirm");
            let puid_bytes = conn.recv(Some(Duration::from_secs(1))).expect("recv puid");
            assert_eq!(puid_bytes.len(), 8);
            let puid = u64::from_le_bytes(puid_bytes.try_into().unwrap());
            assert_eq!(puid, 42);
            conn.close();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        let result = adapter.serve_stream(GraphicsStreamKind::ProcessPipe, conn);
        assert!(result.is_ok());

        client_thread.join().expect("client thread join");
        assert_eq!(fake.process_created.load(Ordering::Relaxed), 1);
        assert_eq!(fake.process_destroyed.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn nfr5_a_renderer_without_a_device_still_gives_a_guest_process_its_id() {
        let adapter = GfxstreamAdapter::without_backend("no Vulkan device".into());
        assert!(!adapter.is_available());

        let (mut server, mut client) = memory::pair();
        let client_thread = std::thread::spawn(move || {
            let mut conn = client.connect(Duration::from_secs(1)).expect("connect");
            conn.send(&100i32.to_le_bytes()).expect("send confirm");
            let puid_bytes = conn
                .recv(Some(Duration::from_secs(1)))
                .expect("the renderer answers with the process ID at once");
            assert_eq!(puid_bytes.len(), 8);
            assert_ne!(u64::from_le_bytes(puid_bytes.try_into().unwrap()), 0);
            conn.close();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        let result = adapter.serve_stream(GraphicsStreamKind::ProcessPipe, conn);
        assert!(result.is_ok(), "{result:?}");
        client_thread.join().expect("client thread join");
    }

    #[test]
    fn pr3_fake_backend_serves_command_stream() {
        let fake = Arc::new(TestFakeBackend::new());
        let adapter = GfxstreamAdapter::with_backend(fake.clone());

        let (mut server, mut client) = memory::pair();
        let client_thread = std::thread::spawn(move || {
            let mut conn = client.connect(Duration::from_secs(1)).expect("connect");
            conn.send(b"ping").expect("send ping");
            let reply = conn.recv(Some(Duration::from_secs(1))).expect("recv reply");
            assert_eq!(reply, b"pong");
            conn.close();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        let result = adapter.serve_stream(GraphicsStreamKind::Command, conn);
        assert!(result.is_ok());

        client_thread.join().expect("client thread join");
        assert_eq!(fake.serve_stream_calls.load(Ordering::Relaxed), 1);
    }

    /// A backend whose command stream counts every read it makes and what each returned,
    /// answers "pong" to the guest's bytes, and, when `ends_itself`, ends the stream itself from
    /// another thread a moment after it starts, as the renderer does when its channel stops.
    #[derive(Default)]
    struct ReadCountingBackend {
        reads: Mutex<Vec<c_int>>,
        ends_itself: bool,
    }

    impl GfxBackend for ReadCountingBackend {
        unsafe fn serve_stream(
            &self,
            read_cb: StreamReadFn,
            write_cb: StreamWriteFn,
            user_data: *mut c_void,
        ) -> Result<(), String> {
            let ender = self.ends_itself.then(|| {
                let user = user_data as usize;
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(200));
                    // SAFETY: the stream's context lives until this thread is joined below.
                    unsafe { write_cb(user as *mut c_void, std::ptr::null(), 0) }
                })
            });
            let mut buf = [0u8; 64];
            loop {
                let n = read_cb(user_data, buf.as_mut_ptr() as *mut c_void, buf.len());
                self.reads.lock().unwrap().push(n);
                if n < 0 {
                    break;
                }
                if n > 0 {
                    let resp = b"pong";
                    write_cb(user_data, resp.as_ptr() as *const c_void, resp.len());
                }
            }
            if let Some(ender) = ender {
                assert_eq!(ender.join().unwrap(), 0);
            }
            Ok(())
        }

        unsafe fn process_pipe(
            &self,
            _: StreamReadFn,
            _: StreamWriteFn,
            _: *mut c_void,
        ) -> Result<(), String> {
            Ok(())
        }

        fn on_process_create(&self) -> u64 {
            1
        }

        fn on_process_destroy(&self, _: u64) {}
    }

    #[test]
    fn nfr3_an_idle_guest_stream_wakes_no_read_until_the_guest_sends() {
        let backend = Arc::new(ReadCountingBackend::default());
        let adapter = GfxstreamAdapter::with_backend(backend.clone());

        let (mut server, mut client) = memory::pair();
        let client_thread = std::thread::spawn(move || {
            let mut conn = client.connect(Duration::from_secs(1)).expect("connect");
            // The guest says nothing for a while, as a dozing guest's processes do.
            std::thread::sleep(Duration::from_millis(400));
            conn.send(b"ping").expect("send ping");
            let reply = conn.recv(Some(Duration::from_secs(5))).expect("recv reply");
            assert_eq!(reply, b"pong");
            conn.close();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        adapter
            .serve_stream(GraphicsStreamKind::Command, conn)
            .unwrap();
        client_thread.join().expect("client thread join");
        // One read waited the whole silence and got the guest's bytes; the next ended with the
        // stream. No read came back empty-handed to be asked again.
        assert_eq!(*backend.reads.lock().unwrap(), vec![4, -1]);
    }

    #[test]
    fn nfr3_the_renderer_ending_a_stream_ends_the_read_that_waits_for_the_guest() {
        let backend = Arc::new(ReadCountingBackend {
            ends_itself: true,
            ..Default::default()
        });
        let adapter = GfxstreamAdapter::with_backend(backend.clone());

        let (mut server, mut client) = memory::pair();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let client_thread = std::thread::spawn(move || {
            let _conn = client.connect(Duration::from_secs(1)).expect("connect");
            // The guest sends nothing and keeps its end open until the test is over.
            let _ = done_rx.recv();
        });

        let conn = server.accept(Some(Duration::from_secs(1))).expect("accept");
        let started = Instant::now();
        adapter
            .serve_stream(GraphicsStreamKind::Command, conn)
            .unwrap();
        // The read the renderer's write of nothing ended is the only one.
        assert_eq!(*backend.reads.lock().unwrap(), vec![-1]);
        assert!(started.elapsed() < Duration::from_secs(5));
        let _ = done_tx.send(());
        client_thread.join().expect("client thread join");
    }

    /// What the fake `dsa_gfx_select_gpu` was last called with.
    type Selected = (u32, Option<[u8; 8]>, Option<String>);
    static SELECTED: Mutex<Option<Selected>> = Mutex::new(None);

    unsafe extern "C" fn fake_select_gpu(rule: u32, luid: *const u8, name: *const c_char) -> c_int {
        let luid = (!luid.is_null()).then(|| {
            let mut bytes = [0u8; 8];
            std::ptr::copy_nonoverlapping(luid, bytes.as_mut_ptr(), 8);
            bytes
        });
        let name = (!name.is_null()).then(|| CStr::from_ptr(name).to_string_lossy().into_owned());
        *SELECTED.lock().unwrap() = Some((rule, luid, name));
        0
    }

    #[test]
    fn pr3_the_render_gpu_request_reaches_the_backend() {
        let luid = Luid([1, 2, 3, 4, 5, 6, 7, 8]);
        let cases = [
            (GpuRequest::Luid(luid), (GPU_LUID, Some(luid.0), None)),
            (GpuRequest::Integrated, (GPU_INTEGRATED, None, None)),
            (GpuRequest::Discrete, (GPU_DISCRETE, None, None)),
            (
                GpuRequest::Named("RTX".into()),
                (GPU_NAME, None, Some("RTX".to_string())),
            ),
        ];
        for (request, expected) in cases {
            *SELECTED.lock().unwrap() = None;
            assert_eq!(unsafe { select_gpu(Some(fake_select_gpu), &request) }, None);
            assert_eq!(SELECTED.lock().unwrap().clone(), Some(expected));
        }

        // Nothing asked: the backend is not called.
        *SELECTED.lock().unwrap() = None;
        assert_eq!(
            unsafe { select_gpu(Some(fake_select_gpu), &GpuRequest::Ranking) },
            None
        );
        assert_eq!(*SELECTED.lock().unwrap(), None);

        // A backend that cannot be asked says so, for the log.
        let note = unsafe { select_gpu(None, &GpuRequest::Discrete) }.unwrap();
        assert!(note.contains("ranks the GPUs itself"));
    }

    #[test]
    fn pr3_the_renderer_reports_its_gpu_and_whether_it_was_asked_for() {
        let mut info = GpuInfo {
            name: [0; 256],
            device_type: 1,
            luid: [0x8a, 0x4e, 0x01, 0, 0, 0, 0, 0],
            luid_valid: 1,
            preference_matched: 1,
        };
        let name = b"Intel(R) Arc(TM) Graphics";
        info.name[..name.len()].copy_from_slice(name);
        let gpu = renderer_gpu(&info);
        assert_eq!(gpu.name, "Intel(R) Arc(TM) Graphics");
        assert_eq!(gpu.luid, Some(Luid::from_parts(0x0001_4e8a, 0)));
        assert_eq!(gpu.matched, Some(true));

        info.luid_valid = 0;
        info.preference_matched = 0;
        let gpu = renderer_gpu(&info);
        assert_eq!(gpu.luid, None);
        assert_eq!(gpu.matched, Some(false));

        info.preference_matched = -1;
        assert_eq!(renderer_gpu(&info).matched, None);
    }

    #[test]
    fn nfr2_the_renderers_memory_count_is_read_by_kind() {
        let stats = MemoryStats {
            device_local_bytes: 64 << 20,
            host_visible_bytes: 8 << 20,
            imported_bytes: 2 << 20,
            largest_bytes: 16 << 20,
            device_local_count: 9,
            host_visible_count: 2,
            imported_count: 1,
            guest_processes: 5,
        };
        let memory = renderer_memory(&stats);
        assert_eq!(memory.device_local_kb, 64 * 1024);
        assert_eq!(memory.host_visible_kb, 8 * 1024);
        assert_eq!(memory.imported_kb, 2 * 1024);
        assert_eq!(memory.largest_kb, 16 * 1024);
        assert_eq!(
            (
                memory.device_local_count,
                memory.host_visible_count,
                memory.imported_count
            ),
            (9, 2, 1)
        );
        assert_eq!(memory.guest_processes, 5);
        // The layout matches the backend's `dsa_gfx_memory_stats`: four 64-bit sizes, then
        // three counts and the process count.
        assert_eq!(std::mem::size_of::<MemoryStats>(), 48);
    }

    #[test]
    fn nfr1_the_renderers_memory_is_read_by_owner() {
        let owners = MemoryOwners {
            renderer_bytes: [300 << 20, 0, 159 << 20],
            guest_bytes: [104 << 20, 116 << 20, 0],
            largest_guest_device_bytes: [60 << 20, 40 << 20, 0, 0],
            renderer_count: [120, 0, 126],
            guest_count: [49, 56, 0],
            guest_devices: 10,
            _reserved: 0,
        };
        let read = renderer_owners(&owners);
        assert_eq!(read.renderer[0].kb, 300 * 1024);
        assert_eq!(read.renderer[2].count, 126);
        assert_eq!(read.guests[1].kb, 116 * 1024);
        assert_eq!(read.guest_devices, 10);
        assert_eq!(read.largest_guest_devices_kb, [60 * 1024, 40 * 1024, 0, 0]);
        // The layout matches the backend's `dsa_gfx_memory_owners`: ten 64-bit sizes, then
        // six counts, the device count and a spare.
        assert_eq!(std::mem::size_of::<MemoryOwners>(), 112);
    }

    #[test]
    fn nfr1_a_guest_device_is_read_with_its_process_and_imports() {
        let mut raw = GuestDeviceRaw {
            bytes: [10 << 20, 20 << 20, 30 << 20],
            color_buffer_import_bytes: 12 << 20,
            grant_bytes: 18 << 20,
            color_buffer_imports: 3,
            grants: 5,
            pid: 4321,
            ..Default::default()
        };
        raw.name[..11].copy_from_slice(b"com.example");
        let device = guest_device(&raw);
        assert_eq!(device.name, "com.example");
        assert_eq!(device.pid, 4321);
        assert_eq!(device.kb, 60 * 1024);
        assert_eq!(device.color_buffers.count, 3);
        assert_eq!(device.grants.kb, 18 * 1024);
        // The layout matches the backend's `dsa_gfx_guest_device`: six 64-bit values, six
        // 32-bit values and a 56-byte name.
        assert_eq!(std::mem::size_of::<GuestDeviceRaw>(), 128);
    }
}
