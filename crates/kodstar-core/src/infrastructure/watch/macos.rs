// Purpose: macOS 감시를 시작할 때만 FSEvents를 로드하고 한 루트의 변경을 전달.
// Pattern: Native Adapter.
// Usage: watch::Changes가 스트림과 직렬 dispatch 큐의 수명을 소유.
// Related: crates/kodstar-core/src/infrastructure/watch.rs.

use super::{Error, Result, Signal};
use nix::libc;
use std::{
    ffi::{CStr, CString, OsStr, c_char, c_void},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
    sync::Arc,
};

type Handle = *mut c_void;
type Ref = *const c_void;

// These dispatch symbols are part of libSystem. No framework is needed at launch.
unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: Ref) -> Handle;
    fn dispatch_sync_f(queue: Handle, context: Handle, work: extern "C" fn(Handle));
    fn dispatch_release(queue: Handle);
}

struct Library(Handle);

impl Library {
    fn open(path: &CStr) -> Result<Self> {
        // SAFETY: the caller supplies only absolute system framework paths.
        let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(Error::operation(format!(
                "load macOS watcher framework {path:?}"
            )));
        }
        Ok(Self(handle))
    }

    fn symbol(&self, name: &CStr) -> Result<Handle> {
        // SAFETY: the library is open and the symbol name is NUL terminated.
        let entry = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        if entry.is_null() {
            return Err(Error::operation(format!(
                "missing macOS watcher API {name:?}"
            )));
        }
        Ok(entry)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: one successful dlopen, after the last call through its symbols.
        unsafe { libc::dlclose(self.0) };
    }
}

macro_rules! function {
    ($lib:ident, $name:literal, $signature:ty) => {{
        let entry = $lib.symbol($name)?;
        // SAFETY: private call sites specify the exact C signature from the macOS SDK.
        unsafe { std::mem::transmute::<Handle, $signature>(entry) }
    }};
}

#[repr(C)]
struct Context {
    version: isize,
    info: Handle,
    retain: unsafe extern "C" fn(Ref) -> Ref,
    release: unsafe extern "C" fn(Ref),
    description: Option<unsafe extern "C" fn(Ref) -> Ref>,
}

unsafe extern "C" fn retain(info: Ref) -> Ref {
    // SAFETY: stream creation holds the original Arc while FSEvents retains it.
    unsafe { Arc::increment_strong_count(info.cast::<Signal>()) };
    info
}

unsafe extern "C" fn release(info: Ref) {
    // SAFETY: FSEvents balances the retain when disposing its stream context.
    unsafe { Arc::decrement_strong_count(info.cast::<Signal>()) };
}

type Callback = unsafe extern "C" fn(Ref, Handle, usize, Handle, *const u32, *const u64);
type Create = unsafe extern "C" fn(Ref, Callback, *mut Context, Ref, u64, f64, u32) -> Handle;
type StreamOp = unsafe extern "C" fn(Handle);

unsafe extern "C" fn changed(
    _: Ref,
    info: Handle,
    count: usize,
    paths: Handle,
    flags: *const u32,
    _: *const u64,
) {
    // SAFETY: the stream retains its context until all its callbacks have ended.
    let signal = unsafe { &*info.cast::<Signal>() };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if count == 0 || paths.is_null() || flags.is_null() {
            signal.event([], false, true);
            return;
        }
        // FSEvents.h: MustScanSubDirs, UserDropped, KernelDropped and EventIdsWrapped.
        const RESCAN: u32 = 0x01 | 0x02 | 0x04 | 0x08;
        const IS_DIR: u32 = 0x0002_0000;
        const CREATED_OR_REMOVED: u32 = 0x100 | 0x200;
        for n in 0..count {
            // SAFETY: without UseCFTypes, FSEvents owns parallel arrays of count
            // flags and NUL-terminated filesystem paths for this callback only.
            let flag = unsafe { *flags.add(n) };
            let path = unsafe { *paths.cast::<*const c_char>().add(n) };
            if flag & RESCAN != 0 || path.is_null() {
                signal.event([], false, true);
                break;
            }
            let bytes = unsafe { CStr::from_ptr(path) }.to_bytes();
            let path = Path::new(OsStr::from_bytes(bytes));
            let directory = flag & IS_DIR != 0 && flag & CREATED_OR_REMOVED != 0;
            signal.event([path], directory, false);
        }
    }));
    if result.is_err() {
        signal.rescan("filesystem event handler failed".into());
    }
}

pub(super) struct Watcher {
    stream: Handle,
    queue: Handle,
    started: bool,
    stop: StreamOp,
    invalidate: StreamOp,
    release: StreamOp,
    _events: Library,
    _foundation: Library,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        extern "C" fn drained(_: Handle) {}
        // SAFETY: only scheduled streams reach here. The private queue never owns
        // this Watcher, so waiting for queued callbacks cannot wait on ourselves.
        unsafe {
            if self.started {
                (self.stop)(self.stream);
            }
            (self.invalidate)(self.stream);
            dispatch_sync_f(self.queue, null_mut(), drained);
            (self.release)(self.stream);
            dispatch_release(self.queue);
        }
    }
}

pub(super) fn start(root: &Path, signal: Arc<Signal>) -> Result<Watcher> {
    let path = CString::new(root.as_os_str().as_bytes())
        .map_err(|e| Error::caused_by("invalid macOS watch path", e))?;
    let cf = Library::open(c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")?;
    let events = Library::open(c"/System/Library/Frameworks/CoreServices.framework/CoreServices")?;
    let string = function!(
        cf,
        c"CFStringCreateWithFileSystemRepresentation",
        unsafe extern "C" fn(Ref, *const c_char) -> Ref
    );
    let array = function!(
        cf,
        c"CFArrayCreate",
        unsafe extern "C" fn(Ref, *const Ref, isize, Ref) -> Ref
    );
    let free = function!(cf, c"CFRelease", unsafe extern "C" fn(Ref));
    let callbacks = cf.symbol(c"kCFTypeArrayCallBacks")?;
    let create = function!(events, c"FSEventStreamCreate", Create);
    let schedule = function!(
        events,
        c"FSEventStreamSetDispatchQueue",
        unsafe extern "C" fn(Handle, Handle)
    );
    let start = function!(
        events,
        c"FSEventStreamStart",
        unsafe extern "C" fn(Handle) -> u8
    );
    let stop = function!(events, c"FSEventStreamStop", StreamOp);
    let invalidate = function!(events, c"FSEventStreamInvalidate", StreamOp);
    let release_stream = function!(events, c"FSEventStreamRelease", StreamOp);

    // SAFETY: all C APIs above remain loaded. The one-element CFArray retains
    // its string via kCFTypeArrayCallBacks. Balance both create references.
    let stream = unsafe {
        let name = string(null(), path.as_ptr());
        if name.is_null() {
            return Err(Error::operation("convert macOS watch path"));
        }
        let paths = array(null(), &name, 1, callbacks);
        free(name);
        if paths.is_null() {
            return Err(Error::operation("allocate macOS watch paths"));
        }
        let info = Arc::into_raw(signal);
        let mut context = Context {
            version: 0,
            info: info.cast_mut().cast(),
            retain,
            release,
            description: None,
        };
        // SinceNow, zero latency, file-level events and no initial deferral.
        let stream = create(
            null(),
            changed,
            &mut context,
            paths,
            u64::MAX,
            0.0,
            0x10 | 0x02,
        );
        drop(Arc::from_raw(info));
        free(paths);
        stream
    };
    if stream.is_null() {
        return Err(Error::operation("create FSEvents stream"));
    }
    // SAFETY: null attributes create a serial queue. A failure before scheduling
    // needs only release. Once scheduled, Watcher owns the full cleanup path.
    let queue = unsafe { dispatch_queue_create(c"kodstar.watch".as_ptr(), null()) };
    if queue.is_null() {
        unsafe { release_stream(stream) };
        return Err(Error::operation("create FSEvents dispatch queue"));
    }
    unsafe { schedule(stream, queue) };
    let mut watcher = Watcher {
        stream,
        queue,
        started: false,
        stop,
        invalidate,
        release: release_stream,
        _events: events,
        _foundation: cf,
    };
    // SAFETY: stream is scheduled on the retained queue and has not been started.
    watcher.started = unsafe { start(stream) != 0 };
    if !watcher.started {
        return Err(Error::operation("start FSEvents stream"));
    }
    Ok(watcher)
}
