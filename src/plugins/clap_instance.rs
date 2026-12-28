//! The CLAP side of [`instance`](super::instance).

use std::cell::{Cell, RefCell, UnsafeCell};
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use atomic_queue::Queue;
use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::*;
use clap_sys::ext::{
    audio_ports::*, audio_ports_activation::*, audio_ports_config::*, configurable_audio_ports::*, gui::*, latency::*,
    note_ports::*, params::*, render::*, state::*, surround::*, tail::*, thread_check::*, timer_support::*,
};
#[cfg(unix)]
use clap_sys::ext::posix_fd_support::*;
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::fixedpoint::{CLAP_BEATTIME_FACTOR, CLAP_SECTIME_FACTOR};
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::plugin_features::CLAP_PLUGIN_FEATURE_INSTRUMENT;
use clap_sys::process::{CLAP_PROCESS_ERROR, clap_process};
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::{CLAP_VERSION, clap_version_is_compatible};

use super::WindowHandle;
use super::instance::{
    Bus, Changes, Controller, Edit, Edits, Error, Event, Halves, Info, Listed, ParamInfo, Processor, Resize, Setup,
    Speakers, State, Transport,
};

const EVENTS: usize = 4096;
const SYSEX_BYTES: usize = 1 << 16;
const EDITS: usize = 4096;
const TEXT: usize = 256;

thread_local! {
    /// Whether this thread runs audio right now, for plugins that ask.
    static IS_AUDIO: Cell<bool> = const { Cell::new(false) };
}

/// Runs `call` as the audio thread.
fn as_audio<R>(call: impl FnOnce() -> R) -> R {
    let before = IS_AUDIO.replace(true);
    let result = call();
    IS_AUDIO.set(before);
    result
}

/// # Safety
///
/// `text` is null or ends with a zero.
unsafe fn string(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: the caller's promise.
    unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
}

fn fixed_string(text: &[c_char]) -> String {
    let bytes: Vec<u8> = text.iter().take_while(|byte| **byte != 0).map(|byte| *byte as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

// -----------------------------------------------------------------------------
//  Files
// -----------------------------------------------------------------------------

/// The folders where plugins are installed, and those in `CLAP_PATH`.
pub fn folders() -> Vec<PathBuf> {
    let variable = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut folders: Vec<PathBuf> = if cfg!(windows) {
        let shared = variable("COMMONPROGRAMFILES").map(|folder| folder.join("CLAP"));
        let own = variable("LOCALAPPDATA").map(|folder| folder.join("Programs/Common/CLAP"));
        shared.into_iter().chain(own).collect()
    } else if cfg!(target_vendor = "apple") {
        let own = variable("HOME").map(|home| home.join("Library/Audio/Plug-Ins/CLAP"));
        [PathBuf::from("/Library/Audio/Plug-Ins/CLAP")].into_iter().chain(own).collect()
    } else {
        let own = variable("HOME").map(|home| home.join(".clap"));
        [PathBuf::from("/usr/lib/clap")].into_iter().chain(own).collect()
    };
    if let Some(more) = std::env::var_os("CLAP_PATH") {
        folders.extend(std::env::split_paths(&more));
    }
    folders
}

/// The loaded code of a file. Every plugin of the file shares it, because older ones cannot be
/// initialized twice.
struct Module {
    entry: *const clap_plugin_entry,
    _library: libloading::Library,
}

// SAFETY: the entry is read-only data of the library, and is only called on the main thread.
unsafe impl Send for Module {}
// SAFETY: as above.
unsafe impl Sync for Module {}

static MODULES: Mutex<Vec<(PathBuf, Weak<Module>)>> = Mutex::new(Vec::new());

/// The code inside of a macOS bundle, or the file itself.
fn binary(file: &Path) -> PathBuf {
    let folder = file.join("Contents/MacOS");
    let same_name = file.file_stem().map(|name| folder.join(name)).filter(|path| path.is_file());
    let first = || std::fs::read_dir(&folder).ok()?.flatten().map(|entry| entry.path()).find(|path| path.is_file());
    same_name.or_else(first).unwrap_or_else(|| file.to_path_buf())
}

impl Module {
    fn open(file: &Path) -> Result<Arc<Self>, Error> {
        let mut modules = MODULES.lock().unwrap_or_else(PoisonError::into_inner);
        modules.retain(|(_, module)| module.strong_count() > 0);
        if let Some(module) = modules.iter().find(|(path, _)| path == file).and_then(|(_, module)| module.upgrade()) {
            return Ok(module);
        }
        let failed = |error: libloading::Error| Error::Load(error.to_string());
        // SAFETY: this loads code that the caller chose to trust.
        let library = unsafe { libloading::Library::new(binary(file)) }.map_err(failed)?;
        // SAFETY: CLAP says that this symbol is an entry.
        let entry = *unsafe { library.get::<*const clap_plugin_entry>(b"clap_entry\0") }.map_err(failed)?;
        // SAFETY: as above.
        let found = unsafe { entry.as_ref() }.ok_or_else(|| Error::Load("its entry is null".into()))?;
        if !clap_version_is_compatible(found.clap_version) {
            return Err(Error::Load("it was made for an older version of CLAP".into()));
        }
        let path = CString::new(file.to_string_lossy().as_bytes()).map_err(|error| Error::Load(error.to_string()))?;
        // SAFETY: the entry is live, and the path ends with a zero.
        if !found.init.is_some_and(|init| unsafe { init(path.as_ptr()) }) {
            return Err(Error::Refused("initialize"));
        }
        let module = Arc::new(Self { entry, _library: library });
        modules.push((file.to_path_buf(), Arc::downgrade(&module)));
        Ok(module)
    }

    fn factory(&self) -> Result<&clap_plugin_factory, Error> {
        // SAFETY: the library is loaded and initialized. The factory lives as long as it.
        let factory = unsafe {
            let get = (*self.entry).get_factory;
            get.and_then(|get| get(CLAP_PLUGIN_FACTORY_ID.as_ptr()).cast::<clap_plugin_factory>().as_ref())
        };
        factory.ok_or_else(|| Error::Load("it makes no plugins".into()))
    }

    fn descriptors(&self) -> Result<Vec<&clap_plugin_descriptor>, Error> {
        let factory = self.factory()?;
        // SAFETY: the factory is live, and so are its descriptors as long as the library.
        unsafe {
            let count = factory.get_plugin_count.map_or(0, |count| count(factory));
            let get = |index| factory.get_plugin_descriptor.and_then(|get| get(factory, index).as_ref());
            Ok((0..count).filter_map(get).collect())
        }
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: the library is still loaded, and no plugin of it is left.
        if let Some(deinit) = unsafe { (*self.entry).deinit } {
            // SAFETY: as above.
            unsafe { deinit() };
        }
    }
}

fn listed(descriptor: &clap_plugin_descriptor) -> Listed {
    let mut kinds = Vec::new();
    // SAFETY: the texts of a descriptor are null or end with a zero, and its list ends with null.
    unsafe {
        let mut feature = descriptor.features;
        while !feature.is_null() && !(*feature).is_null() {
            kinds.push(string(*feature));
            feature = feature.add(1);
        }
        Listed {
            id: string(descriptor.id),
            name: string(descriptor.name),
            vendor: string(descriptor.vendor),
            version: string(descriptor.version),
            is_instrument: kinds.iter().any(|kind| kind.as_bytes() == CLAP_PLUGIN_FEATURE_INSTRUMENT.to_bytes()),
            kinds,
        }
    }
}

/// The plugins in a `.clap` file. This runs the file's code, which can crash.
///
/// # Errors
///
/// The file will not load.
pub fn list(file: &Path) -> Result<Vec<Listed>, Error> {
    Ok(Module::open(file)?.descriptors()?.into_iter().map(listed).collect())
}

// -----------------------------------------------------------------------------
//  The host side a plugin talks to
// -----------------------------------------------------------------------------

struct Timer {
    id: clap_id,
    interval: Duration,
    next: Instant,
}

struct Host {
    raw: clap_host,
    main_thread: ThreadId,
    edits: Edits,
    /// How many edits the processor took from the main thread.
    taken: AtomicU64,
    /// Edits that the plugin made itself.
    from_plugin: Queue<Edit>,
    wants_restart: AtomicBool,
    wants_callback: AtomicBool,
    wants_flush: AtomicBool,
    has_new_values: AtomicBool,
    has_new_params: AtomicBool,
    is_dirty: AtomicBool,
    /// A size that the plugin asked for on another thread: the width in the upper half.
    wanted_size: AtomicU64,
    // The fields below belong to the main thread.
    resize: RefCell<Option<Resize>>,
    timers: RefCell<Vec<Timer>>,
    next_timer: Cell<clap_id>,
    #[cfg(unix)]
    files: RefCell<Vec<(i32, clap_posix_fd_flags)>>,
}

/// # Safety
///
/// `host` is the one that this module gave to the plugin.
unsafe fn host<'a>(host: *const clap_host) -> &'a Host {
    // SAFETY: the data points to the box around it, which outlives the plugin.
    unsafe { &*(*host).host_data.cast::<Host>() }
}

const GUI: clap_host_gui = clap_host_gui {
    resize_hints_changed: Some(resize_hints_changed),
    request_resize: Some(request_resize),
    request_show: Some(request_show),
    request_hide: Some(request_show),
    closed: Some(closed),
};
const PARAMS: clap_host_params =
    clap_host_params { rescan: Some(rescan_params), clear: Some(clear_param), request_flush: Some(request_flush) };
const LATENCY: clap_host_latency = clap_host_latency { changed: Some(nothing_changed) };
const TAIL: clap_host_tail = clap_host_tail { changed: Some(nothing_changed) };
const STATE: clap_host_state = clap_host_state { mark_dirty: Some(mark_dirty) };
const SURROUND: clap_host_surround = clap_host_surround { changed: Some(request_restart) };
const AUDIO_PORTS: clap_host_audio_ports =
    clap_host_audio_ports { is_rescan_flag_supported: Some(supports_rescan), rescan: Some(rescan_ports) };
const CONFIGS: clap_host_audio_ports_config = clap_host_audio_ports_config { rescan: Some(request_restart) };
const NOTE_PORTS: clap_host_note_ports =
    clap_host_note_ports { supported_dialects: Some(dialects), rescan: Some(rescan_notes) };
const THREADS: clap_host_thread_check =
    clap_host_thread_check { is_main_thread: Some(is_main_thread), is_audio_thread: Some(is_audio_thread) };
const TIMERS: clap_host_timer_support =
    clap_host_timer_support { register_timer: Some(register_timer), unregister_timer: Some(unregister_timer) };
#[cfg(unix)]
const FILES: clap_host_posix_fd_support = clap_host_posix_fd_support {
    register_fd: Some(register_fd),
    modify_fd: Some(modify_fd),
    unregister_fd: Some(unregister_fd),
};

unsafe extern "C" fn host_extension(_host: *const clap_host, id: *const c_char) -> *const c_void {
    fn pointer<T>(extension: &'static T) -> *const c_void {
        ptr::from_ref(extension).cast()
    }
    if id.is_null() {
        return ptr::null();
    }
    // SAFETY: the plugin passes text that ends with a zero.
    let id = unsafe { CStr::from_ptr(id) };
    let extensions = [
        (CLAP_EXT_GUI, pointer(&GUI)),
        (CLAP_EXT_PARAMS, pointer(&PARAMS)),
        (CLAP_EXT_LATENCY, pointer(&LATENCY)),
        (CLAP_EXT_TAIL, pointer(&TAIL)),
        (CLAP_EXT_STATE, pointer(&STATE)),
        (CLAP_EXT_SURROUND, pointer(&SURROUND)),
        (CLAP_EXT_AUDIO_PORTS, pointer(&AUDIO_PORTS)),
        (CLAP_EXT_AUDIO_PORTS_CONFIG, pointer(&CONFIGS)),
        (CLAP_EXT_NOTE_PORTS, pointer(&NOTE_PORTS)),
        (CLAP_EXT_THREAD_CHECK, pointer(&THREADS)),
        (CLAP_EXT_TIMER_SUPPORT, pointer(&TIMERS)),
        #[cfg(unix)]
        (CLAP_EXT_POSIX_FD_SUPPORT, pointer(&FILES)),
    ];
    extensions.iter().find(|(name, _)| *name == id).map_or(ptr::null(), |(_, extension)| *extension)
}

unsafe extern "C" fn request_restart(raw: *const clap_host) {
    // SAFETY: the plugin passes its host. This also holds for the functions below.
    unsafe { host(raw) }.wants_restart.store(true, Ordering::Release);
}

unsafe extern "C" fn nothing_changed(_host: *const clap_host) {}

unsafe extern "C" fn request_callback(raw: *const clap_host) {
    // SAFETY: as in `request_restart`.
    unsafe { host(raw) }.wants_callback.store(true, Ordering::Release);
}

unsafe extern "C" fn mark_dirty(raw: *const clap_host) {
    // SAFETY: as in `request_restart`.
    unsafe { host(raw) }.is_dirty.store(true, Ordering::Release);
}

unsafe extern "C" fn rescan_params(raw: *const clap_host, flags: clap_param_rescan_flags) {
    // SAFETY: as in `request_restart`.
    let host = unsafe { host(raw) };
    if flags & (CLAP_PARAM_RESCAN_INFO | CLAP_PARAM_RESCAN_ALL) != 0 {
        host.has_new_params.store(true, Ordering::Release);
    }
    if flags & (CLAP_PARAM_RESCAN_VALUES | CLAP_PARAM_RESCAN_TEXT | CLAP_PARAM_RESCAN_ALL) != 0 {
        host.has_new_values.store(true, Ordering::Release);
    }
}

/// Automation belongs to the caller, who learns from the new parameters what is gone.
unsafe extern "C" fn clear_param(_host: *const clap_host, _id: clap_id, _flags: clap_param_clear_flags) {}

unsafe extern "C" fn request_flush(raw: *const clap_host) {
    // SAFETY: as in `request_restart`.
    unsafe { host(raw) }.wants_flush.store(true, Ordering::Release);
}

unsafe extern "C" fn supports_rescan(_host: *const clap_host, _flag: u32) -> bool {
    true
}

unsafe extern "C" fn rescan_ports(raw: *const clap_host, flags: u32) {
    // The names of ports are not kept.
    if flags & !CLAP_AUDIO_PORTS_RESCAN_NAMES != 0 {
        // SAFETY: as in `request_restart`.
        unsafe { request_restart(raw) };
    }
}

unsafe extern "C" fn rescan_notes(raw: *const clap_host, flags: u32) {
    if flags & CLAP_NOTE_PORTS_RESCAN_ALL != 0 {
        // SAFETY: as in `request_restart`.
        unsafe { request_restart(raw) };
    }
}

unsafe extern "C" fn dialects(_host: *const clap_host) -> clap_note_dialect {
    CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI
}

unsafe extern "C" fn is_main_thread(raw: *const clap_host) -> bool {
    // SAFETY: as in `request_restart`.
    unsafe { host(raw) }.main_thread == std::thread::current().id()
}

unsafe extern "C" fn is_audio_thread(_host: *const clap_host) -> bool {
    IS_AUDIO.get()
}

unsafe extern "C" fn resize_hints_changed(_host: *const clap_host) {}

unsafe extern "C" fn request_show(_host: *const clap_host) -> bool {
    false
}

unsafe extern "C" fn closed(_host: *const clap_host, _was_destroyed: bool) {}

unsafe extern "C" fn request_resize(raw: *const clap_host, width: u32, height: u32) -> bool {
    // SAFETY: as in `request_restart`.
    let host = unsafe { host(raw) };
    if host.main_thread != std::thread::current().id() {
        host.wanted_size.store(u64::from(width) << 32 | u64::from(height), Ordering::Release);
        return true;
    }
    host.resize_window(width, height)
}

unsafe extern "C" fn register_timer(raw: *const clap_host, period: u32, id: *mut clap_id) -> bool {
    // SAFETY: as in `request_restart`, and the plugin passes room for an id.
    let (host, Some(id)) = (unsafe { host(raw) }, unsafe { id.as_mut() }) else { return false };
    *id = host.next_timer.get();
    host.next_timer.set(id.wrapping_add(1));
    let interval = Duration::from_millis(u64::from(period.max(1)));
    host.timers.borrow_mut().push(Timer { id: *id, interval, next: Instant::now() + interval });
    true
}

unsafe extern "C" fn unregister_timer(raw: *const clap_host, id: clap_id) -> bool {
    // SAFETY: as in `request_restart`.
    let mut timers = unsafe { host(raw) }.timers.borrow_mut();
    let count = timers.len();
    timers.retain(|timer| timer.id != id);
    timers.len() < count
}

#[cfg(unix)]
unsafe extern "C" fn register_fd(raw: *const clap_host, fd: i32, flags: clap_posix_fd_flags) -> bool {
    // SAFETY: as in `request_restart`.
    unsafe { host(raw) }.files.borrow_mut().push((fd, flags));
    true
}

#[cfg(unix)]
unsafe extern "C" fn modify_fd(raw: *const clap_host, fd: i32, flags: clap_posix_fd_flags) -> bool {
    // SAFETY: as in `request_restart`.
    let mut files = unsafe { host(raw) }.files.borrow_mut();
    let file = files.iter_mut().find(|(other, _)| *other == fd);
    file.map(|file| file.1 = flags).is_some()
}

#[cfg(unix)]
unsafe extern "C" fn unregister_fd(raw: *const clap_host, fd: i32) -> bool {
    // SAFETY: as in `request_restart`.
    let mut files = unsafe { host(raw) }.files.borrow_mut();
    let count = files.len();
    files.retain(|(other, _)| *other != fd);
    files.len() < count
}

impl Host {
    fn new() -> Box<Self> {
        let mut host = Box::new(Self {
            raw: clap_host {
                clap_version: CLAP_VERSION,
                host_data: ptr::null_mut(),
                name: c"atome".as_ptr(),
                vendor: c"atome".as_ptr(),
                url: c"".as_ptr(),
                version: concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast(),
                get_extension: Some(host_extension),
                request_restart: Some(request_restart),
                request_process: Some(nothing_changed),
                request_callback: Some(request_callback),
            },
            main_thread: std::thread::current().id(),
            edits: Edits::new(EDITS),
            taken: AtomicU64::new(0),
            from_plugin: atomic_queue::bounded(EDITS),
            wants_restart: AtomicBool::new(false),
            wants_callback: AtomicBool::new(false),
            wants_flush: AtomicBool::new(false),
            has_new_values: AtomicBool::new(false),
            has_new_params: AtomicBool::new(false),
            is_dirty: AtomicBool::new(false),
            wanted_size: AtomicU64::new(0),
            resize: RefCell::new(None),
            timers: RefCell::default(),
            next_timer: Cell::new(0),
            #[cfg(unix)]
            files: RefCell::default(),
        });
        host.raw.host_data = ptr::from_mut(&mut *host).cast();
        host
    }

    fn resize_window(&self, width: u32, height: u32) -> bool {
        // The callback is taken out while it runs, because it may call back into the editor.
        let Some(mut resize) = self.resize.take() else { return false };
        let accepted = resize(width, height);
        self.resize.replace(Some(resize));
        accepted
    }
}

// -----------------------------------------------------------------------------
//  Events
// -----------------------------------------------------------------------------

#[derive(Clone, Copy)]
#[repr(C)]
union Slot {
    header: clap_event_header,
    note: clap_event_note,
    expression: clap_event_note_expression,
    value: clap_event_param_value,
    midi: clap_event_midi,
    /// Until [`List::link`] the buffer is a position in the list's bytes.
    sysex: clap_event_midi_sysex,
}

/// The events of one block, sorted by time.
struct List {
    slots: Vec<Slot>,
    bytes: Vec<u8>,
}

fn header<T>(kind: clap_event_type, frame: usize) -> clap_event_header {
    clap_event_header {
        size: size_of::<T>() as u32,
        time: u32::try_from(frame).unwrap_or(u32::MAX),
        space_id: CLAP_CORE_EVENT_SPACE_ID,
        type_: kind,
        flags: 0,
    }
}

impl List {
    fn new() -> Self {
        Self { slots: Vec::with_capacity(EVENTS), bytes: Vec::with_capacity(SYSEX_BYTES) }
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.bytes.clear();
    }

    fn push(&mut self, slot: Slot) -> bool {
        // SAFETY: every kind of slot starts with a header.
        let time = |slot: &Slot| unsafe { slot.header.time };
        let has_room = self.slots.len() < EVENTS;
        if has_room {
            let place = self.slots.partition_point(|other| time(other) <= time(&slot));
            self.slots.insert(place, slot);
        }
        has_room
    }

    fn push_value(&mut self, frame: usize, range: &Range, value: f64) -> bool {
        self.push(Slot {
            value: clap_event_param_value {
                header: header::<clap_event_param_value>(CLAP_EVENT_PARAM_VALUE, frame),
                param_id: range.id,
                cookie: range.cookie,
                note_id: -1,
                port_index: -1,
                channel: -1,
                key: -1,
                value: range.plain(value),
            },
        })
    }

    fn push_sysex(&mut self, frame: usize, data: &[u8]) -> bool {
        let start = self.bytes.len();
        if start + data.len() > SYSEX_BYTES {
            return false;
        }
        self.bytes.extend_from_slice(data);
        self.push(Slot {
            sysex: clap_event_midi_sysex {
                header: header::<clap_event_midi_sysex>(CLAP_EVENT_MIDI_SYSEX, frame),
                port_index: 0,
                buffer: ptr::without_provenance(start),
                size: data.len() as u32,
            },
        })
    }

    fn link(&mut self) {
        let start = self.bytes.as_ptr();
        for slot in &mut self.slots {
            // SAFETY: the header says which field is in use, and the position is inside `bytes`.
            unsafe {
                if slot.header.type_ == CLAP_EVENT_MIDI_SYSEX {
                    slot.sysex.buffer = start.add(slot.sysex.buffer.addr());
                }
            }
        }
    }

    fn as_input(&self) -> clap_input_events {
        clap_input_events { ctx: ptr::from_ref(self).cast_mut().cast(), size: Some(event_count), get: Some(event_at) }
    }
}

unsafe extern "C" fn event_count(list: *const clap_input_events) -> u32 {
    // SAFETY: the context is a list that lives until the call that got it returns.
    unsafe { &*(*list).ctx.cast::<List>() }.slots.len() as u32
}

unsafe extern "C" fn event_at(list: *const clap_input_events, index: u32) -> *const clap_event_header {
    // SAFETY: as in `event_count`.
    let list = unsafe { &*(*list).ctx.cast::<List>() };
    list.slots.get(index as usize).map_or(ptr::null(), |slot| ptr::from_ref(slot).cast())
}

/// Where a plugin puts what it sends.
struct Outbox<'a> {
    host: &'a Host,
    ranges: &'a [Range],
    /// Notes are lost without one, which is so outside of a block.
    list: Option<&'a mut List>,
}

impl Outbox<'_> {
    fn as_output(&mut self) -> clap_output_events {
        clap_output_events { ctx: ptr::from_mut(self).cast(), try_push: Some(take_event) }
    }
}

unsafe extern "C" fn take_event(raw: *const clap_output_events, event: *const clap_event_header) -> bool {
    // SAFETY: the context is an outbox that lives until the call that got it returns, and only one
    // thread uses it.
    let outbox = unsafe { &mut *(*raw).ctx.cast::<Outbox<'_>>() };
    // SAFETY: the plugin passes null or a live event.
    let Some(found) = (unsafe { event.as_ref() }) else { return false };
    if found.space_id != CLAP_CORE_EVENT_SPACE_ID {
        return true;
    }
    // SAFETY: the type says what kind of event it is, and its size is checked.
    unsafe {
        macro_rules! read {
            ($kind:ty) => {{
                if (found.size as usize) < size_of::<$kind>() {
                    return false;
                }
                event.cast::<$kind>().read_unaligned()
            }};
        }
        let from_plugin = &outbox.host.from_plugin;
        match found.type_ {
            CLAP_EVENT_PARAM_GESTURE_BEGIN => from_plugin.push(Edit::Begin(read!(clap_event_param_gesture).param_id)),
            CLAP_EVENT_PARAM_GESTURE_END => from_plugin.push(Edit::End(read!(clap_event_param_gesture).param_id)),
            CLAP_EVENT_PARAM_VALUE => {
                let value = read!(clap_event_param_value);
                let range = find(outbox.ranges, value.param_id);
                range.is_some_and(|range| from_plugin.push(Edit::Change(range.id, range.normalized(value.value))))
            }
            kind => {
                let Some(list) = &mut outbox.list else { return false };
                let slot = match kind {
                    CLAP_EVENT_NOTE_ON | CLAP_EVENT_NOTE_OFF | CLAP_EVENT_NOTE_CHOKE => {
                        Slot { note: read!(clap_event_note) }
                    }
                    CLAP_EVENT_NOTE_EXPRESSION => Slot { expression: read!(clap_event_note_expression) },
                    CLAP_EVENT_MIDI => Slot { midi: read!(clap_event_midi) },
                    CLAP_EVENT_MIDI_SYSEX => {
                        let sysex = read!(clap_event_midi_sysex);
                        if sysex.buffer.is_null() {
                            return false;
                        }
                        let data = std::slice::from_raw_parts(sysex.buffer, sysex.size as usize);
                        return list.push_sysex(found.time as usize, data);
                    }
                    _ => return true,
                };
                list.push(slot)
            }
        }
    }
}

/// The CLAP number and value of one of VST3's per-note controls.
fn expression(kind: u32, value: f64) -> Option<(clap_note_expression, f64)> {
    let expression = i32::try_from(kind).ok().filter(|kind| *kind <= CLAP_NOTE_EXPRESSION_BRIGHTNESS)?;
    Some((
        expression,
        match expression {
            CLAP_NOTE_EXPRESSION_VOLUME => value * 4.0,
            CLAP_NOTE_EXPRESSION_TUNING => (value - 0.5) * 240.0,
            _ => value,
        },
    ))
}

fn read<'a>(slot: &Slot, bytes: &'a [u8]) -> Option<Event<'a>> {
    let channel = |channel: i16| u8::try_from(channel).ok().filter(|channel| *channel < 16);
    let key = |key: i16| u8::try_from(key).ok().filter(|key| *key < 128);
    // SAFETY: the header says which field is in use.
    unsafe {
        Some(match slot.header.type_ {
            CLAP_EVENT_NOTE_ON => {
                let note = slot.note;
                let (channel, key) = (channel(note.channel)?, key(note.key)?);
                Event::NoteOn { channel, key, velocity: note.velocity as f32, id: note.note_id }
            }
            CLAP_EVENT_NOTE_OFF | CLAP_EVENT_NOTE_CHOKE => {
                let note = slot.note;
                let (channel, key) = (channel(note.channel)?, key(note.key)?);
                Event::NoteOff { channel, key, velocity: note.velocity as f32, id: note.note_id }
            }
            CLAP_EVENT_NOTE_EXPRESSION => {
                let note = slot.expression;
                let id = note.note_id;
                match note.expression_id {
                    CLAP_NOTE_EXPRESSION_PRESSURE => {
                        let (channel, key) = (channel(note.channel)?, key(note.key)?);
                        Event::KeyPressure { channel, key, pressure: note.value as f32, id }
                    }
                    CLAP_NOTE_EXPRESSION_TUNING => Event::NoteTuning { id, semitones: note.value },
                    CLAP_NOTE_EXPRESSION_VOLUME => Event::NoteExpression { id, kind: 0, value: note.value / 4.0 },
                    other => Event::NoteExpression { id, kind: u32::try_from(other).ok()?, value: note.value },
                }
            }
            CLAP_EVENT_MIDI => {
                let [status, first, second] = slot.midi.data;
                let (channel, first, second) = (status & 0x0F, first & 0x7F, second & 0x7F);
                let level = |value: u8| f64::from(value) / 127.0;
                match status & 0xF0 {
                    0x90 if second > 0 => {
                        Event::NoteOn { channel, key: first, velocity: level(second) as f32, id: -1 }
                    }
                    0x80 | 0x90 => Event::NoteOff { channel, key: first, velocity: level(second) as f32, id: -1 },
                    0xA0 => Event::KeyPressure { channel, key: first, pressure: level(second) as f32, id: -1 },
                    0xB0 => Event::Controller { channel, number: first, value: level(second) },
                    0xC0 => Event::Program { channel, number: first },
                    0xD0 => Event::ChannelPressure { channel, pressure: level(first) },
                    0xE0 => {
                        let bend = u16::from(second) << 7 | u16::from(first);
                        Event::PitchBend { channel, value: f64::from(bend) / 16384.0 }
                    }
                    _ => return None,
                }
            }
            CLAP_EVENT_MIDI_SYSEX => {
                let start = slot.sysex.buffer.addr();
                Event::Sysex(bytes.get(start..start + slot.sysex.size as usize)?)
            }
            _ => return None,
        })
    }
}

// -----------------------------------------------------------------------------
//  The plugin
// -----------------------------------------------------------------------------

/// The values of a parameter, which CLAP does not normalize.
#[derive(Clone, Copy)]
struct Range {
    id: clap_id,
    least: f64,
    most: f64,
    is_stepped: bool,
    cookie: *mut c_void,
}

impl Range {
    fn new(info: &clap_param_info) -> Self {
        Self {
            id: info.id,
            least: info.min_value,
            most: info.max_value,
            is_stepped: info.flags & CLAP_PARAM_IS_STEPPED != 0,
            cookie: info.cookie,
        }
    }

    fn plain(&self, value: f64) -> f64 {
        let plain = self.least + value.clamp(0.0, 1.0) * (self.most - self.least);
        if self.is_stepped { plain.round() } else { plain }
    }

    fn normalized(&self, plain: f64) -> f64 {
        let width = self.most - self.least;
        if width > 0.0 { ((plain - self.least) / width).clamp(0.0, 1.0) } else { 0.0 }
    }
}

fn find(ranges: &[Range], id: clap_id) -> Option<&Range> {
    ranges.binary_search_by_key(&id, |range| range.id).ok().map(|index| &ranges[index])
}

struct Loaded {
    plugin: *const clap_plugin,
    params: Option<&'static clap_plugin_params>,
    is_active: AtomicBool,
    tail: AtomicU32,
    host: Box<Host>,
    // Last, so that the code stays loaded until the plugin is gone.
    _module: Arc<Module>,
}

// SAFETY: CLAP says which thread may call what. `Controller` makes only the calls of the main
// thread and is not `Send`. `Processor` makes those of the audio thread, and documents that its
// others belong to the main thread. The parts of `Host` that both use are atomic or locked.
unsafe impl Send for Loaded {}
// SAFETY: as above.
unsafe impl Sync for Loaded {}

impl Drop for Loaded {
    fn drop(&mut self) {
        // SAFETY: the plugin is live, off, and nothing else uses it any more.
        if let Some(destroy) = unsafe { (*self.plugin).destroy } {
            // SAFETY: as above.
            unsafe { destroy(self.plugin) };
        }
    }
}

impl Loaded {
    /// The `'static` ends with the plugin, so results must not leave this module.
    fn extension<T>(&self, id: &CStr) -> Option<&'static T> {
        // SAFETY: the plugin is live, and CLAP says what each id returns.
        unsafe { (*self.plugin).get_extension.and_then(|get| get(self.plugin, id.as_ptr()).cast::<T>().as_ref()) }
    }

    fn param_infos(&self) -> Vec<clap_param_info> {
        let Some(params) = self.params else { return Vec::new() };
        // SAFETY: this is the main thread, and the struct is plain numbers and text.
        unsafe {
            let count = params.count.map_or(0, |count| count(self.plugin));
            let info = |index| {
                let mut info: clap_param_info = std::mem::zeroed();
                params.get_info?(self.plugin, index, &raw mut info).then_some(info)
            };
            (0..count).filter_map(info).collect()
        }
    }

    fn ranges(&self) -> Vec<Range> {
        let mut ranges: Vec<Range> = self.param_infos().iter().map(Range::new).collect();
        ranges.sort_by_key(|range| range.id);
        ranges
    }

    fn ports(&self, is_input: bool) -> Vec<Port> {
        let Some(ports) = self.extension::<clap_plugin_audio_ports>(CLAP_EXT_AUDIO_PORTS) else { return Vec::new() };
        // SAFETY: this is the main thread, and the struct is plain numbers and text.
        unsafe {
            let count = ports.count.map_or(0, |count| count(self.plugin, is_input));
            let port = |index| {
                let mut info: clap_audio_port_info = std::mem::zeroed();
                let is_known = ports.get.is_some_and(|get| get(self.plugin, index, is_input, &raw mut info));
                Some(if is_known { self.port(is_input, index, &info) } else { Port::default() })
            };
            (0..count).filter_map(port).collect()
        }
    }

    /// # Safety
    ///
    /// The type of the port is null or text.
    unsafe fn port(&self, is_input: bool, index: u32, info: &clap_audio_port_info) -> Port {
        let count = info.channel_count.min(63) as usize;
        // SAFETY: the caller's promise.
        let is_surround = !info.port_type.is_null() && unsafe { CStr::from_ptr(info.port_type) } == CLAP_PORT_SURROUND;
        if is_surround {
            let mut map = [0u8; 64];
            let surround = self
                .extension::<clap_plugin_surround>(CLAP_EXT_SURROUND)
                .or_else(|| self.extension(CLAP_EXT_SURROUND_COMPAT));
            let get = surround.and_then(|surround| surround.get_channel_map);
            // SAFETY: this is the main thread, and `map` has the size that is passed.
            let filled = get.map_or(0, |get| unsafe { get(self.plugin, is_input, index, map.as_mut_ptr(), 64) });
            let bits = map[..count].iter().fold(0, |bits, speaker| bits | speaker_bit(*speaker));
            if filled as usize == count && Speakers(bits).channels() == count {
                let place = |speaker: &u8| (bits & (speaker_bit(*speaker) - 1)).count_ones() as usize;
                return Port { speakers: Speakers(bits), order: map[..count].iter().map(place).collect() };
            }
        }
        let speakers = match count {
            1 => Speakers::MONO,
            2 => Speakers::STEREO,
            _ => Speakers((1 << count) - 1),
        };
        Port { speakers, order: (0..count).collect() }
    }

    fn speakers(&self, is_input: bool) -> Vec<Speakers> {
        self.ports(is_input).into_iter().map(|port| port.speakers).collect()
    }

    /// Sends what waits to a plugin that is off.
    fn flush(&self, ranges: &[Range]) {
        let Some(flush) = self.params.and_then(|params| params.flush) else { return };
        let mut list = List::new();
        while let Some((id, value)) = self.host.edits.pop() {
            self.host.taken.fetch_add(1, Ordering::AcqRel);
            if let Some(range) = find(ranges, id) {
                list.push_value(0, range, value);
            }
        }
        let mut outbox = Outbox { host: &self.host, ranges, list: None };
        let (input, output) = (list.as_input(), outbox.as_output());
        // SAFETY: this is the main thread, the plugin is off, and both lists live until it returns.
        unsafe { flush(self.plugin, &raw const input, &raw const output) };
    }
}

#[derive(Default)]
struct Port {
    speakers: Speakers,
    /// Where each of the plugin's channels is in ours, which follow the bits of the speakers.
    order: Vec<usize>,
}

/// CLAP numbers its speakers like VST3, apart from the two top side ones.
fn speaker_bit(speaker: u8) -> u64 {
    match u32::from(speaker) {
        CLAP_SURROUND_TSL => 1 << 24,
        CLAP_SURROUND_TSR => 1 << 25,
        speaker => 1 << speaker.min(63),
    }
}

fn speaker_map(speakers: Speakers) -> Option<Vec<u8>> {
    let speaker = |bit: u8| match bit {
        0..=17 => Some(bit),
        24 => Some(CLAP_SURROUND_TSL as u8),
        25 => Some(CLAP_SURROUND_TSR as u8),
        _ => None,
    };
    (0..64).filter(|bit| speakers.0 >> bit & 1 != 0).map(speaker).collect()
}

/// Opens a plugin of a `.clap` file: the one with this `id`, or the first.
///
/// Call it on the main thread. It runs the plugin's code, which can crash. Scan in a helper
/// process to find out first.
///
/// # Errors
///
/// The file will not load, or it does not hold the plugin.
pub fn open(file: &Path, id: Option<&str>) -> Result<Halves, Error> {
    super::instance::prepare_thread();
    let module = Module::open(file)?;
    let descriptors = module.descriptors()?;
    let mut found = descriptors.into_iter();
    let found = match id {
        // SAFETY: the text of a descriptor is null or ends with a zero.
        Some(id) => found.find(|descriptor| unsafe { string(descriptor.id) } == id),
        None => found.next(),
    };
    let descriptor = found.ok_or_else(|| Error::Load("the file does not hold this plugin".into()))?;
    let listed = listed(descriptor);
    let host = Host::new();
    let factory = module.factory()?;
    // SAFETY: the factory is live, and the host lives longer than the plugin.
    let plugin = factory.create_plugin.map(|create| unsafe { create(factory, &raw const host.raw, descriptor.id) });
    let plugin = plugin.filter(|plugin| !plugin.is_null()).ok_or(Error::Refused("start"))?;
    let mut loaded = Loaded {
        plugin,
        params: None,
        is_active: AtomicBool::new(false),
        tail: AtomicU32::new(0),
        host,
        _module: Arc::clone(&module),
    };
    // SAFETY: the plugin was just made, and this is the first call it gets.
    if !unsafe { (*plugin).init.is_some_and(|init| init(plugin)) } {
        return Err(Error::Refused("initialize"));
    }
    loaded.params = loaded.extension(CLAP_EXT_PARAMS);
    let notes = |is_input| {
        let ports = loaded.extension::<clap_plugin_note_ports>(CLAP_EXT_NOTE_PORTS)?.count?;
        // SAFETY: this is the main thread.
        Some(unsafe { ports(plugin, is_input) } > 0)
    };
    let gui = loaded.extension::<clap_plugin_gui>(CLAP_EXT_GUI);
    let info = Info {
        name: listed.name,
        vendor: listed.vendor,
        version: listed.version,
        id: listed.id,
        inputs: loaded.speakers(true),
        outputs: loaded.speakers(false),
        takes_notes: notes(true).unwrap_or(false),
        sends_notes: notes(false).unwrap_or(false),
        is_instrument: listed.is_instrument,
        // SAFETY: this is the main thread.
        has_editor: gui.and_then(|gui| gui.is_api_supported).is_some_and(|ask| unsafe { ask(plugin, API.as_ptr(), false) }),
    };
    let ranges = loaded.ranges();
    let loaded = Arc::new(loaded);
    let half =
        Half { loaded: Arc::clone(&loaded), info, gui, ranges, set: Vec::new(), sent: 0, is_open: false, _main_thread: std::marker::PhantomData };
    Ok((Box::new(half), Box::new(Audio::new(loaded))))
}

const API: &CStr = if cfg!(windows) {
    CLAP_WINDOW_API_WIN32
} else if cfg!(target_vendor = "apple") {
    CLAP_WINDOW_API_COCOA
} else {
    CLAP_WINDOW_API_X11
};

// -----------------------------------------------------------------------------
//  The main thread
// -----------------------------------------------------------------------------

struct Half {
    loaded: Arc<Loaded>,
    info: Info,
    gui: Option<&'static clap_plugin_gui>,
    ranges: Vec<Range>,
    /// Values that the processor has not taken yet, and how many were ever sent.
    set: Vec<(clap_id, f64)>,
    sent: u64,
    is_open: bool,
    _main_thread: std::marker::PhantomData<*const ()>,
}

impl Half {
    fn run_timers(&self) {
        let now = Instant::now();
        let mut due = Vec::new();
        for timer in self.loaded.host.timers.borrow_mut().iter_mut().filter(|timer| now >= timer.next) {
            timer.next = now + timer.interval;
            due.push(timer.id);
        }
        let support = self.loaded.extension::<clap_plugin_timer_support>(CLAP_EXT_TIMER_SUPPORT);
        if let Some(on_timer) = support.and_then(|support| support.on_timer) {
            for id in due {
                // SAFETY: this is the main thread.
                unsafe { on_timer(self.loaded.plugin, id) };
            }
        }
    }

    #[cfg(unix)]
    fn run_files(&self) {
        const PAIRS: [(clap_posix_fd_flags, i16); 3] =
            [(CLAP_POSIX_FD_READ, 1), (CLAP_POSIX_FD_WRITE, 4), (CLAP_POSIX_FD_ERROR, 8)];
        let files = self.loaded.host.files.borrow().clone();
        let wanted: Vec<(i32, i16)> = files
            .iter()
            .map(|(fd, flags)| {
                let pairs = PAIRS.iter().filter(|(flag, _)| flags & flag != 0);
                (*fd, pairs.fold(0, |events, (_, event)| events | event))
            })
            .collect();
        let support = self.loaded.extension::<clap_plugin_posix_fd_support>(CLAP_EXT_POSIX_FD_SUPPORT);
        let Some(on_fd) = support.and_then(|support| support.on_fd) else { return };
        for (fd, ready) in super::instance::poll_files(&wanted) {
            let flags = PAIRS.iter().filter(|(_, event)| ready & event != 0).fold(0, |flags, (flag, _)| flags | flag);
            // SAFETY: this is the main thread.
            unsafe { on_fd(self.loaded.plugin, fd, if flags == 0 { CLAP_POSIX_FD_ERROR } else { flags }) };
        }
    }
}

impl Controller for Half {
    fn info(&self) -> &Info {
        &self.info
    }

    fn params(&self) -> Vec<ParamInfo> {
        let param = |info: clap_param_info| {
            let range = Range::new(&info);
            let has = |flag| info.flags & flag != 0;
            ParamInfo {
                id: info.id,
                name: fixed_string(&info.name),
                unit: String::new(),
                group: fixed_string(&info.module),
                default: range.normalized(info.default_value),
                steps: if range.is_stepped { (range.most - range.least).max(0.0) as u32 } else { 0 },
                is_automatable: has(CLAP_PARAM_IS_AUTOMATABLE),
                is_bypass: has(CLAP_PARAM_IS_BYPASS),
                is_hidden: has(CLAP_PARAM_IS_HIDDEN),
                is_read_only: has(CLAP_PARAM_IS_READONLY),
            }
        };
        self.loaded.param_infos().into_iter().map(param).collect()
    }

    fn value(&self, id: u32) -> f64 {
        if let Some((_, value)) = self.set.iter().find(|(other, _)| *other == id) {
            return *value;
        }
        let (Some(range), Some(get)) = (find(&self.ranges, id), self.loaded.params.and_then(|params| params.get_value))
        else {
            return 0.0;
        };
        let mut value = 0.0;
        // SAFETY: this is the main thread, and there is room for one number.
        if unsafe { get(self.loaded.plugin, id, &raw mut value) } { range.normalized(value) } else { 0.0 }
    }

    fn set_value(&mut self, id: u32, value: f64) {
        let value = value.clamp(0.0, 1.0);
        // Many edits of one parameter count once while they wait, so this only counts new ones.
        self.sent += u64::from(self.loaded.host.edits.set(id, value));
        if self.loaded.is_active.load(Ordering::Acquire) {
            match self.set.iter_mut().find(|(other, _)| *other == id) {
                Some(set) => set.1 = value,
                None => self.set.push((id, value)),
            }
        } else {
            self.loaded.flush(&self.ranges);
        }
    }

    fn to_text(&self, id: u32, value: f64) -> Option<String> {
        let range = find(&self.ranges, id)?;
        let mut text: [c_char; TEXT] = [0; TEXT];
        // SAFETY: this is the main thread, and `text` has the size that is passed.
        let is_known = unsafe {
            self.loaded.params?.value_to_text?(self.loaded.plugin, id, range.plain(value), text.as_mut_ptr(), TEXT as u32)
        };
        is_known.then(|| fixed_string(&text))
    }

    fn parse_text(&self, id: u32, text: &str) -> Option<f64> {
        let range = find(&self.ranges, id)?;
        let text = CString::new(text).ok()?;
        let mut value = 0.0;
        // SAFETY: this is the main thread, and `text` ends with a zero.
        let is_known =
            unsafe { self.loaded.params?.text_to_value?(self.loaded.plugin, id, text.as_ptr(), &raw mut value) };
        is_known.then(|| range.normalized(value))
    }

    fn save(&self) -> Result<State, Error> {
        unsafe extern "C" fn write(stream: *const clap_ostream, data: *const c_void, size: u64) -> i64 {
            // SAFETY: the context is the vector below, and the plugin passes `size` bytes.
            unsafe {
                let bytes = std::slice::from_raw_parts(data.cast::<u8>(), size as usize);
                (*(*stream).ctx.cast::<Vec<u8>>()).extend_from_slice(bytes);
            }
            size as i64
        }
        let mut bytes = Vec::new();
        let Some(state) = self.loaded.extension::<clap_plugin_state>(CLAP_EXT_STATE) else {
            return Ok(State::default());
        };
        let stream = clap_ostream { ctx: ptr::from_mut(&mut bytes).cast(), write: Some(write) };
        // SAFETY: this is the main thread, and the stream lives until the call returns.
        let is_saved = state.save.is_some_and(|save| unsafe { save(self.loaded.plugin, &raw const stream) });
        is_saved.then_some(State { processor: bytes, controller: Vec::new() }).ok_or(Error::Refused("save its state"))
    }

    fn load(&mut self, state: &State) -> Result<(), Error> {
        unsafe extern "C" fn read(stream: *const clap_istream, data: *mut c_void, size: u64) -> i64 {
            // SAFETY: the context is the slice below, and the plugin passes room for `size` bytes.
            unsafe {
                let left = &mut *(*stream).ctx.cast::<&[u8]>();
                let count = left.len().min(size as usize);
                ptr::copy_nonoverlapping(left.as_ptr(), data.cast(), count);
                *left = &left[count..];
                count as i64
            }
        }
        if state.processor.is_empty() {
            return Ok(());
        }
        let mut left: &[u8] = &state.processor;
        let extension = self.loaded.extension::<clap_plugin_state>(CLAP_EXT_STATE);
        let load = extension.and_then(|state| state.load).ok_or(Error::Refused("load its state"))?;
        let stream = clap_istream { ctx: ptr::from_mut(&mut left).cast(), read: Some(read) };
        self.set.clear();
        // SAFETY: this is the main thread, and the stream lives until the call returns.
        let is_loaded = unsafe { load(self.loaded.plugin, &raw const stream) };
        is_loaded.then_some(()).ok_or(Error::Refused("load its state"))
    }

    fn poll(&mut self) -> Changes {
        let host = &self.loaded.host;
        self.run_timers();
        #[cfg(unix)]
        self.run_files();
        if host.wants_callback.swap(false, Ordering::AcqRel) {
            // SAFETY: the plugin is live, and this is the main thread.
            unsafe {
                if let Some(call) = (*self.loaded.plugin).on_main_thread {
                    call(self.loaded.plugin);
                }
            }
        }
        let size = host.wanted_size.swap(0, Ordering::AcqRel);
        if size != 0 && host.resize_window((size >> 32) as u32, size as u32) {
            self.resize_editor((size >> 32) as u32, size as u32);
        }
        let host = &self.loaded.host;
        let params = host.has_new_params.swap(false, Ordering::AcqRel);
        if params {
            self.ranges = self.loaded.ranges();
        }
        host.edits.pass_on();
        let wants_flush = host.wants_flush.swap(false, Ordering::AcqRel);
        if !self.loaded.is_active.load(Ordering::Acquire) && (wants_flush || host.taken.load(Ordering::Acquire) < self.sent) {
            self.loaded.flush(&self.ranges);
        }
        if host.taken.load(Ordering::Acquire) >= self.sent {
            self.set.clear();
        }
        Changes {
            edits: std::iter::from_fn(|| host.from_plugin.pop()).collect(),
            values: host.has_new_values.swap(false, Ordering::AcqRel),
            params,
            restart: host.wants_restart.swap(false, Ordering::AcqRel),
            is_dirty: host.is_dirty.swap(false, Ordering::AcqRel),
        }
    }

    fn open_editor(&mut self, parent: WindowHandle, scale: f64, resize: Resize) -> Result<(u32, u32), Error> {
        self.close_editor();
        let plugin = self.loaded.plugin;
        let gui = self.gui.ok_or(Error::Refused("make an editor"))?;
        let (api, specific) = match parent {
            WindowHandle::NSView(view) => (CLAP_WINDOW_API_COCOA, clap_window_handle { cocoa: view }),
            WindowHandle::HWND(window) => (CLAP_WINDOW_API_WIN32, clap_window_handle { win32: window }),
            WindowHandle::X11(window) => (CLAP_WINDOW_API_X11, clap_window_handle { x11: window as _ }),
        };
        let window = clap_window { api: api.as_ptr(), specific };
        // SAFETY: this is the main thread, the caller's window is live, and this is the order that
        // CLAP asks for.
        unsafe {
            if !gui.create.is_some_and(|create| create(plugin, api.as_ptr(), false)) {
                return Err(Error::Refused("open its editor in this kind of window"));
            }
            self.is_open = true;
            if let Some(set_scale) = gui.set_scale.filter(|_| !cfg!(target_vendor = "apple")) {
                set_scale(plugin, scale);
            }
            let (mut width, mut height) = (0, 0);
            let is_sized = gui.get_size.is_some_and(|get| get(plugin, &raw mut width, &raw mut height));
            if !is_sized || !gui.set_parent.is_some_and(|set| set(plugin, &raw const window)) {
                self.close_editor();
                return Err(Error::Refused("open its editor"));
            }
            self.loaded.host.resize.replace(Some(resize));
            // Some plugins show themselves with their parent and refuse this call.
            if let Some(show) = gui.show {
                show(plugin);
            }
            Ok((width, height))
        }
    }

    fn close_editor(&mut self) {
        self.loaded.host.resize.replace(None);
        if std::mem::take(&mut self.is_open) {
            if let Some(destroy) = self.gui.and_then(|gui| gui.destroy) {
                // SAFETY: this is the main thread, and the editor exists.
                unsafe { destroy(self.loaded.plugin) };
            }
        }
    }

    fn can_resize_editor(&self) -> bool {
        let can_resize = self.gui.and_then(|gui| gui.can_resize).filter(|_| self.is_open);
        // SAFETY: this is the main thread, and the editor exists.
        can_resize.is_some_and(|can_resize| unsafe { can_resize(self.loaded.plugin) })
    }

    fn resize_editor(&mut self, mut width: u32, mut height: u32) -> Option<(u32, u32)> {
        let gui = self.gui.filter(|_| self.is_open)?;
        // SAFETY: this is the main thread, and the editor exists.
        unsafe {
            if let Some(adjust) = gui.adjust_size {
                adjust(self.loaded.plugin, &raw mut width, &raw mut height);
            }
            gui.set_size?(self.loaded.plugin, width, height).then_some((width, height))
        }
    }
}

impl Drop for Half {
    fn drop(&mut self) {
        self.close_editor();
    }
}

// -----------------------------------------------------------------------------
//  The audio thread
// -----------------------------------------------------------------------------

struct Audio {
    loaded: Arc<Loaded>,
    inputs: Vec<Bus>,
    outputs: Vec<Bus>,
    input_buffers: Vec<clap_audio_buffer>,
    output_buffers: Vec<clap_audio_buffer>,
    events_in: List,
    events_out: UnsafeCell<List>,
    ranges: Vec<Range>,
    tail: Option<unsafe extern "C" fn(*const clap_plugin) -> u32>,
    takes_clap: bool,
    takes_midi: bool,
    is_processing: bool,
    sample_rate: f64,
    max_frames: usize,
    steady: i64,
    /// Counts on when the host does not say where it is.
    clock: i64,
    latency: u32,
}

// SAFETY: the pointers lead to the plugin, whose thread rules the methods follow, and into the
// vectors beside them. One thread at a time uses them.
unsafe impl Send for Audio {}

impl Audio {
    fn new(loaded: Arc<Loaded>) -> Self {
        Self {
            loaded,
            inputs: Vec::new(),
            outputs: Vec::new(),
            input_buffers: Vec::new(),
            output_buffers: Vec::new(),
            events_in: List::new(),
            events_out: UnsafeCell::new(List::new()),
            ranges: Vec::new(),
            tail: None,
            takes_clap: false,
            takes_midi: false,
            is_processing: false,
            sample_rate: 0.0,
            max_frames: 0,
            steady: 0,
            clock: 0,
            latency: 0,
        }
    }

    /// Asks for the layout, while the plugin is off.
    fn arrange(&self, setup: &Setup) {
        let (inputs, outputs) = (self.loaded.speakers(true), self.loaded.speakers(false));
        let mut wanted = Vec::new();
        for (is_input, index, ports, speakers) in
            [(true, 0, &inputs, setup.input), (true, 1, &inputs, setup.sidechain), (false, 0, &outputs, setup.output)]
        {
            if speakers != Speakers::NONE && ports.get(index).is_some_and(|port| *port != speakers) {
                wanted.push((is_input, index as u32, speakers, speaker_map(speakers).unwrap_or_default()));
            }
        }
        if !wanted.is_empty() && !self.configure(&wanted) {
            self.select(setup);
        }
        let activation = self
            .loaded
            .extension::<clap_plugin_audio_ports_activation>(CLAP_EXT_AUDIO_PORTS_ACTIVATION)
            .or_else(|| self.loaded.extension(CLAP_EXT_AUDIO_PORTS_ACTIVATION_COMPAT));
        if let Some(set_active) = activation.and_then(|activation| activation.set_active) {
            for index in 0..self.loaded.speakers(true).len() {
                let is_on = match index {
                    0 => setup.input != Speakers::NONE,
                    1 => setup.sidechain != Speakers::NONE,
                    _ => false,
                };
                // SAFETY: activation runs on the main thread while the plugin is off.
                unsafe { set_active(self.loaded.plugin, true, index as u32, is_on, 32) };
            }
        }
    }

    fn configure(&self, wanted: &[(bool, u32, Speakers, Vec<u8>)]) -> bool {
        let ports = self
            .loaded
            .extension::<clap_plugin_configurable_audio_ports>(CLAP_EXT_CONFIGURABLE_AUDIO_PORTS)
            .or_else(|| self.loaded.extension(CLAP_EXT_CONFIGURABLE_AUDIO_PORTS_COMPAT));
        let request = |(is_input, port_index, speakers, map): &(bool, u32, Speakers, Vec<u8>)| {
            let (port_type, port_details) = match *speakers {
                Speakers::MONO => (CLAP_PORT_MONO.as_ptr(), ptr::null()),
                Speakers::STEREO => (CLAP_PORT_STEREO.as_ptr(), ptr::null()),
                _ if !map.is_empty() => (CLAP_PORT_SURROUND.as_ptr(), map.as_ptr().cast()),
                _ => (ptr::null(), ptr::null()),
            };
            let channel_count = speakers.channels() as u32;
            clap_audio_port_configuration_request {
                is_input: *is_input,
                port_index: *port_index,
                channel_count,
                port_type,
                port_details,
            }
        };
        let requests: Vec<_> = wanted.iter().map(request).collect();
        let apply = ports.and_then(|ports| ports.apply_configuration);
        // SAFETY: activation runs on the main thread while the plugin is off, and the requests and
        // their maps live until the call returns.
        apply.is_some_and(|apply| unsafe { apply(self.loaded.plugin, requests.as_ptr(), requests.len() as u32) })
    }

    /// Picks one of the plugin's fixed layouts by its channel counts.
    fn select(&self, setup: &Setup) {
        let configs = self.loaded.extension::<clap_plugin_audio_ports_config>(CLAP_EXT_AUDIO_PORTS_CONFIG);
        let Some(clap_plugin_audio_ports_config { count: Some(count), get: Some(get), select: Some(select) }) = configs
        else {
            return;
        };
        let plugin = self.loaded.plugin;
        // SAFETY: activation runs on the main thread while the plugin is off, and the struct is
        // plain numbers and text.
        unsafe {
            for index in 0..count(plugin) {
                let mut config: clap_audio_ports_config = std::mem::zeroed();
                let is_known = get(plugin, index, &raw mut config);
                let input = if config.has_main_input { config.main_input_channel_count as usize } else { 0 };
                let output = if config.has_main_output { config.main_output_channel_count as usize } else { 0 };
                if is_known && input == setup.input.channels() && output == setup.output.channels() {
                    select(plugin, config.id);
                    return;
                }
            }
        }
    }

    fn send_midi(&mut self, frame: usize, data: [u8; 3]) -> bool {
        let header = header::<clap_event_midi>(CLAP_EVENT_MIDI, frame);
        self.takes_midi && self.events_in.push(Slot { midi: clap_event_midi { header, port_index: 0, data } })
    }

    fn send_note(&mut self, frame: usize, kind: clap_event_type, note: (u8, u8, f32, i32)) -> bool {
        let (channel, key, velocity, note_id) = note;
        if !self.takes_clap {
            let status = if kind == CLAP_EVENT_NOTE_ON { 0x90 } else { 0x80 };
            let least = u8::from(kind == CLAP_EVENT_NOTE_ON);
            return self.send_midi(frame, [status | channel, key, midi_level(velocity.into()).max(least)]);
        }
        self.events_in.push(Slot {
            note: clap_event_note {
                header: header::<clap_event_note>(kind, frame),
                note_id,
                port_index: 0,
                channel: channel.into(),
                key: key.into(),
                velocity: velocity.into(),
            },
        })
    }

    fn send_expression(&mut self, frame: usize, kind: clap_note_expression, value: f64, note: (i32, i16, i16)) -> bool {
        let (note_id, channel, key) = note;
        self.takes_clap
            && self.events_in.push(Slot {
                expression: clap_event_note_expression {
                    header: header::<clap_event_note_expression>(CLAP_EVENT_NOTE_EXPRESSION, frame),
                    expression_id: kind,
                    note_id,
                    port_index: 0,
                    channel,
                    key,
                    value,
                },
            })
    }

    fn transport(&mut self, frames: usize, transport: &Transport) -> clap_event_transport {
        let position = transport.frames.unwrap_or(self.clock);
        if transport.is_playing || transport.frames.is_some() {
            self.clock = position + frames as i64 * i64::from(transport.is_playing);
        }
        let beats = |beats: f64| (beats * CLAP_BEATTIME_FACTOR as f64).round() as i64;
        let seconds = |seconds: f64| (seconds * CLAP_SECTIME_FACTOR as f64).round() as i64;
        let mut flags = CLAP_TRANSPORT_HAS_SECONDS_TIMELINE;
        let mut know = |flag, is_known: bool| flags |= if is_known { flag } else { 0 };
        know(CLAP_TRANSPORT_HAS_TEMPO, transport.tempo.is_some());
        know(CLAP_TRANSPORT_HAS_BEATS_TIMELINE, transport.beats.is_some());
        know(CLAP_TRANSPORT_HAS_TIME_SIGNATURE, transport.time_signature.is_some());
        know(CLAP_TRANSPORT_IS_PLAYING, transport.is_playing);
        know(CLAP_TRANSPORT_IS_RECORDING, transport.is_recording);
        know(CLAP_TRANSPORT_IS_LOOP_ACTIVE, transport.loop_beats.is_some());
        let tempo = transport.tempo.unwrap_or(120.0);
        let (top, bottom) = transport.time_signature.unwrap_or((4, 4));
        let bar = f64::from(top) * 4.0 / f64::from(bottom.max(1));
        let bar_start = transport.bar_start.unwrap_or(0.0);
        let (start, end) = transport.loop_beats.unwrap_or((0.0, 0.0));
        clap_event_transport {
            header: header::<clap_event_transport>(CLAP_EVENT_TRANSPORT, 0),
            flags,
            song_pos_beats: beats(transport.beats.unwrap_or(0.0)),
            song_pos_seconds: seconds(position as f64 / self.sample_rate),
            tempo,
            tempo_inc: 0.0,
            loop_start_beats: beats(start),
            loop_end_beats: beats(end),
            loop_start_seconds: seconds(start * 60.0 / tempo),
            loop_end_seconds: seconds(end * 60.0 / tempo),
            bar_start: beats(bar_start),
            bar_number: if bar > 0.0 { (bar_start / bar).round() as i32 } else { 0 },
            tsig_num: top,
            tsig_denom: bottom,
        }
    }
}

fn midi_level(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 127.0).round() as u8
}

impl Processor for Audio {
    fn activate(&mut self, setup: &Setup) -> Result<(Speakers, Speakers), Error> {
        self.deactivate();
        let plugin = self.loaded.plugin;
        let max_frames = setup.max_frames.max(1);
        self.arrange(setup);
        let render = self.loaded.extension::<clap_plugin_render>(CLAP_EXT_RENDER);
        if let Some(set) = render.and_then(|render| render.set) {
            let mode = if setup.is_offline { CLAP_RENDER_OFFLINE } else { CLAP_RENDER_REALTIME };
            // SAFETY: activation runs on the main thread.
            unsafe { set(plugin, mode) };
        }
        // SAFETY: as above, and the plugin is off.
        let is_on = unsafe {
            (*plugin).activate.is_some_and(|activate| activate(plugin, setup.sample_rate, 1, max_frames as u32))
        };
        if !is_on {
            return Err(Error::Refused("start"));
        }
        self.loaded.is_active.store(true, Ordering::Release);
        let (inputs, outputs) = (self.loaded.ports(true), self.loaded.ports(false));
        let make = |ports: &[Port]| ports.iter().map(|port| Bus::new(&port.order, max_frames)).collect();
        (self.inputs, self.outputs) = (make(&inputs), make(&outputs));
        self.input_buffers = Vec::with_capacity(inputs.len());
        self.output_buffers = Vec::with_capacity(outputs.len());
        self.ranges = self.loaded.ranges();
        self.events_in.clear();
        self.events_out.get_mut().clear();
        self.tail = self.loaded.extension::<clap_plugin_tail>(CLAP_EXT_TAIL).and_then(|tail| tail.get);
        // SAFETY: activation runs on the main thread, and the plugin is on.
        self.loaded.tail.store(self.tail.map_or(0, |get| unsafe { get(plugin) }), Ordering::Release);
        let latency = self.loaded.extension::<clap_plugin_latency>(CLAP_EXT_LATENCY).and_then(|latency| latency.get);
        // SAFETY: activation runs on the main thread, and the plugin is on.
        self.latency = latency.map_or(0, |get| unsafe { get(plugin) });
        let notes = self.loaded.extension::<clap_plugin_note_ports>(CLAP_EXT_NOTE_PORTS).and_then(|ports| ports.get);
        // SAFETY: as above, and the struct is plain numbers and text.
        let dialects = unsafe {
            let mut port: clap_note_port_info = std::mem::zeroed();
            if notes.is_some_and(|get| get(plugin, 0, true, &raw mut port)) { port.supported_dialects } else { 0 }
        };
        self.takes_clap = dialects & CLAP_NOTE_DIALECT_CLAP != 0;
        self.takes_midi = dialects & (CLAP_NOTE_DIALECT_MIDI | CLAP_NOTE_DIALECT_MIDI_MPE) != 0;
        (self.sample_rate, self.max_frames) = (setup.sample_rate, max_frames);
        (self.steady, self.clock) = (0, 0);
        let first = |ports: &[Port]| ports.first().map(|port| port.speakers).unwrap_or_default();
        Ok((first(&inputs), first(&outputs)))
    }

    fn deactivate(&mut self) {
        let plugin = self.loaded.plugin;
        // SAFETY: this runs on the main thread, and no block is being processed. The call that
        // belongs to the audio thread is safe here, because that thread has stopped.
        unsafe {
            if std::mem::take(&mut self.is_processing) {
                if let Some(stop) = (*plugin).stop_processing {
                    as_audio(|| stop(plugin));
                }
            }
            if self.loaded.is_active.swap(false, Ordering::AcqRel) {
                if let Some(deactivate) = (*plugin).deactivate {
                    deactivate(plugin);
                }
            }
        }
        self.max_frames = 0;
    }

    fn reset(&mut self) {
        self.events_in.clear();
        let plugin = self.loaded.plugin;
        // SAFETY: the plugin is live, and this is the audio thread.
        if let Some(reset) = unsafe { (*plugin).reset }.filter(|_| self.max_frames > 0) {
            // SAFETY: as above, and the plugin is on.
            as_audio(|| unsafe { reset(plugin) });
        }
    }

    fn latency(&self) -> u32 {
        self.latency
    }

    fn tail(&self) -> u32 {
        match self.loaded.tail.load(Ordering::Acquire) {
            // CLAP says that everything from here on is endless.
            tail if tail >= i32::MAX as u32 => u32::MAX,
            tail => tail,
        }
    }

    fn input(&mut self, bus: usize, channel: usize) -> Option<&mut [f32]> {
        self.inputs.get_mut(bus)?.channel_mut(channel)
    }

    fn output(&self, bus: usize, channel: usize) -> Option<&[f32]> {
        self.outputs.get(bus)?.channel(channel)
    }

    fn send(&mut self, frame: usize, event: Event<'_>) -> bool {
        match event {
            Event::NoteOn { channel, key, velocity, id } => {
                self.send_note(frame, CLAP_EVENT_NOTE_ON, (channel & 15, key & 127, velocity, id))
            }
            Event::NoteOff { channel, key, velocity, id } => {
                self.send_note(frame, CLAP_EVENT_NOTE_OFF, (channel & 15, key & 127, velocity, id))
            }
            Event::KeyPressure { channel, key, pressure, id } => {
                let note = (id, i16::from(channel), i16::from(key));
                self.send_expression(frame, CLAP_NOTE_EXPRESSION_PRESSURE, pressure.into(), note)
                    || self.send_midi(frame, [0xA0 | channel & 15, key & 127, midi_level(pressure.into())])
            }
            Event::NoteTuning { id, semitones } => {
                self.send_expression(frame, CLAP_NOTE_EXPRESSION_TUNING, semitones.clamp(-120.0, 120.0), (id, -1, -1))
            }
            Event::NoteExpression { id, kind, value } => expression(kind, value)
                .is_some_and(|(kind, value)| self.send_expression(frame, kind, value, (id, -1, -1))),
            Event::ChannelPressure { channel, pressure } => {
                self.send_midi(frame, [0xD0 | channel & 15, midi_level(pressure), 0])
            }
            Event::PitchBend { channel, value } => {
                let bend = (value.clamp(0.0, 1.0) * 16384.0).round().min(16383.0) as u16;
                self.send_midi(frame, [0xE0 | channel & 15, (bend & 127) as u8, (bend >> 7) as u8])
            }
            Event::Controller { channel, number, value } => {
                self.send_midi(frame, [0xB0 | channel & 15, number & 127, midi_level(value)])
            }
            Event::Program { channel, number } => self.send_midi(frame, [0xC0 | channel & 15, number & 127, 0]),
            Event::Sysex(bytes) => self.takes_midi && self.events_in.push_sysex(frame, bytes),
        }
    }

    fn set_value(&mut self, frame: usize, id: u32, value: f64) -> bool {
        find(&self.ranges, id).copied().is_some_and(|range| self.events_in.push_value(frame, &range, value))
    }

    fn process(&mut self, frames: usize, transport: &Transport) -> Result<(), Error> {
        if frames > self.max_frames {
            return Err(Error::NotReady);
        }
        let plugin = self.loaded.plugin;
        // SAFETY: the plugin is on, and this is the audio thread.
        unsafe {
            if !self.is_processing {
                if (*plugin).start_processing.is_some_and(|start| !as_audio(|| start(plugin))) {
                    return Err(Error::Refused("process"));
                }
                self.is_processing = true;
            }
        }
        while self.events_in.slots.len() < EVENTS {
            let Some((id, value)) = self.loaded.host.edits.pop() else { break };
            self.loaded.host.taken.fetch_add(1, Ordering::AcqRel);
            self.set_value(0, id, value);
        }
        self.events_in.link();
        self.events_out.get_mut().clear();
        self.input_buffers.clear();
        self.input_buffers.extend(self.inputs.iter_mut().map(buffer));
        self.output_buffers.clear();
        for bus in &mut self.outputs {
            bus.silence();
            self.output_buffers.push(buffer(bus));
        }
        let transport = self.transport(frames, transport);
        let input = self.events_in.as_input();
        let mut outbox =
            Outbox { host: &self.loaded.host, ranges: &self.ranges, list: Some(self.events_out.get_mut()) };
        let output = outbox.as_output();
        let process = clap_process {
            steady_time: self.steady,
            frames_count: frames as u32,
            transport: &raw const transport,
            audio_inputs: self.input_buffers.as_ptr(),
            audio_outputs: self.output_buffers.as_mut_ptr(),
            audio_inputs_count: self.input_buffers.len() as u32,
            audio_outputs_count: self.output_buffers.len() as u32,
            in_events: &raw const input,
            out_events: &raw const output,
        };
        self.steady += frames as i64;
        // SAFETY: the plugin is on, this is the audio thread, and everything in `process` lives
        // until the call returns.
        let status = as_audio(|| unsafe {
            if let Some(tail) = self.tail {
                self.loaded.tail.store(tail(plugin), Ordering::Release);
            }
            (*plugin).process.map_or(CLAP_PROCESS_ERROR, |run| run(plugin, &raw const process))
        });
        self.events_in.clear();
        if status == CLAP_PROCESS_ERROR { Err(Error::Refused("process this block")) } else { Ok(()) }
    }

    fn receive(&self, receive: &mut dyn FnMut(usize, Event<'_>)) {
        // SAFETY: the plugin writes here only during `process`, which needs `&mut self`.
        let list = unsafe { &*self.events_out.get() };
        for slot in &list.slots {
            if let Some(event) = read(slot, &list.bytes) {
                // SAFETY: every kind of slot starts with a header.
                receive(unsafe { slot.header.time } as usize, event);
            }
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.deactivate();
    }
}

fn buffer(bus: &mut Bus) -> clap_audio_buffer {
    let (data32, channel_count) = bus.pointers();
    clap_audio_buffer { data32, data64: ptr::null_mut(), channel_count, latency: 0, constant_mask: 0 }
}
