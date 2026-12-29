//! The LV2 side of [`instance`](super::instance).

use std::cell::{Cell, RefCell, UnsafeCell};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use super::WindowHandle;
use super::instance::{
    Bus, Changes, Controller, Edit, Error, Event, Halves, Info, ParamInfo, Processor, Resize, Setup, Speakers, State,
    Transport,
};
use super::lv2_files::{Control, Description, Kind, describe};

/// The block size that a plugin starts with, until the host asks for a longer one.
const FRAMES: usize = 4096;
/// The longest block that a plugin gets. Many have fixed buffers of this size, whatever the host says,
/// so longer blocks are split.
const MOST_FRAMES: usize = 8192;
const USUAL_RATE: f64 = 48_000.0;
const EVENTS: usize = 4096;
const EVENT_BYTES: usize = 1 << 16;
const MESSAGE_BYTES: usize = 1 << 20;
const VALUES: usize = 4096;
const STATE_HEAD: &[u8; 8] = b"atomeLV2";

// -----------------------------------------------------------------------------
//  The C interface
// -----------------------------------------------------------------------------

#[repr(C)]
struct Descriptor {
    uri: *const c_char,
    instantiate:
        Option<unsafe extern "C" fn(*const Self, f64, *const c_char, *const *const Feature) -> *mut c_void>,
    connect_port: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void)>,
    activate: Option<unsafe extern "C" fn(*mut c_void)>,
    run: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

#[repr(C)]
struct Feature {
    uri: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
struct Map {
    handle: *mut c_void,
    map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

#[repr(C)]
struct Unmap {
    handle: *mut c_void,
    unmap: unsafe extern "C" fn(*mut c_void, u32) -> *const c_char,
}

#[repr(C)]
struct Setting {
    context: u32,
    subject: u32,
    key: u32,
    size: u32,
    kind: u32,
    value: *const c_void,
}

#[repr(C)]
struct Schedule {
    handle: *mut c_void,
    schedule_work: unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32,
}

type Respond = unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32;

#[repr(C)]
struct Worker {
    work: Option<unsafe extern "C" fn(*mut c_void, Respond, *mut c_void, u32, *const c_void) -> u32>,
    work_response: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32>,
    end_run: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
}

type Store = unsafe extern "C" fn(*mut c_void, u32, *const c_void, usize, u32, u32) -> u32;
type Retrieve = unsafe extern "C" fn(*mut c_void, u32, *mut usize, *mut u32, *mut u32) -> *const c_void;

#[repr(C)]
struct StateInterface {
    save: Option<unsafe extern "C" fn(*mut c_void, Store, *mut c_void, u32, *const *const Feature) -> u32>,
    restore: Option<unsafe extern "C" fn(*mut c_void, Retrieve, *mut c_void, u32, *const *const Feature) -> u32>,
}

#[repr(C)]
struct MapPath {
    handle: *mut c_void,
    abstract_path: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
    absolute_path: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char,
}

#[repr(C)]
struct FreePath {
    handle: *mut c_void,
    free_path: unsafe extern "C" fn(*mut c_void, *mut c_char),
}

type Write = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void);

#[repr(C)]
struct UiDescriptor {
    uri: *const c_char,
    instantiate: Option<
        unsafe extern "C" fn(
            *const Self,
            *const c_char,
            *const c_char,
            Write,
            *mut c_void,
            *mut *mut c_void,
            *const *const Feature,
        ) -> *mut c_void,
    >,
    cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
    port_event: Option<unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const c_void)>,
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

#[repr(C)]
struct UiResize {
    handle: *mut c_void,
    resize: Option<unsafe extern "C" fn(*mut c_void, i32, i32) -> i32>,
}

#[repr(C)]
struct UiTouch {
    handle: *mut c_void,
    touch: unsafe extern "C" fn(*mut c_void, u32, bool),
}

#[repr(C)]
struct UiPortMap {
    handle: *mut c_void,
    port_index: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

#[repr(C)]
struct UiIdle {
    idle: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
}

#[repr(C)]
struct DataAccess {
    data_access: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

const URID_MAP: &CStr = c"http://lv2plug.in/ns/ext/urid#map";
const URID_UNMAP: &CStr = c"http://lv2plug.in/ns/ext/urid#unmap";
const OPTIONS: &CStr = c"http://lv2plug.in/ns/ext/options#options";
const BOUNDED: &CStr = c"http://lv2plug.in/ns/ext/buf-size#boundedBlockLength";
const SCHEDULE: &CStr = c"http://lv2plug.in/ns/ext/worker#schedule";
const WORKER: &CStr = c"http://lv2plug.in/ns/ext/worker#interface";
const STATE: &CStr = c"http://lv2plug.in/ns/ext/state#interface";
const MAP_PATH: &CStr = c"http://lv2plug.in/ns/ext/state#mapPath";
const FREE_PATH: &CStr = c"http://lv2plug.in/ns/ext/state#freePath";
const INSTANCE: &CStr = c"http://lv2plug.in/ns/ext/instance-access";
const DATA: &CStr = c"http://lv2plug.in/ns/ext/data-access";
const UI_PARENT: &CStr = c"http://lv2plug.in/ns/extensions/ui#parent";
const UI_RESIZE: &CStr = c"http://lv2plug.in/ns/extensions/ui#resize";
const UI_TOUCH: &CStr = c"http://lv2plug.in/ns/extensions/ui#touch";
const UI_IDLE: &CStr = c"http://lv2plug.in/ns/extensions/ui#idleInterface";
const UI_PORT_MAP: &CStr = c"http://lv2plug.in/ns/extensions/ui#portMap";
/// What this host does without passing any data.
const PROMISES: [&CStr; 4] = [
    BOUNDED,
    c"http://lv2plug.in/ns/lv2core#hardRTCapable",
    c"http://lv2plug.in/ns/lv2core#inPlaceBroken",
    c"http://lv2plug.in/ns/lv2core#isLive",
];

/// The numbers of all names in use. Plugins keep them, so they stay for the whole run.
#[derive(Default)]
struct Names {
    numbers: HashMap<&'static CStr, u32>,
    texts: Vec<&'static CStr>,
}

static NAMES: Mutex<Option<Names>> = Mutex::new(None);

fn number(name: &CStr) -> u32 {
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    let names = names.get_or_insert_default();
    if let Some(number) = names.numbers.get(name) {
        return *number;
    }
    let name: &'static CStr = Box::leak(name.to_owned().into_boxed_c_str());
    names.texts.push(name);
    let number = names.texts.len() as u32;
    names.numbers.insert(name, number);
    number
}

fn name_of(number: u32) -> Option<&'static CStr> {
    let names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    names.as_ref()?.texts.get((number as usize).checked_sub(1)?).copied()
}

unsafe extern "C" fn map(_handle: *mut c_void, name: *const c_char) -> u32 {
    // SAFETY: the plugin passes null or text that ends with a zero.
    if name.is_null() { 0 } else { number(unsafe { CStr::from_ptr(name) }) }
}

unsafe extern "C" fn unmap(_handle: *mut c_void, number: u32) -> *const c_char {
    name_of(number).map_or(ptr::null(), CStr::as_ptr)
}

macro_rules! numbers {
    ($($field:ident: $name:literal,)+) => {
        #[derive(Clone, Copy)]
        struct Numbers { $($field: u32,)+ }

        impl Numbers {
            fn new() -> Self {
                Self { $($field: number($name),)+ }
            }
        }
    };
}

numbers! {
    int: c"http://lv2plug.in/ns/ext/atom#Int",
    long: c"http://lv2plug.in/ns/ext/atom#Long",
    float: c"http://lv2plug.in/ns/ext/atom#Float",
    double: c"http://lv2plug.in/ns/ext/atom#Double",
    object: c"http://lv2plug.in/ns/ext/atom#Object",
    sequence: c"http://lv2plug.in/ns/ext/atom#Sequence",
    chunk: c"http://lv2plug.in/ns/ext/atom#Chunk",
    transfer: c"http://lv2plug.in/ns/ext/atom#eventTransfer",
    midi: c"http://lv2plug.in/ns/ext/midi#MidiEvent",
    state_changed: c"http://lv2plug.in/ns/ext/state#StateChanged",
    most_frames: c"http://lv2plug.in/ns/ext/buf-size#maxBlockLength",
    least_frames: c"http://lv2plug.in/ns/ext/buf-size#minBlockLength",
    usual_frames: c"http://lv2plug.in/ns/ext/buf-size#nominalBlockLength",
    sequence_size: c"http://lv2plug.in/ns/ext/buf-size#sequenceSize",
    sample_rate: c"http://lv2plug.in/ns/ext/parameters#sampleRate",
    scale: c"http://lv2plug.in/ns/extensions/ui#scaleFactor",
    update_rate: c"http://lv2plug.in/ns/extensions/ui#updateRate",
    position: c"http://lv2plug.in/ns/ext/time#Position",
    frame: c"http://lv2plug.in/ns/ext/time#frame",
    speed: c"http://lv2plug.in/ns/ext/time#speed",
    bar: c"http://lv2plug.in/ns/ext/time#bar",
    bar_beat: c"http://lv2plug.in/ns/ext/time#barBeat",
    beat: c"http://lv2plug.in/ns/ext/time#beat",
    beat_unit: c"http://lv2plug.in/ns/ext/time#beatUnit",
    beats_per_bar: c"http://lv2plug.in/ns/ext/time#beatsPerBar",
    tempo: c"http://lv2plug.in/ns/ext/time#beatsPerMinute",
}

fn setting<T>(key: u32, kind: u32, value: &T) -> Setting {
    Setting { context: 0, subject: 0, key, size: size_of::<T>() as u32, kind, value: ptr::from_ref(value).cast() }
}

fn feature<T>(uri: &'static CStr, data: *const T) -> Feature {
    Feature { uri: uri.as_ptr(), data: data.cast_mut().cast() }
}

fn list(features: &[Feature]) -> Vec<*const Feature> {
    features.iter().map(ptr::from_ref).chain([ptr::null()]).collect()
}

// -----------------------------------------------------------------------------
//  Messages between threads
// -----------------------------------------------------------------------------

/// Carries messages from one thread to one other. It does not lock or allocate.
struct Pipe {
    bytes: Box<[UnsafeCell<u8>]>,
    /// How many bytes were ever read and written.
    read: AtomicUsize,
    written: AtomicUsize,
}

// SAFETY: the reader only touches bytes between the two counts, and the writer only those outside.
unsafe impl Sync for Pipe {}

impl Pipe {
    fn new() -> Self {
        let bytes = (0..MESSAGE_BYTES).map(|_| UnsafeCell::new(0)).collect();
        Self { bytes, read: AtomicUsize::new(0), written: AtomicUsize::new(0) }
    }

    /// Adds a message for a port. Returns `false` if there is no room.
    fn send(&self, port: u32, message: &[u8]) -> bool {
        let start = self.written.load(Ordering::Relaxed);
        let used = start.wrapping_sub(self.read.load(Ordering::Acquire));
        if message.len() + 8 > MESSAGE_BYTES - used {
            return false;
        }
        let head = [port.to_ne_bytes(), (message.len() as u32).to_ne_bytes()];
        let mut end = start;
        for byte in head.as_flattened().iter().chain(message) {
            // SAFETY: the reader leaves these bytes alone until `written` passes them.
            unsafe { *self.bytes[end % MESSAGE_BYTES].get() = *byte };
            end = end.wrapping_add(1);
        }
        self.written.store(end, Ordering::Release);
        true
    }

    /// Moves the next message into `message` and returns its port. This does not allocate if
    /// `message` has room for [`MESSAGE_BYTES`].
    fn receive(&self, message: &mut Vec<u8>) -> Option<u32> {
        let start = self.read.load(Ordering::Relaxed);
        if start == self.written.load(Ordering::Acquire) {
            return None;
        }
        // SAFETY: the writer finished these bytes before it moved `written`.
        let byte = |place: usize| unsafe { *self.bytes[place % MESSAGE_BYTES].get() };
        let word = |place: usize| u32::from_ne_bytes(std::array::from_fn(|index| byte(place.wrapping_add(index))));
        let (port, size) = (word(start), word(start.wrapping_add(4)) as usize);
        message.clear();
        message.extend((0..size).map(|index| byte(start.wrapping_add(8 + index))));
        self.read.store(start.wrapping_add(8 + size), Ordering::Release);
        Some(port)
    }
}

// -----------------------------------------------------------------------------
//  Values
// -----------------------------------------------------------------------------

impl Control {
    fn range(&self, rate: f64) -> (f32, f32) {
        let factor = if self.is_rate { rate as f32 } else { 1.0 };
        (self.least * factor, self.most * factor)
    }

    fn steps(&self) -> u32 {
        if self.is_toggle || self.is_enabled {
            1
        } else if self.is_choice {
            self.points.len() as u32 - 1
        } else if self.is_whole {
            (self.most - self.least) as u32
        } else {
            0
        }
    }

    /// The number in the port for a value from 0 to 1.
    fn plain(&self, value: f64, rate: f64) -> f32 {
        let value = value.clamp(0.0, 1.0);
        let (least, most) = self.range(rate);
        if self.is_enabled {
            return if value >= 0.5 { least } else { most };
        }
        if self.is_toggle {
            return if value >= 0.5 { most } else { least };
        }
        if self.is_choice {
            return self.points[(value * (self.points.len() - 1) as f64).round() as usize].0;
        }
        let (low, high) = (f64::from(least), f64::from(most));
        let plain = if self.is_logarithmic { low * (high / low).powf(value) } else { low + (high - low) * value };
        let plain = if self.is_whole { plain.round() } else { plain };
        (plain as f32).clamp(least, most)
    }

    fn normalized(&self, plain: f32, rate: f64) -> f64 {
        let (least, most) = self.range(rate);
        if self.is_enabled || self.is_toggle {
            return f64::from(u8::from((plain > 0.0) != self.is_enabled));
        }
        if self.is_choice {
            let far = |point: &(f32, String)| (point.0 - plain).abs();
            let nearest = self.points.iter().enumerate().min_by(|a, b| far(a.1).total_cmp(&far(b.1)));
            return nearest.map_or(0.0, |(index, _)| index as f64 / (self.points.len() - 1) as f64);
        }
        if most <= least {
            return 0.0;
        }
        let (low, high, plain) = (f64::from(least), f64::from(most), f64::from(plain.clamp(least, most)));
        if self.is_logarithmic { (plain / low).ln() / (high / low).ln() } else { (plain - low) / (high - low) }
    }

    fn text(&self, plain: f32) -> String {
        if let Some((_, name)) = self.points.iter().find(|(point, name)| *point == plain && !name.is_empty()) {
            return name.clone();
        }
        if self.is_toggle || self.is_enabled {
            return if (plain > 0.0) != self.is_enabled { "On".into() } else { "Off".into() };
        }
        let digits = if self.is_whole {
            0
        } else if (self.most - self.least).abs() >= 1000.0 {
            1
        } else if plain == 0.0 {
            2
        } else {
            // Small numbers keep two digits that say something.
            (1.0 - plain.abs().log10().floor()).clamp(2.0, 7.0) as usize
        };
        format!("{plain:.digits$}")
    }

    fn parse(&self, text: &str) -> Option<f32> {
        let text = text.trim();
        if let Some((point, _)) = self.points.iter().find(|(_, name)| name.eq_ignore_ascii_case(text)) {
            return Some(*point);
        }
        if self.is_toggle || self.is_enabled {
            let is_on = match text.to_ascii_lowercase().as_str() {
                "on" | "yes" | "1" => true,
                "off" | "no" | "0" => false,
                _ => return None,
            };
            return Some(if is_on != self.is_enabled { self.most } else { self.least });
        }
        let end = text.find(|letter: char| !matches!(letter, '0'..='9' | '.' | '-' | '+')).unwrap_or(text.len());
        text[..end].parse().ok().filter(|number: &f32| number.is_finite())
    }
}

// -----------------------------------------------------------------------------
//  What both halves share
// -----------------------------------------------------------------------------

/// How a plugin was started.
#[derive(Clone, Copy, PartialEq)]
struct Start {
    rate: f64,
    frames: usize,
}

struct Shared {
    about: Description,
    descriptor: *const Descriptor,
    /// The running plugin. Only the main thread replaces it, while no block is processed.
    handle: AtomicPtr<c_void>,
    numbers: Numbers,
    /// The number in each control port, as bits.
    values: Vec<AtomicU32>,
    is_active: AtomicBool,
    /// Taken by the audio thread for a block, and by the main thread while it loads a state.
    is_busy: AtomicBool,
    is_dirty: AtomicBool,
    has_editor: AtomicBool,
    to_plugin: Pipe,
    to_editor: Pipe,
    // The fields below belong to the main thread.
    start: Cell<Start>,
    options: RefCell<Option<Box<Options>>>,
    work: Work,
    editor: RefCell<Option<Editor>>,
    edits: RefCell<Vec<Edit>>,
    resize: RefCell<Option<Resize>>,
    asked_size: Cell<Option<(u32, u32)>>,
    _library: libloading::Library,
}

// SAFETY: the audio thread uses only the atomic fields, the pipes, `about`, and the parts of `work`
// that are made for it. The main thread uses the rest.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

/// What a running plugin may keep pointers to.
struct Options {
    most: i32,
    least: i32,
    sequence: i32,
    rate: f32,
    list: Vec<Setting>,
    features: Vec<Feature>,
    pointers: Vec<*const Feature>,
}

/// Runs the slow jobs of a plugin on a thread of their own.
struct Work {
    jobs: Arc<Jobs>,
    schedule: Box<Schedule>,
    thread: RefCell<Option<JoinHandle<()>>>,
}

struct Jobs {
    asked: Pipe,
    done: Pipe,
    handle: AtomicPtr<c_void>,
    interface: AtomicPtr<Worker>,
    is_ending: AtomicBool,
    /// Rendering to a file waits for each job, so that the result is always the same.
    is_offline: AtomicBool,
    /// Held while a job runs, so that a state is not loaded at the same time.
    running: Mutex<()>,
    thread: std::sync::OnceLock<std::thread::Thread>,
}

unsafe extern "C" fn schedule_work(handle: *mut c_void, size: u32, data: *const c_void) -> u32 {
    // SAFETY: the handle is the jobs of the plugin, and the plugin passes `size` bytes.
    let (jobs, data) = unsafe { (&*handle.cast::<Jobs>(), bytes(data, size as usize)) };
    if jobs.is_offline.load(Ordering::Acquire) {
        jobs.run(data);
        return 0;
    }
    if !jobs.asked.send(0, data) {
        return 3;
    }
    if let Some(thread) = jobs.thread.get() {
        thread.unpark();
    }
    0
}

unsafe extern "C" fn respond(handle: *mut c_void, size: u32, data: *const c_void) -> u32 {
    // SAFETY: as in `schedule_work`.
    let (jobs, data) = unsafe { (&*handle.cast::<Jobs>(), bytes(data, size as usize)) };
    if jobs.done.send(0, data) { 0 } else { 3 }
}

/// # Safety
///
/// `data` is null or leads to `size` bytes that live for `'a`.
unsafe fn bytes<'a>(data: *const c_void, size: usize) -> &'a [u8] {
    // SAFETY: the caller's promise.
    if data.is_null() || size == 0 { &[] } else { unsafe { std::slice::from_raw_parts(data.cast(), size) } }
}

impl Jobs {
    fn run(&self, data: &[u8]) {
        let interface = self.interface.load(Ordering::Acquire);
        let handle = self.handle.load(Ordering::Acquire);
        // SAFETY: the interface belongs to the library, which outlives this thread, and the plugin
        // is not removed while `running` is held or a block is processed.
        if let Some(work) = unsafe { interface.as_ref() }.and_then(|interface| interface.work) {
            if !handle.is_null() {
                // SAFETY: as above.
                unsafe {
                    work(handle, respond, ptr::from_ref(self).cast_mut().cast(), data.len() as u32, data.as_ptr().cast())
                };
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Work {
    fn new() -> Self {
        let jobs = Arc::new(Jobs {
            asked: Pipe::new(),
            done: Pipe::new(),
            handle: AtomicPtr::default(),
            interface: AtomicPtr::default(),
            is_ending: AtomicBool::new(false),
            is_offline: AtomicBool::new(false),
            running: Mutex::new(()),
            thread: std::sync::OnceLock::new(),
        });
        let handle = Arc::as_ptr(&jobs).cast_mut().cast();
        Self { jobs, schedule: Box::new(Schedule { handle, schedule_work }), thread: RefCell::new(None) }
    }

    /// Starts the thread for a plugin that has slow jobs.
    fn start(&self, handle: *mut c_void, interface: Option<&'static Worker>) -> Result<(), Error> {
        self.jobs.handle.store(handle, Ordering::Release);
        let Some(interface) = interface else { return Ok(()) };
        self.jobs.interface.store(ptr::from_ref(interface).cast_mut(), Ordering::Release);
        let mut thread = self.thread.borrow_mut();
        if thread.is_none() {
            let jobs = Arc::clone(&self.jobs);
            let run = move || {
                let mut job = Vec::new();
                while !jobs.is_ending.load(Ordering::Acquire) {
                    let guard = jobs.lock();
                    if jobs.asked.receive(&mut job).is_some() {
                        jobs.run(&job);
                    } else {
                        drop(guard);
                        std::thread::park();
                    }
                }
            };
            let builder = std::thread::Builder::new().name("LV2 worker".into());
            let started = builder.spawn(run).map_err(|error| Error::Load(error.to_string()))?;
            let _ = self.jobs.thread.set(started.thread().clone());
            *thread = Some(started);
        }
        Ok(())
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        self.jobs.is_ending.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

impl Shared {
    fn handle(&self) -> *mut c_void {
        self.handle.load(Ordering::Acquire)
    }

    fn descriptor(&self) -> &Descriptor {
        // SAFETY: the descriptor belongs to the library beside it.
        unsafe { &*self.descriptor }
    }

    fn extension<T>(&self, uri: &CStr) -> Option<&'static T> {
        // SAFETY: LV2 says what the data of each name is. It belongs to the library, and nothing
        // that uses it outlives this value.
        unsafe { self.descriptor().extension_data?(uri.as_ptr()).cast::<T>().as_ref() }
    }

    fn control(&self, id: u32) -> Option<&Control> {
        match &self.about.ports.get(id as usize)?.kind {
            Kind::Control(control) => Some(control),
            _ => None,
        }
    }

    fn value(&self, id: u32) -> f32 {
        self.values.get(id as usize).map_or(0.0, |value| f32::from_bits(value.load(Ordering::Acquire)))
    }

    fn set_value(&self, id: u32, value: f32) {
        if let Some(place) = self.values.get(id as usize) {
            place.store(value.to_bits(), Ordering::Release);
        }
    }

    /// Makes the plugin run in another way. Its settings stay, and so does its editor.
    fn restart(&self, start: Start) -> Result<(), Error> {
        if self.start.get() == start && !self.handle().is_null() {
            return Ok(());
        }
        let is_first = self.handle().is_null();
        let state = if is_first { Vec::new() } else { self.save()? };
        let window = self.editor.borrow().as_ref().map(|editor| (editor.parent, editor.scale));
        self.close_editor();
        let guard = self.work.jobs.lock();
        self.remove();
        let result = self.instantiate(start);
        if result.is_err() && !is_first {
            // Goes on as before.
            self.instantiate(self.start.get())?;
        }
        drop(guard);
        if !is_first {
            self.load(&state)?;
        }
        if let Some((parent, scale)) = window {
            self.open_editor(parent, scale)?;
        }
        result
    }

    fn instantiate(&self, start: Start) -> Result<(), Error> {
        let numbers = &self.numbers;
        let mut options = Box::new(Options {
            most: i32::try_from(start.frames).unwrap_or(i32::MAX),
            least: 0,
            sequence: EVENT_BYTES as i32,
            rate: start.rate as f32,
            list: Vec::new(),
            features: Vec::new(),
            pointers: Vec::new(),
        });
        options.list = vec![
            setting(numbers.most_frames, numbers.int, &options.most),
            setting(numbers.usual_frames, numbers.int, &options.most),
            setting(numbers.least_frames, numbers.int, &options.least),
            setting(numbers.sequence_size, numbers.int, &options.sequence),
            setting(numbers.sample_rate, numbers.float, &options.rate),
            Setting { context: 0, subject: 0, key: 0, size: 0, kind: 0, value: ptr::null() },
        ];
        let mut features = state_features(&options.list);
        features.push(feature(SCHEDULE, &raw const *self.work.schedule));
        features.extend(PROMISES.map(|uri| feature::<c_void>(uri, ptr::null())));
        for wanted in &self.about.required {
            // SAFETY: every name of a feature ends with a zero.
            if !features.iter().any(|known| unsafe { CStr::from_ptr(known.uri) }.to_bytes() == wanted.as_bytes()) {
                return Err(Error::Load(format!("it needs {wanted}, which this host does not have")));
            }
        }
        let folder = folder_text(&self.about.folder)?;
        let instantiate = self.descriptor().instantiate.ok_or(Error::Refused("start"))?;
        // The plugin may keep pointers to its features, so they stay as long as it.
        options.features = features;
        options.pointers = list(&options.features);
        // SAFETY: the texts end with zeros, and the list of features ends with null.
        let handle = unsafe { instantiate(self.descriptor, start.rate, folder.as_ptr(), options.pointers.as_ptr()) };
        if handle.is_null() {
            return Err(Error::Refused("start"));
        }
        self.handle.store(handle, Ordering::Release);
        self.options.replace(Some(options));
        self.start.set(start);
        self.work.start(handle, self.extension::<Worker>(WORKER))
    }

    /// Removes the running plugin. The caller holds the lock of the jobs.
    fn remove(&self) {
        let handle = self.handle.swap(ptr::null_mut(), Ordering::AcqRel);
        self.work.jobs.handle.store(ptr::null_mut(), Ordering::Release);
        let mut old = Vec::new();
        while self.work.jobs.asked.receive(&mut old).is_some() {}
        while self.work.jobs.done.receive(&mut old).is_some() {}
        if let Some(cleanup) = self.descriptor().cleanup.filter(|_| !handle.is_null()) {
            // SAFETY: the plugin is off, and nothing else uses it any more.
            unsafe { cleanup(handle) };
        }
    }

    /// Keeps the audio thread out while `call` runs.
    fn alone<R>(&self, call: impl FnOnce() -> R) -> R {
        while self.is_busy.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            std::thread::yield_now();
        }
        let result = call();
        self.is_busy.store(false, Ordering::Release);
        result
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.close_editor();
        let jobs = Arc::clone(&self.work.jobs);
        let _guard = jobs.lock();
        self.remove();
    }
}

fn common_features(options: &[Setting]) -> Vec<Feature> {
    struct Common(Map, Unmap);
    // SAFETY: both handles are null.
    unsafe impl Sync for Common {}
    static COMMON: Common =
        Common(Map { handle: ptr::null_mut(), map }, Unmap { handle: ptr::null_mut(), unmap });
    vec![
        feature(URID_MAP, &raw const COMMON.0),
        feature(URID_UNMAP, &raw const COMMON.1),
        feature(OPTIONS, options.as_ptr()),
    ]
}

extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn free(memory: *mut c_void);
}

/// A state names the files of the user where they are, so both directions copy the path. It comes
/// from the C library, because older plugins free it there themselves.
unsafe extern "C" fn copy_path(_handle: *mut c_void, path: *const c_char) -> *mut c_char {
    if path.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: the path ends with a zero, and the copy has room for all of it.
    unsafe {
        let path = CStr::from_ptr(path).to_bytes_with_nul();
        let copy = malloc(path.len()).cast::<u8>();
        if !copy.is_null() {
            ptr::copy_nonoverlapping(path.as_ptr(), copy, path.len());
        }
        copy.cast()
    }
}

unsafe extern "C" fn free_path(_handle: *mut c_void, path: *mut c_char) {
    // SAFETY: the path comes from `copy_path`, or is null.
    unsafe { free(path.cast()) };
}

/// The features for saving and loading a state.
fn state_features(options: &[Setting]) -> Vec<Feature> {
    struct Paths(MapPath, FreePath);
    // SAFETY: both handles are null.
    unsafe impl Sync for Paths {}
    static PATHS: Paths = Paths(
        MapPath { handle: ptr::null_mut(), abstract_path: copy_path, absolute_path: copy_path },
        FreePath { handle: ptr::null_mut(), free_path },
    );
    let mut features = common_features(options);
    features.extend([feature(MAP_PATH, &raw const PATHS.0), feature(FREE_PATH, &raw const PATHS.1)]);
    features
}

/// A folder as LV2 passes it, with a separator at its end.
fn folder_text(folder: &Path) -> Result<CString, Error> {
    let text = folder.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    CString::new(format!("{text}{}", std::path::MAIN_SEPARATOR)).map_err(|error| Error::Load(error.to_string()))
}

/// Opens a plugin of an `.lv2` folder: the one called `id`, or the first.
///
/// # Errors
///
/// The folder has no such plugin, it needs something that this host does not have, or it refused to
/// start.
pub fn open(file: &Path, id: Option<&str>) -> Result<Halves, Error> {
    super::instance::prepare_thread();
    let about = describe(file, id)?;
    let missing = |port: &&super::lv2_files::Port| matches!(port.kind, Kind::Unknown) && !port.is_optional;
    if let Some(port) = about.ports.iter().find(missing) {
        return Err(Error::Load(format!("this host does not know the kind of its port {}", port.symbol)));
    }
    let failed = |error: libloading::Error| Error::Load(error.to_string());
    // SAFETY: this loads code that the caller chose to trust.
    let library = unsafe { libloading::Library::new(&about.binary) }.map_err(failed)?;
    type Entry = unsafe extern "C" fn(u32) -> *const Descriptor;
    // SAFETY: LV2 says that this symbol is such a function.
    let entry = *unsafe { library.get::<Entry>(b"lv2_descriptor\0") }.map_err(failed)?;
    // SAFETY: the function returns null after the last plugin.
    let mut descriptors = (0..).map(|index| unsafe { entry(index) }).take_while(|descriptor| !descriptor.is_null());
    // SAFETY: a descriptor lives as long as the library, and its name ends with a zero.
    let is_it = |found: &*const Descriptor| unsafe { CStr::from_ptr((**found).uri) }.to_bytes() == about.listed.id.as_bytes();
    let descriptor = descriptors.find(is_it).ok_or_else(|| Error::Load("its library lacks the plugin".into()))?;
    let value = |port: &super::lv2_files::Port| match &port.kind {
        Kind::Control(control) if control.is_rate => control.default * USUAL_RATE as f32,
        Kind::Control(control) => control.default,
        _ => 0.0,
    };
    let values = about.ports.iter().map(|port| AtomicU32::new(value(port).to_bits())).collect();
    let events = |is_input: bool| {
        about.ports.iter().any(|port| port.is_input == is_input && matches!(port.kind, Kind::Events { takes_midi: true, .. }))
    };
    let speakers = |buses: &[super::lv2_files::Bus]| buses.iter().map(|bus| bus.speakers).collect();
    let info = Info {
        name: about.listed.name.clone(),
        vendor: about.listed.vendor.clone(),
        version: about.listed.version.clone(),
        id: about.listed.id.clone(),
        inputs: speakers(&about.inputs),
        outputs: speakers(&about.outputs),
        takes_notes: events(true),
        sends_notes: events(false),
        is_instrument: about.listed.is_instrument,
        has_editor: about.editor.is_some(),
    };
    let start = Start { rate: USUAL_RATE, frames: FRAMES };
    let shared = Arc::new(Shared {
        about,
        descriptor,
        handle: AtomicPtr::default(),
        numbers: Numbers::new(),
        values,
        is_active: AtomicBool::new(false),
        is_busy: AtomicBool::new(false),
        is_dirty: AtomicBool::new(false),
        has_editor: AtomicBool::new(false),
        to_plugin: Pipe::new(),
        to_editor: Pipe::new(),
        start: Cell::new(start),
        options: RefCell::new(None),
        work: Work::new(),
        editor: RefCell::new(None),
        edits: RefCell::default(),
        resize: RefCell::new(None),
        asked_size: Cell::new(None),
        _library: library,
    });
    shared.restart(start)?;
    let audio = Audio::new(Arc::clone(&shared));
    Ok((Box::new(Half { shared, info, _main_thread: std::marker::PhantomData }), Box::new(audio)))
}

// -----------------------------------------------------------------------------
//  State
// -----------------------------------------------------------------------------

struct Property {
    key: u32,
    kind: u32,
    flags: u32,
    value: Vec<u8>,
}

/// What a plugin answers while it has nothing to save.
const NO_PROPERTY: u32 = 5;
/// Whether the bytes of a property can be copied.
const IS_PLAIN: u32 = 1;

unsafe extern "C" fn store(
    handle: *mut c_void,
    key: u32,
    value: *const c_void,
    size: usize,
    kind: u32,
    flags: u32,
) -> u32 {
    if flags & IS_PLAIN == 0 {
        return 3;
    }
    // SAFETY: the handle is the list of the call to `save`, and the plugin passes `size` bytes.
    let (properties, value) = unsafe { (&mut *handle.cast::<Vec<Property>>(), bytes(value, size)) };
    properties.retain(|property| property.key != key);
    // Each value starts at a multiple of eight, as LV2 asks, because a vector of bytes may not.
    properties.push(Property { key, kind, flags, value: value.to_vec() });
    0
}

unsafe extern "C" fn retrieve(
    handle: *mut c_void,
    key: u32,
    size: *mut usize,
    kind: *mut u32,
    flags: *mut u32,
) -> *const c_void {
    // SAFETY: the handle is the list of the call to `restore`.
    let properties = unsafe { &*handle.cast::<Vec<(Property, Vec<u64>)>>() };
    let Some((property, aligned)) = properties.iter().find(|(property, _)| property.key == key) else {
        return ptr::null();
    };
    // SAFETY: the plugin passes null or room for each number.
    unsafe {
        if let Some(size) = size.as_mut() {
            *size = property.value.len();
        }
        if let Some(kind) = kind.as_mut() {
            *kind = property.kind;
        }
        if let Some(flags) = flags.as_mut() {
            *flags = property.flags;
        }
    }
    aligned.as_ptr().cast()
}

fn put(bytes: &mut Vec<u8>, part: &[u8]) {
    bytes.extend_from_slice(&(part.len() as u32).to_le_bytes());
    bytes.extend_from_slice(part);
}

fn take<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (size, rest) = bytes.split_first_chunk::<4>()?;
    let (part, rest) = rest.split_at_checked(u32::from_le_bytes(*size) as usize)?;
    *bytes = rest;
    Some(part)
}

impl Shared {
    /// The numbers in the ports by their symbols, then what the plugin saves itself.
    fn save(&self) -> Result<Vec<u8>, Error> {
        if self.handle().is_null() {
            return Err(Error::NotReady);
        }
        let mut state = STATE_HEAD.to_vec();
        let ports = self.about.ports.iter().enumerate();
        let inputs = ports.filter(|(_, port)| port.is_input && matches!(port.kind, Kind::Control(_)));
        let inputs: Vec<_> = inputs.collect();
        state.extend_from_slice(&(inputs.len() as u32).to_le_bytes());
        for (index, port) in inputs {
            put(&mut state, port.symbol.as_bytes());
            put(&mut state, &self.value(index as u32).to_le_bytes());
        }
        let save = self.extension::<StateInterface>(STATE).and_then(|state| state.save);
        let mut properties: Vec<Property> = Vec::new();
        if let Some(save) = save {
            let features = state_features(self.options.borrow().as_ref().map_or(&[], |options| &options.list));
            // SAFETY: the plugin is live, this is the main thread, and the lists live until the
            // call returns.
            let result = unsafe {
                save(self.handle(), store, ptr::from_mut(&mut properties).cast(), IS_PLAIN, list(&features).as_ptr())
            };
            if result != 0 && result != NO_PROPERTY {
                return Err(Error::Refused("save its state"));
            }
        }
        for property in &properties {
            let (Some(key), Some(kind)) = (name_of(property.key), name_of(property.kind)) else {
                return Err(Error::Refused("save its state"));
            };
            put(&mut state, key.to_bytes());
            put(&mut state, kind.to_bytes());
            state.extend_from_slice(&property.flags.to_le_bytes());
            put(&mut state, &property.value);
        }
        Ok(state)
    }

    fn load(&self, state: &[u8]) -> Result<(), Error> {
        if self.handle().is_null() {
            return Err(Error::NotReady);
        }
        let broken = || Error::Refused("load its state");
        let mut rest = state.strip_prefix(STATE_HEAD).ok_or_else(broken)?;
        let word = |rest: &mut &[u8]| {
            let (word, after) = rest.split_first_chunk::<4>()?;
            *rest = after;
            Some(u32::from_le_bytes(*word))
        };
        let mut values = Vec::new();
        for _ in 0..word(&mut rest).ok_or_else(broken)? {
            let symbol = take(&mut rest).ok_or_else(broken)?;
            let value = take(&mut rest).and_then(|value| value.try_into().ok()).ok_or_else(broken)?;
            values.push((symbol, f32::from_le_bytes(value)));
        }
        let mut properties = Vec::new();
        while !rest.is_empty() {
            let mut name = || Some(number(&CString::new(take(&mut rest)?).ok()?));
            let (key, kind) = (name().ok_or_else(broken)?, name().ok_or_else(broken)?);
            let flags = word(&mut rest).ok_or_else(broken)?;
            let value = take(&mut rest).ok_or_else(broken)?.to_vec();
            let mut aligned = vec![0_u64; value.len().div_ceil(8).max(1)];
            // SAFETY: the vector has room for all bytes of the value.
            unsafe { ptr::copy_nonoverlapping(value.as_ptr(), aligned.as_mut_ptr().cast(), value.len()) };
            properties.push((Property { key, kind, flags, value }, aligned));
        }
        for (symbol, value) in values {
            let ports = self.about.ports.iter().enumerate();
            let mut same = ports.filter(|(_, port)| port.is_input && port.symbol.as_bytes() == symbol);
            if let Some((index, _)) = same.next().filter(|_| value.is_finite()) {
                self.set_value(index as u32, value);
            }
        }
        let restore = self.extension::<StateInterface>(STATE).and_then(|state| state.restore);
        let Some(restore) = restore.filter(|_| !properties.is_empty()) else { return Ok(()) };
        let features = state_features(self.options.borrow().as_ref().map_or(&[], |options| &options.list));
        let _guard = self.work.jobs.lock();
        // SAFETY: the plugin is live, and neither its audio thread nor its worker runs now. The
        // lists live until the call returns.
        let result = self.alone(|| unsafe {
            restore(self.handle(), retrieve, ptr::from_mut(&mut properties).cast(), 0, list(&features).as_ptr())
        });
        if result == 0 { Ok(()) } else { Err(broken()) }
    }
}

// -----------------------------------------------------------------------------
//  The editor
// -----------------------------------------------------------------------------

struct Editor {
    handle: *mut c_void,
    widget: *mut c_void,
    descriptor: *const UiDescriptor,
    parent: WindowHandle,
    scale: f64,
    /// The numbers that the editor knows.
    seen: Vec<u32>,
    has_ended: bool,
    /// What the features point to.
    _kept: Kept,
    _library: libloading::Library,
}

struct Kept {
    _options: Box<(f32, f32, f32, Vec<Setting>)>,
    data: Box<DataAccess>,
    resize: Box<UiResize>,
    touch: Box<UiTouch>,
    ports: Box<UiPortMap>,
    features: Vec<Feature>,
}

unsafe extern "C" fn write(handle: *mut c_void, port: u32, size: u32, protocol: u32, data: *const c_void) {
    // SAFETY: the handle is the shared part of the plugin, and the editor passes `size` bytes.
    let (shared, data) = unsafe { (&*handle.cast::<Shared>(), bytes(data, size as usize)) };
    if protocol == 0 {
        let number = data.try_into().ok().map(f32::from_ne_bytes).filter(|number| number.is_finite());
        let is_input = shared.about.ports.get(port as usize).is_some_and(|port| port.is_input);
        if let (Some(number), Some(control), true) = (number, shared.control(port), is_input) {
            shared.set_value(port, number);
            let value = control.normalized(number, shared.start.get().rate);
            shared.edits.borrow_mut().push(Edit::Change(port, value));
        }
    } else if protocol == shared.numbers.transfer {
        shared.to_plugin.send(port, data);
    }
}

unsafe extern "C" fn touch(handle: *mut c_void, port: u32, is_held: bool) {
    // SAFETY: as in `write`.
    let shared = unsafe { &*handle.cast::<Shared>() };
    if shared.control(port).is_some() {
        shared.edits.borrow_mut().push(if is_held { Edit::Begin(port) } else { Edit::End(port) });
    }
}

unsafe extern "C" fn port_index(handle: *mut c_void, symbol: *const c_char) -> u32 {
    // SAFETY: as in `write`, and the text ends with a zero.
    let (shared, symbol) = unsafe { (&*handle.cast::<Shared>(), CStr::from_ptr(symbol)) };
    let place = shared.about.ports.iter().position(|port| port.symbol.as_bytes() == symbol.to_bytes());
    place.map_or(u32::MAX, |place| place as u32)
}

unsafe extern "C" fn ask_size(handle: *mut c_void, width: i32, height: i32) -> i32 {
    // SAFETY: as in `write`.
    let shared = unsafe { &*handle.cast::<Shared>() };
    let (Ok(width @ 1..), Ok(height @ 1..)) = (u32::try_from(width), u32::try_from(height)) else { return 1 };
    shared.asked_size.set(Some((width, height)));
    // The callback is taken out while it runs, because it may call back into the editor.
    let Some(mut resize) = shared.resize.take() else { return 0 };
    let is_accepted = resize(width, height);
    shared.resize.replace(Some(resize));
    i32::from(!is_accepted)
}

impl Shared {
    fn open_editor(&self, parent: WindowHandle, scale: f64) -> Result<(u32, u32), Error> {
        if self.handle().is_null() {
            return Err(Error::NotReady);
        }
        let refused = Error::Refused("open its editor in this kind of window");
        let about = self.about.editor.as_ref().ok_or(Error::Refused("make an editor"))?;
        let window: *mut c_void = match parent {
            WindowHandle::NSView(view) if cfg!(target_vendor = "apple") => view,
            WindowHandle::HWND(window) if cfg!(windows) => window,
            WindowHandle::X11(window) if cfg!(not(any(windows, target_vendor = "apple"))) => {
                ptr::without_provenance_mut(window as usize)
            }
            _ => return Err(refused),
        };
        let failed = |error: libloading::Error| Error::Load(error.to_string());
        // SAFETY: this loads code that the caller chose to trust.
        let library = unsafe { libloading::Library::new(&about.binary) }.map_err(failed)?;
        type Entry = unsafe extern "C" fn(u32) -> *const UiDescriptor;
        // SAFETY: LV2 says that this symbol is such a function.
        let entry = *unsafe { library.get::<Entry>(b"lv2ui_descriptor\0") }.map_err(failed)?;
        // SAFETY: the function returns null after the last editor.
        let mut found = (0..).map(|index| unsafe { entry(index) }).take_while(|descriptor| !descriptor.is_null());
        // SAFETY: a descriptor lives as long as the library, and its name ends with a zero.
        let is_it = |found: &*const UiDescriptor| unsafe { CStr::from_ptr((**found).uri) }.to_bytes() == about.id.as_bytes();
        let descriptor = found.find(is_it).ok_or_else(|| Error::Load("its library lacks the editor".into()))?;

        let handle = ptr::from_ref(self).cast_mut().cast();
        let mut options = Box::new((scale as f32, 30.0_f32, self.start.get().rate as f32, Vec::new()));
        let numbers = &self.numbers;
        options.3 = vec![
            setting(numbers.scale, numbers.float, &options.0),
            setting(numbers.update_rate, numbers.float, &options.1),
            setting(numbers.sample_rate, numbers.float, &options.2),
            Setting { context: 0, subject: 0, key: 0, size: 0, kind: 0, value: ptr::null() },
        ];
        let mut kept = Kept {
            data: Box::new(DataAccess { data_access: self.descriptor().extension_data }),
            resize: Box::new(UiResize { handle, resize: Some(ask_size) }),
            touch: Box::new(UiTouch { handle, touch }),
            ports: Box::new(UiPortMap { handle, port_index }),
            features: common_features(&options.3),
            _options: options,
        };
        kept.features.extend([
            feature(UI_PARENT, window),
            feature(INSTANCE, self.handle()),
            feature(DATA, &raw const *kept.data),
            feature(UI_RESIZE, &raw const *kept.resize),
            feature(UI_TOUCH, &raw const *kept.touch),
            feature(UI_PORT_MAP, &raw const *kept.ports),
            feature::<c_void>(UI_IDLE, ptr::null()),
        ]);
        let is_known = |wanted: &String| {
            // SAFETY: every name of a feature ends with a zero.
            let is_it = |known: &Feature| unsafe { CStr::from_ptr(known.uri) }.to_bytes() == wanted.as_bytes();
            wanted.contains("ui#noUserResize") || wanted.contains("ui#fixedSize") || kept.features.iter().any(is_it)
        };
        if let Some(wanted) = about.required.iter().find(|wanted| !is_known(wanted)) {
            return Err(Error::Load(format!("its editor needs {wanted}, which this host does not have")));
        }
        let plugin = CString::new(self.about.listed.id.as_str()).map_err(|error| Error::Load(error.to_string()))?;
        let folder = folder_text(&about.folder)?;
        let mut widget = ptr::null_mut();
        let features = list(&kept.features);
        self.asked_size.set(None);
        // SAFETY: this is the main thread, the caller's window is live, and all that the features
        // point to stays until the editor is closed.
        let editor = unsafe {
            let instantiate = (*descriptor).instantiate.ok_or(refused)?;
            instantiate(descriptor, plugin.as_ptr(), folder.as_ptr(), write, handle, &raw mut widget, features.as_ptr())
        };
        if editor.is_null() {
            return Err(Error::Refused("open its editor"));
        }
        adopt(window, widget);
        let seen = vec![f32::NAN.to_bits(); self.values.len()];
        self.editor.replace(Some(Editor {
            handle: editor,
            widget,
            descriptor,
            parent,
            scale,
            seen,
            has_ended: false,
            _kept: kept,
            _library: library,
        }));
        self.has_editor.store(true, Ordering::Release);
        self.tell_editor();
        let size = self.asked_size.take().or_else(|| widget_size(window, widget));
        Ok(size.unwrap_or((640, 480)))
    }

    fn close_editor(&self) {
        self.has_editor.store(false, Ordering::Release);
        let editor = self.editor.take();
        if let Some(editor) = editor {
            // SAFETY: this is the main thread, and the editor is live until this call.
            unsafe {
                if let Some(cleanup) = (*editor.descriptor).cleanup {
                    cleanup(editor.handle);
                }
            }
        }
        let mut old = Vec::new();
        while self.to_editor.receive(&mut old).is_some() {}
    }

    /// An extension of the open editor, with its handle.
    fn editor_extension<T>(&self, uri: &CStr) -> Option<(*mut c_void, *const T)> {
        let editor = self.editor.borrow();
        let editor = editor.as_ref().filter(|editor| !editor.has_ended)?;
        // SAFETY: the editor is live, and LV2 says what the data of each name is.
        let data = unsafe { (*editor.descriptor).extension_data?(uri.as_ptr()) }.cast::<T>();
        (!data.is_null()).then_some((editor.handle, data))
    }

    /// Passes new numbers and messages of the plugin to the editor.
    fn tell_editor(&self) {
        let mut news = Vec::new();
        let (handle, port_event) = {
            let mut editor = self.editor.borrow_mut();
            let Some(editor) = editor.as_mut().filter(|editor| !editor.has_ended) else { return };
            // SAFETY: the descriptor belongs to the library of the editor.
            let Some(port_event) = (unsafe { (*editor.descriptor).port_event }) else { return };
            for (index, seen) in editor.seen.iter_mut().enumerate() {
                let value = self.values[index].load(Ordering::Acquire);
                if *seen != value && self.control(index as u32).is_some() {
                    *seen = value;
                    news.push((index as u32, 0, value.to_ne_bytes().to_vec()));
                }
            }
            (editor.handle, port_event)
        };
        let mut message = Vec::new();
        while let Some(port) = self.to_editor.receive(&mut message) {
            news.push((port, self.numbers.transfer, std::mem::take(&mut message)));
        }
        for (port, protocol, data) in news {
            let mut aligned = vec![0_u64; data.len().div_ceil(8)];
            // SAFETY: the vector has room for the data. This is the main thread, and the editor is
            // live.
            unsafe {
                ptr::copy_nonoverlapping(data.as_ptr(), aligned.as_mut_ptr().cast(), data.len());
                port_event(handle, port, data.len() as u32, protocol, aligned.as_ptr().cast());
            }
        }
    }
}

/// Puts the editor's view into the parent, if it did not do so itself.
#[cfg(target_os = "macos")]
fn adopt(parent: *mut c_void, widget: *mut c_void) {
    use objc2_app_kit::NSView;
    // SAFETY: both are null or live views, and this is the main thread.
    unsafe {
        if let (Some(parent), Some(view)) = (parent.cast::<NSView>().as_ref(), widget.cast::<NSView>().as_ref()) {
            if parent != view && view.superview().is_none() {
                parent.addSubview(view);
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn adopt(_parent: *mut c_void, _widget: *mut c_void) {}

#[cfg(target_os = "macos")]
fn widget_size(_parent: *mut c_void, widget: *mut c_void) -> Option<(u32, u32)> {
    // SAFETY: the widget is null or a live view, and this is the main thread.
    let size = unsafe { widget.cast::<objc2_app_kit::NSView>().as_ref() }?.frame().size;
    (size.width >= 1.0 && size.height >= 1.0).then_some((size.width as u32, size.height as u32))
}

#[cfg(target_os = "macos")]
fn resize_widget(_parent: *mut c_void, widget: *mut c_void, width: u32, height: u32) {
    let size = objc2_foundation::NSSize::new(width.into(), height.into());
    // SAFETY: as in `widget_size`.
    if let Some(view) = unsafe { widget.cast::<objc2_app_kit::NSView>().as_ref() } {
        view.setFrameSize(size);
    }
}

#[cfg(windows)]
mod user32 {
    use std::ffi::c_void;

    #[link(name = "user32")]
    extern "system" {
        pub(super) fn GetClientRect(window: *mut c_void, area: *mut [i32; 4]) -> i32;
        pub(super) fn SetWindowPos(
            window: *mut c_void,
            after: *mut c_void,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            flags: u32,
        ) -> i32;
    }
}

#[cfg(windows)]
fn widget_size(parent: *mut c_void, widget: *mut c_void) -> Option<(u32, u32)> {
    let mut area = [0; 4];
    // SAFETY: the system checks the window, and there is room for the area.
    let is_known = parent != widget && unsafe { user32::GetClientRect(widget, &raw mut area) } != 0;
    (is_known && area[2] > 0 && area[3] > 0).then_some((area[2] as u32, area[3] as u32))
}

#[cfg(windows)]
fn resize_widget(parent: *mut c_void, widget: *mut c_void, width: u32, height: u32) {
    /// Without moving it, its order or the focus.
    const FLAGS: u32 = 0x2 | 0x4 | 0x10;
    if parent != widget {
        // SAFETY: the system checks the window.
        unsafe { user32::SetWindowPos(widget, ptr::null_mut(), 0, 0, width as i32, height as i32, FLAGS) };
    }
}

/// Runs `call` with a connection to the X server.
#[cfg(not(any(windows, target_os = "macos")))]
fn with_x11<R>(call: impl FnOnce(&libloading::Library, *mut c_void) -> Option<R>) -> Option<R> {
    // SAFETY: this is the system's library, and the types are those of its headers.
    unsafe {
        let library = libloading::Library::new("libX11.so.6").ok()?;
        let open = library.get::<unsafe extern "C" fn(*const c_char) -> *mut c_void>(b"XOpenDisplay\0").ok()?;
        let close = library.get::<unsafe extern "C" fn(*mut c_void) -> i32>(b"XCloseDisplay\0").ok()?;
        let display = open(ptr::null());
        if display.is_null() {
            return None;
        }
        let result = call(&library, display);
        close(display);
        result
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn widget_size(parent: *mut c_void, widget: *mut c_void) -> Option<(u32, u32)> {
    type Long = std::ffi::c_ulong;
    type Get = unsafe extern "C" fn(
        *mut c_void,
        Long,
        *mut Long,
        *mut i32,
        *mut i32,
        *mut u32,
        *mut u32,
        *mut u32,
        *mut u32,
    ) -> i32;
    if parent == widget || widget.is_null() {
        return None;
    }
    with_x11(|library, display| {
        let (mut root, mut place, mut size, mut more) = (0, [0; 2], [0; 2], [0; 2]);
        // SAFETY: the display is open, and there is room for each number.
        unsafe {
            let get = library.get::<Get>(b"XGetGeometry\0").ok()?;
            let ([x, y], [width, height], [border, depth]) = (&mut place, &mut size, &mut more);
            let is_known = get(display, widget.addr() as Long, &mut root, x, y, width, height, border, depth) != 0;
            (is_known && *width > 1 && *height > 1).then_some((*width, *height))
        }
    })
}

#[cfg(not(any(windows, target_os = "macos")))]
fn resize_widget(parent: *mut c_void, widget: *mut c_void, width: u32, height: u32) {
    type Set = unsafe extern "C" fn(*mut c_void, std::ffi::c_ulong, u32, u32) -> i32;
    if parent == widget || widget.is_null() {
        return;
    }
    with_x11(|library, display| {
        // SAFETY: the display is open. Closing it sends the request.
        let set = unsafe { library.get::<Set>(b"XResizeWindow\0") }.ok()?;
        // SAFETY: as above.
        Some(unsafe { set(display, widget.addr() as std::ffi::c_ulong, width.max(1), height.max(1)) })
    });
}

// -----------------------------------------------------------------------------
//  The main thread
// -----------------------------------------------------------------------------

struct Half {
    shared: Arc<Shared>,
    info: Info,
    _main_thread: std::marker::PhantomData<*const ()>,
}

impl Half {
    fn rate(&self) -> f64 {
        self.shared.start.get().rate
    }
}

impl Controller for Half {
    fn info(&self) -> &Info {
        &self.info
    }

    fn params(&self) -> Vec<ParamInfo> {
        let ports = self.shared.about.ports.iter().enumerate();
        let param = |(index, port): (usize, &super::lv2_files::Port)| {
            let Kind::Control(control) = &port.kind else { return None };
            let factor = if control.is_rate { self.rate() as f32 } else { 1.0 };
            Some(ParamInfo {
                id: index as u32,
                name: control.name.clone(),
                unit: control.unit.clone(),
                group: control.group.clone(),
                default: control.normalized(control.default * factor, self.rate()),
                steps: control.steps(),
                is_automatable: port.is_input && control.is_automatable,
                is_bypass: control.is_enabled,
                is_hidden: control.is_hidden,
                is_read_only: !port.is_input,
            })
        };
        ports.filter_map(param).collect()
    }

    fn value(&self, id: u32) -> f64 {
        self.shared.control(id).map_or(0.0, |control| control.normalized(self.shared.value(id), self.rate()))
    }

    fn set_value(&mut self, id: u32, value: f64) {
        let is_input = self.shared.about.ports.get(id as usize).is_some_and(|port| port.is_input);
        if let Some(control) = self.shared.control(id).filter(|_| is_input) {
            self.shared.set_value(id, control.plain(value, self.rate()));
        }
    }

    fn to_text(&self, id: u32, value: f64) -> Option<String> {
        let control = self.shared.control(id)?;
        Some(control.text(control.plain(value, self.rate())))
    }

    fn parse_text(&self, id: u32, text: &str) -> Option<f64> {
        let control = self.shared.control(id)?;
        Some(control.normalized(control.parse(text)?, self.rate()))
    }

    fn save(&self) -> Result<State, Error> {
        Ok(State { processor: self.shared.save()?, controller: Vec::new() })
    }

    fn load(&mut self, state: &State) -> Result<(), Error> {
        if state.processor.is_empty() { Ok(()) } else { self.shared.load(&state.processor) }
    }

    fn poll(&mut self) -> Changes {
        self.shared.tell_editor();
        if let Some((handle, idle)) = self.shared.editor_extension::<UiIdle>(UI_IDLE) {
            // SAFETY: this is the main thread, and the editor is live.
            let has_ended = unsafe { (*idle).idle.is_some_and(|idle| idle(handle) != 0) };
            if let Some(editor) = self.shared.editor.borrow_mut().as_mut() {
                editor.has_ended |= has_ended;
            }
        }
        Changes {
            edits: self.shared.edits.take(),
            is_dirty: self.shared.is_dirty.swap(false, Ordering::AcqRel),
            ..Changes::default()
        }
    }

    fn open_editor(&mut self, parent: WindowHandle, scale: f64, resize: Resize) -> Result<(u32, u32), Error> {
        self.close_editor();
        let size = self.shared.open_editor(parent, scale)?;
        self.shared.resize.replace(Some(resize));
        Ok(size)
    }

    fn close_editor(&mut self) {
        self.shared.resize.replace(None);
        self.shared.close_editor();
    }

    fn can_resize_editor(&self) -> bool {
        let is_fixed = self.shared.about.editor.as_ref().is_none_or(|editor| editor.is_fixed);
        !is_fixed && self.shared.editor_extension::<UiResize>(UI_RESIZE).is_some()
    }

    fn resize_editor(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        let (handle, extension) = self.shared.editor_extension::<UiResize>(UI_RESIZE)?;
        self.shared.asked_size.set(None);
        // SAFETY: this is the main thread, and the editor is live.
        let is_accepted = unsafe { (*extension).resize?(handle, width as i32, height as i32) } == 0;
        if !is_accepted {
            return None;
        }
        let (parent, widget) = {
            let editor = self.shared.editor.borrow();
            let editor = editor.as_ref()?;
            (editor.parent, editor.widget)
        };
        let parent = match parent {
            WindowHandle::NSView(window) | WindowHandle::HWND(window) => window,
            WindowHandle::X11(window) => ptr::without_provenance_mut(window as usize),
        };
        let taken = widget_size(parent, widget).filter(|size| *size != (0, 0));
        match self.shared.asked_size.take() {
            Some(size) => Some(size),
            None if taken == Some((width, height)) => taken,
            None => {
                resize_widget(parent, widget, width, height);
                Some((width, height))
            }
        }
    }
}

impl Drop for Half {
    fn drop(&mut self) {
        self.close_editor();
    }
}

// -----------------------------------------------------------------------------
//  Events
// -----------------------------------------------------------------------------

/// A sequence of events in the memory that a plugin reads or writes.
struct Sequence {
    /// Whole numbers of eight bytes, because LV2 aligns its events so.
    words: Vec<u64>,
    port: u32,
}

const ATOM: usize = 8;
const BODY: usize = 16;

impl Sequence {
    fn new(port: usize, bytes: usize) -> Self {
        Self { words: vec![0; bytes.div_ceil(8) + 2], port: port as u32 }
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: all bytes of the words are set.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast(), self.words.len() * 8) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, and any bytes make valid words.
        unsafe { std::slice::from_raw_parts_mut(self.words.as_mut_ptr().cast(), self.words.len() * 8) }
    }

    fn put(&mut self, start: usize, words: &[u32]) {
        for (index, word) in words.iter().enumerate() {
            self.bytes_mut()[start + index * 4..][..4].copy_from_slice(&word.to_ne_bytes());
        }
    }

    fn word(&self, start: usize) -> u32 {
        let bytes = &self.bytes()[start..start + 4];
        u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    fn clear(&mut self, numbers: &Numbers) {
        self.put(0, &[8, numbers.sequence, 0, 0]);
    }

    /// Tells the plugin how much it may write.
    fn offer(&mut self, numbers: &Numbers) {
        let size = (self.words.len() * 8 - ATOM) as u32;
        self.put(0, &[size, numbers.chunk, 0, 0]);
    }

    fn push(&mut self, frame: usize, kind: u32, data: &[u8]) -> bool {
        let start = ATOM + self.word(0) as usize;
        let end = (start + BODY + data.len()).next_multiple_of(8);
        if end > self.words.len() * 8 {
            return false;
        }
        self.bytes_mut()[start..start + 8].copy_from_slice(&(frame as i64).to_ne_bytes());
        self.put(start + 8, &[data.len() as u32, kind]);
        self.bytes_mut()[start + BODY..start + BODY + data.len()].copy_from_slice(data);
        self.put(0, &[(end - ATOM) as u32]);
        true
    }

    /// Calls `receive` with the frame, the kind and the whole atom of each event.
    fn each(&self, numbers: &Numbers, mut receive: impl FnMut(usize, u32, &[u8])) {
        if self.word(4) != numbers.sequence {
            return;
        }
        let end = (ATOM + self.word(0) as usize).min(self.words.len() * 8);
        let mut start = BODY;
        while start + BODY <= end {
            let size = self.word(start + 8) as usize;
            if size > end - start - BODY {
                return;
            }
            let frame = (u64::from(self.word(start)) | u64::from(self.word(start + 4)) << 32) as i64;
            let frame = if cfg!(target_endian = "big") { frame.rotate_left(32) } else { frame };
            receive(frame.max(0) as usize, self.word(start + 12), &self.bytes()[start + 8..start + BODY + size]);
            start = (start + BODY + size).next_multiple_of(8);
        }
    }
}

/// Writes an object into a small buffer without allocating.
struct Object {
    bytes: [u8; 256],
    size: usize,
}

impl Object {
    fn new(kind: u32) -> Self {
        let mut object = Self { bytes: [0; 256], size: 8 };
        object.bytes[4..8].copy_from_slice(&kind.to_ne_bytes());
        object
    }

    fn add<const N: usize>(&mut self, key: u32, kind: u32, value: [u8; N]) {
        for (index, word) in [key, 0, N as u32, kind].into_iter().enumerate() {
            self.bytes[self.size + index * 4..][..4].copy_from_slice(&word.to_ne_bytes());
        }
        self.bytes[self.size + 16..][..N].copy_from_slice(&value);
        self.size = (self.size + 16 + N).next_multiple_of(8);
    }
}

fn level(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 127.0).round() as u8
}

/// The bytes of an event in MIDI 1 and their number.
fn to_midi(event: Event<'_>) -> Option<([u8; 3], usize)> {
    Some(match event {
        Event::NoteOn { channel, key, velocity, .. } => {
            ([0x90 | channel & 15, key & 127, level(velocity.into()).max(1)], 3)
        }
        Event::NoteOff { channel, key, velocity, .. } => ([0x80 | channel & 15, key & 127, level(velocity.into())], 3),
        Event::KeyPressure { channel, key, pressure, .. } => {
            ([0xA0 | channel & 15, key & 127, level(pressure.into())], 3)
        }
        Event::Controller { channel, number, value } => ([0xB0 | channel & 15, number & 127, level(value)], 3),
        Event::Program { channel, number } => ([0xC0 | channel & 15, number & 127, 0], 2),
        Event::ChannelPressure { channel, pressure } => ([0xD0 | channel & 15, level(pressure), 0], 2),
        Event::PitchBend { channel, value } => {
            let bend = (value.clamp(0.0, 1.0) * 16384.0).round().min(16383.0) as u16;
            ([0xE0 | channel & 15, (bend & 127) as u8, (bend >> 7) as u8], 3)
        }
        Event::NoteTuning { .. } | Event::NoteExpression { .. } | Event::Sysex(_) => return None,
    })
}

fn from_midi(bytes: &[u8]) -> Option<Event<'_>> {
    let (&status, data) = bytes.split_first()?;
    if status == 0xF0 {
        return Some(Event::Sysex(bytes));
    }
    let channel = status & 15;
    let first = *data.first()? & 127;
    let second = data.get(1).map(|byte| byte & 127);
    let part = |value: u8| f32::from(value) / 127.0;
    let id = -1;
    Some(match status & 0xF0 {
        0x90 if second? > 0 => Event::NoteOn { channel, key: first, velocity: part(second?), id },
        0x80 | 0x90 => Event::NoteOff { channel, key: first, velocity: part(second?), id },
        0xA0 => Event::KeyPressure { channel, key: first, pressure: part(second?), id },
        0xB0 => Event::Controller { channel, number: first, value: part(second?).into() },
        0xC0 => Event::Program { channel, number: first },
        0xD0 => Event::ChannelPressure { channel, pressure: part(first).into() },
        0xE0 => {
            let bend = f64::from(u16::from(second?) << 7 | u16::from(first));
            Event::PitchBend { channel, value: bend / 16384.0 }
        }
        _ => return None,
    })
}

// -----------------------------------------------------------------------------
//  The audio thread
// -----------------------------------------------------------------------------

struct Audio {
    shared: Arc<Shared>,
    inputs: Vec<Bus>,
    outputs: Vec<Bus>,
    /// The numbers that the control ports lead to.
    controls: Vec<f32>,
    /// What the main thread last said, to tell its changes from those of the plugin.
    known: Vec<u32>,
    /// Memory for signals that this host leaves at zero, and for those that it does not read.
    silence: Vec<f32>,
    unread: Vec<f32>,
    events_in: Vec<Sequence>,
    events_out: Vec<Sequence>,
    /// The frame, the start and the size of each event for the next block, sorted.
    waiting: Vec<(usize, usize, usize)>,
    waiting_bytes: Vec<u8>,
    /// Changes of parameters in the next block, sorted by their frames.
    changes: Vec<(usize, u32, f32)>,
    /// What the plugin sent in the last block.
    sent: Vec<(usize, usize, usize)>,
    sent_bytes: Vec<u8>,
    message: Vec<u8>,
    worker: Option<&'static Worker>,
    takes_notes: bool,
    has_sidechain: bool,
    rate: f64,
    max_frames: usize,
    /// Counts on when the host does not say where it is.
    clock: i64,
    latency: u32,
}

// SAFETY: the interface of the worker is read-only data of the library, which `shared` keeps.
unsafe impl Send for Audio {}

impl Audio {
    fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            inputs: Vec::new(),
            outputs: Vec::new(),
            controls: Vec::new(),
            known: Vec::new(),
            silence: Vec::new(),
            unread: Vec::new(),
            events_in: Vec::new(),
            events_out: Vec::new(),
            waiting: Vec::with_capacity(EVENTS),
            waiting_bytes: Vec::with_capacity(EVENT_BYTES),
            changes: Vec::with_capacity(VALUES),
            sent: Vec::with_capacity(EVENTS),
            sent_bytes: Vec::with_capacity(EVENT_BYTES),
            message: Vec::with_capacity(MESSAGE_BYTES),
            worker: None,
            takes_notes: false,
            has_sidechain: false,
            rate: 0.0,
            max_frames: 0,
            clock: 0,
            latency: 0,
        }
    }

    fn latency_port(&self) -> Option<usize> {
        self.shared.about.ports.iter().position(|port| matches!(port.kind, Kind::Latency))
    }

    fn connect(&self, port: usize, data: *mut c_void) {
        if let Some(connect) = self.shared.descriptor().connect_port {
            // SAFETY: the plugin is live, and the data fits the port and stays while it is
            // connected.
            unsafe { connect(self.shared.handle(), port as u32, data) };
        }
    }

    /// Connects everything but the sound, which moves with the part of the block.
    fn connect_all(&mut self) {
        let shared = Arc::clone(&self.shared);
        for (index, port) in shared.about.ports.iter().enumerate() {
            let data: *mut c_void = match &port.kind {
                Kind::Sound(..) => continue,
                Kind::Voltage if port.is_input => self.silence.as_mut_ptr().cast(),
                Kind::Voltage => self.unread.as_mut_ptr().cast(),
                Kind::Control(_) | Kind::Latency | Kind::IsOffline => (&raw mut self.controls[index]).cast(),
                Kind::Events { .. } => {
                    let lists = if port.is_input { &mut self.events_in } else { &mut self.events_out };
                    let list = lists.iter_mut().find(|list| list.port as usize == index);
                    list.map_or(ptr::null_mut(), |list| list.words.as_mut_ptr().cast())
                }
                Kind::Unknown => ptr::null_mut(),
            };
            self.connect(index, data);
        }
        self.connect_sound(0);
    }

    fn connect_sound(&mut self, start: usize) {
        let shared = Arc::clone(&self.shared);
        for (index, port) in shared.about.ports.iter().enumerate() {
            let Kind::Sound(bus, channel) = port.kind else { continue };
            let is_off = port.is_input && bus == 1 && !self.has_sidechain && port.is_optional;
            let buses = if port.is_input { &mut self.inputs } else { &mut self.outputs };
            let sound = buses.get_mut(bus).and_then(|bus| bus.channel_mut(channel)).filter(|_| !is_off);
            let data = sound.map_or(ptr::null_mut(), |sound| sound[start..].as_mut_ptr().cast());
            self.connect(index, data);
        }
    }

    /// Fills the transport into every list that takes it.
    fn send_transport(&mut self, frames: usize, transport: &Transport) {
        let position = transport.frames.unwrap_or(self.clock);
        if transport.is_playing || transport.frames.is_some() {
            self.clock = position + frames as i64 * i64::from(transport.is_playing);
        }
        let numbers = self.shared.numbers;
        let mut object = Object::new(numbers.position);
        let speed = f32::from(u8::from(transport.is_playing));
        object.add(numbers.frame, numbers.long, position.to_ne_bytes());
        object.add(numbers.speed, numbers.float, speed.to_ne_bytes());
        let (count, unit) = transport.time_signature.unwrap_or((4, 4));
        // LV2 counts in the lower number of the time signature, and the host in quarter notes.
        let beats = f64::from(unit.max(1)) / 4.0;
        if transport.time_signature.is_some() {
            object.add(numbers.beat_unit, numbers.int, i32::from(unit).to_ne_bytes());
            object.add(numbers.beats_per_bar, numbers.float, f32::from(count).to_ne_bytes());
        }
        if let Some(tempo) = transport.tempo {
            object.add(numbers.tempo, numbers.float, ((tempo * beats) as f32).to_ne_bytes());
        }
        if let Some(position) = transport.beats {
            let bar = f64::from(count.max(1)) / beats;
            let start = transport.bar_start.unwrap_or_else(|| (position / bar).floor() * bar);
            object.add(numbers.beat, numbers.double, (position * beats).to_ne_bytes());
            object.add(numbers.bar, numbers.long, ((start / bar).round() as i64).to_ne_bytes());
            object.add(numbers.bar_beat, numbers.float, (((position - start) * beats) as f32).to_ne_bytes());
        }
        for list in &mut self.events_in {
            let kind = &self.shared.about.ports[list.port as usize].kind;
            if matches!(kind, Kind::Events { takes_time: true, .. }) {
                list.push(0, numbers.object, &object.bytes[..object.size]);
            }
        }
    }

    /// Runs the plugin for a part of the block in which no parameter changes.
    fn run(&mut self, start: usize, end: usize) {
        let numbers = self.shared.numbers;
        let is_last = |frame: usize| frame < end;
        let count = self.waiting.iter().take_while(|(frame, ..)| is_last(*frame)).count();
        let notes = |list: &&mut Sequence| {
            matches!(self.shared.about.ports[list.port as usize].kind, Kind::Events { takes_midi: true, .. })
        };
        if let Some(list) = self.events_in.iter_mut().find(notes) {
            for (frame, place, size) in self.waiting.drain(..count) {
                list.push(frame.saturating_sub(start), numbers.midi, &self.waiting_bytes[place..place + size]);
            }
        }
        for list in &mut self.events_out {
            list.offer(&numbers);
        }
        self.connect_sound(start);
        if let Some(run) = self.shared.descriptor().run {
            // SAFETY: the plugin is on, this is the audio thread, and every port is connected to
            // room for these frames.
            unsafe { run(self.shared.handle(), (end - start) as u32) };
        }
        self.finish_jobs();
        let has_editor = self.shared.has_editor.load(Ordering::Acquire);
        for list in &self.events_out {
            list.each(&numbers, |frame, kind, atom| {
                let body = &atom[ATOM..];
                if kind == numbers.midi {
                    let place = self.sent_bytes.len();
                    if self.sent.len() < EVENTS && place + body.len() <= EVENT_BYTES {
                        self.sent_bytes.extend_from_slice(body);
                        self.sent.push((start + frame, place, body.len()));
                    }
                } else if kind == numbers.object && body.get(4..8) == Some(&numbers.state_changed.to_ne_bytes()) {
                    self.shared.is_dirty.store(true, Ordering::Release);
                }
                if has_editor && kind != numbers.midi {
                    self.shared.to_editor.send(list.port, atom);
                }
            });
        }
        for list in &mut self.events_in {
            list.clear(&numbers);
        }
    }

    /// Hands the results of slow jobs to the plugin.
    fn finish_jobs(&mut self) {
        let Some(worker) = self.worker else { return };
        let handle = self.shared.handle();
        // SAFETY: the plugin is on, and this is the audio thread, right after its block.
        unsafe {
            if let Some(response) = worker.work_response {
                while self.shared.work.jobs.done.receive(&mut self.message).is_some() {
                    response(handle, self.message.len() as u32, self.message.as_ptr().cast());
                }
            }
            if let Some(end_run) = worker.end_run {
                end_run(handle);
            }
        }
    }

    fn process_alone(&mut self, frames: usize, transport: &Transport) {
        for (index, value) in self.shared.values.iter().enumerate() {
            let value = value.load(Ordering::Acquire);
            if self.known[index] != value {
                self.known[index] = value;
                self.controls[index] = f32::from_bits(value);
            }
        }
        self.sent.clear();
        self.sent_bytes.clear();
        self.send_transport(frames, transport);
        while let Some(port) = self.shared.to_plugin.receive(&mut self.message) {
            let list = self.events_in.iter_mut().find(|list| list.port == port);
            if let (Some(list), Some((head, body))) = (list, self.message.split_at_checked(ATOM)) {
                let kind = u32::from_ne_bytes([head[4], head[5], head[6], head[7]]);
                list.push(0, kind, body);
            }
        }
        let mut start = 0;
        let mut next = 0;
        while start < frames {
            while let Some((_, port, value)) = self.changes.get(next).filter(|(frame, ..)| *frame <= start) {
                self.controls[*port as usize] = *value;
                self.known[*port as usize] = value.to_bits();
                self.shared.set_value(*port, *value);
                next += 1;
            }
            let end = self.changes.get(next).map_or(frames, |(frame, ..)| (*frame).min(frames)).min(start + MOST_FRAMES);
            self.run(start, end);
            start = end;
        }
        for (index, port) in self.shared.about.ports.iter().enumerate() {
            if !port.is_input && matches!(port.kind, Kind::Control(_)) {
                self.shared.set_value(index as u32, self.controls[index]);
            }
        }
    }
}

impl Processor for Audio {
    fn activate(&mut self, setup: &Setup) -> Result<(Speakers, Speakers), Error> {
        self.deactivate();
        let frames = setup.max_frames.max(1);
        let old = self.shared.start.get();
        self.shared.restart(Start { rate: setup.sample_rate, frames: old.frames.max(frames.min(MOST_FRAMES)) })?;
        for (index, port) in self.shared.about.ports.iter().enumerate() {
            if let Kind::Control(control) = &port.kind {
                // Numbers that are parts of the sample rate move with it.
                if control.is_rate && old.rate != setup.sample_rate {
                    let value = f64::from(self.shared.value(index as u32)) * setup.sample_rate / old.rate;
                    self.shared.set_value(index as u32, value as f32);
                }
            }
        }
        let shared = Arc::clone(&self.shared);
        let make = |buses: &[super::lv2_files::Bus]| {
            buses.iter().map(|bus| Bus::new(&bus.order, frames)).collect::<Vec<_>>()
        };
        (self.inputs, self.outputs) = (make(&shared.about.inputs), make(&shared.about.outputs));
        self.controls = shared.values.iter().map(|value| f32::from_bits(value.load(Ordering::Acquire))).collect();
        self.known = self.controls.iter().map(|value| value.to_bits()).collect();
        (self.silence, self.unread) = (vec![0.0; frames], vec![0.0; frames]);
        self.events_in.clear();
        self.events_out.clear();
        self.takes_notes = false;
        for (index, port) in shared.about.ports.iter().enumerate() {
            match port.kind {
                Kind::Events { bytes, takes_midi, .. } => {
                    let mut list = Sequence::new(index, bytes);
                    list.clear(&shared.numbers);
                    if port.is_input {
                        self.takes_notes |= takes_midi;
                        self.events_in.push(list);
                    } else {
                        self.events_out.push(list);
                    }
                }
                Kind::IsOffline => self.controls[index] = f32::from(u8::from(setup.is_offline)),
                _ => {}
            }
        }
        self.has_sidechain = setup.sidechain != Speakers::NONE;
        self.worker = shared.extension(WORKER);
        shared.work.jobs.is_offline.store(setup.is_offline, Ordering::Release);
        (self.rate, self.max_frames, self.clock) = (setup.sample_rate, frames, 0);
        self.connect_all();
        if let Some(activate) = shared.descriptor().activate {
            // SAFETY: activation runs on the main thread, and the plugin is off.
            unsafe { activate(shared.handle()) };
        }
        shared.is_active.store(true, Ordering::Release);
        self.latency = 0;
        if let Some(port) = self.latency_port() {
            // A plugin says its latency only while it runs, and LV2 has blocks of no frames for that.
            if let Some(run) = shared.descriptor().run {
                for list in &mut self.events_out {
                    list.offer(&shared.numbers);
                }
                // SAFETY: the plugin is on, every port is connected, and no audio thread runs yet.
                unsafe { run(shared.handle(), 0) };
            }
            self.latency = self.controls[port].max(0.0) as u32;
        }
        let first = |buses: &[super::lv2_files::Bus]| buses.first().map(|bus| bus.speakers).unwrap_or_default();
        Ok((first(&shared.about.inputs), first(&shared.about.outputs)))
    }

    fn deactivate(&mut self) {
        if self.shared.is_active.swap(false, Ordering::AcqRel) {
            if let Some(deactivate) = self.shared.descriptor().deactivate {
                // SAFETY: this runs on the main thread, and no block is being processed.
                unsafe { deactivate(self.shared.handle()) };
            }
        }
        self.max_frames = 0;
    }

    fn reset(&mut self) {
        self.waiting.clear();
        self.waiting_bytes.clear();
        self.changes.clear();
        let descriptor = self.shared.descriptor();
        let calls = descriptor.deactivate.zip(descriptor.activate);
        if let Some((deactivate, activate)) = calls.filter(|_| self.max_frames > 0) {
            // LV2 forgets sound only through these two, which it allows on the audio thread.
            self.shared.alone(|| {
                // SAFETY: the plugin is on, and no block is being processed.
                unsafe {
                    deactivate(self.shared.handle());
                    activate(self.shared.handle());
                }
            });
        }
    }

    fn latency(&self) -> u32 {
        self.latency
    }

    /// LV2 has no word for this.
    fn tail(&self) -> u32 {
        0
    }

    fn input(&mut self, bus: usize, channel: usize) -> Option<&mut [f32]> {
        self.inputs.get_mut(bus)?.channel_mut(channel)
    }

    fn output(&self, bus: usize, channel: usize) -> Option<&[f32]> {
        self.outputs.get(bus)?.channel(channel)
    }

    fn send(&mut self, frame: usize, event: Event<'_>) -> bool {
        let short = to_midi(event);
        let data = match (&short, event) {
            (Some((bytes, size)), _) => &bytes[..*size],
            (None, Event::Sysex(bytes)) => bytes,
            _ => return false,
        };
        let place = self.waiting_bytes.len();
        if !self.takes_notes || self.waiting.len() == EVENTS || place + data.len() > EVENT_BYTES {
            return false;
        }
        self.waiting_bytes.extend_from_slice(data);
        let index = self.waiting.partition_point(|(other, ..)| *other <= frame);
        self.waiting.insert(index, (frame, place, data.len()));
        true
    }

    fn set_value(&mut self, frame: usize, id: u32, value: f64) -> bool {
        let is_input = self.shared.about.ports.get(id as usize).is_some_and(|port| port.is_input);
        let Some(control) = self.shared.control(id).filter(|_| is_input && self.changes.len() < VALUES) else {
            return false;
        };
        let value = control.plain(value, self.rate);
        let index = self.changes.partition_point(|(other, ..)| *other <= frame);
        self.changes.insert(index, (frame, id, value));
        true
    }

    fn process(&mut self, frames: usize, transport: &Transport) -> Result<(), Error> {
        if frames > self.max_frames {
            return Err(Error::NotReady);
        }
        for bus in &mut self.outputs {
            bus.silence();
        }
        let shared = Arc::clone(&self.shared);
        // While the main thread loads a state, this block stays silent.
        if shared.is_busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            self.process_alone(frames, transport);
            shared.is_busy.store(false, Ordering::Release);
        }
        self.waiting.clear();
        self.waiting_bytes.clear();
        self.changes.clear();
        Ok(())
    }

    fn receive(&self, receive: &mut dyn FnMut(usize, Event<'_>)) {
        for (frame, place, size) in &self.sent {
            if let Some(event) = from_midi(&self.sent_bytes[*place..place + size]) {
                receive(*frame, event);
            }
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.deactivate();
    }
}
