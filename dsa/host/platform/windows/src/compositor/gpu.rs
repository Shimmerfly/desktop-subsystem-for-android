//! The window manager's Direct3D 11 devices, and the textures task frames arrive in.
//!
//! The window manager makes a [`SharedTexture`] for each task window and the renderer copies
//! the task's frame into it on the GPU. The window manager then copies each frame from there
//! into the window's swapchain (`surfaces`), so the app window programs make no Direct3D
//! device of their own. A GPU reset removes the devices, and [`Gpu`] makes new ones.
//!
//! Once no task window has existed for a while ([`IdleDevice`]), the devices are let go of
//! ([`Gpu::release_idle`]): every texture, swapchain and frame copy made on them holds them,
//! so they go only when all of those have, and the driver frees what it kept for them. The
//! next window has them made again, ahead of its first frame when it can
//! ([`Gpu::prepare`]), and the log says how long that took.
//!
//! [`IdleDevice`]: dsa_host_core::compositor::idle_device::IdleDevice

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use dsa_host_core::compositor::idle_device::remade_line;
use dsa_host_core::queue::{Bell, Bells};

use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE, HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Device4, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_RESOURCE_MISC_SHARED,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIAdapter, IDXGIAdapter3, IDXGIDevice, IDXGIDevice3, IDXGIFactory2,
    IDXGIFactory4, IDXGIResource1, DXGI_CREATE_FACTORY_FLAGS, DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
    DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, DXGI_SHARED_RESOURCE_READ,
    DXGI_SHARED_RESOURCE_WRITE,
};

use super::device_recovery::{Held, MakeDevices, Recovering, Removable};

thread_local! {
    /// Set on a thread that makes the devices ahead of a window's first frame
    /// ([`Gpu::prepare`]), so the log can say which it was.
    static AHEAD: Cell<bool> = const { Cell::new(false) };
}

/// Where a line about the devices goes.
type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// Who is told when the devices are made or a GPU reset removes them, so the window manager
/// looks at them then rather than asking them on a timer.
#[derive(Default)]
pub(super) struct Changes(Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>);

impl Changes {
    fn add(&self, changed: Arc<dyn Fn() + Send + Sync>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(changed);
    }

    fn ring(&self) {
        let told = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for changed in told {
            changed();
        }
    }
}

/// Who hears that something made on the devices let memory go: a task window's frame texture,
/// a swapchain, or a copy of a frame. The driver and the heaps keep what they freed committed
/// for the next allocation, so the trim gives it back a few seconds later; it hears it here
/// rather than looking on a timer.
#[derive(Default)]
pub(super) struct LetGo {
    /// Set when something let go, until [`Gpu::take_let_go`] reads it.
    flag: AtomicBool,
    bells: Bells,
}

impl LetGo {
    /// Something let go: rings the bells when the flag was not already set, so a burst of
    /// let-gos (every swapchain of a window that closed) wakes the trim once.
    pub(super) fn ring(&self) {
        if !self.flag.swap(true, Ordering::SeqCst) {
            self.bells.ring();
        }
    }
}

/// `make`, timed: when the devices are made again after [`Gpu::release_idle`] let them go,
/// `log` is told how long it took. Each make rings `made` and tells `changes`.
fn timed(
    make: impl Fn() -> Result<Devices, String> + Send + Sync + 'static,
    released: Arc<AtomicBool>,
    made: Arc<Bells>,
    changes: Arc<Changes>,
    log: Option<Log>,
) -> MakeDevices<Devices> {
    Box::new(move || {
        let started = Instant::now();
        let devices = make()?;
        if released.swap(false, Ordering::SeqCst) {
            if let Some(log) = &log {
                log(&remade_line(started.elapsed(), AHEAD.with(Cell::get)));
            }
        }
        made.ring();
        changes.ring();
        Ok(devices)
    })
}

/// The event Direct3D sets when the driver removes a device (a GPU reset, a driver update, the
/// GPU taken away), waited for on Windows' thread pool, which then tells the device's
/// [`Changes`]. Dropping it ends the wait, after a callback under way has returned.
struct RemovedWatch {
    device: ID3D11Device4,
    cookie: u32,
    event: windows_sys::Win32::Foundation::HANDLE,
    wait: windows_sys::Win32::Foundation::HANDLE,
    changes: *const Changes,
}

// SAFETY: the device is free-threaded, the handles are kernel handles, and `changes` is an
// `Arc` this owns, only read.
unsafe impl Send for RemovedWatch {}
unsafe impl Sync for RemovedWatch {}

/// The thread pool's callback: the device was removed.
unsafe extern "system" fn device_removed(context: *mut std::ffi::c_void, _timed_out: bool) {
    // SAFETY: the `Changes` the watch holds, which lives until the wait is unregistered and
    // every callback has returned.
    let changes = unsafe { &*(context as *const Changes) };
    changes.ring();
}

impl RemovedWatch {
    /// Follows `device`'s removal, telling `changes`. `None` when the system cannot say (a
    /// Direct3D 11 runtime older than 11.4): the device is then asked at each look, and a
    /// failed call on it finds the removal as it always did.
    fn start(device: &ID3D11Device, changes: &Arc<Changes>) -> Option<RemovedWatch> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            CreateEventW, RegisterWaitForSingleObject, INFINITE, WT_EXECUTEONLYONCE,
        };
        let device = device.cast::<ID3D11Device4>().ok()?;
        // SAFETY: an unnamed auto-reset event, not signalled.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            return None;
        }
        // SAFETY: an event this owns; Direct3D sets it when the device is removed.
        let cookie = match unsafe {
            device.RegisterDeviceRemovedEvent(windows::Win32::Foundation::HANDLE(event))
        } {
            Ok(cookie) => cookie,
            Err(_) => {
                // SAFETY: the event created above.
                unsafe { CloseHandle(event) };
                return None;
            }
        };
        let changes = Arc::into_raw(Arc::clone(changes));
        let mut wait = std::ptr::null_mut();
        // SAFETY: a valid event, a callback of the right signature and a context that outlives
        // the wait (released in Drop, after the wait is unregistered).
        let registered = unsafe {
            RegisterWaitForSingleObject(
                &mut wait,
                event,
                Some(device_removed),
                changes as *const std::ffi::c_void,
                INFINITE,
                WT_EXECUTEONLYONCE,
            )
        } != 0;
        if !registered {
            // SAFETY: what was made above, which nothing else holds.
            unsafe {
                device.UnregisterDeviceRemoved(cookie);
                CloseHandle(event);
                drop(Arc::from_raw(changes));
            }
            return None;
        }
        Some(RemovedWatch {
            device,
            cookie,
            event,
            wait,
            changes,
        })
    }
}

impl Drop for RemovedWatch {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Threading::UnregisterWaitEx;
        // SAFETY: the wait, registration and event `start` made, each ended once.
        // INVALID_HANDLE_VALUE returns only after a callback under way has finished, so the
        // context is free after it.
        unsafe {
            UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE);
            self.device.UnregisterDeviceRemoved(self.cookie);
            CloseHandle(self.event);
            drop(Arc::from_raw(self.changes));
        }
    }
}

fn failed(what: &str, error: windows::core::Error) -> String {
    format!("{what}: {error}")
}

/// One set of devices: the Direct3D 11 device and the DXGI factory. A GPU reset removes them,
/// and [`Gpu`] makes a new set.
pub struct Devices {
    pub(super) device: ID3D11Device,
    pub(super) context: Mutex<ID3D11DeviceContext>,
    pub(super) factory: IDXGIFactory2,
    /// Whether the device is on the GPU the renderer named; frames cannot cross GPUs.
    on_renderer_gpu: bool,
    /// Tells the window manager when the driver removes the device.
    _removed: Option<RemovedWatch>,
}

// SAFETY: the Direct3D 11 device and the DXGI factory are free-threaded. The immediate
// context is used only under its lock.
unsafe impl Send for Devices {}
unsafe impl Sync for Devices {}

impl Removable for Devices {
    fn removed(&self) -> Option<i32> {
        // SAFETY: a plain COM call with no arguments, which the device answers at any time.
        unsafe { self.device.GetDeviceRemovedReason() }
            .err()
            .map(|error| error.code().0)
    }
}

/// The devices a process shows or shares frames with, made again after a GPU reset.
pub struct Gpu {
    devices: Recovering<Devices>,
    /// Set when the devices were let go of while no window existed; the next make says how
    /// long it took.
    released: Arc<AtomicBool>,
    /// Rung each time devices are made, for the trim, which lets go of them again while
    /// Android is stopped or no window exists.
    made: Arc<Bells>,
    /// Told when devices are made or removed.
    changes: Arc<Changes>,
    /// Told when something made on the devices let memory go ([`Gpu::let_go`]).
    let_go: Arc<LetGo>,
}

impl Gpu {
    /// Says that something made on the devices let memory go (a swapchain, a frame texture, a
    /// frame copy), for the trim, which gives back what the driver and the heaps keep of it.
    pub fn let_go(&self) {
        self.let_go.ring();
    }

    /// Rings `bell` each time something made on the devices lets memory go
    /// ([`let_go`](Self::let_go)), once for each [`take_let_go`](Self::take_let_go).
    pub fn ring_on_let_go(&self, bell: &Bell) {
        self.let_go.bells.add(bell.clone());
    }

    /// Whether something made on the devices let memory go since the last call.
    pub fn take_let_go(&self) -> bool {
        self.let_go.flag.swap(false, Ordering::SeqCst)
    }

    /// Creates the devices on the GPU `luid` names (the renderer's), else on the default
    /// GPU, else on the software rasteriser. A GPU reset makes them again the same way.
    pub fn new(luid: Option<[u8; 8]>) -> Result<Arc<Gpu>, String> {
        let released = Arc::new(AtomicBool::new(false));
        let made = Arc::new(Bells::default());
        let changes = Arc::new(Changes::default());
        let removed = Arc::clone(&changes);
        let devices = Recovering::new(timed(
            move || Devices::new(luid, &removed),
            Arc::clone(&released),
            Arc::clone(&made),
            Arc::clone(&changes),
            None,
        ))?;
        Ok(Arc::new(Gpu {
            devices,
            released,
            made,
            changes,
            let_go: Arc::default(),
        }))
    }

    /// Rings `bell` each time devices are made from now on.
    pub fn ring_on_make(&self, bell: &Bell) {
        self.made.add(bell.clone());
    }

    /// Calls `changed` each time devices are made, and when the driver removes them (a GPU
    /// reset), from whichever thread found it: the window manager then asks them what
    /// happened ([`recover`](Self::recover)).
    pub fn on_change(&self, changed: Arc<dyn Fn() + Send + Sync>) {
        self.changes.add(changed);
    }

    /// Rings `bell` when the last thing made on the devices goes after a
    /// [`park`](Self::park) or [`release_idle`](Self::release_idle) found them held, so the
    /// release is tried again then.
    pub fn ring_on_free(&self, bell: &Bell) {
        self.devices.ring_on_free(bell);
    }

    /// Whether the last thing made on the devices went since the last call, after a release
    /// found them held.
    pub fn take_freed(&self) -> bool {
        self.devices.take_freed()
    }

    /// Makes no devices until a window or a frame needs them, and then on the GPU `luid` names
    /// at that moment (the renderer's, which it says once it has started). While Android is
    /// stopped the window manager then holds no Direct3D device at all; [`Gpu::park`] lets go
    /// of one it made. `log` is told when the renderer's GPU was not found.
    pub fn lazy(
        luid: Box<dyn Fn() -> Option<[u8; 8]> + Send + Sync>,
        log: Box<dyn Fn(&str) + Send + Sync>,
    ) -> Arc<Gpu> {
        let log: Log = Arc::from(log);
        let said = Arc::clone(&log);
        let released = Arc::new(AtomicBool::new(false));
        let made = Arc::new(Bells::default());
        let changes = Arc::new(Changes::default());
        let removed = Arc::clone(&changes);
        let devices = Recovering::lazy(timed(
            move || {
                let wanted = luid();
                let devices = Devices::new(wanted, &removed)?;
                if wanted.is_some() && !devices.on_renderer_gpu {
                    said("the renderer's GPU was not found; task windows may stay empty");
                }
                Ok(devices)
            },
            Arc::clone(&released),
            Arc::clone(&made),
            Arc::clone(&changes),
            Some(log),
        ));
        Arc::new(Gpu {
            devices,
            released,
            made,
            changes,
            let_go: Arc::default(),
        })
    }

    /// Whether the device is on the GPU the renderer named; frames cannot cross GPUs. `None`
    /// while no devices are made.
    pub fn on_renderer_gpu(&self) -> Option<bool> {
        self.devices.peek().map(|devices| devices.on_renderer_gpu)
    }

    /// How many times the devices were made: 1 until a GPU reset makes them again.
    pub fn generation(&self) -> u64 {
        self.devices.generation()
    }

    /// The current devices and their generation, made now when there are none.
    pub fn devices(&self) -> Result<(Arc<Held<Devices>>, u64), String> {
        self.devices.current()
    }

    /// Lets go of the devices when no window holds them, so the driver frees their memory;
    /// true when they went. The next window or frame makes new ones.
    pub fn park(&self) -> bool {
        self.devices.park()
    }

    /// Whether devices are made now.
    pub fn is_made(&self) -> bool {
        self.devices.is_made()
    }

    /// Lets go of the devices because no task window exists: the context's work is flushed
    /// first, so the resources the windows released are destroyed with the devices, and the
    /// driver frees the memory it kept for them (its command buffers, its pools mapped
    /// write-combined, the runtime's allocations). True when they went; while anything made
    /// on them (a texture, a swapchain, a frame copy) is still alive, they stay. The next
    /// window or frame makes them again, and the log says how long that took.
    pub fn release_idle(&self) -> bool {
        self.trim();
        let released = self.devices.park();
        if released {
            self.released.store(true, Ordering::SeqCst);
        }
        released
    }

    /// Makes the devices now when none are made, on the calling thread: for a window that is
    /// about to appear, so its first frame finds them ready. A window that asks meanwhile waits
    /// for these rather than making others.
    pub fn prepare(&self) -> Result<(), String> {
        if self.devices.is_made() {
            return Ok(());
        }
        AHEAD.with(|ahead| ahead.set(true));
        let made = self.devices.current().map(|_| ());
        AHEAD.with(|ahead| ahead.set(false));
        made
    }

    /// How many GPU resets had the devices made again; devices let go of while unused and
    /// made again later do not count.
    pub fn resets(&self) -> u64 {
        self.devices.resets()
    }

    /// Asks the device whether a GPU reset removed it, and makes new devices if it did.
    /// Returns why it was removed and the new generation when it made them; an error when no
    /// new ones could be made yet, which the next call tries again.
    pub fn recover(&self) -> Result<Option<(i32, u64)>, String> {
        self.devices.recover()
    }

    /// The devices of `generation` failed as removed devices do: new ones are made unless
    /// someone made them already. Returns the generation now current.
    pub fn replace(&self, generation: u64) -> Result<u64, String> {
        self.devices.replace(generation)
    }

    /// Asks the driver to free the memory it keeps for this device beyond the resources that
    /// are alive (its command buffers, caches and pools), as an app does on suspend. Called when
    /// no task window is shown; the driver makes what it needs again on the next copy.
    pub fn trim(&self) {
        if let Some(devices) = self.devices.peek() {
            devices.trim();
        }
    }

    /// The GPU memory this whole process uses on this device's GPU, in KiB: its dedicated
    /// video memory (local) and the system memory the GPU maps for it (non-local). It counts
    /// every API in the process, so the renderer's Vulkan memory is in it too.
    pub fn video_memory_kb(&self) -> Option<(u64, u64)> {
        self.devices.peek()?.video_memory_kb()
    }

    /// A texture the renderer can open by its shared handle and copy a frame into. Made on new
    /// devices when a GPU reset removed the current ones. When it goes, it says so
    /// ([`let_go`](Self::let_go)).
    pub fn shared_texture(&self, width: u32, height: u32) -> Result<SharedTexture, String> {
        let ((mut texture, devices), generation) = self
            .devices
            .with_held(|devices| {
                devices
                    .shared_texture(width, height)
                    .map(|texture| (texture, Arc::clone(devices)))
            })
            .map_err(|e| failed("creating a shared texture for a task window", e))?;
        texture.generation = generation;
        texture._devices = Some(devices);
        texture.let_go = Some(Arc::clone(&self.let_go));
        Ok(texture)
    }
}

impl Devices {
    fn new(luid: Option<[u8; 8]>, changes: &Arc<Changes>) -> Result<Devices, String> {
        // SAFETY: plain COM calls; every out pointer is a local.
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))
                .map_err(|e| failed("creating the DXGI factory", e))?;
            let adapter: Option<IDXGIAdapter> = luid.and_then(|luid| {
                let luid = LUID {
                    LowPart: u32::from_le_bytes([luid[0], luid[1], luid[2], luid[3]]),
                    HighPart: i32::from_le_bytes([luid[4], luid[5], luid[6], luid[7]]),
                };
                factory
                    .cast::<IDXGIFactory4>()
                    .ok()?
                    .EnumAdapterByLuid::<IDXGIAdapter>(luid)
                    .ok()
            });
            let on_renderer_gpu = adapter.is_some();
            let attempts: Vec<(Option<&IDXGIAdapter>, D3D_DRIVER_TYPE)> = match &adapter {
                Some(adapter) => vec![(Some(adapter), D3D_DRIVER_TYPE_UNKNOWN)],
                None => vec![
                    (None, D3D_DRIVER_TYPE_HARDWARE),
                    (None, D3D_DRIVER_TYPE_WARP),
                ],
            };
            let mut last_error = None;
            for (adapter, driver) in attempts {
                let mut device = None;
                let mut context = None;
                match D3D11CreateDevice(
                    adapter,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                ) {
                    Ok(()) => {
                        let (Some(device), Some(context)) = (device, context) else {
                            continue;
                        };
                        // The swapchains' calls and the copies of every task window run on
                        // the threads of their window hosts. The runtime serialises each call
                        // of the device and its context; the lock around the context orders
                        // the sequences of calls that must not interleave.
                        if let Ok(multithread) = context.cast::<ID3D11Multithread>() {
                            let _ = multithread.SetMultithreadProtected(true);
                        }
                        let removed = RemovedWatch::start(&device, changes);
                        return Ok(Devices {
                            device,
                            context: Mutex::new(context),
                            factory,
                            on_renderer_gpu,
                            _removed: removed,
                        });
                    }
                    Err(error) => last_error = Some(error),
                }
            }
            Err(match last_error {
                Some(error) => failed("creating the Direct3D 11 device", error),
                None => "creating the Direct3D 11 device returned no device".into(),
            })
        }
    }

    fn trim(&self) {
        let context = self.context.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: plain COM calls under the context's lock. Every copy binds nothing, so
        // clearing the context's state loses nothing a later copy needs.
        unsafe {
            context.ClearState();
            context.Flush();
            if let Ok(dxgi) = self.device.cast::<IDXGIDevice3>() {
                dxgi.Trim();
            }
        }
    }

    fn video_memory_kb(&self) -> Option<(u64, u64)> {
        // SAFETY: plain COM calls; the out structures are locals.
        unsafe {
            let adapter: IDXGIAdapter3 = self
                .device
                .cast::<IDXGIDevice>()
                .ok()?
                .GetAdapter()
                .ok()?
                .cast()
                .ok()?;
            let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let mut non_local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut non_local)
                .ok()?;
            Some((local.CurrentUsage / 1024, non_local.CurrentUsage / 1024))
        }
    }

    fn shared_texture(
        &self,
        width: u32,
        height: u32,
    ) -> Result<SharedTexture, windows::core::Error> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0)
                as u32,
        };
        // SAFETY: plain COM calls; every out pointer is a local.
        unsafe {
            let mut texture = None;
            self.device
                .CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture: ID3D11Texture2D =
                texture.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let resource: IDXGIResource1 = texture.cast()?;
            let handle = resource.CreateSharedHandle(
                None,
                DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0,
                PCWSTR::null(),
            )?;
            Ok(SharedTexture {
                _texture: texture,
                handle,
                size: (width, height),
                generation: 0,
                _devices: None,
                let_go: None,
            })
        }
    }
}

/// A texture the renderer copies a task's frame into, opening it by its shared NT handle, and
/// the window manager copies the frame out of into the task window's swapchain. The handle closes when the last reference goes.
pub struct SharedTexture {
    /// Held so the texture is this process's for as long as its handle is handed out.
    _texture: ID3D11Texture2D,
    handle: HANDLE,
    size: (u32, u32),
    /// The generation of the devices it was made on: after a GPU reset it is made again.
    generation: u64,
    /// The devices it was made on, held so they are not let go of while no window exists
    /// but this texture does; dropped after the texture.
    _devices: Option<Arc<Held<Devices>>>,
    /// Told when the texture goes (the window closed, or its frames need a new one), so the
    /// memory the driver keeps of it is given back.
    let_go: Option<Arc<LetGo>>,
}

// SAFETY: a Direct3D 11 resource may be used from any thread; the handle is a kernel handle.
unsafe impl Send for SharedTexture {}
unsafe impl Sync for SharedTexture {}

impl SharedTexture {
    /// The NT handle the texture is shared by, in this process.
    pub fn handle(&self) -> isize {
        self.handle.0 as isize
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The generation of the devices it was made on ([`Gpu::generation`]).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The texture itself, on the window manager's devices.
    pub(super) fn texture(&self) -> &ID3D11Texture2D {
        &self._texture
    }
}

impl Drop for SharedTexture {
    fn drop(&mut self) {
        // SAFETY: the handle was created for this texture and is closed once.
        unsafe {
            let _ = CloseHandle(self.handle);
        }
        if let Some(let_go) = &self.let_go {
            let_go.ring();
        }
    }
}
