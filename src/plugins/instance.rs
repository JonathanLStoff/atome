//! Hosted plugins with everything a DAW needs: any speaker layout, sidechains, notes, automation at
//! exact frames, the transport, and the plugin's edits.
//!
//! [`Plugin`](super::Plugin) runs an effect inside one of atome's chains. This module is for hosts
//! that drive a plugin themselves. A plugin opens in two halves:
//!
//! - [`Controller`] belongs to the main thread: parameters, saved state and the editor window.
//! - [`Processor`] can move to the audio thread. Between [`activate`](Processor::activate) and
//!   [`deactivate`](Processor::deactivate) it does not allocate or lock.
//!
//! ```no_run
//! use atome::plugins::instance::{open_vst3, Event, Setup, Speakers, Transport};
//!
//! let bundle = "/Library/Audio/Plug-Ins/VST3/Some Synth.vst3".as_ref();
//! let (mut controller, mut processor) = open_vst3(bundle, None)?;
//! processor.activate(&Setup::new(48_000.0, 512, Speakers::NONE, Speakers::STEREO))?;
//! processor.send(0, Event::NoteOn { channel: 0, key: 60, velocity: 0.8, id: 1 });
//! processor.process(512, &Transport::default())?;
//! let left = processor.output(0, 0).unwrap();
//! println!("{} frames from {}", left.len(), controller.info().name);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::sync::{Mutex, MutexGuard, PoisonError};

use atomic_queue::Queue;

use super::WindowHandle;

#[cfg(feature = "clap")]
pub use super::clap_instance::{folders as clap_folders, list as list_clap, open as open_clap};
#[cfg(feature = "lv2")]
pub use super::lv2_files::{folders as lv2_folders, list as list_lv2};
#[cfg(feature = "lv2")]
pub use super::lv2_instance::open as open_lv2;
#[cfg(feature = "vst3")]
pub use super::vst3_host::default_vst3_paths as vst3_folders;
#[cfg(feature = "vst3")]
pub use super::vst3_instance::{list as list_vst3, open as open_vst3};

/// Why a plugin does not work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The file is no plugin, or the plugin refused to start.
    Load(String),
    /// The plugin refused a call.
    Refused(&'static str),
    /// Processing without [`Processor::activate`], or more frames than it was activated for.
    NotReady,
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Load(reason) => write!(formatter, "the plugin did not load: {reason}"),
            Self::Refused(call) => write!(formatter, "the plugin refused to {call}"),
            Self::NotReady => formatter.write_str("the plugin is not ready for this block"),
        }
    }
}

impl std::error::Error for Error {}

/// The speakers of one bus, one bit for each. The bits are those of VST3's `SpeakerArrangement`,
/// and the channels of a bus are in the order of the bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Speakers(pub u64);

impl Speakers {
    pub const NONE: Self = Self(0);
    pub const MONO: Self = Self(1 << 19);
    pub const STEREO: Self = Self(0b11);

    pub fn channels(self) -> usize {
        self.0.count_ones() as usize
    }
}

/// One plugin in a file, as the file describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    /// What opens the plugin.
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub is_instrument: bool,
    /// The words it is sorted by, such as `Fx` and `Reverb` in VST3 or `reverb` in CLAP.
    pub kinds: Vec<String>,
}

/// What a plugin is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub name: String,
    pub vendor: String,
    pub version: String,
    /// What finds the plugin again in its file.
    pub id: String,
    /// The buses it has before activation. The first is the main one.
    pub inputs: Vec<Speakers>,
    pub outputs: Vec<Speakers>,
    pub takes_notes: bool,
    pub sends_notes: bool,
    pub is_instrument: bool,
    pub has_editor: bool,
}

/// One parameter. Values run from 0 to 1.
#[derive(Clone, Debug, PartialEq)]
pub struct ParamInfo {
    pub id: u32,
    pub name: String,
    pub unit: String,
    /// The name of the group it belongs to, or empty.
    pub group: String,
    pub default: f64,
    /// The number of steps between its values, or 0 for a continuous one.
    pub steps: u32,
    pub is_automatable: bool,
    pub is_bypass: bool,
    pub is_hidden: bool,
    /// A display that the plugin moves itself.
    pub is_read_only: bool,
}

/// What a processor must be ready for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Setup {
    pub sample_rate: f64,
    pub max_frames: usize,
    pub input: Speakers,
    pub output: Speakers,
    /// The second input bus, or [`Speakers::NONE`] to leave it off.
    pub sidechain: Speakers,
    /// Rendering to a file, not to a listener.
    pub is_offline: bool,
}

impl Setup {
    pub fn new(sample_rate: f64, max_frames: usize, input: Speakers, output: Speakers) -> Self {
        Self { sample_rate, max_frames, input, output, sidechain: Speakers::NONE, is_offline: false }
    }
}

/// The position of the host. A field is `None` when it is not known.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Transport {
    pub is_playing: bool,
    pub is_recording: bool,
    pub tempo: Option<f64>,
    pub time_signature: Option<(u16, u16)>,
    /// The position in quarter notes.
    pub beats: Option<f64>,
    /// The position in frames.
    pub frames: Option<i64>,
    /// The start of the current bar in quarter notes.
    pub bar_start: Option<f64>,
    /// The loop start and end in quarter notes.
    pub loop_beats: Option<(f64, f64)>,
}

/// Something that sounds at one frame. Levels run from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event<'a> {
    /// `id` tells this note from others with the same key, or is -1.
    NoteOn { channel: u8, key: u8, velocity: f32, id: i32 },
    NoteOff { channel: u8, key: u8, velocity: f32, id: i32 },
    KeyPressure { channel: u8, key: u8, pressure: f32, id: i32 },
    /// Moves one sounding note by this many semitones.
    NoteTuning { id: i32, semitones: f64 },
    /// One of the other per-note controls of VST3, by its type number.
    NoteExpression { id: i32, kind: u32, value: f64 },
    ChannelPressure { channel: u8, pressure: f64 },
    /// 0.5 is the centre.
    PitchBend { channel: u8, value: f64 },
    Controller { channel: u8, number: u8, value: f64 },
    Program { channel: u8, number: u8 },
    /// A system exclusive message from `F0` to `F7`.
    Sysex(&'a [u8]),
}

/// An edit in the plugin's own window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edit {
    Begin(u32),
    Change(u32, f64),
    End(u32),
}

/// What changed in a plugin since the last [`Controller::poll`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    pub edits: Vec<Edit>,
    /// Read all values again.
    pub values: bool,
    /// Read [`Controller::params`] again.
    pub params: bool,
    /// Deactivate and activate the processor: its latency, buses or settings changed.
    pub restart: bool,
    /// Something changed that belongs into the saved project.
    pub is_dirty: bool,
}

/// The saved state of a plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub processor: Vec<u8>,
    /// The settings of the window. Empty when the plugin saves none.
    pub controller: Vec<u8>,
}

/// Asks the host for a new size of the editor's parent window. Returns whether it changed.
pub type Resize = Box<dyn FnMut(u32, u32) -> bool>;

/// An opened plugin.
pub type Halves = (Box<dyn Controller>, Box<dyn Processor>);

/// The main thread's half of a plugin.
pub trait Controller {
    fn info(&self) -> &Info;
    fn params(&self) -> Vec<ParamInfo>;
    fn value(&self, id: u32) -> f64;

    /// Sets a value in the window and, from the next block, in the sound.
    fn set_value(&mut self, id: u32, value: f64);
    fn to_text(&self, id: u32, value: f64) -> Option<String>;
    fn parse_text(&self, id: u32, text: &str) -> Option<f64>;

    fn save(&self) -> Result<State, Error>;

    /// # Errors
    ///
    /// The plugin refused the state.
    fn load(&mut self, state: &State) -> Result<(), Error>;

    /// Passes on what happened between the halves. Call it often, such as 30 times a second: on
    /// Linux it also keeps the editor alive.
    fn poll(&mut self) -> Changes;

    /// Opens the editor inside a window of the host and returns its size.
    ///
    /// # Errors
    ///
    /// The plugin has no editor, or it does not work with this kind of window.
    fn open_editor(&mut self, parent: WindowHandle, scale: f64, resize: Resize) -> Result<(u32, u32), Error>;
    fn close_editor(&mut self);
    fn can_resize_editor(&self) -> bool;

    /// Follows a new size of the parent window and returns the size the editor took.
    fn resize_editor(&mut self, width: u32, height: u32) -> Option<(u32, u32)>;
}

/// The audio thread's half of a plugin.
///
/// Call [`activate`](Self::activate) and [`deactivate`](Self::deactivate) on the main thread, and
/// drop it there too.
pub trait Processor: Send {
    /// Returns the speakers that the plugin chose for its main input and main output. They can
    /// differ from what was asked.
    ///
    /// # Errors
    ///
    /// The plugin refused to start.
    fn activate(&mut self, setup: &Setup) -> Result<(Speakers, Speakers), Error>;
    fn deactivate(&mut self);

    /// Forgets all sound and notes, and the events for the next block. This belongs to the audio
    /// thread.
    fn reset(&mut self);

    /// The delay in frames. Read it after activation.
    fn latency(&self) -> u32;

    /// How many frames sound continues after its input ends, where `u32::MAX` means without end.
    fn tail(&self) -> u32;

    /// One channel of an input bus, to fill before [`process`](Self::process).
    fn input(&mut self, bus: usize, channel: usize) -> Option<&mut [f32]>;
    /// One channel of an output bus, to read after [`process`](Self::process).
    fn output(&self, bus: usize, channel: usize) -> Option<&[f32]>;

    /// Adds an event to the next block. Send them in the order of their frames. Returns `false`
    /// if the plugin cannot take it.
    fn send(&mut self, frame: usize, event: Event<'_>) -> bool;

    /// Moves a parameter at a frame of the next block. A VST3 plugin moves the value in a straight
    /// line between two points, and the others jump. Returns `false` if there are too many.
    fn set_value(&mut self, frame: usize, id: u32, value: f64) -> bool;

    /// Runs one block.
    ///
    /// # Errors
    ///
    /// The processor is not active, the block is too long, or the plugin failed.
    fn process(&mut self, frames: usize, transport: &Transport) -> Result<(), Error>;

    /// Calls `receive` with each event that the plugin sent in the last block.
    fn receive(&self, receive: &mut dyn FnMut(usize, Event<'_>));
}

/// Readies this thread for plugins: on Windows many of them load pictures and fonts through COM,
/// and crash if the host has not started it.
pub(super) fn prepare_thread() {
    #[cfg(windows)]
    {
        #[link(name = "ole32")]
        extern "system" {
            fn OleInitialize(reserved: *mut std::ffi::c_void) -> i32;
        }
        // SAFETY: the argument must be null. A thread that has COM already is left as it is.
        unsafe { OleInitialize(std::ptr::null_mut()) };
    }
}

/// Values on their way from the main thread to the audio thread.
#[cfg_attr(not(any(feature = "clap", feature = "vst3")), allow(dead_code))]
pub(super) struct Edits {
    queue: Queue<(u32, f64)>,
    /// Those that did not fit yet.
    waiting: Mutex<Vec<(u32, f64)>>,
}

#[cfg_attr(not(any(feature = "clap", feature = "vst3")), allow(dead_code))]
impl Edits {
    pub(super) fn new(size: usize) -> Self {
        Self { queue: atomic_queue::bounded(size), waiting: Mutex::default() }
    }

    fn waiting(&self) -> MutexGuard<'_, Vec<(u32, f64)>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns `false` if this replaced a value that was still waiting.
    pub(super) fn set(&self, id: u32, value: f64) -> bool {
        let mut waiting = self.waiting();
        let old = waiting.iter_mut().find(|(other, _)| *other == id);
        let is_new = old.is_none();
        match old {
            Some(change) => change.1 = value,
            None => waiting.push((id, value)),
        }
        drop(waiting);
        self.pass_on();
        is_new
    }

    pub(super) fn pass_on(&self) {
        let mut waiting = self.waiting();
        let mut sent = 0;
        while sent < waiting.len() && self.queue.push(waiting[sent]) {
            sent += 1;
        }
        waiting.drain(..sent);
    }

    /// Takes the next value. This does not lock.
    pub(super) fn pop(&self) -> Option<(u32, f64)> {
        self.queue.pop()
    }
}

/// The channels of one bus, one after the other, and the pointers that a plugin reads.
#[cfg_attr(not(any(feature = "clap", feature = "vst3")), allow(dead_code))]
pub(super) struct Bus {
    samples: Vec<f32>,
    pointers: Vec<*mut f32>,
    /// Which of the channels each pointer leads to.
    order: Vec<usize>,
    stride: usize,
}

#[cfg_attr(not(any(feature = "clap", feature = "vst3")), allow(dead_code))]
impl Bus {
    pub(super) fn new(order: &[usize], frames: usize) -> Self {
        let pointers = vec![std::ptr::null_mut(); order.len()];
        Self { samples: vec![0.0; order.len() * frames], pointers, order: order.to_vec(), stride: frames }
    }

    pub(super) fn channel(&self, channel: usize) -> Option<&[f32]> {
        let start = channel * self.stride;
        (channel < self.order.len()).then(|| &self.samples[start..start + self.stride])
    }

    pub(super) fn channel_mut(&mut self, channel: usize) -> Option<&mut [f32]> {
        let start = channel * self.stride;
        (channel < self.order.len()).then(|| &mut self.samples[start..start + self.stride])
    }

    pub(super) fn silence(&mut self) {
        self.samples.fill(0.0);
    }

    /// The pointers for one block and their number. They are taken again for each block, because
    /// the slices above end the last ones.
    pub(super) fn pointers(&mut self) -> (*mut *mut f32, u32) {
        let start = self.samples.as_mut_ptr();
        for (pointer, channel) in self.pointers.iter_mut().zip(&self.order) {
            // SAFETY: every channel is inside `samples`.
            *pointer = unsafe { start.add(channel * self.stride) };
        }
        (self.pointers.as_mut_ptr(), self.pointers.len() as u32)
    }
}

/// Returns those of the files that are ready, with their events, as in `poll` of POSIX.
#[cfg(unix)]
pub(super) fn poll_files(files: &[(i32, i16)]) -> Vec<(i32, i16)> {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    type Count = std::ffi::c_ulong;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    type Count = std::ffi::c_uint;
    extern "C" {
        fn poll(files: *mut PollFd, count: Count, timeout: i32) -> i32;
    }
    let mut states: Vec<_> = files.iter().map(|(fd, events)| PollFd { fd: *fd, events: *events, revents: 0 }).collect();
    // SAFETY: the pointer and the count describe `states`.
    if states.is_empty() || unsafe { poll(states.as_mut_ptr(), states.len() as Count, 0) } <= 0 {
        return Vec::new();
    }
    states.iter().filter(|state| state.revents != 0).map(|state| (state.fd, state.revents)).collect()
}
