//! The binder service the guest's clients (the agent and the hwcomposer) reach the daemon
//! through: `io.github.thisisthepy.dsa.channel.IChannel/default`, registered with
//! servicemanager on `/dev/binder`.
//!
//! It is written over the NDK binder (`libbinder_ndk`), which a vendor process may use. The
//! library is opened at run time rather than linked: the NDK's stub library leaves out the
//! calls that register a service and run the thread pool, which only platform code links
//! against, though the device's library has them all.
//!
//! This layer only turns transactions into calls on the [`Router`] and listener callbacks
//! into one-way transactions; what goes where is decided there.
//!
//! Before it serves anyone, it looks once whether the guest's Bluetooth HAL is registered, and
//! if so watches for its death ([`Router::bluetooth_hal_running`]): a daemon that has just
//! started again does not know what Android's stack holds through that HAL until it says.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::{Arc, OnceLock};

use crate::aidl;
use crate::router::{
    agent_caller, bluetooth_hal_caller, Delivery, Listener, ListenerId, Peer, Router,
};

/// The Bluetooth HAL's instance. servicemanager has it registered from when the HAL starts
/// serving until it exits, once the stack has let it go.
const BLUETOOTH_HAL_INSTANCE: &CStr = c"android.hardware.bluetooth.IBluetoothHci/default";

#[allow(non_camel_case_types)]
type binder_status_t = i32;
#[allow(non_camel_case_types)]
type binder_exception_t = i32;

#[repr(C)]
struct AIBinder {
    _private: [u8; 0],
}
#[repr(C)]
struct AIBinderClass {
    _private: [u8; 0],
}
#[repr(C)]
struct AParcel {
    _private: [u8; 0],
}
#[repr(C)]
struct AStatus {
    _private: [u8; 0],
}
#[repr(C)]
struct AIBinderDeathRecipient {
    _private: [u8; 0],
}

const STATUS_OK: binder_status_t = 0;
const STATUS_DEAD_OBJECT: binder_status_t = -32; // -EPIPE
const STATUS_UNKNOWN_TRANSACTION: binder_status_t = -74; // -EBADMSG
const EX_NONE: binder_exception_t = 0;
const EX_ILLEGAL_ARGUMENT: binder_exception_t = -3;
const EX_NULL_POINTER: binder_exception_t = -4;
const FLAG_ONEWAY: u32 = 0x01;
/// What a vendor process's generated code adds to each call: check the callee's stability
/// against the vendor's level rather than the system library's own.
const FLAG_PRIVATE_VENDOR: u32 = 0x1000_0000;
const RTLD_NOW: c_int = 2;

type OnCreate = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type OnDestroy = unsafe extern "C" fn(*mut c_void);
type OnTransact =
    unsafe extern "C" fn(*mut AIBinder, u32, *const AParcel, *mut AParcel) -> binder_status_t;
type ByteArrayAllocator = unsafe extern "C" fn(*mut c_void, i32, *mut *mut i8) -> bool;

#[link(name = "dl")]
extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

/// The `libbinder_ndk` calls the service makes.
#[allow(non_snake_case)]
struct Ndk {
    AIBinder_Class_define:
        unsafe extern "C" fn(*const c_char, OnCreate, OnDestroy, OnTransact) -> *mut AIBinderClass,
    AIBinder_new: unsafe extern "C" fn(*const AIBinderClass, *mut c_void) -> *mut AIBinder,
    AIBinder_markVintfStability: unsafe extern "C" fn(*mut AIBinder),
    AIBinder_associateClass: unsafe extern "C" fn(*mut AIBinder, *const AIBinderClass) -> bool,
    AIBinder_decStrong: unsafe extern "C" fn(*mut AIBinder),
    AIBinder_getCallingPid: unsafe extern "C" fn() -> i32,
    AIBinder_prepareTransaction:
        unsafe extern "C" fn(*mut AIBinder, *mut *mut AParcel) -> binder_status_t,
    AIBinder_transact: unsafe extern "C" fn(
        *mut AIBinder,
        u32,
        *mut *mut AParcel,
        *mut *mut AParcel,
        u32,
    ) -> binder_status_t,
    AIBinder_DeathRecipient_new:
        unsafe extern "C" fn(unsafe extern "C" fn(*mut c_void)) -> *mut AIBinderDeathRecipient,
    AIBinder_linkToDeath: unsafe extern "C" fn(
        *mut AIBinder,
        *mut AIBinderDeathRecipient,
        *mut c_void,
    ) -> binder_status_t,
    AParcel_delete: unsafe extern "C" fn(*mut AParcel),
    AParcel_readByteArray:
        unsafe extern "C" fn(*const AParcel, *mut c_void, ByteArrayAllocator) -> binder_status_t,
    AParcel_writeByteArray: unsafe extern "C" fn(*mut AParcel, *const i8, i32) -> binder_status_t,
    AParcel_readStrongBinder:
        unsafe extern "C" fn(*const AParcel, *mut *mut AIBinder) -> binder_status_t,
    AParcel_writeInt32: unsafe extern "C" fn(*mut AParcel, i32) -> binder_status_t,
    AParcel_readInt32: unsafe extern "C" fn(*const AParcel, *mut i32) -> binder_status_t,
    AParcel_readFloat: unsafe extern "C" fn(*const AParcel, *mut f32) -> binder_status_t,
    AParcel_writeString: unsafe extern "C" fn(*mut AParcel, *const c_char, i32) -> binder_status_t,
    AParcel_writeStatusHeader:
        unsafe extern "C" fn(*mut AParcel, *const AStatus) -> binder_status_t,
    AStatus_newOk: unsafe extern "C" fn() -> *mut AStatus,
    AStatus_fromExceptionCodeWithMessage:
        unsafe extern "C" fn(binder_exception_t, *const c_char) -> *mut AStatus,
    AStatus_delete: unsafe extern "C" fn(*mut AStatus),
    AServiceManager_addService:
        unsafe extern "C" fn(*mut AIBinder, *const c_char) -> binder_exception_t,
    AServiceManager_checkService: unsafe extern "C" fn(*const c_char) -> *mut AIBinder,
    ABinderProcess_setThreadPoolMaxThreadCount: unsafe extern "C" fn(u32) -> bool,
    ABinderProcess_startThreadPool: unsafe extern "C" fn(),
}

fn last_dl_error() -> String {
    // SAFETY: dlerror returns null or a NUL-terminated string valid until the next dl call.
    let text = unsafe { dlerror() };
    if text.is_null() {
        "unknown error".to_string()
    } else {
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    }
}

impl Ndk {
    // Each symbol becomes the type of the field it fills, which the macro cannot name.
    #[allow(clippy::missing_transmute_annotations)]
    fn open() -> Result<Ndk, String> {
        // SAFETY: a constant NUL-terminated name.
        let library = unsafe { dlopen(c"libbinder_ndk.so".as_ptr(), RTLD_NOW) };
        if library.is_null() {
            return Err(format!(
                "could not open libbinder_ndk.so: {}",
                last_dl_error()
            ));
        }
        macro_rules! symbols {
            ($($name:ident),* $(,)?) => {
                Ndk {
                    $($name: {
                        let symbol = concat!(stringify!($name), "\0");
                        // SAFETY: a NUL-terminated name and a handle dlopen returned.
                        let address = unsafe { dlsym(library, symbol.as_ptr().cast()) };
                        if address.is_null() {
                            return Err(format!(
                                "libbinder_ndk.so has no {}: {}",
                                stringify!($name),
                                last_dl_error()
                            ));
                        }
                        // SAFETY: the symbol is the NDK function of that name, whose C
                        // signature the field's type spells out.
                        unsafe { std::mem::transmute::<*mut c_void, _>(address) }
                    },)*
                }
            };
        }
        Ok(symbols!(
            AIBinder_Class_define,
            AIBinder_new,
            AIBinder_markVintfStability,
            AIBinder_associateClass,
            AIBinder_decStrong,
            AIBinder_getCallingPid,
            AIBinder_prepareTransaction,
            AIBinder_transact,
            AIBinder_DeathRecipient_new,
            AIBinder_linkToDeath,
            AParcel_delete,
            AParcel_readByteArray,
            AParcel_writeByteArray,
            AParcel_readStrongBinder,
            AParcel_writeInt32,
            AParcel_readInt32,
            AParcel_readFloat,
            AParcel_writeString,
            AParcel_writeStatusHeader,
            AStatus_newOk,
            AStatus_fromExceptionCodeWithMessage,
            AStatus_delete,
            AServiceManager_addService,
            AServiceManager_checkService,
            ABinderProcess_setThreadPoolMaxThreadCount,
            ABinderProcess_startThreadPool,
        ))
    }
}

/// The calls that report a caller's SELinux context. They are platform calls rather than NDK
/// ones, so a library without them must not stop the service: without them no caller can show
/// it is the agent, and the daemon says so.
struct CallerContext {
    set_requesting: unsafe extern "C" fn(*mut AIBinder, bool),
    get: unsafe extern "C" fn() -> *const c_char,
}

impl CallerContext {
    fn open() -> Option<CallerContext> {
        // SAFETY: a constant NUL-terminated name; the library is already open, and stays so.
        let library = unsafe { dlopen(c"libbinder_ndk.so".as_ptr(), RTLD_NOW) };
        if library.is_null() {
            return None;
        }
        // SAFETY: NUL-terminated names and a handle dlopen returned.
        let (set_requesting, get) = unsafe {
            (
                dlsym(library, c"AIBinder_setRequestingSid".as_ptr()),
                dlsym(library, c"AIBinder_getCallingSid".as_ptr()),
            )
        };
        if set_requesting.is_null() || get.is_null() {
            return None;
        }
        // SAFETY: the symbols are the functions of those names, with these C signatures.
        unsafe {
            Some(CallerContext {
                set_requesting: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(*mut AIBinder, bool),
                >(set_requesting),
                get: std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> *const c_char>(
                    get,
                ),
            })
        }
    }
}

/// Everything the binder callbacks reach. Set once, when the service starts.
struct Service {
    ndk: Ndk,
    caller_context: Option<CallerContext>,
    router: Arc<Router>,
    listener_class: *mut AIBinderClass,
    death: *mut AIBinderDeathRecipient,
    /// Hears the death of the Bluetooth HAL that ran when the daemon started.
    bluetooth_hal_death: *mut AIBinderDeathRecipient,
}

// SAFETY: the class and the death recipients are created once and never freed; libbinder_ndk
// allows them to be used from any thread.
unsafe impl Send for Service {}
unsafe impl Sync for Service {}

static SERVICE: OnceLock<Service> = OnceLock::new();

/// How many binder threads take the clients' calls. The clients are the agent and the
/// hwcomposer, and no call blocks for long.
const THREADS: u32 = 4;

/// Opens the NDK binder, registers the service with servicemanager and starts the threads
/// that take calls. Frames the clients send go to `router`; the caller hands the host's
/// frames to it.
pub fn serve(router: Arc<Router>) -> Result<(), String> {
    if SERVICE.get().is_some() {
        return Err("the binder service is already running".to_string());
    }
    let ndk = Ndk::open()?;
    let channel_descriptor = CString::new(aidl::CHANNEL_DESCRIPTOR).unwrap();
    let listener_descriptor = CString::new(aidl::LISTENER_DESCRIPTOR).unwrap();
    // SAFETY: valid function pointers; the descriptors are leaked below, since a class keeps
    // its descriptor for the life of the process.
    let (channel_class, listener_class, death) = unsafe {
        let channel_class = (ndk.AIBinder_Class_define)(
            channel_descriptor.into_raw(),
            on_create,
            on_destroy,
            channel_on_transact,
        );
        let listener_class = (ndk.AIBinder_Class_define)(
            listener_descriptor.into_raw(),
            on_create,
            on_destroy,
            listener_on_transact,
        );
        let death = (ndk.AIBinder_DeathRecipient_new)(on_listener_died);
        (channel_class, listener_class, death)
    };
    if channel_class.is_null() || listener_class.is_null() || death.is_null() {
        return Err("libbinder_ndk could not define the channel's classes".to_string());
    }
    // SAFETY: a valid function pointer.
    let bluetooth_hal_death = unsafe { (ndk.AIBinder_DeathRecipient_new)(on_bluetooth_hal_died) };
    let caller_context = CallerContext::open();
    if caller_context.is_none() {
        eprintln!(
            "libbinder_ndk.so does not report a caller's SELinux context, so the agent cannot be \
             recognised and the host will report that it is not connected"
        );
    }
    let service = Service {
        ndk,
        caller_context,
        router,
        listener_class,
        death,
        bluetooth_hal_death,
    };
    if SERVICE.set(service).is_err() {
        return Err("the binder service is already running".to_string());
    }
    let service = SERVICE.get().unwrap();
    let ndk = &service.ndk;
    // Before the service is registered, so neither the HAL nor the agent can reach the daemon
    // before the router knows whether to wait for the HAL.
    watch_bluetooth_hal(service);
    let instance = CString::new(aidl::INSTANCE).unwrap();
    // SAFETY: the class is valid; the binder is handed to servicemanager, which keeps it.
    unsafe {
        let binder = (ndk.AIBinder_new)(channel_class, std::ptr::null_mut());
        if binder.is_null() {
            return Err("libbinder_ndk could not make the channel's binder".to_string());
        }
        // Each call then carries its caller's context, which `check_agent` reads.
        if let Some(caller_context) = &service.caller_context {
            (caller_context.set_requesting)(binder, true);
        }
        // The interface is declared in the vendor manifest, and system apps call it.
        (ndk.AIBinder_markVintfStability)(binder);
        let exception = (ndk.AServiceManager_addService)(binder, instance.as_ptr());
        if exception != EX_NONE {
            (ndk.AIBinder_decStrong)(binder);
            return Err(format!(
                "servicemanager refused {} (exception {exception}); is it in the vendor \
                 manifest and in vendor_service_contexts?",
                aidl::INSTANCE
            ));
        }
        (ndk.ABinderProcess_setThreadPoolMaxThreadCount)(THREADS);
        (ndk.ABinderProcess_startThreadPool)();
    }
    Ok(())
}

/// The SELinux context of the caller of the binder call this thread is handling, when the
/// library reports it.
fn calling_context() -> Option<String> {
    SERVICE
        .get()
        .and_then(|service| service.caller_context.as_ref())
        .and_then(|caller_context| {
            // SAFETY: called during the transaction; null, or a string that outlives it.
            let context = unsafe { (caller_context.get)() };
            (!context.is_null()).then(|| {
                // SAFETY: not null, and NUL-terminated.
                unsafe { CStr::from_ptr(context) }
                    .to_string_lossy()
                    .into_owned()
            })
        })
}

/// Whether the caller of the binder call this thread is handling is the Bluetooth HAL. Asked
/// only while the daemon waits for the HAL's word, of a caller that says what it uses of
/// Bluetooth; the agent says that too, so a mismatch is not logged.
pub fn check_bluetooth_hal(_peer: Peer) -> Result<(), String> {
    bluetooth_hal_caller(calling_context().as_deref())
}

/// Looks once whether the Bluetooth HAL is registered, and if so has the router wait for its
/// word, watching for its death meanwhile. `checkService` never starts a lazy service, so a
/// HAL that is not running stays so. A HAL that is not registered serves no stack, so the stack
/// holds nothing through it. The reference taken here keeps the HAL from exiting only until it
/// says what the stack holds, which it does as soon as it has subscribed.
fn watch_bluetooth_hal(service: &Service) {
    let ndk = &service.ndk;
    if service.bluetooth_hal_death.is_null() {
        eprintln!(
            "libbinder_ndk could not watch the Bluetooth HAL; the agent hears what Android's \
             Bluetooth stack holds without waiting for it"
        );
        return;
    }
    // SAFETY: a NUL-terminated name; the reference returned, if any, is ours to release.
    let binder = unsafe { (ndk.AServiceManager_checkService)(BLUETOOTH_HAL_INSTANCE.as_ptr()) };
    if binder.is_null() {
        return;
    }
    // SAFETY: a live reference and the recipient made for it; no cookie is needed, since there
    // is only one such HAL.
    let linked = unsafe {
        (ndk.AIBinder_linkToDeath)(binder, service.bluetooth_hal_death, std::ptr::null_mut())
    };
    let watch = HalWatch { binder };
    if linked != STATUS_OK {
        // It died as it was found: the stack holds nothing through it.
        return;
    }
    eprintln!(
        "the Bluetooth HAL is running; the agent hears what Android's Bluetooth stack holds once \
         the HAL has said it"
    );
    service.router.bluetooth_hal_running(watch);
}

unsafe extern "C" fn on_bluetooth_hal_died(_cookie: *mut c_void) {
    if let Some(service) = SERVICE.get() {
        service.router.bluetooth_hal_gone();
    }
}

/// The daemon's reference to the Bluetooth HAL it waits for, released once the HAL has spoken
/// or died.
struct HalWatch {
    binder: *mut AIBinder,
}

// SAFETY: an AIBinder may be used and released from any thread.
unsafe impl Send for HalWatch {}

impl Drop for HalWatch {
    fn drop(&mut self) {
        if let Some(service) = SERVICE.get() {
            // SAFETY: the reference AServiceManager_checkService handed us, released once.
            unsafe { (service.ndk.AIBinder_decStrong)(self.binder) };
        }
    }
}

/// Whether the caller of the binder call this thread is handling is the agent.
pub fn check_agent(peer: Peer) -> Result<(), String> {
    let context = calling_context();
    // The call is not one way, so the caller waits in it and its process ID is still its own.
    let cmdline = std::fs::read(format!("/proc/{}/cmdline", peer.0)).ok();
    let checked = agent_caller(context.as_deref(), cmdline.as_deref());
    if let Err(why) = &checked {
        eprintln!(
            "refused a claim to be the agent from process {}: {why}",
            peer.0
        );
    }
    checked
}

unsafe extern "C" fn on_create(args: *mut c_void) -> *mut c_void {
    args
}

unsafe extern "C" fn on_destroy(_user_data: *mut c_void) {}

/// The listener class is only ever a proxy here; nothing calls into it locally.
unsafe extern "C" fn listener_on_transact(
    _binder: *mut AIBinder,
    _code: u32,
    _input: *const AParcel,
    _output: *mut AParcel,
) -> binder_status_t {
    STATUS_UNKNOWN_TRANSACTION
}

unsafe extern "C" fn on_listener_died(cookie: *mut c_void) {
    if let Some(service) = SERVICE.get() {
        service.router.remove(ListenerId(cookie as u64));
    }
}

/// Collects a byte array from a parcel: `None` for a null array.
unsafe extern "C" fn allocate_bytes(
    target: *mut c_void,
    length: i32,
    buffer: *mut *mut i8,
) -> bool {
    let target = &mut *(target as *mut Option<Vec<u8>>);
    if length < 0 {
        *target = None;
        *buffer = std::ptr::null_mut();
        return true;
    }
    let bytes = target.insert(vec![0u8; length as usize]);
    *buffer = bytes.as_mut_ptr().cast();
    true
}

/// Writes a reply's status: no exception, or `exception` with `message`.
unsafe fn write_status(
    ndk: &Ndk,
    output: *mut AParcel,
    error: Option<(binder_exception_t, &str)>,
) -> binder_status_t {
    let status = match error {
        None => (ndk.AStatus_newOk)(),
        Some((exception, message)) => {
            let message = CString::new(message.replace('\0', " ")).unwrap();
            (ndk.AStatus_fromExceptionCodeWithMessage)(exception, message.as_ptr())
        }
    };
    let result = (ndk.AParcel_writeStatusHeader)(output, status);
    (ndk.AStatus_delete)(status);
    result
}

unsafe extern "C" fn channel_on_transact(
    _binder: *mut AIBinder,
    code: u32,
    input: *const AParcel,
    output: *mut AParcel,
) -> binder_status_t {
    let Some(service) = SERVICE.get() else {
        return STATUS_UNKNOWN_TRANSACTION;
    };
    // A panic must not unwind into libbinder_ndk; the call fails instead.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        transact(service, code, input, output)
    }))
    .unwrap_or(STATUS_UNKNOWN_TRANSACTION)
}

unsafe fn transact(
    service: &Service,
    code: u32,
    input: *const AParcel,
    output: *mut AParcel,
) -> binder_status_t {
    let ndk = &service.ndk;
    match code {
        aidl::SEND => {
            let mut frame: Option<Vec<u8>> = None;
            let read = (ndk.AParcel_readByteArray)(
                input,
                (&mut frame as *mut Option<Vec<u8>>).cast(),
                allocate_bytes,
            );
            if read != STATUS_OK {
                return read;
            }
            let Some(frame) = frame else {
                return write_status(ndk, output, Some((EX_NULL_POINTER, "frame is null")));
            };
            let peer = Peer((ndk.AIBinder_getCallingPid)());
            match service.router.from_guest(peer, frame) {
                Ok(()) => write_status(ndk, output, None),
                Err(error) => {
                    write_status(ndk, output, Some((EX_ILLEGAL_ARGUMENT, &error.to_string())))
                }
            }
        }
        aidl::SUBSCRIBE => {
            let mut binder: *mut AIBinder = std::ptr::null_mut();
            let read = (ndk.AParcel_readStrongBinder)(input, &mut binder);
            if read != STATUS_OK {
                return read;
            }
            if binder.is_null() {
                return write_status(ndk, output, Some((EX_NULL_POINTER, "listener is null")));
            }
            if !(ndk.AIBinder_associateClass)(binder, service.listener_class) {
                (ndk.AIBinder_decStrong)(binder);
                let message = format!("the listener is not an {}", aidl::LISTENER_DESCRIPTOR);
                return write_status(ndk, output, Some((EX_ILLEGAL_ARGUMENT, &message)));
            }
            let peer = Peer((ndk.AIBinder_getCallingPid)());
            let listener = Arc::new(BinderListener { binder });
            let id = service.router.subscribe(peer, listener);
            let linked = (ndk.AIBinder_linkToDeath)(binder, service.death, id.0 as *mut c_void);
            if linked != STATUS_OK {
                // Died before it could be watched, or cannot be watched: either way it
                // would never be dropped otherwise.
                service.router.remove(id);
            }
            write_status(ndk, output, None)
        }
        aidl::TOUCH => {
            let (mut pointer_id, mut action, mut x, mut y) = (0i32, 0i32, 0f32, 0f32);
            for read in [
                (ndk.AParcel_readInt32)(input, &mut pointer_id),
                (ndk.AParcel_readInt32)(input, &mut action),
                (ndk.AParcel_readFloat)(input, &mut x),
                (ndk.AParcel_readFloat)(input, &mut y),
            ] {
                if read != STATUS_OK {
                    return read;
                }
            }
            let peer = Peer((ndk.AIBinder_getCallingPid)());
            match service.router.key_map_touch(peer, pointer_id, action, x, y) {
                Ok(()) => write_status(ndk, output, None),
                Err(error) => {
                    write_status(ndk, output, Some((EX_ILLEGAL_ARGUMENT, &error.to_string())))
                }
            }
        }
        aidl::GET_INTERFACE_VERSION => {
            let written = write_status(ndk, output, None);
            if written != STATUS_OK {
                return written;
            }
            (ndk.AParcel_writeInt32)(output, aidl::VERSION)
        }
        aidl::GET_INTERFACE_HASH => {
            let written = write_status(ndk, output, None);
            if written != STATUS_OK {
                return written;
            }
            let hash = aidl::HASH;
            (ndk.AParcel_writeString)(output, hash.as_ptr().cast(), hash.len() as i32)
        }
        _ => STATUS_UNKNOWN_TRANSACTION,
    }
}

/// A client's `IChannelListener`, called one way.
struct BinderListener {
    binder: *mut AIBinder,
}

// SAFETY: an AIBinder may be used and released from any thread.
unsafe impl Send for BinderListener {}
unsafe impl Sync for BinderListener {}

impl BinderListener {
    /// Makes the one-way call `code`, whose arguments `write` puts in the parcel.
    fn call(
        &self,
        code: u32,
        write: impl FnOnce(&Ndk, *mut AParcel) -> binder_status_t,
    ) -> Delivery {
        let Some(service) = SERVICE.get() else {
            return Delivery::Failed;
        };
        let ndk = &service.ndk;
        // SAFETY: the binder is held strongly until drop; the parcels are created and
        // released by libbinder_ndk as AIBinder_transact documents.
        unsafe {
            let mut input: *mut AParcel = std::ptr::null_mut();
            let mut status = (ndk.AIBinder_prepareTransaction)(self.binder, &mut input);
            if status == STATUS_OK {
                status = write(ndk, input);
                if status == STATUS_OK {
                    let mut output: *mut AParcel = std::ptr::null_mut();
                    status = (ndk.AIBinder_transact)(
                        self.binder,
                        code,
                        &mut input,
                        &mut output,
                        FLAG_ONEWAY | FLAG_PRIVATE_VENDOR,
                    );
                    if !output.is_null() {
                        (ndk.AParcel_delete)(output);
                    }
                    input = std::ptr::null_mut(); // AIBinder_transact took it
                }
            }
            if !input.is_null() {
                (ndk.AParcel_delete)(input);
            }
            match status {
                STATUS_OK => Delivery::Delivered,
                STATUS_DEAD_OBJECT => Delivery::Gone,
                _ => Delivery::Failed,
            }
        }
    }
}

impl Listener for BinderListener {
    fn deliver(&self, frame: &[u8]) -> Delivery {
        self.call(aidl::ON_FRAME, |ndk, input| {
            // SAFETY: a parcel prepareTransaction made, and a slice that outlives the call.
            unsafe {
                (ndk.AParcel_writeByteArray)(input, frame.as_ptr().cast(), frame.len() as i32)
            }
        })
    }

    fn property(&self, name: &str, value: &str) -> Delivery {
        self.call(aidl::ON_PROPERTY, |ndk, input| {
            // SAFETY: a parcel prepareTransaction made; each string is UTF-8 of the length
            // given, which libbinder_ndk writes as the String the Java client reads.
            unsafe {
                let status =
                    (ndk.AParcel_writeString)(input, name.as_ptr().cast(), name.len() as i32);
                if status != STATUS_OK {
                    return status;
                }
                (ndk.AParcel_writeString)(input, value.as_ptr().cast(), value.len() as i32)
            }
        })
    }
}

impl Drop for BinderListener {
    fn drop(&mut self) {
        if let Some(service) = SERVICE.get() {
            // SAFETY: the reference AParcel_readStrongBinder handed us, released once.
            unsafe { (service.ndk.AIBinder_decStrong)(self.binder) };
        }
    }
}
