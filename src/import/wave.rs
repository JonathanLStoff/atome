//! Reads a WAVE file whose header does not match it: one a recorder never got
//! to finish, a copy cut short, one written to a pipe, or an RF64 file.

use std::io::{Read, Result, Seek, SeekFrom};

use symphonia::core::io::MediaSource;

/// Most chunks looked at before the sound's own.
const MOST_CHUNKS: usize = 64;

/// A source with some of its bytes read as others.
pub(super) struct Mended {
    source: Box<dyn MediaSource>,
    at: u64,
    patches: Vec<(u64, [u8; 4])>,
}

/// `source`, with the sizes in its header put right if it is a WAVE file and
/// they are wrong. Anything else is handed back as it came.
pub(super) fn mend(mut source: Box<dyn MediaSource>) -> Result<Box<dyn MediaSource>> {
    let Some(length) = source.byte_len().filter(|_| source.is_seekable()) else {
        return Ok(source);
    };
    let start = source.stream_position()?;
    let patches = if start == 0 { patches_for(&mut source, length).unwrap_or_default() } else { Vec::new() };
    source.seek(SeekFrom::Start(start))?;
    if patches.is_empty() {
        return Ok(source);
    }
    Ok(Box::new(Mended { source, at: start, patches }))
}

fn exactly<const N: usize>(source: &mut dyn MediaSource, at: u64) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    source.seek(SeekFrom::Start(at)).ok()?;
    source.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn patches_for(source: &mut Box<dyn MediaSource>, length: u64) -> Option<Vec<(u64, [u8; 4])>> {
    let source = source.as_mut();
    let head: [u8; 12] = exactly(source, 0)?;
    let long = matches!(&head[..4], b"RF64" | b"BW64");
    if !(long || &head[..4] == b"RIFF") || &head[8..] != b"WAVE" {
        return None;
    }
    let whole = u32::try_from(length - 8).ok()?;
    let told = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);

    let (mut at, mut align, mut wide) = (12, 1, None);
    for _ in 0..MOST_CHUNKS {
        let chunk: [u8; 8] = exactly(source, at)?;
        let size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        match &chunk[..4] {
            b"ds64" => wide = Some(u64::from_le_bytes(exactly(source, at + 16)?)),
            b"fmt " => align = u32::from(u16::from_le_bytes(exactly(source, at + 20)?)).max(1),
            b"data" => {
                let left = u32::try_from(length - at - 8).ok()?;
                let named = match wide {
                    Some(wide) if long && size == u32::MAX => u32::try_from(wide).unwrap_or(u32::MAX),
                    _ => size,
                };
                let unfinished = named == 0 && told != whole;
                let sound = if unfinished || named > left { left - left % align } else { named };

                let mut patches = Vec::new();
                if long {
                    patches.push((0, *b"RIFF"));
                }
                if sound != size {
                    patches.push((at + 4, sound.to_le_bytes()));
                }
                if told != whole {
                    patches.push((4, whole.to_le_bytes()));
                }
                return Some(patches);
            }
            _ => {}
        }
        at += 8 + u64::from(size) + u64::from(size & 1);
    }
    None
}

impl Read for Mended {
    fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
        let read = self.source.read(buffer)?;
        for (at, bytes) in &self.patches {
            for (place, byte) in (*at..).zip(bytes) {
                if let Some(slot) = place.checked_sub(self.at).and_then(|offset| buffer[..read].get_mut(offset as usize)) {
                    *slot = *byte;
                }
            }
        }
        self.at += read as u64;
        Ok(read)
    }
}

impl Seek for Mended {
    fn seek(&mut self, position: SeekFrom) -> Result<u64> {
        self.at = self.source.seek(position)?;
        Ok(self.at)
    }
}

impl MediaSource for Mended {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.source.byte_len()
    }
}
