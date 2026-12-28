//! The VST3 side of [`instance`](super::instance).

// The enums of VST3 are signed on Windows and unsigned elsewhere.
#![allow(clippy::unnecessary_cast)]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use atomic_queue::Queue;
use vst3::Steinberg::Vst::{
    AudioBusBuffers, AudioBusBuffers__type0, BusDirections_, BusInfo, ControllerNumbers_, DataEvent, Event as RawEvent,
    Event_::EventTypes_, Event__type0, IAudioProcessor, IAudioProcessorTrait, IComponent, IComponentHandler,
    IComponentHandler2, IComponentHandler2Trait, IComponentHandlerTrait, IComponentTrait, IConnectionPoint,
    IConnectionPointTrait, IEditController, IEditControllerTrait, IEventList, IEventListTrait, IHostApplication,
    IHostApplicationTrait, IMidiMapping, IMidiMappingTrait, IParamValueQueue, IParamValueQueueTrait, IParameterChanges,
    IParameterChangesTrait, IUnitInfo, IUnitInfoTrait, MediaTypes_, NoteExpressionTypeIDs_, NoteExpressionValueEvent,
    NoteOffEvent, NoteOnEvent, ParamID, ParamValue, ParameterInfo_::ParameterFlags_, PolyPressureEvent,
    ProcessContext, ProcessContext_::StatesAndFlags_, ProcessData, ProcessModes_, ProcessSetup, RestartFlags_,
    SpeakerArrangement, String128, SymbolicSampleSizes_, UnitInfo,
};
use vst3::Steinberg::{
    FIDString, IBStream, IPlugFrame, IPlugFrameTrait, IPlugView, IPlugViewContentScaleSupport,
    IPlugViewContentScaleSupportTrait, IPlugViewTrait, IPluginBaseTrait, IPluginFactory, IPluginFactoryTrait,
    TBool, TUID, ViewRect, kInvalidArgument, kNotImplemented, kResultFalse,
    kResultOk, kResultTrue,
};
#[cfg(target_os = "linux")]
use vst3::Steinberg::Linux::{IEventHandler, IEventHandlerTrait, IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait};
use vst3::{Class, ComPtr, ComRef, ComWrapper};

use super::WindowHandle;
use super::instance::{
    Bus, Changes, Controller, Edit, Edits, Error, Event, Halves, Info, Listed, ParamInfo, Processor, Resize, Setup, Speakers, State, Transport,
};
use super::vst3_host::{
    LoadedModule, MemoryStream, char8_array_to_string, class_info, create_editor_view, create_host_object, create_instance,
    empty_parameter_info, hex_to_tuid, platform_type_for_handle, string128_to_string, tuid_to_hex,
};

const EVENTS: usize = 2048;
const SYSEX_BYTES: usize = 1 << 16;
const POINTS: usize = 256;
const LEAST_QUEUES: usize = 64;
const MOST_QUEUES: usize = 4096;
const EDITS: usize = 4096;
const CHANNELS: usize = 16;
const CONTROLLERS: usize = ControllerNumbers_::kCountCtrlNumber as usize;
const NO_PARAM: ParamID = ParamID::MAX;
const AUDIO: i32 = MediaTypes_::kAudio as i32;
const EVENT: i32 = MediaTypes_::kEvent as i32;
const INPUT: i32 = BusDirections_::kInput as i32;
const OUTPUT: i32 = BusDirections_::kOutput as i32;
/// A VST3 note can move by this many semitones either way.
const TUNING_RANGE: f64 = 120.0;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn size(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

// -----------------------------------------------------------------------------
//  The host side a plugin talks to
// -----------------------------------------------------------------------------

type Change = (ParamID, ParamValue);

/// The host's context, component handler and plugin frame, in one object.
struct Host {
    edits: Mutex<Vec<Edit>>,
    to_processor: Edits,
    /// Values that the processor changed, on their way to the window.
    to_controller: Queue<Change>,
    restart: AtomicI32,
    is_dirty: AtomicBool,
    resize: RefCell<Option<Resize>>,
    #[cfg(target_os = "linux")]
    run_loop: RunLoop,
}

impl Host {
    fn new() -> Self {
        Self {
            edits: Mutex::default(),
            to_processor: Edits::new(EDITS),
            to_controller: atomic_queue::bounded(EDITS),
            restart: AtomicI32::new(0),
            is_dirty: AtomicBool::new(false),
            resize: RefCell::new(None),
            #[cfg(target_os = "linux")]
            run_loop: RunLoop::default(),
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl Class for Host {
    type Interfaces = (IHostApplication, IComponentHandler, IComponentHandler2, IPlugFrame);
}

#[cfg(target_os = "linux")]
impl Class for Host {
    type Interfaces = (IHostApplication, IComponentHandler, IComponentHandler2, IPlugFrame, IRunLoop);
}

impl IHostApplicationTrait for Host {
    unsafe fn getName(&self, name: *mut String128) -> i32 {
        // SAFETY: the plugin passes null or room for one string.
        let Some(name) = (unsafe { name.as_mut() }) else { return kInvalidArgument };
        name.fill(0);
        for (slot, unit) in name.iter_mut().zip("atome".encode_utf16()) {
            *slot = unit;
        }
        kResultOk
    }

    unsafe fn createInstance(&self, cid: *mut TUID, _iid: *mut TUID, object: *mut *mut c_void) -> i32 {
        // SAFETY: passed on as the plugin gave them.
        unsafe { create_host_object(cid, object) }
    }
}

impl IComponentHandlerTrait for Host {
    unsafe fn beginEdit(&self, id: ParamID) -> i32 {
        lock(&self.edits).push(Edit::Begin(id));
        kResultOk
    }

    unsafe fn performEdit(&self, id: ParamID, value: ParamValue) -> i32 {
        self.to_processor.set(id, value);
        lock(&self.edits).push(Edit::Change(id, value));
        kResultOk
    }

    unsafe fn endEdit(&self, id: ParamID) -> i32 {
        lock(&self.edits).push(Edit::End(id));
        kResultOk
    }

    unsafe fn restartComponent(&self, flags: i32) -> i32 {
        self.restart.fetch_or(flags, Ordering::AcqRel);
        kResultOk
    }
}

impl IComponentHandler2Trait for Host {
    unsafe fn setDirty(&self, state: TBool) -> i32 {
        self.is_dirty.store(state != 0, Ordering::Release);
        kResultOk
    }

    unsafe fn requestOpenEditor(&self, _name: FIDString) -> i32 {
        kNotImplemented
    }

    unsafe fn startGroupEdit(&self) -> i32 {
        kResultOk
    }

    unsafe fn finishGroupEdit(&self) -> i32 {
        kResultOk
    }
}

impl IPlugFrameTrait for Host {
    unsafe fn resizeView(&self, view: *mut IPlugView, size: *mut ViewRect) -> i32 {
        // SAFETY: the plugin passes null or its live view and a rectangle.
        let (view, rect) = unsafe { (ComRef::from_raw(view), size.as_mut()) };
        let (Some(view), Some(rect)) = (view, rect) else { return kInvalidArgument };
        // The callback is taken out while it runs, because the host may call back into the editor.
        let Some(mut resize) = self.resize.take() else {
            // SAFETY: as above. The window is still opening and asks for the size afterwards.
            return unsafe { view.onSize(size) };
        };
        let accepted = extent(rect).is_some_and(|(width, height)| resize(width, height));
        self.resize.replace(Some(resize));
        if accepted {
            // SAFETY: as above.
            unsafe { view.onSize(size) }
        } else {
            kResultFalse
        }
    }
}

fn extent(rect: &ViewRect) -> Option<(u32, u32)> {
    let width = u32::try_from(rect.right - rect.left).ok()?;
    let height = u32::try_from(rect.bottom - rect.top).ok()?;
    Some((width, height))
}

/// Linux has no message loop that all programs share, so plugins ask the host for one.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct RunLoop {
    files: RefCell<Vec<(ComPtr<IEventHandler>, i32)>>,
    timers: RefCell<Vec<(ComPtr<ITimerHandler>, std::time::Duration, std::time::Instant)>>,
}

#[cfg(target_os = "linux")]
impl RunLoop {
    fn run(&self) {
        const POLLIN: i16 = 1;
        // Handlers may register and unregister while they run, so the lists are copied first.
        let files: Vec<_> = self.files.borrow().clone();
        let wanted: Vec<_> = files.iter().map(|(_, fd)| (*fd, POLLIN)).collect();
        for (ready, _) in super::instance::poll_files(&wanted) {
            for (handler, fd) in files.iter().filter(|(_, fd)| *fd == ready) {
                // SAFETY: the handler is alive, because this holds a reference.
                unsafe { handler.onFDIsSet(*fd) };
            }
        }
        let now = std::time::Instant::now();
        let mut due = Vec::new();
        for (handler, interval, next) in self.timers.borrow_mut().iter_mut() {
            if now >= *next {
                *next = now + *interval;
                due.push(handler.clone());
            }
        }
        for handler in due {
            // SAFETY: as above.
            unsafe { handler.onTimer() };
        }
    }
}

#[cfg(target_os = "linux")]
impl IRunLoopTrait for Host {
    unsafe fn registerEventHandler(&self, handler: *mut IEventHandler, fd: i32) -> i32 {
        // SAFETY: the plugin passes null or a live handler.
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else { return kInvalidArgument };
        self.run_loop.files.borrow_mut().push((handler.to_com_ptr(), fd));
        kResultOk
    }

    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> i32 {
        self.run_loop.files.borrow_mut().retain(|(other, _)| other.as_ptr() != handler);
        kResultOk
    }

    unsafe fn registerTimer(&self, handler: *mut ITimerHandler, milliseconds: u64) -> i32 {
        // SAFETY: the plugin passes null or a live handler.
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else { return kInvalidArgument };
        let interval = std::time::Duration::from_millis(milliseconds.max(1));
        let next = std::time::Instant::now() + interval;
        self.run_loop.timers.borrow_mut().push((handler.to_com_ptr(), interval, next));
        kResultOk
    }

    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> i32 {
        self.run_loop.timers.borrow_mut().retain(|(other, ..)| other.as_ptr() != handler);
        kResultOk
    }
}

// -----------------------------------------------------------------------------
//  Loading
// -----------------------------------------------------------------------------

/// The objects of one plugin, which both halves use.
struct Loaded {
    component: ComPtr<IComponent>,
    processor: ComPtr<IAudioProcessor>,
    controller: ComPtr<IEditController>,
    /// Set when the controller is an object of its own.
    connection: Option<(ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>)>,
    is_separate: bool,
    is_active: AtomicBool,
    host: ComWrapper<Host>,
    // Last, so that the code stays loaded until every object above is gone.
    _module: LoadedModule,
}

// SAFETY: VST3 says which thread may call what. `Controller` makes only the calls of the main
// thread and is not `Send`. `Processor` makes those of the audio thread, and documents that its
// others belong to the main thread. The parts of `Host` that both use are atomic or locked.
unsafe impl Send for Loaded {}
// SAFETY: as above.
unsafe impl Sync for Loaded {}

impl Drop for Loaded {
    fn drop(&mut self) {
        // SAFETY: nothing else uses the plugin any more, and this is the order that VST3 asks for.
        unsafe {
            if self.is_active.load(Ordering::Acquire) {
                self.processor.setProcessing(0);
                self.component.setActive(0);
            }
            if let Some((component, controller)) = &self.connection {
                component.disconnect(controller.as_ptr());
                controller.disconnect(component.as_ptr());
            }
            self.controller.setComponentHandler(ptr::null_mut());
            if self.is_separate {
                self.controller.terminate();
            }
            self.component.terminate();
        }
    }
}

fn buses(component: &ComPtr<IComponent>, processor: &ComPtr<IAudioProcessor>, direction: i32) -> Vec<Speakers> {
    // SAFETY: the component is initialized, and the pointers have room for one value.
    let count = unsafe { component.getBusCount(AUDIO, direction) }.max(0);
    let speakers = |index| {
        let mut speakers: SpeakerArrangement = 0;
        // SAFETY: as above.
        if unsafe { processor.getBusArrangement(direction, index, &raw mut speakers) } == kResultOk {
            return Speakers(speakers);
        }
        // SAFETY: the struct is plain numbers and text.
        let mut info: BusInfo = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        let is_known = unsafe { component.getBusInfo(AUDIO, direction, index, &raw mut info) } == kResultOk;
        let channels = if is_known { info.channelCount.clamp(0, 63) } else { 0 };
        Speakers((1 << channels) - 1)
    };
    (0..count).map(speakers).collect()
}

/// The plugins in a `.vst3` bundle. This runs the bundle's code, which can crash.
///
/// # Errors
///
/// The bundle will not load.
pub fn list(bundle: &Path) -> Result<Vec<Listed>, Error> {
    let load = |error: truce_rack_core::error::Error| Error::Load(error.to_string());
    // SAFETY: this loads code that the caller chose to trust.
    let module = unsafe { LoadedModule::open(bundle) }.map_err(load)?;
    let factory = module.factory().map_err(load)?;
    // SAFETY: the factory is live.
    let count = unsafe { factory.countClasses() };
    let plugins = (0..count).filter_map(|index| class_info(&factory, index));
    Ok(plugins
        .filter(|class| class.category == "Audio Module Class")
        .map(|class| {
            let described = describe(&factory, &class.cid);
            Listed {
                id: tuid_to_hex(&class.cid),
                name: described.name,
                vendor: described.vendor,
                version: described.version,
                is_instrument: described.is_instrument,
                kinds: class.sub_categories.split('|').filter(|word| !word.is_empty()).map(str::to_owned).collect(),
            }
        })
        .collect())
}

/// Opens a plugin of a `.vst3` bundle: the one with this class `id`, from [`list`] or a
/// [`scan`](super::scan), or the first.
///
/// Call it on the main thread. It runs the plugin's code, which can crash. Scan in a helper
/// process to find out first.
///
/// # Errors
///
/// The bundle will not load, or it does not hold the plugin.
pub fn open(bundle: &Path, id: Option<&str>) -> Result<Halves, Error> {
    super::instance::prepare_thread();
    let load = |error: truce_rack_core::error::Error| Error::Load(error.to_string());
    // SAFETY: this loads code that the caller chose to trust.
    let module = unsafe { LoadedModule::open(bundle) }.map_err(load)?;
    let factory = module.factory().map_err(load)?;
    let class = find_class(&factory, id)?;
    let missing = |name: &str| Error::Load(format!("it does not create an {name}"));
    // SAFETY: the factory is live. This also holds for the calls below: each object was just
    // created, and VST3 asks for this order.
    let component =
        unsafe { create_instance::<IComponent>(&factory, &class) }.ok_or_else(|| missing("IComponent"))?;
    let host = ComWrapper::new(Host::new());
    let context = host.as_com_ref::<IHostApplication>().map_or(ptr::null_mut(), |host| host.as_ptr().cast());
    if unsafe { component.initialize(context) } != kResultOk {
        return Err(Error::Refused("initialize"));
    }
    let processor = component.cast::<IAudioProcessor>().ok_or_else(|| missing("IAudioProcessor"))?;

    let mut controller_class: TUID = [0; 16];
    let same = component.cast::<IEditController>();
    let (controller, is_separate) = match same {
        Some(controller) => (controller, false),
        None => {
            if unsafe { component.getControllerClassId(&raw mut controller_class) } != kResultTrue {
                return Err(missing("IEditController"));
            }
            let controller = unsafe { create_instance::<IEditController>(&factory, &controller_class) }
                .ok_or_else(|| missing("IEditController"))?;
            if unsafe { controller.initialize(context) } != kResultOk {
                return Err(Error::Refused("initialize its controller"));
            }
            (controller, true)
        }
    };
    if let Some(handler) = host.as_com_ref::<IComponentHandler>() {
        unsafe { controller.setComponentHandler(handler.as_ptr()) };
    }
    let points = component.cast::<IConnectionPoint>().zip(controller.cast::<IConnectionPoint>());
    let connection = points.filter(|_| is_separate);
    if let Some((component, controller)) = &connection {
        unsafe {
            component.connect(controller.as_ptr());
            controller.connect(component.as_ptr());
        }
    }

    let mut info = describe(&factory, &class);
    info.id = id.map_or_else(|| tuid_to_hex(&class), str::to_owned);
    info.inputs = buses(&component, &processor, INPUT);
    info.outputs = buses(&component, &processor, OUTPUT);
    info.takes_notes = unsafe { component.getBusCount(EVENT, INPUT) } > 0;
    info.sends_notes = unsafe { component.getBusCount(EVENT, OUTPUT) } > 0;
    info.has_editor = unsafe { create_editor_view(&controller) }.is_some();

    let loaded = Arc::new(Loaded {
        component,
        processor,
        controller,
        connection,
        is_separate,
        is_active: AtomicBool::new(false),
        host,
        _module: module,
    });
    let half = Half { loaded: Arc::clone(&loaded), info, view: None, _main_thread: std::marker::PhantomData };
    // The window starts with the values of the sound.
    if is_separate {
        if let Ok(state) = half.save() {
            half.show(&state);
        }
    }
    Ok((Box::new(half), Box::new(Audio::new(loaded))))
}

/// The class with an `id`, or the first plugin.
fn find_class(factory: &ComPtr<IPluginFactory>, id: Option<&str>) -> Result<TUID, Error> {
    // SAFETY: the factory is live.
    let count = unsafe { factory.countClasses() };
    let mut plugins = (0..count)
        .filter_map(|index| class_info(factory, index))
        .filter(|found| found.category == "Audio Module Class")
        .map(|found| found.cid);
    let Some(id) = id else {
        return plugins.next().ok_or_else(|| Error::Load("the bundle holds no plugin".into()));
    };
    let wanted = hex_to_tuid(id).ok_or_else(|| Error::Load(format!("{id:?} is no class id")))?;
    // A `moduleinfo.json` spells an id as Windows prints a GUID, where the first three numbers are
    // little-endian in memory.
    let mut printed = wanted;
    printed[..4].reverse();
    printed[4..6].reverse();
    printed[6..8].reverse();
    let is_wanted = |class: &TUID| *class == wanted || (cfg!(windows) && *class == printed);
    plugins.find(is_wanted).ok_or_else(|| Error::Load(format!("the bundle holds no plugin {id}")))
}

fn describe(factory: &ComPtr<IPluginFactory>, class: &TUID) -> Info {
    let mut info = Info::default();
    // SAFETY: the factory is live, and the struct is plain text that it fills.
    let count = unsafe { factory.countClasses() };
    if let Some(found) = (0..count).filter_map(|index| class_info(factory, index)).find(|found| found.cid == *class) {
        info.is_instrument = found.is_instrument();
        (info.name, info.vendor, info.version) = (found.name, found.vendor, found.version);
    }
    if info.vendor.is_empty() {
        // SAFETY: as above.
        let mut raw = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        if unsafe { factory.getFactoryInfo(&raw mut raw) } == kResultOk {
            info.vendor = char8_array_to_string(&raw.vendor);
        }
    }
    info
}

// -----------------------------------------------------------------------------
//  The main thread
// -----------------------------------------------------------------------------

struct Half {
    loaded: Arc<Loaded>,
    info: Info,
    view: Option<ComPtr<IPlugView>>,
    _main_thread: std::marker::PhantomData<*const ()>,
}

fn stream(bytes: &[u8]) -> Option<ComPtr<IBStream>> {
    ComWrapper::new(MemoryStream::new(bytes)).to_com_ptr()
}

/// What a plugin wrote, which is nothing if it has no state.
fn written(write: impl FnOnce(*mut IBStream) -> i32) -> Option<Vec<u8>> {
    let stream = ComWrapper::new(MemoryStream::new(&[]));
    let pointer = stream.to_com_ptr::<IBStream>()?;
    let result = write(pointer.as_ptr());
    (result == kResultOk || result == kNotImplemented).then(|| stream.bytes())
}

impl Half {
    /// Shows a state in the window.
    fn show(&self, state: &State) {
        // SAFETY: this is the main thread, and each stream lives until its call returns.
        unsafe {
            if let Some(stream) = stream(&state.processor) {
                self.loaded.controller.setComponentState(stream.as_ptr());
            }
            if !state.controller.is_empty() {
                if let Some(stream) = stream(&state.controller) {
                    self.loaded.controller.setState(stream.as_ptr());
                }
            }
        }
    }

    fn groups(&self) -> Vec<(i32, String)> {
        let Some(units) = self.loaded.controller.cast::<IUnitInfo>() else { return Vec::new() };
        // SAFETY: this is the main thread, and the struct is plain numbers and text.
        let count = unsafe { units.getUnitCount() };
        let name = |index| {
            let mut unit: UnitInfo = unsafe { std::mem::zeroed() };
            let is_known = unsafe { units.getUnitInfo(index, &raw mut unit) } == kResultOk;
            (is_known && unit.id != 0).then(|| (unit.id, string128_to_string(&unit.name)))
        };
        (0..count).filter_map(name).collect()
    }
}

impl Controller for Half {
    fn info(&self) -> &Info {
        &self.info
    }

    fn params(&self) -> Vec<ParamInfo> {
        let groups = self.groups();
        // SAFETY: this is the main thread, and the struct has room for the answer.
        let count = unsafe { self.loaded.controller.getParameterCount() };
        let param = |index| {
            let mut raw = empty_parameter_info();
            if unsafe { self.loaded.controller.getParameterInfo(index, &raw mut raw) } != kResultOk {
                return None;
            }
            let has = |flag| raw.flags & flag as i32 != 0;
            let group = groups.iter().find(|(id, _)| *id == raw.unitId);
            Some(ParamInfo {
                id: raw.id,
                name: string128_to_string(&raw.title),
                unit: string128_to_string(&raw.units),
                group: group.map(|(_, name)| name.clone()).unwrap_or_default(),
                default: raw.defaultNormalizedValue,
                steps: u32::try_from(raw.stepCount).unwrap_or(0),
                is_automatable: has(ParameterFlags_::kCanAutomate),
                is_bypass: has(ParameterFlags_::kIsBypass),
                is_hidden: has(ParameterFlags_::kIsHidden),
                is_read_only: has(ParameterFlags_::kIsReadOnly),
            })
        };
        (0..count).filter_map(param).collect()
    }

    fn value(&self, id: u32) -> f64 {
        // SAFETY: this is the main thread.
        unsafe { self.loaded.controller.getParamNormalized(id) }
    }

    fn set_value(&mut self, id: u32, value: f64) {
        let value = value.clamp(0.0, 1.0);
        // SAFETY: this is the main thread.
        unsafe { self.loaded.controller.setParamNormalized(id, value) };
        self.loaded.host.to_processor.set(id, value);
    }

    fn to_text(&self, id: u32, value: f64) -> Option<String> {
        let mut text: String128 = [0; 128];
        // SAFETY: this is the main thread, and `text` has the size that VST3 asks for.
        let result = unsafe { self.loaded.controller.getParamStringByValue(id, value, &raw mut text) };
        (result == kResultOk).then(|| string128_to_string(&text))
    }

    fn parse_text(&self, id: u32, text: &str) -> Option<f64> {
        let mut text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut value = 0.0;
        // SAFETY: this is the main thread, and `text` ends with a zero.
        let result = unsafe { self.loaded.controller.getParamValueByString(id, text.as_mut_ptr(), &raw mut value) };
        (result == kResultOk && (0.0..=1.0).contains(&value)).then_some(value)
    }

    fn save(&self) -> Result<State, Error> {
        // SAFETY: this is the main thread, and each stream lives until its call returns.
        let processor = written(|stream| unsafe { self.loaded.component.getState(stream) });
        let controller = if self.loaded.is_separate {
            written(|stream| unsafe { self.loaded.controller.getState(stream) })
        } else {
            None
        };
        Ok(State {
            processor: processor.ok_or(Error::Refused("save its state"))?,
            controller: controller.unwrap_or_default(),
        })
    }

    fn load(&mut self, state: &State) -> Result<(), Error> {
        if state.processor.is_empty() {
            return Ok(());
        }
        let stream = stream(&state.processor).ok_or(Error::Refused("load its state"))?;
        // SAFETY: this is the main thread, and the stream lives until the call returns.
        let result = unsafe { self.loaded.component.setState(stream.as_ptr()) };
        if result != kResultOk && result != kNotImplemented {
            return Err(Error::Refused("load its state"));
        }
        self.show(state);
        Ok(())
    }

    fn poll(&mut self) -> Changes {
        let host = &self.loaded.host;
        #[cfg(target_os = "linux")]
        host.run_loop.run();
        host.to_processor.pass_on();
        while let Some((id, value)) = host.to_controller.pop() {
            // SAFETY: this is the main thread.
            unsafe { self.loaded.controller.setParamNormalized(id, value) };
        }
        let restart = host.restart.swap(0, Ordering::AcqRel);
        let has = |flags: i32| restart & flags != 0;
        Changes {
            edits: std::mem::take(&mut *lock(&host.edits)),
            values: has(RestartFlags_::kParamValuesChanged as i32),
            params: has(RestartFlags_::kParamTitlesChanged as i32 | RestartFlags_::kReloadComponent as i32),
            restart: has(RestartFlags_::kLatencyChanged as i32
                | RestartFlags_::kIoChanged as i32
                | RestartFlags_::kReloadComponent as i32
                | RestartFlags_::kMidiCCAssignmentChanged as i32),
            is_dirty: host.is_dirty.swap(false, Ordering::AcqRel),
        }
    }

    fn open_editor(&mut self, parent: WindowHandle, scale: f64, resize: Resize) -> Result<(u32, u32), Error> {
        self.close_editor();
        // SAFETY: this is the main thread, and the caller's window is live. The frame lives as
        // long as the plugin.
        unsafe {
            let view = create_editor_view(&self.loaded.controller).ok_or(Error::Refused("make an editor"))?;
            let (kind, parent) = platform_type_for_handle(parent);
            if view.isPlatformTypeSupported(kind) != kResultOk {
                return Err(Error::Refused("open its editor in this kind of window"));
            }
            if let Some(frame) = self.loaded.host.as_com_ref::<IPlugFrame>() {
                view.setFrame(frame.as_ptr());
            }
            let scaling = view.cast::<IPlugViewContentScaleSupport>().filter(|_| !cfg!(target_vendor = "apple"));
            if let Some(scaling) = &scaling {
                scaling.setContentScaleFactor(scale as f32);
            }
            if view.attached(parent, kind) != kResultOk {
                view.setFrame(ptr::null_mut());
                return Err(Error::Refused("open its editor"));
            }
            let mut rect = ViewRect { left: 0, top: 0, right: 0, bottom: 0 };
            view.getSize(&raw mut rect);
            self.view = Some(view);
            self.loaded.host.resize.replace(Some(resize));
            extent(&rect).ok_or(Error::Refused("tell the size of its editor"))
        }
    }

    fn close_editor(&mut self) {
        self.loaded.host.resize.replace(None);
        if let Some(view) = self.view.take() {
            // SAFETY: this is the main thread, and the view is attached.
            unsafe {
                view.setFrame(ptr::null_mut());
                view.removed();
            }
        }
    }

    fn can_resize_editor(&self) -> bool {
        // SAFETY: this is the main thread.
        self.view.as_ref().is_some_and(|view| unsafe { view.canResize() } == kResultTrue)
    }

    fn resize_editor(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        let view = self.view.as_ref()?;
        let mut rect =
            ViewRect { left: 0, top: 0, right: i32::try_from(width).ok()?, bottom: i32::try_from(height).ok()? };
        // SAFETY: this is the main thread, and the plugin may correct the rectangle.
        unsafe {
            view.checkSizeConstraint(&raw mut rect);
            (view.onSize(&raw mut rect) == kResultOk).then(|| extent(&rect))?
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

fn buffers(bus: &mut Bus) -> AudioBusBuffers {
    let (pointers, count) = bus.pointers();
    AudioBusBuffers {
        numChannels: count as i32,
        silenceFlags: 0,
        __field0: AudioBusBuffers__type0 { channelBuffers32: pointers },
    }
}

/// The notes of one block. Long messages are kept in `bytes`, and their events hold the position
/// there until [`Events::link`] turns it into a pointer.
struct Events {
    list: RefCell<Vec<RawEvent>>,
    bytes: RefCell<Vec<u8>>,
}

impl Class for Events {
    type Interfaces = (IEventList,);
}

fn is_data(event: &RawEvent) -> bool {
    i32::from(event.r#type) == EventTypes_::kDataEvent as i32
}

impl Events {
    fn new() -> Self {
        Self { list: RefCell::new(Vec::with_capacity(EVENTS)), bytes: RefCell::new(Vec::with_capacity(SYSEX_BYTES)) }
    }

    fn shared() -> Shared<Self, IEventList> {
        let events = ComWrapper::new(Self::new());
        let pointer = events.to_com_ptr();
        Shared(events, pointer)
    }

    fn clear(&self) {
        self.list.borrow_mut().clear();
        self.bytes.borrow_mut().clear();
    }

    fn push(&self, event: RawEvent) -> bool {
        let mut list = self.list.borrow_mut();
        let has_room = list.len() < EVENTS;
        if has_room {
            list.push(event);
        }
        has_room
    }

    fn keep(&self, data: &[u8]) -> Option<DataEvent> {
        let mut bytes = self.bytes.borrow_mut();
        let start = bytes.len();
        if start + data.len() > SYSEX_BYTES {
            return None;
        }
        bytes.extend_from_slice(data);
        Some(DataEvent { size: data.len() as u32, r#type: 0, bytes: ptr::without_provenance(start) })
    }

    fn link(&self) {
        let start = self.bytes.borrow().as_ptr();
        for event in self.list.borrow_mut().iter_mut().filter(|event| is_data(event)) {
            // SAFETY: the event holds data, and its position is inside `bytes`.
            unsafe { event.__field0.data.bytes = start.add(event.__field0.data.bytes.addr()) };
        }
    }
}

impl IEventListTrait for Events {
    unsafe fn getEventCount(&self) -> i32 {
        size(self.list.borrow().len())
    }

    unsafe fn getEvent(&self, index: i32, event: *mut RawEvent) -> i32 {
        let list = self.list.borrow();
        let found = usize::try_from(index).ok().and_then(|index| list.get(index));
        // SAFETY: the plugin passes null or room for one event.
        match (found, unsafe { event.as_mut() }) {
            (Some(found), Some(event)) => {
                *event = *found;
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn addEvent(&self, event: *mut RawEvent) -> i32 {
        // SAFETY: the plugin passes null or a live event.
        let Some(mut event) = (unsafe { event.as_ref() }).copied() else { return kInvalidArgument };
        if is_data(&event) {
            // SAFETY: the event holds data, which is valid during this call.
            let data = unsafe { event.__field0.data };
            if data.bytes.is_null() {
                return kInvalidArgument;
            }
            // SAFETY: as above.
            let Some(kept) = self.keep(unsafe { std::slice::from_raw_parts(data.bytes, data.size as usize) }) else {
                return kResultFalse;
            };
            event.__field0.data = kept;
        }
        if self.push(event) { kResultOk } else { kResultFalse }
    }
}

/// The points of one parameter in a block.
struct Points {
    id: Cell<ParamID>,
    list: RefCell<Vec<(i32, ParamValue)>>,
}

impl Class for Points {
    type Interfaces = (IParamValueQueue,);
}

impl Points {
    fn add(&self, frame: i32, value: ParamValue) -> usize {
        let mut list = self.list.borrow_mut();
        let index = list.partition_point(|(other, _)| *other < frame);
        if list.get(index).is_some_and(|(other, _)| *other == frame) {
            list[index].1 = value;
        } else if list.len() < POINTS {
            list.insert(index, (frame, value));
        } else {
            // A full list keeps its newest point, so that the value ends where it should.
            list[POINTS - 1] = (frame, value);
        }
        index.min(POINTS - 1)
    }
}

impl IParamValueQueueTrait for Points {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id.get()
    }

    unsafe fn getPointCount(&self) -> i32 {
        size(self.list.borrow().len())
    }

    unsafe fn getPoint(&self, index: i32, frame: *mut i32, value: *mut ParamValue) -> i32 {
        let list = self.list.borrow();
        let found = usize::try_from(index).ok().and_then(|index| list.get(index));
        // SAFETY: the plugin passes null or room for one number each.
        match (found, unsafe { frame.as_mut() }, unsafe { value.as_mut() }) {
            (Some(found), Some(frame), Some(value)) => {
                (*frame, *value) = *found;
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn addPoint(&self, frame: i32, value: ParamValue, index: *mut i32) -> i32 {
        let added = self.add(frame, value);
        // SAFETY: the plugin passes null or room for one number.
        if let Some(index) = unsafe { index.as_mut() } {
            *index = size(added);
        }
        kResultOk
    }
}

/// The parameters that move in a block. Every list is made in advance.
struct Moves {
    lists: Vec<(ComWrapper<Points>, ComPtr<IParamValueQueue>)>,
    used: Cell<usize>,
}

impl Class for Moves {
    type Interfaces = (IParameterChanges,);
}

impl Moves {
    fn new(count: usize) -> Self {
        let points = |_| {
            let list = RefCell::new(Vec::with_capacity(POINTS));
            let points = ComWrapper::new(Points { id: Cell::new(NO_PARAM), list });
            let pointer = points.to_com_ptr::<IParamValueQueue>()?;
            Some((points, pointer))
        };
        Self { lists: (0..count).filter_map(points).collect(), used: Cell::new(0) }
    }

    fn shared(count: usize) -> Shared<Self, IParameterChanges> {
        let moves = ComWrapper::new(Self::new(count));
        let pointer = moves.to_com_ptr();
        Shared(moves, pointer)
    }

    fn clear(&self) {
        for (points, _) in &self.lists[..self.used.replace(0)] {
            points.list.borrow_mut().clear();
        }
    }

    /// The list of a parameter, which is a new one if it has none.
    fn list(&self, id: ParamID) -> Option<usize> {
        let used = self.used.get();
        if let Some(index) = self.lists[..used].iter().position(|(points, _)| points.id.get() == id) {
            return Some(index);
        }
        let (points, _) = self.lists.get(used)?;
        points.id.set(id);
        self.used.set(used + 1);
        Some(used)
    }

    fn add(&self, id: ParamID, frame: usize, value: ParamValue) -> bool {
        let list = self.list(id);
        if let Some(index) = list {
            self.lists[index].0.add(size(frame), value.clamp(0.0, 1.0));
        }
        list.is_some()
    }

    fn has_room(&self) -> bool {
        self.used.get() < self.lists.len()
    }

    fn last_values(&self) -> impl Iterator<Item = Change> + '_ {
        self.lists[..self.used.get()].iter().filter_map(|(points, _)| {
            let list = points.list.borrow();
            list.last().map(|(_, value)| (points.id.get(), *value))
        })
    }
}

impl IParameterChangesTrait for Moves {
    unsafe fn getParameterCount(&self) -> i32 {
        size(self.used.get())
    }

    unsafe fn getParameterData(&self, index: i32) -> *mut IParamValueQueue {
        let list = usize::try_from(index).ok().and_then(|index| self.lists[..self.used.get()].get(index));
        list.map_or(ptr::null_mut(), |(_, pointer)| pointer.as_ptr())
    }

    unsafe fn addParameterData(&self, id: *const ParamID, index: *mut i32) -> *mut IParamValueQueue {
        // SAFETY: the plugin passes null or live numbers.
        let list = (unsafe { id.as_ref() }).and_then(|id| self.list(*id));
        let Some(list) = list else { return ptr::null_mut() };
        // SAFETY: as above.
        if let Some(index) = unsafe { index.as_mut() } {
            *index = size(list);
        }
        self.lists[list].1.as_ptr()
    }
}

/// An object and the interface of it that plugins get.
struct Shared<C: Class, I: vst3::Interface>(ComWrapper<C>, Option<ComPtr<I>>);

impl<C: Class, I: vst3::Interface> Shared<C, I> {
    fn pointer(&self) -> *mut I {
        self.1.as_ref().map_or(ptr::null_mut(), ComPtr::as_ptr)
    }
}

struct Audio {
    loaded: Arc<Loaded>,
    inputs: Vec<Bus>,
    outputs: Vec<Bus>,
    input_buffers: Vec<AudioBusBuffers>,
    output_buffers: Vec<AudioBusBuffers>,
    events_in: Shared<Events, IEventList>,
    events_out: Shared<Events, IEventList>,
    moves_in: Shared<Moves, IParameterChanges>,
    moves_out: Shared<Moves, IParameterChanges>,
    /// The parameters that follow MIDI controllers, for each channel.
    controllers: Vec<[ParamID; CONTROLLERS]>,
    /// The parameter that picks a program, and its last step.
    program: Option<(ParamID, u32)>,
    sample_rate: f64,
    max_frames: usize,
    is_offline: bool,
    /// Counts on when the host does not say where it is.
    clock: i64,
    latency: u32,
}

// SAFETY: the objects in here are made while no plugin code runs, and are used by one thread at a
// time from then on: the one that calls `process`. The pointers lead into the vectors beside them.
unsafe impl Send for Audio {}

impl Audio {
    fn new(loaded: Arc<Loaded>) -> Self {
        Self {
            loaded,
            inputs: Vec::new(),
            outputs: Vec::new(),
            input_buffers: Vec::new(),
            output_buffers: Vec::new(),
            events_in: Events::shared(),
            events_out: Events::shared(),
            moves_in: Moves::shared(0),
            moves_out: Moves::shared(0),
            controllers: Vec::new(),
            program: None,
            sample_rate: 0.0,
            max_frames: 0,
            is_offline: false,
            clock: 0,
            latency: 0,
        }
    }

    fn read_controllers(&mut self) {
        self.controllers = vec![[NO_PARAM; CONTROLLERS]; CHANNELS];
        if let Some(mapping) = self.loaded.controller.cast::<IMidiMapping>() {
            for (channel, params) in self.controllers.iter_mut().enumerate() {
                for (number, param) in params.iter_mut().enumerate() {
                    let mut id = 0;
                    // SAFETY: activation runs on the main thread, and there is room for one id.
                    let result = unsafe {
                        mapping.getMidiControllerAssignment(0, channel as i16, number as i16, &raw mut id)
                    };
                    if result == kResultTrue {
                        *param = id;
                    }
                }
            }
        }
    }

    /// Returns the number of parameters.
    fn read_program(&mut self) -> usize {
        // SAFETY: activation runs on the main thread.
        let count = unsafe { self.loaded.controller.getParameterCount() }.max(0);
        self.program = (0..count).find_map(|index| {
            let mut info = empty_parameter_info();
            // SAFETY: as above, and there is room for the answer.
            let is_known = unsafe { self.loaded.controller.getParameterInfo(index, &raw mut info) } == kResultOk;
            let is_program = is_known && info.flags & ParameterFlags_::kIsProgramChange as i32 != 0;
            is_program.then(|| (info.id, u32::try_from(info.stepCount).unwrap_or(0)))
        });
        count as usize
    }

    fn arrange(&self, setup: &Setup) {
        let component = &self.loaded.component;
        // SAFETY: activation runs on the main thread while the plugin is off, and the pointers
        // lead to one entry for each bus.
        unsafe {
            let count = |direction| component.getBusCount(AUDIO, direction).max(0) as usize;
            let (inputs, outputs) = (count(INPUT), count(OUTPUT));
            let current = |direction| buses(component, &self.loaded.processor, direction);
            let mut wanted_in: Vec<SpeakerArrangement> = current(INPUT).iter().map(|bus| bus.0).collect();
            let mut wanted_out: Vec<SpeakerArrangement> = current(OUTPUT).iter().map(|bus| bus.0).collect();
            for (slot, speakers) in wanted_in.iter_mut().zip([setup.input, setup.sidechain]) {
                if speakers != Speakers::NONE {
                    *slot = speakers.0;
                }
            }
            if let Some(slot) = wanted_out.first_mut().filter(|_| setup.output != Speakers::NONE) {
                *slot = setup.output.0;
            }
            self.loaded.processor.setBusArrangements(
                wanted_in.as_mut_ptr(),
                size(inputs),
                wanted_out.as_mut_ptr(),
                size(outputs),
            );
            for index in 0..inputs {
                let is_on = match index {
                    0 => setup.input != Speakers::NONE,
                    1 => setup.sidechain != Speakers::NONE,
                    _ => false,
                };
                component.activateBus(AUDIO, INPUT, size(index), is_on.into());
            }
            for index in 0..outputs {
                component.activateBus(AUDIO, OUTPUT, size(index), 1);
            }
            for direction in [INPUT, OUTPUT] {
                for index in 0..component.getBusCount(EVENT, direction) {
                    component.activateBus(EVENT, direction, index, 1);
                }
            }
        }
    }

    fn controller(&self, channel: u8, number: usize) -> Option<ParamID> {
        let param = *self.controllers.get(usize::from(channel))?.get(number)?;
        (param != NO_PARAM).then_some(param)
    }

    fn move_controller(&mut self, frame: usize, channel: u8, number: usize, value: f64) -> bool {
        let param = self.controller(channel, number);
        param.is_some_and(|param| self.set_value(frame, param, value))
    }

    fn context(&mut self, frames: usize, transport: &Transport) -> ProcessContext {
        // SAFETY: the struct is plain numbers, and zero means that nothing is known.
        let mut context: ProcessContext = unsafe { std::mem::zeroed() };
        context.sampleRate = self.sample_rate;
        let position = transport.frames.unwrap_or(self.clock);
        if transport.is_playing || transport.frames.is_some() {
            self.clock = position + frames as i64 * i64::from(transport.is_playing);
        }
        context.projectTimeSamples = position;
        let mut state = 0;
        let mut know = |flag, is_known: bool| state |= if is_known { flag as u32 } else { 0 };
        know(StatesAndFlags_::kPlaying, transport.is_playing);
        know(StatesAndFlags_::kRecording, transport.is_recording);
        know(StatesAndFlags_::kTempoValid, transport.tempo.is_some());
        context.tempo = transport.tempo.unwrap_or(120.0);
        know(StatesAndFlags_::kTimeSigValid, transport.time_signature.is_some());
        let (top, bottom) = transport.time_signature.unwrap_or((4, 4));
        (context.timeSigNumerator, context.timeSigDenominator) = (top.into(), bottom.into());
        know(StatesAndFlags_::kProjectTimeMusicValid, transport.beats.is_some());
        context.projectTimeMusic = transport.beats.unwrap_or(0.0);
        know(StatesAndFlags_::kBarPositionValid, transport.bar_start.is_some());
        context.barPositionMusic = transport.bar_start.unwrap_or(0.0);
        know(StatesAndFlags_::kCycleValid, transport.loop_beats.is_some());
        know(StatesAndFlags_::kCycleActive, transport.loop_beats.is_some());
        (context.cycleStartMusic, context.cycleEndMusic) = transport.loop_beats.unwrap_or((0.0, 0.0));
        context.state = state;
        context
    }
}

impl Processor for Audio {
    fn activate(&mut self, setup: &Setup) -> Result<(Speakers, Speakers), Error> {
        self.deactivate();
        let max_frames = setup.max_frames.max(1);
        self.arrange(setup);
        let mode = if setup.is_offline { ProcessModes_::kOffline } else { ProcessModes_::kRealtime };
        let mut raw = ProcessSetup {
            processMode: mode as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            maxSamplesPerBlock: size(max_frames),
            sampleRate: setup.sample_rate,
        };
        // SAFETY: this runs on the main thread while the plugin is off, in the order of VST3.
        unsafe {
            if self.loaded.processor.setupProcessing(&raw mut raw) != kResultOk {
                return Err(Error::Refused("take this sample rate and block size"));
            }
            if self.loaded.component.setActive(1) != kResultOk {
                return Err(Error::Refused("start"));
            }
            self.latency = self.loaded.processor.getLatencySamples();
            // Many plugins do not implement this one, so its answer says nothing.
            self.loaded.processor.setProcessing(1);
        }
        self.loaded.is_active.store(true, Ordering::Release);
        let params = self.read_program();
        self.read_controllers();
        let lists = (params + LEAST_QUEUES).min(MOST_QUEUES);
        self.moves_in = Moves::shared(lists);
        self.moves_out = Moves::shared(lists);
        let inputs = buses(&self.loaded.component, &self.loaded.processor, INPUT);
        let outputs = buses(&self.loaded.component, &self.loaded.processor, OUTPUT);
        let make = |buses: &[Speakers]| buses.iter().map(|bus| Bus::new(&Vec::from_iter(0..bus.channels()), max_frames)).collect();
        (self.inputs, self.outputs) = (make(&inputs), make(&outputs));
        self.input_buffers = Vec::with_capacity(inputs.len());
        self.output_buffers = Vec::with_capacity(outputs.len());
        self.events_in.0.clear();
        self.events_out.0.clear();
        (self.sample_rate, self.max_frames, self.is_offline) = (setup.sample_rate, max_frames, setup.is_offline);
        self.clock = 0;
        // All of this was just read, so a plugin that announces it as it starts needs no restart.
        let is_read = RestartFlags_::kLatencyChanged as i32
            | RestartFlags_::kIoChanged as i32
            | RestartFlags_::kMidiCCAssignmentChanged as i32;
        self.loaded.host.restart.fetch_and(!is_read, Ordering::AcqRel);
        let first = |buses: &[Speakers]| buses.first().copied().unwrap_or_default();
        Ok((first(&inputs), first(&outputs)))
    }

    fn deactivate(&mut self) {
        if self.loaded.is_active.swap(false, Ordering::AcqRel) {
            // SAFETY: this runs on the main thread, and no block is being processed.
            unsafe {
                self.loaded.processor.setProcessing(0);
                self.loaded.component.setActive(0);
            }
        }
        self.max_frames = 0;
    }

    fn reset(&mut self) {
        self.events_in.0.clear();
        self.moves_in.0.clear();
        if self.max_frames > 0 {
            // SAFETY: the plugin is active, and this pair of calls is how VST3 resets.
            unsafe {
                self.loaded.processor.setProcessing(0);
                self.loaded.processor.setProcessing(1);
            }
        }
    }

    fn latency(&self) -> u32 {
        self.latency
    }

    fn tail(&self) -> u32 {
        // SAFETY: the plugin is live.
        unsafe { self.loaded.processor.getTailSamples() }
    }

    fn input(&mut self, bus: usize, channel: usize) -> Option<&mut [f32]> {
        self.inputs.get_mut(bus)?.channel_mut(channel)
    }

    fn output(&self, bus: usize, channel: usize) -> Option<&[f32]> {
        self.outputs.get(bus)?.channel(channel)
    }

    fn send(&mut self, frame: usize, event: Event<'_>) -> bool {
        let (kind, body) = match event {
            Event::NoteOn { channel, key, velocity, id } => {
                let (channel, pitch) = (channel.into(), key.into());
                let note = NoteOnEvent { channel, pitch, tuning: 0.0, velocity, length: 0, noteId: id };
                (EventTypes_::kNoteOnEvent, Event__type0 { noteOn: note })
            }
            Event::NoteOff { channel, key, velocity, id } => {
                let (channel, pitch) = (channel.into(), key.into());
                let note = NoteOffEvent { channel, pitch, velocity, noteId: id, tuning: 0.0 };
                (EventTypes_::kNoteOffEvent, Event__type0 { noteOff: note })
            }
            Event::KeyPressure { channel, key, pressure, id } => {
                let (channel, pitch) = (channel.into(), key.into());
                let note = PolyPressureEvent { channel, pitch, pressure, noteId: id };
                (EventTypes_::kPolyPressureEvent, Event__type0 { polyPressure: note })
            }
            Event::NoteTuning { id, semitones } => {
                let value = (0.5 + semitones / (2.0 * TUNING_RANGE)).clamp(0.0, 1.0);
                let kind = NoteExpressionTypeIDs_::kTuningTypeID as u32;
                return self.send(frame, Event::NoteExpression { id, kind, value });
            }
            Event::NoteExpression { id, kind, value } => {
                let note = NoteExpressionValueEvent { typeId: kind, noteId: id, value };
                (EventTypes_::kNoteExpressionValueEvent, Event__type0 { noteExpressionValue: note })
            }
            Event::ChannelPressure { channel, pressure } => {
                return self.move_controller(frame, channel, ControllerNumbers_::kAfterTouch as usize, pressure);
            }
            Event::PitchBend { channel, value } => {
                return self.move_controller(frame, channel, ControllerNumbers_::kPitchBend as usize, value);
            }
            Event::Controller { channel, number, value } => {
                return self.move_controller(frame, channel, usize::from(number), value);
            }
            Event::Program { number, .. } => {
                return self.program.is_some_and(|(param, steps)| {
                    let value = f64::from(number) / f64::from(steps.max(1));
                    self.set_value(frame, param, value)
                });
            }
            Event::Sysex(bytes) => match self.events_in.0.keep(bytes) {
                Some(data) => (EventTypes_::kDataEvent, Event__type0 { data }),
                None => return false,
            },
        };
        self.events_in.0.push(RawEvent {
            busIndex: 0,
            sampleOffset: size(frame),
            ppqPosition: 0.0,
            flags: 0,
            r#type: kind as u16,
            __field0: body,
        })
    }

    fn set_value(&mut self, frame: usize, id: u32, value: f64) -> bool {
        // The window is late by one poll when its queue is full, which later values correct.
        self.loaded.host.to_controller.push((id, value));
        self.moves_in.0.add(id, frame, value)
    }

    fn process(&mut self, frames: usize, transport: &Transport) -> Result<(), Error> {
        if frames > self.max_frames {
            return Err(Error::NotReady);
        }
        while self.moves_in.0.has_room() {
            let Some((id, value)) = self.loaded.host.to_processor.pop() else { break };
            self.moves_in.0.add(id, 0, value);
        }
        self.events_in.0.link();
        self.events_out.0.clear();
        self.moves_out.0.clear();
        for bus in &mut self.outputs {
            bus.silence();
        }
        self.input_buffers.clear();
        self.input_buffers.extend(self.inputs.iter_mut().map(buffers));
        self.output_buffers.clear();
        self.output_buffers.extend(self.outputs.iter_mut().map(buffers));
        let mut context = self.context(frames, transport);
        let mode = if self.is_offline { ProcessModes_::kOffline } else { ProcessModes_::kRealtime };
        let list = |buffers: &mut Vec<AudioBusBuffers>| {
            if buffers.is_empty() { ptr::null_mut() } else { buffers.as_mut_ptr() }
        };
        let mut data = ProcessData {
            processMode: mode as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            numSamples: size(frames),
            numInputs: size(self.input_buffers.len()),
            numOutputs: size(self.output_buffers.len()),
            inputs: list(&mut self.input_buffers),
            outputs: list(&mut self.output_buffers),
            inputParameterChanges: self.moves_in.pointer(),
            outputParameterChanges: self.moves_out.pointer(),
            inputEvents: self.events_in.pointer(),
            outputEvents: self.events_out.pointer(),
            processContext: &raw mut context,
        };
        // SAFETY: the plugin is active, and everything in `data` lives until this returns.
        let result = unsafe { self.loaded.processor.process(&raw mut data) };
        self.events_in.0.clear();
        self.moves_in.0.clear();
        for change in self.moves_out.0.last_values() {
            self.loaded.host.to_controller.push(change);
        }
        if result == kResultOk || result == kNotImplemented {
            Ok(())
        } else {
            Err(Error::Refused("process this block"))
        }
    }

    fn receive(&self, receive: &mut dyn FnMut(usize, Event<'_>)) {
        let bytes = self.events_out.0.bytes.borrow();
        for raw in self.events_out.0.list.borrow().iter() {
            let frame = usize::try_from(raw.sampleOffset).unwrap_or(0);
            if let Some(event) = read(raw, &bytes) {
                receive(frame, event);
            }
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        self.deactivate();
    }
}

fn read<'a>(raw: &RawEvent, bytes: &'a [u8]) -> Option<Event<'a>> {
    let channel = |channel: i16| u8::try_from(channel).ok().filter(|channel| *channel < 16);
    let key = |pitch: i16| u8::try_from(pitch).ok().filter(|key| *key < 128);
    let kind = i32::from(raw.r#type);
    // SAFETY: the type says which field of the union is in use.
    unsafe {
        Some(match kind {
            _ if kind == EventTypes_::kNoteOnEvent as i32 => {
                let note = raw.__field0.noteOn;
                let (channel, key) = (channel(note.channel)?, key(note.pitch)?);
                Event::NoteOn { channel, key, velocity: note.velocity, id: note.noteId }
            }
            _ if kind == EventTypes_::kNoteOffEvent as i32 => {
                let note = raw.__field0.noteOff;
                let (channel, key) = (channel(note.channel)?, key(note.pitch)?);
                Event::NoteOff { channel, key, velocity: note.velocity, id: note.noteId }
            }
            _ if kind == EventTypes_::kPolyPressureEvent as i32 => {
                let note = raw.__field0.polyPressure;
                let (channel, key) = (channel(note.channel)?, key(note.pitch)?);
                Event::KeyPressure { channel, key, pressure: note.pressure, id: note.noteId }
            }
            _ if kind == EventTypes_::kNoteExpressionValueEvent as i32 => {
                let note = raw.__field0.noteExpressionValue;
                Event::NoteExpression { id: note.noteId, kind: note.typeId, value: note.value }
            }
            _ if is_data(raw) => {
                let data = raw.__field0.data;
                let start = data.bytes.addr();
                Event::Sysex(bytes.get(start..start + data.size as usize)?)
            }
            _ if kind == EventTypes_::kLegacyMIDICCOutEvent as i32 => {
                let raw = raw.__field0.midiCCOut;
                let channel = channel(raw.channel.into())?;
                let (low, high) = (raw.value & 0x7F, raw.value2 & 0x7F);
                match i32::from(raw.controlNumber) {
                    number if number < 128 => {
                        Event::Controller { channel, number: raw.controlNumber, value: f64::from(low) / 127.0 }
                    }
                    number if number == ControllerNumbers_::kAfterTouch as i32 => {
                        Event::ChannelPressure { channel, pressure: f64::from(low) / 127.0 }
                    }
                    number if number == ControllerNumbers_::kPitchBend as i32 => {
                        let bend = i32::from(high) << 7 | i32::from(low);
                        let value = f64::from(bend) / 16384.0;
                        Event::PitchBend { channel, value }
                    }
                    number if number == ControllerNumbers_::kCtrlProgramChange as i32 => {
                        Event::Program { channel, number: low as u8 }
                    }
                    _ => return None,
                }
            }
            _ => return None,
        })
    }
}
