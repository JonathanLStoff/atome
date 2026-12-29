//! Reads what an LV2 bundle says about its plugins. This runs none of their code.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use oxrdf::Term;
use oxttl::TurtleParser;

use super::instance::{Error, Listed, Speakers};

const LV2: &str = "http://lv2plug.in/ns/lv2core#";
const ATOM: &str = "http://lv2plug.in/ns/ext/atom#";
const GROUPS: &str = "http://lv2plug.in/ns/ext/port-groups#";
const PROPS: &str = "http://lv2plug.in/ns/ext/port-props#";
const UI: &str = "http://lv2plug.in/ns/extensions/ui#";
const UNITS: &str = "http://lv2plug.in/ns/extensions/units#";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
const DOAP: &str = "http://usefulinc.com/ns/doap#";
const FOAF: &str = "http://xmlns.com/foaf/0.1/";
const TIME: &str = "http://lv2plug.in/ns/ext/time#Position";
const MIDI: &str = "http://lv2plug.in/ns/ext/midi#MidiEvent";

/// The folders where plugins are installed, or those in `LV2_PATH`.
pub fn folders() -> Vec<PathBuf> {
    if let Some(folders) = std::env::var_os("LV2_PATH") {
        return std::env::split_paths(&folders).collect();
    }
    let variable = |name: &str, end: &str| std::env::var_os(name).map(|folder| PathBuf::from(folder).join(end));
    if cfg!(windows) {
        variable("APPDATA", "LV2").into_iter().chain(variable("COMMONPROGRAMFILES", "LV2")).collect()
    } else if cfg!(target_vendor = "apple") {
        let own = [variable("HOME", ".lv2"), variable("HOME", "Library/Audio/Plug-Ins/LV2")];
        let shared = ["/usr/local/lib/lv2", "/Library/Audio/Plug-Ins/LV2"].map(|folder| Some(folder.into()));
        own.into_iter().chain(shared).flatten().collect()
    } else {
        let shared = ["/usr/local/lib/lv2", "/usr/lib/lv2", "/usr/lib64/lv2"].map(PathBuf::from);
        variable("HOME", ".lv2").into_iter().chain(shared).collect()
    }
}

struct Object {
    /// The address or the text, or the name of a node without an address.
    text: String,
    language: Option<String>,
}

/// Everything that the files of a bundle say, by what they say it of.
struct Facts {
    folder: PathBuf,
    base: String,
    facts: HashMap<String, Vec<(String, Object)>>,
    read: Vec<String>,
}

fn encoded(folder: &Path) -> String {
    let path = folder.to_string_lossy().replace('\\', "/");
    let path = path.strip_prefix("//?/").unwrap_or(&path);
    let mut address = if path.starts_with('/') { "file://".to_owned() } else { "file:///".to_owned() };
    for byte in path.trim_end_matches('/').bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(&byte) {
            address.push(byte.into());
        } else {
            address.push_str(&format!("%{byte:02X}"));
        }
    }
    address + "/"
}

fn decoded(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((&byte, after)) = rest.split_first() {
        let digits = after.get(..2).filter(|_| byte == b'%').and_then(|digits| std::str::from_utf8(digits).ok());
        if let Some(value) = digits.and_then(|digits| u8::from_str_radix(digits, 16).ok()) {
            bytes.push(value);
            rest = &after[2..];
        } else {
            bytes.push(byte);
            rest = after;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

impl Facts {
    fn open(folder: &Path) -> Result<Self, Error> {
        let folder = folder.canonicalize().map_err(|error| Error::Load(error.to_string()))?;
        let base = encoded(&folder);
        let mut facts = Self { folder, base, facts: HashMap::new(), read: Vec::new() };
        facts.read(&format!("{}manifest.ttl", facts.base))?;
        Ok(facts)
    }

    /// The file behind an address, if it is in the bundle.
    fn path(&self, address: &str) -> Option<PathBuf> {
        let name = decoded(address.strip_prefix(&self.base)?);
        let is_inside = Path::new(&name).components().all(|part| matches!(part, std::path::Component::Normal(_)));
        is_inside.then(|| self.folder.join(name))
    }

    fn read(&mut self, address: &str) -> Result<(), Error> {
        if self.read.iter().any(|read| read == address) {
            return Ok(());
        }
        let failed = |reason: String| Error::Load(format!("{address}: {reason}"));
        let path = self.path(address).ok_or_else(|| failed("it is outside of the bundle".into()))?;
        let text = std::fs::read(path).map_err(|error| failed(error.to_string()))?;
        let file = self.read.len();
        // A node without an address means something else in each file.
        let name = |term: Term| match term {
            Term::NamedNode(node) => node.into_string(),
            other => format!("{file}{other}"),
        };
        let parser = TurtleParser::new().lenient().with_base_iri(address).map_err(|error| failed(error.to_string()))?;
        for triple in parser.for_slice(&text) {
            let triple = triple.map_err(|error| failed(error.to_string()))?;
            let object = match triple.object {
                Term::Literal(text) => {
                    Object { text: text.value().to_owned(), language: text.language().map(str::to_owned) }
                }
                other => Object { text: name(other), language: None },
            };
            let about = self.facts.entry(name(triple.subject.into())).or_default();
            about.push((triple.predicate.into_string(), object));
        }
        self.read.push(address.to_owned());
        Ok(())
    }

    /// Reads the other files about a subject.
    fn read_more(&mut self, subject: &str) -> Result<(), Error> {
        let files = self.all(subject, RDFS, "seeAlso").filter(|file| file.starts_with(&self.base));
        let files: Vec<_> = files.map(str::to_owned).collect();
        files.iter().try_for_each(|file| self.read(file))
    }

    fn objects<'a>(&'a self, subject: &str, space: &'a str, name: &'a str) -> impl Iterator<Item = &'a Object> {
        let facts = self.facts.get(subject).map(Vec::as_slice).unwrap_or_default();
        facts
            .iter()
            .filter(move |(predicate, _)| predicate.strip_prefix(space) == Some(name))
            .map(|(_, object)| object)
    }

    fn all<'a>(&'a self, subject: &str, space: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.objects(subject, space, name).map(|object| object.text.as_str())
    }

    fn one<'a>(&'a self, subject: &str, space: &'a str, name: &'a str) -> Option<&'a str> {
        self.all(subject, space, name).next()
    }

    /// A text for people, in English if there are several.
    fn text(&self, subject: &str, space: &str, name: &str) -> String {
        let rank = |object: &&Object| match object.language.as_deref() {
            None => 0,
            Some(language) if language.starts_with("en") => 1,
            Some(_) => 2,
        };
        self.objects(subject, space, name).min_by_key(rank).map(|object| object.text.clone()).unwrap_or_default()
    }

    fn number(&self, subject: &str, space: &str, name: &str) -> Option<f32> {
        let text = self.one(subject, space, name)?;
        let number = text.parse().ok().filter(|number: &f32| number.is_finite());
        number.or(match text {
            "true" => Some(1.0),
            "false" => Some(0.0),
            _ => None,
        })
    }

    fn has(&self, subject: &str, space: &str, name: &str, object: &str) -> bool {
        self.all(subject, space, name).any(|other| other == object)
    }

    fn is_a(&self, subject: &str, kind: &str) -> bool {
        self.has(subject, RDF, "type", kind)
    }

    /// The plugins of the manifest, sorted.
    fn plugins(&self) -> Vec<String> {
        let kind = format!("{LV2}Plugin");
        let mut plugins: Vec<_> = self.facts.keys().filter(|subject| self.is_a(subject, &kind)).cloned().collect();
        plugins.sort();
        plugins
    }

    fn listed(&self, plugin: &str) -> Listed {
        let version = |name| self.number(plugin, LV2, name).unwrap_or(0.0);
        let kinds = self.all(plugin, RDF, "type").filter_map(|kind| kind.strip_prefix(LV2)?.strip_suffix("Plugin"));
        let kinds: Vec<_> = kinds.filter(|kind| !kind.is_empty()).map(str::to_owned).collect();
        let maker = self.one(plugin, DOAP, "maintainer").or_else(|| {
            let project = self.one(plugin, LV2, "project")?;
            self.one(project, DOAP, "maintainer")
        });
        Listed {
            id: plugin.to_owned(),
            name: self.text(plugin, DOAP, "name"),
            vendor: maker.map(|maker| self.text(maker, FOAF, "name")).unwrap_or_default(),
            version: format!("{}.{}", version("minorVersion"), version("microVersion")),
            is_instrument: kinds.iter().any(|kind| kind == "Instrument"),
            kinds,
        }
    }
}

/// The plugins in an `.lv2` folder. This runs none of their code.
///
/// # Errors
///
/// The folder has no manifest, or it cannot be read.
pub fn list(file: &Path) -> Result<Vec<Listed>, Error> {
    let mut facts = Facts::open(file)?;
    let plugins = facts.plugins();
    for plugin in &plugins {
        // One broken file must not hide the other plugins. Opening this one names the problem.
        let _ = facts.read_more(plugin);
    }
    Ok(plugins.iter().map(|plugin| facts.listed(plugin)).collect())
}

// -----------------------------------------------------------------------------
//  One plugin
// -----------------------------------------------------------------------------

/// What a port with one number holds.
pub(super) struct Control {
    pub(super) name: String,
    pub(super) unit: String,
    pub(super) group: String,
    pub(super) default: f32,
    pub(super) least: f32,
    pub(super) most: f32,
    /// The only values it takes, sorted, with their names.
    pub(super) points: Vec<(f32, String)>,
    /// Whether it takes only the values of `points`.
    pub(super) is_choice: bool,
    pub(super) is_toggle: bool,
    pub(super) is_whole: bool,
    pub(super) is_logarithmic: bool,
    /// Its numbers are parts of the sample rate.
    pub(super) is_rate: bool,
    /// It turns the plugin on, where others have a switch that turns them off.
    pub(super) is_enabled: bool,
    pub(super) is_hidden: bool,
    pub(super) is_automatable: bool,
}

pub(super) enum Kind {
    /// Sound, with its bus and its channel there.
    Sound(usize, usize),
    /// A signal that this host leaves at zero.
    Voltage,
    Control(Box<Control>),
    Latency,
    /// Set while the host renders to a file.
    IsOffline,
    /// Events, with the bytes that they need.
    Events { bytes: usize, takes_midi: bool, takes_time: bool },
    /// Something else, which a host may leave out.
    Unknown,
}

pub(super) struct Port {
    pub(super) symbol: String,
    pub(super) kind: Kind,
    pub(super) is_input: bool,
    pub(super) is_optional: bool,
}

pub(super) struct Editor {
    pub(super) id: String,
    pub(super) binary: PathBuf,
    pub(super) folder: PathBuf,
    pub(super) required: Vec<String>,
    pub(super) is_fixed: bool,
}

/// The speakers of a bus and, for each, the place of its channel in the order of the speakers.
pub(super) struct Bus {
    pub(super) speakers: Speakers,
    pub(super) order: Vec<usize>,
}

pub(super) struct Description {
    pub(super) listed: Listed,
    pub(super) binary: PathBuf,
    pub(super) folder: PathBuf,
    pub(super) required: Vec<String>,
    pub(super) ports: Vec<Port>,
    pub(super) inputs: Vec<Bus>,
    pub(super) outputs: Vec<Bus>,
    pub(super) editor: Option<Editor>,
}

const DEFAULT_EVENT_BYTES: usize = 1 << 16;
const MOST_EVENT_BYTES: usize = 1 << 26;

const EDITOR: &str = if cfg!(windows) {
    "WindowsUI"
} else if cfg!(target_vendor = "apple") {
    "CocoaUI"
} else {
    "X11UI"
};

/// The bit of a named speaker, as in [`Speakers`].
fn speaker(designation: &str) -> Option<u32> {
    Some(match designation.strip_prefix(GROUPS)? {
        "left" => 0,
        "right" => 1,
        "center" => 2,
        "lowFrequencyEffects" => 3,
        "rearLeft" => 4,
        "rearRight" => 5,
        "centerLeft" => 6,
        "centerRight" => 7,
        "rearCenter" => 8,
        "sideLeft" => 9,
        "sideRight" => 10,
        _ => return None,
    })
}

impl Facts {
    fn control(&self, port: &str) -> Control {
        let has = |space: &str, name: &str| self.has(port, LV2, "portProperty", &format!("{space}{name}"));
        let mut points: Vec<_> = self
            .all(port, LV2, "scalePoint")
            .filter_map(|point| Some((self.number(point, RDF, "value")?, self.text(point, RDFS, "label"))))
            .collect();
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        points.dedup_by(|a, b| a.0 == b.0);
        let is_toggle = has(LV2, "toggled");
        let least = self.number(port, LV2, "minimum").unwrap_or(0.0);
        let most = self.number(port, LV2, "maximum").unwrap_or(1.0).max(least);
        let designation = self.one(port, LV2, "designation").unwrap_or_default();
        let group = self.one(port, GROUPS, "group").map(|group| {
            let name = self.text(group, LV2, "name");
            if name.is_empty() { self.text(group, RDFS, "label") } else { name }
        });
        let unit = self.one(port, UNITS, "unit").map(|unit| match unit.strip_prefix(UNITS) {
            Some(name) => unit_symbol(name).to_owned(),
            None => self.text(unit, UNITS, "symbol"),
        });
        Control {
            name: self.text(port, LV2, "name"),
            unit: unit.unwrap_or_default(),
            group: group.unwrap_or_default(),
            default: self.number(port, LV2, "default").unwrap_or(least).clamp(least, most),
            least,
            most,
            is_choice: has(LV2, "enumeration") && points.len() > 1,
            points,
            is_toggle,
            is_whole: has(LV2, "integer"),
            is_logarithmic: has(PROPS, "logarithmic") && least > 0.0,
            is_rate: has(LV2, "sampleRate"),
            is_enabled: designation.strip_prefix(LV2) == Some("enabled"),
            is_hidden: has(PROPS, "notOnGUI"),
            is_automatable: !has(PROPS, "notAutomatic") && !has(PROPS, "expensive") && !has(PROPS, "causesArtifacts"),
        }
    }

    /// Sorts the sound ports of one direction into buses.
    fn buses(&self, plugin: &str, nodes: &[&str], ports: &mut [Port], is_input: bool) -> Vec<Bus> {
        let main = self.one(plugin, GROUPS, if is_input { "mainInput" } else { "mainOutput" });
        let is_side = |port: &str, group: &str| {
            self.has(port, LV2, "portProperty", &format!("{LV2}isSideChain"))
                || self.one(group, GROUPS, "sideChainOf").is_some()
        };
        // The main bus comes first, then the side-chain, then the others in their order.
        let mut buses: Vec<(u8, String, Vec<usize>)> = Vec::new();
        for (index, node) in nodes.iter().enumerate() {
            if ports[index].is_input != is_input || !matches!(ports[index].kind, Kind::Sound(..)) {
                continue;
            }
            let group = self.one(node, GROUPS, "group").unwrap_or_default();
            let is_side = is_side(node, group);
            let rank = if is_side { 1 } else if main.is_none_or(|main| main == group) { 0 } else { 2 };
            let name = format!("{is_side}{group}");
            match buses.iter_mut().find(|(_, other, _)| *other == name) {
                Some((.., channels)) => channels.push(index),
                None => buses.push((rank, name, vec![index])),
            }
        }
        buses.sort_by_key(|(rank, ..)| *rank);
        // A plugin with a side-chain and no main input still has a first bus.
        let gap = is_input && buses.first().is_some_and(|(rank, ..)| *rank == 1);
        let mut made: Vec<Bus> = Vec::new();
        if gap {
            made.push(Bus { speakers: Speakers::NONE, order: Vec::new() });
        }
        for (_, _, channels) in buses {
            let bits: Option<Vec<u32>> =
                channels.iter().map(|port| speaker(self.one(nodes[*port], LV2, "designation")?)).collect();
            let count = channels.len();
            let mask = |bits: &Vec<u32>| bits.iter().fold(0_u64, |mask, bit| mask | 1 << bit);
            let bits = bits.filter(|bits| count > 1 && mask(bits).count_ones() as usize == count);
            let speakers = match (&bits, count) {
                (Some(bits), _) => Speakers(mask(bits)),
                (None, 1) => Speakers::MONO,
                (None, count) => Speakers(u64::MAX >> (64 - count.min(64))),
            };
            let place = |channel: usize| match &bits {
                Some(bits) => bits.iter().filter(|bit| **bit < bits[channel]).count(),
                None => channel,
            };
            let order: Vec<_> = (0..count).map(place).collect();
            for (channel, port) in channels.iter().enumerate() {
                ports[*port].kind = Kind::Sound(made.len(), order[channel]);
            }
            made.push(Bus { speakers, order });
        }
        made
    }

    fn port(&self, node: &str) -> Port {
        let is = |space: &str, name: &str| self.is_a(node, &format!("{space}{name}"));
        let has = |name: &str| self.has(node, LV2, "portProperty", &format!("{LV2}{name}"));
        let designation = self.one(node, LV2, "designation").and_then(|name| name.strip_prefix(LV2));
        let is_input = is(LV2, "InputPort");
        let kind = if is(LV2, "AudioPort") {
            Kind::Sound(0, 0)
        } else if is(LV2, "CVPort") {
            Kind::Voltage
        } else if is(LV2, "ControlPort") {
            match designation {
                Some("latency") if !is_input => Kind::Latency,
                _ if !is_input && has("reportsLatency") => Kind::Latency,
                Some("freeWheeling") if is_input => Kind::IsOffline,
                _ => Kind::Control(Box::new(self.control(node))),
            }
        } else if is(ATOM, "AtomPort") && self.has(node, ATOM, "bufferType", &format!("{ATOM}Sequence")) {
            let bytes = self.number(node, "http://lv2plug.in/ns/ext/resize-port#", "minimumSize").unwrap_or(0.0);
            Kind::Events {
                bytes: (bytes as usize).clamp(DEFAULT_EVENT_BYTES, MOST_EVENT_BYTES),
                takes_midi: self.has(node, ATOM, "supports", MIDI),
                takes_time: self.has(node, ATOM, "supports", TIME),
            }
        } else {
            Kind::Unknown
        };
        Port {
            symbol: self.one(node, LV2, "symbol").unwrap_or_default().to_owned(),
            kind,
            is_input,
            is_optional: has("connectionOptional"),
        }
    }

    fn editor(&mut self, plugin: &str) -> Option<Editor> {
        let editors: Vec<_> = self.all(plugin, UI, "ui").map(str::to_owned).collect();
        let id = editors.into_iter().find(|editor| self.is_a(editor, &format!("{UI}{EDITOR}")))?;
        self.read_more(&id).ok()?;
        let binary = self.one(&id, UI, "binary").or_else(|| self.one(&id, LV2, "binary"))?;
        let binary = self.path(binary)?;
        let is = |feature: &str| {
            let feature = format!("{UI}{feature}");
            ["requiredFeature", "optionalFeature"].iter().any(|kind| self.has(&id, LV2, kind, &feature))
        };
        Some(Editor {
            binary,
            folder: self.folder.clone(),
            required: self.all(&id, LV2, "requiredFeature").map(str::to_owned).collect(),
            is_fixed: is("noUserResize") || is("fixedSize"),
            id,
        })
    }
}

fn unit_symbol(name: &str) -> &str {
    match name {
        "db" => "dB",
        "hz" => "Hz",
        "khz" => "kHz",
        "mhz" => "MHz",
        "pc" => "%",
        "coef" | "midiNote" => "",
        "semitone12TET" => "semi",
        "cent" => "ct",
        "degree" => "°",
        "bar" => "bars",
        "beat" => "beats",
        "frame" => "frames",
        "bpm" => "BPM",
        "min" | "ms" | "s" | "m" | "cm" | "mm" | "km" | "oct" | "inch" | "mile" => name,
        _ => "",
    }
}

/// Reads all about one plugin of a folder: the one called `id`, or the first.
pub(super) fn describe(folder: &Path, id: Option<&str>) -> Result<Description, Error> {
    let mut facts = Facts::open(folder)?;
    let plugins = facts.plugins();
    let plugin = plugins.into_iter().find(|plugin| id.is_none_or(|id| id == plugin));
    let plugin = plugin.ok_or_else(|| Error::Load("it has no such plugin".into()))?;
    facts.read_more(&plugin)?;
    let binary = facts.one(&plugin, LV2, "binary").and_then(|binary| facts.path(binary));
    let binary = binary.ok_or_else(|| Error::Load("its manifest names no library".into()))?;
    let editor = facts.editor(&plugin);
    let mut nodes: Vec<(usize, &str)> = facts
        .all(&plugin, LV2, "port")
        .filter_map(|node| Some((facts.one(node, LV2, "index")?.parse().ok()?, node)))
        .collect();
    nodes.sort();
    if nodes.iter().enumerate().any(|(index, (number, _))| index != *number) {
        return Err(Error::Load("the numbers of its ports have gaps".into()));
    }
    let nodes: Vec<_> = nodes.into_iter().map(|(_, node)| node).collect();
    let mut ports: Vec<_> = nodes.iter().map(|node| facts.port(node)).collect();
    let inputs = facts.buses(&plugin, &nodes, &mut ports, true);
    let outputs = facts.buses(&plugin, &nodes, &mut ports, false);
    Ok(Description {
        listed: facts.listed(&plugin),
        binary,
        folder: facts.folder.clone(),
        required: facts.all(&plugin, LV2, "requiredFeature").map(str::to_owned).collect(),
        ports,
        inputs,
        outputs,
        editor,
    })
}
