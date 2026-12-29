//! Reads where an MP4's sound starts: the edit list of its track, which
//! Symphonia parses but does not act on.

use std::io::{Result, SeekFrom};

use symphonia::core::io::MediaSource;

/// Most boxes looked at in one place.
const MOST_BOXES: u64 = 1_024;

/// More than this many frames cut from the front is a trimmed clip, not the
/// lead-in an encoder writes: the picture beside it starts late by as much.
const LONGEST_LEAD: u64 = 8_192;
const LONGEST_SILENCE_SECONDS: u64 = 600;

/// Where one track's sound starts.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Start {
    track: u32,
    /// Seconds the encoder put in front, not to be heard.
    pub(super) lead: f64,
    /// Seconds of silence before the sound.
    pub(super) silence: f64,
}

/// Where the sound of `track` starts.
pub(super) fn start_of(starts: &[Start], track: u32) -> Start {
    starts.iter().copied().find(|start| start.track == track).unwrap_or_default()
}

/// Every track of an MP4 or QuickTime file with an edit list; none for
/// anything else. `source` is left where it was.
pub(super) fn starts(source: &mut dyn MediaSource) -> Result<Vec<Start>> {
    let Some(length) = source.byte_len().filter(|_| source.is_seekable()) else {
        return Ok(Vec::new());
    };
    let at = source.stream_position()?;
    let found = if at == 0 { read(source, length).unwrap_or_default() } else { Vec::new() };
    source.seek(SeekFrom::Start(at))?;
    Ok(found)
}

type Span = (u64, u64);

fn exactly<const N: usize>(source: &mut dyn MediaSource, at: u64) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    source.seek(SeekFrom::Start(at)).ok()?;
    source.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn word(source: &mut dyn MediaSource, at: u64) -> Option<u32> {
    exactly(source, at).map(u32::from_be_bytes)
}

fn long(source: &mut dyn MediaSource, at: u64) -> Option<u64> {
    exactly(source, at).map(u64::from_be_bytes)
}

/// What is in each box called `name` between the two places.
fn boxes(source: &mut dyn MediaSource, (mut at, end): Span, name: &[u8; 4]) -> Vec<Span> {
    let mut found = Vec::new();
    for _ in 0..MOST_BOXES {
        if at + 8 > end {
            break;
        }
        let (Some(size), Some(kind)) = (word(source, at), exactly::<4>(source, at + 4)) else { break };
        let (head, size) = match size {
            0 => (8, end - at),
            1 => match long(source, at + 8) {
                Some(size) => (16, size),
                None => break,
            },
            size => (8, u64::from(size)),
        };
        let Some(next) = at.checked_add(size).filter(|next| size >= head && *next <= end) else { break };
        if &kind == name {
            found.push((at + head, next));
        }
        at = next;
    }
    found
}

fn first(source: &mut dyn MediaSource, within: Span, name: &[u8; 4]) -> Option<Span> {
    boxes(source, within, name).into_iter().next()
}

/// The timescale of an `mvhd` or `mdhd` box.
fn timescale(source: &mut dyn MediaSource, (at, _): Span) -> Option<u32> {
    let version = word(source, at)? >> 24;
    word(source, at + if version == 1 { 20 } else { 12 }).filter(|scale| *scale > 0)
}

fn read(source: &mut dyn MediaSource, length: u64) -> Option<Vec<Start>> {
    if &exactly::<4>(source, 4)? != b"ftyp" && &exactly::<4>(source, 4)? != b"moov" {
        return None;
    }
    let movie = first(source, (0, length), b"moov")?;
    let header = first(source, movie, b"mvhd")?;
    let movie_scale = timescale(source, header)?;
    let tracks = boxes(source, movie, b"trak");
    Some(tracks.into_iter().filter_map(|track| start(source, track, movie_scale)).collect())
}

fn start(source: &mut dyn MediaSource, track: Span, movie_scale: u32) -> Option<Start> {
    let header = first(source, track, b"tkhd")?.0;
    let version = word(source, header)? >> 24;
    let id = word(source, header + if version == 1 { 20 } else { 12 })?;
    let edits = first(source, track, b"edts")?;
    let list = first(source, edits, b"elst")?.0;
    let media = first(source, track, b"mdia")?;
    let media = first(source, media, b"mdhd")?;
    let media_scale = timescale(source, media)?;

    let wide = word(source, list)? >> 24 == 1;
    let mut silence = 0u64;
    for entry in 0..u64::from(word(source, list + 4)?).min(MOST_BOXES) {
        let (length, from) = if wide {
            let at = list + 8 + entry * 20;
            (long(source, at)?, long(source, at + 8)? as i64)
        } else {
            let at = list + 8 + entry * 12;
            (u64::from(word(source, at)?), i64::from(word(source, at + 4)? as i32))
        };
        let Ok(from) = u64::try_from(from) else {
            silence = silence
                .saturating_add(length)
                .min(u64::from(movie_scale).saturating_mul(LONGEST_SILENCE_SECONDS));
            continue;
        };
        let lead = if from <= LONGEST_LEAD { from } else { 0 };
        return Some(Start { track: id, lead: lead as f64 / f64::from(media_scale), silence: silence as f64 / f64::from(movie_scale) });
    }
    None
}
