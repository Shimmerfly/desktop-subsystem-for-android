//! Giving back the memory the window manager is not using while no task window is shown.
//!
//! The window manager holds every task's frames. While windows are shown
//! that memory is in use; once the last one has closed or been minimized, most of it is not,
//! but Windows takes it back only when it runs short, so until then it counts as the window
//! manager's. As soon as no task window is shown ([`IdleTrim`]), the window manager asks the GPU
//! driver to free what it keeps for its device beyond live resources, decommits the free memory
//! of every heap in the process (heaps keep freed blocks committed for the next allocation, so
//! a window's worth of freed buffers would otherwise stay charged to the process), and empties
//! its working set: pages it touches again come back on their own, and the rest go to the
//! standby list, free for anything else on the host. Emptying the working set alone frees
//! nothing: the pages stay committed, only paged out. The renderer itself stays: the guest's
//! surfaces live in it, and a window that opens again shows at once.
//!
//! While no window is shown that happens again only on an event: Windows says physical memory
//! is low (its low-memory resource notification, waited on by the system thread pool:
//! [`LowMemoryWatch`]), or the window manager let go of something large (a video decoder, a
//! widget removed). Nothing wakes the trim on a timer while Android dozes.
//!
//! While windows are shown, everything above goes back as well, the working set and the
//! renderer's included, twice: once a window's start has settled
//! ([`SETTLED_TRIM_DELAY`] after it opened or the windows were shown again), and whenever the
//! shown windows are still. A start touches far more than the frames after it (the splash, the
//! first buffers, the renderer's new Vulkan device for the app and its pipelines), and a still
//! window touches nothing; what the next frame needs comes back from the standby list.
//!
//! Otherwise, the GPU driver's spare memory and the default heap's free memory go back and the
//! working set stays, only on an event that makes memory free to give back or wanted: when
//! Windows says memory is low, and a few seconds after the window manager let go of something
//! (a task window closed or was minimized and its swapchains went, a swapchain or frame texture
//! was made again smaller, a video decoder closed or its stream went idle, a widget was
//! removed). What those free goes into the heap and the driver, which keep it committed until
//! asked to give it back. Nothing gives back on a timer while windows are shown: windows that
//! keep drawing free nothing until something lets go, and that says so
//! ([`Gpu::let_go`]). With each give-back the pages of the video pictures shared with the
//! guest that no picture holds now go back as well: they are mapped memory, in the working set
//! but not in the private commit, and a player kept open otherwise held every page its slots
//! ever reached.
//!
//! [`Gpu::let_go`]: super::gpu::Gpu::let_go
//!
//! [`SETTLED_TRIM_DELAY`]: dsa_host_core::memory::SETTLED_TRIM_DELAY
//!
//! Each give-back logs what the process still holds (working set, private commit and GPU
//! memory) and its committed memory by owner (`committed`), so a log shows where the window
//! manager's memory goes. The graphics renderer runs in its own process (`dsa-gfx`): it is asked
//! to give back what it does not use at the same moment, and its own line says what it holds.
//! A last line puts what Windows' GPU counters say both processes use (shared and dedicated GPU
//! memory, [`gpu_counters`]) beside their private commit, which may leave GPU-only allocations
//! out.
//!
//! [`gpu_counters`]: super::gpu_counters
//!
//! Once Android has stopped (not dozing: [`SharedPresence`] says when), the window manager
//! holds nothing for it: the renderer process has ended, and the Direct3D device the task
//! windows' textures were made on goes too ([`Gpu::park`]), with the driver's memory for it.
//! The heap's free memory and the working set go back after it. The next app that opens
//! starts Android, the renderer starts with it, and the device is made again when the first
//! window or frame needs it.
//!
//! While Android runs or dozes, the device goes as well once no task window has existed for a
//! few seconds ([`IdleDevice`]): with every texture, swapchain and frame copy made on it gone,
//! the driver's memory for it (its pools mapped write-combined, the runtime's heap
//! allocations) goes with it, and the heap's free memory and the working set go back after.
//! The log says what the process held before and holds after. The next window makes the
//! device again, ahead of its first frame (`hosts`), and the log says how long that took.
//!
//! [`IdleTrim`]: dsa_host_core::memory::IdleTrim
//! [`IdleDevice`]: dsa_host_core::compositor::idle_device::IdleDevice
//! [`SharedPresence`]: dsa_host_core::android_presence::SharedPresence

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dsa_host_core::android_presence::SharedPresence;
use dsa_host_core::compositor::idle_device::{released_line, DeviceRelease, IdleDevice};
use dsa_host_core::memory::{
    committed_line, gpu_process_memory_line, held_line, GpuMemoryOf, HeldMemory, IdleTrim,
};
use dsa_host_core::queue::{Bell, Bells};
use dsa_host_core::renderer::{renderer_line, RendererProcessMemory};
use dsa_host_core::video_slots::{give_back_unused_pictures, PicturesGivenBack};
use dsa_transport::Stop;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::ProcessStatus::{
    K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::adapter::DisplayPresenter;
use super::committed;
use super::gpu_counters;
use super::log::{note, CompositorLogger};
use super::present::Gpu;

/// This process's working set and private commit, in KiB.
fn process_kb() -> Option<(u64, u64)> {
    // SAFETY: plain counters, zero until filled.
    let mut counters: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    counters.cb = size;
    // SAFETY: our own process's pseudo handle, and counters of the size given; the extended
    // counters start with the plain ones.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            size,
        )
    };
    (ok != 0).then_some((
        counters.WorkingSetSize as u64 / 1024,
        counters.PrivateUsage as u64 / 1024,
    ))
}

fn held(gpu: Option<&Gpu>) -> HeldMemory {
    let (working_set_kb, private_kb) = process_kb().unzip();
    let (gpu_local_kb, gpu_non_local_kb) = gpu.and_then(Gpu::video_memory_kb).unzip();
    HeldMemory {
        working_set_kb,
        private_kb,
        gpu_local_kb,
        gpu_non_local_kb,
    }
}

/// Empties this process's working set: for a window host whose window was just minimized,
/// which shows nothing until it is restored. The pages stay on the standby list, so a restore
/// faults them back without reading the disk unless Windows has reused them.
pub fn empty_working_set() {
    // SAFETY: our own process's pseudo handle.
    unsafe {
        K32EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Gives back what a window host holds for a window that was just minimized: the free memory
/// of every heap, and then the working set. A window host has no GPU device of its own; the
/// window manager lets the window's swapchain go and trims its own driver memory. Emptying the
/// working set alone only pages memory out: the heap decommit is what takes private commit
/// down.
pub fn give_back_minimized() {
    committed::compact_heaps();
    empty_working_set();
}

/// What the give-back said of the video pictures shared with the guest: mapped memory, which
/// the working set counts and the private commit does not. Empty while no video has played.
fn pictures_line(pictures: PicturesGivenBack) -> String {
    if pictures.touched == 0 && pictures.given_back == 0 {
        return String::new();
    }
    format!(
        ", and {} of the {} of shared picture memory the video slots had reached that no \
         picture holds now",
        mib(pictures.given_back),
        mib(pictures.touched)
    )
}

fn mib(bytes: usize) -> String {
    format!("{} MiB", bytes / (1024 * 1024))
}

/// The log line that says whose this process's committed memory is.
fn by_owner(held: &HeldMemory) -> String {
    committed_line(&committed::breakdown(
        held.private_kb,
        (held.gpu_local_kb, held.gpu_non_local_kb),
    ))
}

/// Trims the GPU driver's memory for `gpu`, decommits the free memory of every heap, empties
/// this process's working set, and logs what the process held before and holds after, and
/// whose the rest is.
pub fn give_back(
    gpu: Option<&Gpu>,
    renderer: Option<&dyn DisplayPresenter>,
    logger: Option<&CompositorLogger>,
) {
    give_back_because(gpu, renderer, logger, "no task window is shown");
}

/// [`give_back`], saying `why` in the log.
fn give_back_because(
    gpu: Option<&Gpu>,
    renderer: Option<&dyn DisplayPresenter>,
    logger: Option<&CompositorLogger>,
    why: &str,
) {
    let before = held(gpu);
    if let Some(gpu) = gpu {
        gpu.trim();
    }
    committed::compact_heaps();
    let pictures = give_back_unused_pictures();
    // SAFETY: our own process's pseudo handle.
    let emptied = unsafe { K32EmptyWorkingSet(GetCurrentProcess()) } != 0;
    let after = held(gpu);
    let message = if emptied {
        format!(
            "{why}: gave back memory not in use{}; {}",
            pictures_line(pictures),
            held_line(&before, &after)
        )
    } else {
        format!(
            "{why}, but the working set could not be emptied: {}; {}",
            std::io::Error::last_os_error(),
            held_line(&before, &after)
        )
    };
    note(logger, &message);
    note(logger, &by_owner(&after));
    // The renderer's process gives back what it does not use too, and says what it holds.
    let renderer_held = renderer.and_then(|renderer| {
        let held = renderer.give_back();
        note(logger, &renderer_line(held.as_ref()));
        held
    });
    note(logger, &gpu_line(&after, renderer_held.as_ref()));
}

/// The log line that puts what Windows' GPU counters say this process and the renderer use
/// beside their private commit, so a log shows whether GPU-only allocations sit outside the
/// private totals (on an integrated GPU they are system memory either way).
fn gpu_line(own: &HeldMemory, renderer: Option<&RendererProcessMemory>) -> String {
    let own_pid = std::process::id();
    let mut pids = vec![own_pid];
    pids.extend(renderer.map(|r| r.process_id));
    let counters = gpu_counters::gpu_process_memory(&pids);
    let gpu = |pid: u32| counters.as_ref().and_then(|c| c.get(&pid).copied());
    let mut processes = vec![GpuMemoryOf {
        name: "window manager",
        pid: own_pid,
        private_kb: own.private_kb,
        gpu: gpu(own_pid),
    }];
    if let Some(r) = renderer {
        processes.push(GpuMemoryOf {
            name: "graphics renderer",
            pid: r.process_id,
            private_kb: r.held.private_kb,
            gpu: gpu(r.process_id),
        });
    }
    gpu_process_memory_line(&processes)
}

/// Gives back the GPU driver's spare memory and the default heap's free memory while windows
/// may be shown, and logs why (`reason`), what the process held before and holds after, and
/// whose the rest is. The working set stays, so the next frame finds its pages resident.
fn give_back_spare(
    gpu: Option<&Gpu>,
    renderer: Option<&dyn DisplayPresenter>,
    logger: Option<&CompositorLogger>,
    reason: &str,
) {
    let before = held(gpu);
    if let Some(gpu) = gpu {
        gpu.trim();
    }
    committed::compact_heaps();
    let pictures = give_back_unused_pictures();
    let after = held(gpu);
    note(
        logger,
        &format!(
            "{reason}: gave back the GPU driver's spare memory and the heap's free memory{}; {}",
            pictures_line(pictures),
            held_line(&before, &after)
        ),
    );
    note(logger, &by_owner(&after));
    let renderer_held = renderer.and_then(|renderer| {
        let held = renderer.memory();
        note(logger, &renderer_line(held.as_ref()));
        held
    });
    note(logger, &gpu_line(&after, renderer_held.as_ref()));
}

/// Lets go of what the window manager holds only for a running Android, once `presence` says
/// it has stopped: the Direct3D device (when no window holds it), then the heap's free memory
/// and the working set. Done once for each stop, and again whenever a device made meanwhile
/// could be let go of: a device something still holds is let go of when the last holder goes,
/// which rings the trim ([`Gpu::ring_on_free`]).
fn release_while_stopped(
    presence: &SharedPresence,
    gpu: Option<&Gpu>,
    renderer: Option<&dyn DisplayPresenter>,
    logger: Option<&CompositorLogger>,
) {
    if !presence.settled_stopped() {
        return;
    }
    let parked = gpu.is_some_and(Gpu::park);
    if presence.release_due() || parked {
        let why = if parked {
            "Android is stopped; let go of the task windows' Direct3D device"
        } else {
            "Android is stopped"
        };
        give_back_because(gpu, renderer, logger, why);
    }
}

/// Lets go of the task windows' Direct3D device once `device` says no window has existed for
/// long enough, gives back the heap's free memory and the working set after it, and logs what
/// the process held before and holds after, and whose the rest is. The lock on `device` is held
/// until the device has gone, so a window that appears meanwhile waits and then has the device
/// made again, rather than having it let go of under its first frame.
fn release_idle_device(device: &Mutex<IdleDevice>, gpu: &Gpu, logger: Option<&CompositorLogger>) {
    let now = Instant::now();
    let mut device = device.lock().unwrap_or_else(|e| e.into_inner());
    if device.release_due(gpu.is_made(), now) != DeviceRelease::Release {
        return;
    }
    let before = held(Some(gpu));
    let released = gpu.release_idle();
    if device.release_tried(released) {
        note(
            logger,
            "no task window exists, but something made on the task windows' Direct3D device is \
             still alive, so the device stays; it goes when that does",
        );
    }
    if !released {
        return;
    }
    let idle_for = device.idle_for(now);
    // The device is gone: a window that appears from here makes a new one.
    drop(device);
    committed::compact_heaps();
    // SAFETY: our own process's pseudo handle.
    unsafe {
        K32EmptyWorkingSet(GetCurrentProcess());
    }
    let after = held(Some(gpu));
    note(
        logger,
        &released_line(idle_for, &held_line(&before, &after)),
    );
    note(logger, &by_owner(&after));
}

/// Follows Windows' word that physical memory is low (`CreateMemoryResourceNotification`),
/// through waits the system thread pool keeps, so no thread of this process waits or looks for
/// it: each time memory turns low it sets a flag and rings the trim's bell. The low
/// notification stays set for as long as memory is low, so after it the watch waits for the
/// high one (memory plentiful again) before it waits for the next low one: one ring for each
/// time memory runs short, not a ring for every look while it is.
pub(super) struct LowMemoryWatch {
    watch: Arc<LowWatch>,
}

/// What the thread pool's callbacks share with [`LowMemoryWatch`].
struct LowWatch {
    low: HANDLE,
    /// `None` where Windows would not make it: the watch then rings for the first low memory
    /// only, since waiting on the low notification again would ring at once, for ever.
    high: Option<HANDLE>,
    bell: Bell,
    turned_low: AtomicBool,
    waiting: Mutex<Waiting>,
}

/// The wait registered now. Its callback holds one reference to the [`LowWatch`]
/// (`context`, from `Arc::into_raw`); whoever takes `pending` gives that reference back.
struct Waiting {
    pending: Option<Pending>,
    ended: bool,
}

struct Pending {
    wait: usize,
    context: usize,
    /// Whether it waits for the low notification (else the high one).
    low: bool,
}

// SAFETY: the handles are kernel objects any thread may wait on and close; the rest is behind
// atomics and a lock.
unsafe impl Send for LowWatch {}
unsafe impl Sync for LowWatch {}

/// Registers a one-time wait on `watch`'s low or high notification. The callback's reference
/// is one more on `watch`, given back by whoever takes the wait from `pending`.
///
/// # Safety
///
/// `watch` comes from `Arc::into_raw` or `Arc::as_ptr` of a live `Arc<LowWatch>`.
unsafe fn register_memory_wait(watch: *const LowWatch, low: bool) -> Option<Pending> {
    use windows_sys::Win32::System::Threading::{
        RegisterWaitForSingleObject, INFINITE, WT_EXECUTEONLYONCE,
    };
    // SAFETY: the caller's live watch.
    let object = if low {
        unsafe { (*watch).low }
    } else {
        unsafe { (*watch).high? }
    };
    // SAFETY: the callback's own reference, given back by whoever takes the wait.
    unsafe { Arc::increment_strong_count(watch) };
    let mut wait: HANDLE = std::ptr::null_mut();
    // SAFETY: a notification handle that lives as long as the watch, a callback of the right
    // signature, and a context that holds its own reference.
    let registered = unsafe {
        RegisterWaitForSingleObject(
            &mut wait,
            object,
            Some(memory_signaled),
            watch as *const std::ffi::c_void,
            INFINITE,
            WT_EXECUTEONLYONCE,
        )
    } != 0;
    if !registered {
        // SAFETY: the reference taken above, which no callback holds.
        unsafe { Arc::decrement_strong_count(watch) };
        return None;
    }
    Some(Pending {
        wait: wait as usize,
        context: watch as usize,
        low,
    })
}

/// The thread pool's callback: the notification a wait was registered on is set.
unsafe extern "system" fn memory_signaled(context: *mut std::ffi::c_void, _timed_out: bool) {
    use windows_sys::Win32::System::Threading::UnregisterWaitEx;
    let watch = context as *const LowWatch;
    // SAFETY: the reference this wait's registration took, alive until given back below or
    // by the watch's drop.
    let shared = unsafe { &*watch };
    let mut waiting = shared.waiting.lock().unwrap_or_else(|e| e.into_inner());
    // The watch's drop took it: the reference is the drop's to give back.
    let Some(pending) = waiting.pending.take() else {
        return;
    };
    // The one-time wait is done; this frees it without waiting for this callback.
    // SAFETY: the wait this callback belongs to, unregistered once.
    unsafe { UnregisterWaitEx(pending.wait as HANDLE, std::ptr::null_mut()) };
    if !waiting.ended {
        if pending.low {
            shared.turned_low.store(true, Ordering::SeqCst);
            shared.bell.ring();
        }
        // SAFETY: this callback's reference keeps the watch alive here.
        waiting.pending = unsafe { register_memory_wait(watch, !pending.low) };
    }
    drop(waiting);
    // SAFETY: this registration's reference, given back once.
    unsafe { Arc::decrement_strong_count(watch) };
}

impl LowMemoryWatch {
    /// Starts following low memory for `bell`. `None`, said in the log, where Windows makes no
    /// low-memory notification or the wait cannot be registered: the give-back then comes
    /// only on the other events.
    pub(super) fn start(bell: &Bell, logger: Option<&CompositorLogger>) -> Option<LowMemoryWatch> {
        use windows_sys::Win32::System::Memory::{
            CreateMemoryResourceNotification, HighMemoryResourceNotification,
            LowMemoryResourceNotification,
        };
        // SAFETY: plain calls that return a handle or null.
        let low = unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) };
        if low.is_null() {
            note(
                logger,
                &format!(
                    "Windows' low-memory notification is not there, so the window manager gives \
                     memory back only when it lets go of something: {}",
                    std::io::Error::last_os_error()
                ),
            );
            return None;
        }
        // SAFETY: as above.
        let high = unsafe { CreateMemoryResourceNotification(HighMemoryResourceNotification) };
        if high.is_null() {
            note(
                logger,
                "Windows' high-memory notification is not there, so the window manager gives \
                 memory back for the first low memory only",
            );
        }
        let watch = Arc::new(LowWatch {
            low,
            high: (!high.is_null()).then_some(high),
            bell: bell.clone(),
            turned_low: AtomicBool::new(false),
            waiting: Mutex::new(Waiting {
                pending: None,
                ended: false,
            }),
        });
        {
            let mut waiting = watch.waiting.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: a live Arc, which the registration's own reference keeps alive.
            waiting.pending = unsafe { register_memory_wait(Arc::as_ptr(&watch), true) };
            if waiting.pending.is_none() {
                note(
                    logger,
                    &format!(
                        "the wait for Windows' low-memory notification cannot be registered, so \
                         the window manager gives memory back only when it lets go of something: \
                         {}",
                        std::io::Error::last_os_error()
                    ),
                );
                return None;
            }
        }
        Some(LowMemoryWatch { watch })
    }

    /// Whether memory turned low since the last call.
    fn take(&self) -> bool {
        self.watch.turned_low.swap(false, Ordering::SeqCst)
    }
}

impl Drop for LowMemoryWatch {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Threading::UnregisterWaitEx;
        let pending = {
            let mut waiting = self.watch.waiting.lock().unwrap_or_else(|e| e.into_inner());
            waiting.ended = true;
            waiting.pending.take()
        };
        if let Some(pending) = pending {
            // SAFETY: the wait registered last; INVALID_HANDLE_VALUE returns only after a
            // callback under way has finished, and that callback, finding no pending wait,
            // leaves the reference to this drop.
            unsafe {
                UnregisterWaitEx(pending.wait as HANDLE, INVALID_HANDLE_VALUE);
                Arc::decrement_strong_count(pending.context as *const LowWatch);
            }
        }
    }
}

impl Drop for LowWatch {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        // SAFETY: the notifications made in `start`, closed once, after every wait on them.
        unsafe {
            CloseHandle(self.low);
            if let Some(high) = self.high {
                CloseHandle(high);
            }
        }
    }
}

/// What the trim gives back memory of: the task windows' devices, the renderer process,
/// whether Android runs (`None` where the window manager does not follow it), and whether any
/// task window exists, which says when the devices go while Android runs (`None`: they stay).
pub struct Holdings {
    pub gpu: Option<Arc<Gpu>>,
    pub renderer: Option<Arc<dyn DisplayPresenter>>,
    pub presence: Option<Arc<SharedPresence>>,
    pub device: Option<Arc<Mutex<IdleDevice>>>,
}

/// What wakes the trim besides its own deadlines: `wake` is rung where what it follows changes
/// (a task, the windows shown or the windows that exist, a video decoder let go of, which also
/// sets `let_go`), `presence` and `gpu` ring it themselves (a change of Android's state, a
/// device made, the last holder of a device let go of), `wake_on_next_frame` asks for the next
/// frame once the quiet trim was taken, and `ring_when_still` asks to be rung once no frame
/// has come for [`QUIET_TRIM_DELAY`]; it says whether that alarm is in place. `quiet_for` says
/// how long ago the last frame arrived.
///
/// [`QUIET_TRIM_DELAY`]: dsa_host_core::memory::QUIET_TRIM_DELAY
pub struct Wakes {
    pub wake: Arc<Bells>,
    pub quiet_for: Box<dyn Fn() -> Duration + Send>,
    pub wake_on_next_frame: Box<dyn Fn(&Bell) + Send>,
    pub ring_when_still: Box<dyn Fn(&Bell) -> bool + Send>,
    pub let_go: Arc<AtomicBool>,
}

/// Gives memory back whenever `idle`, `presence` or the idle device says so, until `stop`
/// comes. Between give-backs the thread sleeps until the earliest moment one can be due, or
/// until what it follows changes ([`Wakes`]); with nothing due it sleeps until a change. Once
/// windows shown are still, or their start has settled, the working set goes back with the
/// rest, here and in the renderer, and the next frame brings back what it touches. When the
/// window manager let go of something (a task window's swapchains or frame texture, a video
/// decoder, a removed widget's window), what that freed goes back a few seconds later, whether
/// or not windows are shown; when Windows says memory is low, a give-back follows at once. With
/// nothing of that happening, and once the windows shown have settled and are still or keep
/// drawing, the thread sleeps with no time limit.
pub fn run(
    idle: Arc<Mutex<IdleTrim>>,
    held: Holdings,
    wakes: Wakes,
    stop: Stop,
    logger: Option<Arc<CompositorLogger>>,
) {
    let Holdings {
        gpu,
        renderer,
        presence,
        device,
    } = held;
    let Wakes {
        wake,
        quiet_for,
        wake_on_next_frame,
        ring_when_still,
        let_go,
    } = wakes;
    let bell = Bell::new();
    wake.add(bell.clone());
    if let Some(presence) = &presence {
        presence.ring_on_change(&bell);
    }
    if let Some(gpu) = &gpu {
        gpu.ring_on_make(&bell);
        gpu.ring_on_free(&bell);
        // A swapchain or frame texture that goes or shrinks says so.
        gpu.ring_on_let_go(&bell);
    }
    // Frames that keep coming wake nothing: the alarm rings once they have stopped.
    let alarm = ring_when_still(&bell);
    let low_memory = LowMemoryWatch::start(&bell, logger.as_deref());
    // The stop closes the bell, which ends the wait; a closed bell is let go by whoever rings.
    let _closing = stop.close_on_stop(bell.closer());
    let mut seen = 0;
    loop {
        if let (Some(gpu), Some(device)) = (&gpu, &device) {
            if gpu.take_freed() {
                device
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .holders_gone();
            }
        }
        if let Some(presence) = &presence {
            release_while_stopped(
                presence,
                gpu.as_deref(),
                renderer.as_deref(),
                logger.as_deref(),
            );
        }
        if let (Some(gpu), Some(device)) = (&gpu, &device) {
            release_idle_device(device, gpu, logger.as_deref());
        }
        let quiet = quiet_for();
        let low = low_memory.as_ref().is_some_and(LowMemoryWatch::take);
        let surfaces_let_go = gpu.as_ref().is_some_and(|gpu| gpu.take_let_go());
        let (due, settled_due, quiet_due, spare_due) = {
            let mut idle = idle.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if let_go.swap(false, Ordering::SeqCst) | surfaces_let_go {
                idle.let_go(now);
            }
            if low {
                idle.memory_low();
            }
            let spare_due = idle.spare_due(now);
            (
                idle.due(now),
                idle.settled_due(now),
                idle.quiet_due(quiet),
                spare_due,
            )
        };
        if due && low {
            give_back_because(
                gpu.as_deref(),
                renderer.as_deref(),
                logger.as_deref(),
                "no task window is shown and Windows says memory is low",
            );
        } else if due {
            give_back(gpu.as_deref(), renderer.as_deref(), logger.as_deref());
        } else if settled_due {
            // What the start of the windows shown touched goes, in this process and the
            // renderer's; what their frames touch comes back with the next one.
            give_back_because(
                gpu.as_deref(),
                renderer.as_deref(),
                logger.as_deref(),
                "the shown windows' start has settled",
            );
        } else if quiet_due {
            // A still window touches nothing until its next frame, which brings back what it
            // needs from the standby list.
            give_back_because(
                gpu.as_deref(),
                renderer.as_deref(),
                logger.as_deref(),
                "the shown windows are still",
            );
        } else if spare_due {
            give_back_spare(
                gpu.as_deref(),
                renderer.as_deref(),
                logger.as_deref(),
                if low {
                    "Windows says memory is low"
                } else {
                    "the window manager let go of something (a task window, a swapchain, a video \
                     decoder or a widget)"
                },
            );
        }

        // The earliest moment anything can be due without a change, which rings the bell.
        let now = Instant::now();
        let (next_idle, waits_for_a_frame) = {
            let idle = idle.lock().unwrap_or_else(|e| e.into_inner());
            let quiet = (!alarm).then(&quiet_for);
            (idle.next_due(now, quiet), idle.waits_for_a_frame())
        };
        let next_device = match (&gpu, &device) {
            (Some(gpu), Some(device)) => device
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .next_due(gpu.is_made()),
            _ => None,
        };
        let next_release = presence.as_ref().and_then(|p| p.release_at());
        let deadline = [next_idle, next_device, next_release]
            .into_iter()
            .flatten()
            .min();
        if waits_for_a_frame {
            wake_on_next_frame(&bell);
            // A frame that came while the quiet trim ran started the next quiet stretch
            // already: it is looked at now rather than at the frame after it.
            if quiet_for() < quiet {
                bell.ring();
            }
        }
        if !bell.wait_until(&mut seen, deadline) {
            return;
        }
    }
}
