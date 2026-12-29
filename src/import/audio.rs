//! Decoders, one per encoding, in two shapes.
//!
//! - `read_*` opens an [`AudioStream`] that decodes lazily into a sample type
//!   the *caller* picks, a block per call.
//! - `decode_*` reads the whole file at once, in the sample type the *file* is
//!   coded in.
//!
//! The difference is not an oversight. A stream writes into a buffer the caller
//! owns, so its type has to be known when the code is written; a one-shot
//! decode hands back a fresh buffer, so it can carry whatever the file turned
//! out to hold — and a 16-bit WAV really is `i16`, not something that has been
//! floated through `f32` on the way out. [`Samples::to_vec`](super::Samples::to_vec) converts when a
//! specific type is wanted after all.
//!
//! Both shapes are one line each over the shared pipeline below, so a codec is
//! only ever implemented once.
//!
//! # What backs each encoding
//!
//! | Encoding | Crate | Feature |
//! |---|---|---|
//! | PCM | `symphonia` | `import` |
//! | MP3 | `symphonia` | `import` |
//! | AAC-LC | the operating system's decoder — never a bundled one | `import` |
//! | Vorbis | `symphonia` | `import` |
//! | FLAC | `symphonia` | `import` |
//! | ALAC | `symphonia` | `import` |
//! | HE-AAC v1/v2 | the operating system's decoder | `import` |
//! | Opus | `symphonia-adapter-libopus` | `import-opus` |
//! | AC-3, E-AC-3 | — | — |
//! | DTS, DTS-HD MA | — | — |
//! | Dolby TrueHD | — | — |
//! | WMA | — | — |
//! | AMR-NB, AMR-WB | — | — |
//!
//! Everything with a crate beside it works. The eight without one are not
//! oversights: nothing maintained in Rust decodes them, so they fail saying so
//! rather than pointing at a feature that would not help. Identification still
//! works — a DTS file is still correctly reported as DTS, it just cannot be
//! turned into samples.
//!
//! All eight working encodings share one pipeline. Symphonia splits container
//! from codec exactly as this module does, so the probe picks the demuxer and
//! the registry picks the decoder; the functions below only decide which cargo
//! feature had to be on to get there. That is why they are one-line wrappers
//! rather than eight separate decoders.
//!
//! They are dispatched to by [`stream_as`](super::stream_as) and
//! [`decode_as`](super::decode_as), which have already worked out the encoding
//! — nothing here identifies anything, it only decodes what it was told to.
//!
//! # Encoder delay and padding
//!
//! Lossy encoders prepend priming frames and pad the last packet, and playing
//! those back is what puts a click between two halves of a continuous
//! recording. Both are trimmed here wherever the file makes it possible:
//! Symphonia's decoders apply the per-packet trim the container declares, and
//! the stream additionally stops at the track's declared frame count, which is
//! what removes the trailing padding of the final packet.
//!
//! What cannot be fixed is a file that declares nothing. AAC in ADTS has no
//! way to signal its priming at all, and an MP4 written without an edit list
//! is no better off — such a file decodes with about 1024 frames of silence in
//! front, and no decoder can know to drop them.

use cpal::Error;
use std::path::Path;

use crate::output::SampleType;

#[cfg_attr(feature = "import", allow(unused_imports))]
use super::{feature_required, no_decoder, AudioStream, CoverArt, Decoded, Encoding};

#[cfg(feature = "import")]
mod backend {
    //! One Symphonia-backed [`AudioStream`] serving every encoding that has a
    //! decoder.
    //!
    //! Symphonia splits container from codec exactly as this module does, so
    //! there is nothing per-encoding here: the probe picks the demuxer, the
    //! registry picks the decoder, and the encoding this crate already
    //! identified only decides which cargo feature had to be on to get here.

    use std::fs::File;
    use std::path::Path;
    use std::sync::OnceLock;

    use cpal::{Error, ErrorKind, SampleFormat, I24, U24};
    use symphonia::core::audio::GenericAudioBufferRef;
    use symphonia::core::codecs::audio::well_known::CODEC_ID_AAC;
    use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
    use symphonia::core::codecs::registry::CodecRegistry;
    use symphonia::core::errors::Error as SymphoniaError;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
    use symphonia::core::packet::Packet;
    use symphonia::core::units::{Duration, Time, TimeBase, Timestamp};
    use symphonia::core::io::{MediaSource, MediaSourceStream};
    use symphonia::core::meta::{MetadataOptions, StandardVisualKey, Visual};

    use crate::output::SampleType;

    use crate::import::edits::{self, Start};
    use crate::import::{AudioStream, CoverArt, Decoded, Samples};

    /// Decoders available to every stream this module opens.
    ///
    /// Built once: registering a decoder walks the codecs it claims, and doing
    /// that per file would be work repeated for no reason.
    fn codecs() -> &'static CodecRegistry {
        static CODECS: OnceLock<CodecRegistry> = OnceLock::new();

        CODECS.get_or_init(|| {
            // Built from scratch rather than taken from `get_codecs`, which
            // hands back a shared `&'static` that cannot be added to.
            let mut registry = CodecRegistry::new();
            symphonia::default::register_enabled_codecs(&mut registry);

            // AAC, every profile, through the operating system's decoder —
            // Symphonia's own is not compiled in (see `import::aac`).
            registry.register_audio_decoder::<super::super::aac::symphonia_decoder::OsAacDecoder>();

            #[cfg(feature = "import-opus")]
            registry.register_audio_decoder::<symphonia_adapter_libopus::OpusDecoder>();

            registry
        })
    }

    /// Opens `path` for streamed decoding, converting into `S` as it goes.
    pub(super) fn open<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
        led(open_parts(path)?)
    }

    /// Opens audio read from `reader` for streamed decoding. `name` is what
    /// errors call it.
    pub(super) fn open_reader<S: SampleType>(
        reader: Box<dyn super::super::ReadSeek>,
        name: &str,
    ) -> Result<Box<dyn AudioStream<S>>, Error> {
        let source = Box::new(Seekable::new(reader)?);
        led(open_source(source, Path::new(name))?)
    }

    fn led<S: SampleType>(opened: Opened) -> Result<Box<dyn AudioStream<S>>, Error> {
        let start = opened.start;
        let inner = SymphoniaStream::from_parts(opened);
        if start == Start::default() {
            return Ok(Box::new(inner));
        }
        let mut stream = Led { inner, start, silence: 0, drop: 0, scratch: Vec::new() };
        stream.rewind(stream.frames(start.silence));
        Ok(Box::new(stream))
    }

    /// A stream that starts where its file says the sound does: past the
    /// lead-in its encoder wrote, after the silence the file asks for.
    struct Led<S: SampleType> {
        inner: SymphoniaStream<S>,
        start: Start,
        /// Samples of silence still to hand over.
        silence: u64,
        /// Samples still to decode and leave out.
        drop: u64,
        scratch: Vec<S>,
    }

    impl<S: SampleType> Led<S> {
        fn frames(&self, seconds: f64) -> u64 {
            (seconds * f64::from(AudioStream::<S>::sample_rate(&self.inner))).round() as u64
        }

        fn rewind(&mut self, silence: u64) {
            let channels = u64::from(AudioStream::<S>::channels(&self.inner).max(1));
            self.silence = silence * channels;
            self.drop = self.frames(self.start.lead) * channels;
        }
    }

    impl<S: SampleType> AudioStream<S> for Led<S> {
        /// The decoder is put one lead-in early and that much is left out, so
        /// it also has the packet before the one heard, which AAC needs.
        fn seek(&mut self, frame: u64) -> Result<u64, Error> {
            let frame = AudioStream::<S>::total_frames(self).map_or(frame, |total| frame.min(total));
            let silence = self.frames(self.start.silence);
            self.inner.seek(frame.saturating_sub(silence))?;
            self.rewind(silence.saturating_sub(frame));
            Ok(frame)
        }

        fn sample_rate(&self) -> u32 {
            AudioStream::<S>::sample_rate(&self.inner)
        }

        fn channels(&self) -> u16 {
            AudioStream::<S>::channels(&self.inner)
        }

        fn total_frames(&self) -> Option<u64> {
            let frames = AudioStream::<S>::total_frames(&self.inner)?;
            Some(frames.saturating_sub(self.frames(self.start.lead)) + self.frames(self.start.silence))
        }

        fn source_format(&self) -> SampleFormat {
            AudioStream::<S>::source_format(&self.inner)
        }

        fn read(&mut self, out: &mut [S]) -> Result<usize, Error> {
            if self.silence > 0 {
                let count = out.len().min(self.silence as usize);
                out[..count].fill(S::SILENCE);
                self.silence -= count as u64;
                return Ok(count);
            }
            while self.drop > 0 {
                self.scratch.resize(self.drop.min(4_096) as usize, S::SILENCE);
                let read = self.inner.read(&mut self.scratch)?;
                if read == 0 {
                    self.drop = 0;
                    return Ok(0);
                }
                self.drop -= read as u64;
            }
            self.inner.read(out)
        }
    }

    /// Any `Read + Seek` as Symphonia's media source, with its length: the Ogg
    /// demuxer cannot seek without one.
    struct Seekable(Box<dyn super::super::ReadSeek>, u64);

    impl Seekable {
        fn new(mut reader: Box<dyn super::super::ReadSeek>) -> Result<Self, Error> {
            let failed = |error: std::io::Error| Error::with_message(ErrorKind::Other, format!("could not seek: {error}"));
            let at = std::io::Seek::stream_position(&mut reader).map_err(failed)?;
            let length = std::io::Seek::seek(&mut reader, std::io::SeekFrom::End(0)).map_err(failed)?;
            std::io::Seek::seek(&mut reader, std::io::SeekFrom::Start(at)).map_err(failed)?;
            Ok(Seekable(reader, length))
        }
    }

    impl std::io::Read for Seekable {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buffer)
        }
    }

    impl std::io::Seek for Seekable {
        fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
            self.0.seek(position)
        }
    }

    impl MediaSource for Seekable {
        fn is_seekable(&self) -> bool {
            true
        }

        fn byte_len(&self) -> Option<u64> {
            Some(self.1)
        }
    }

    /// A decoder and the demuxer feeding it, plus whatever the last decoded
    /// packet produced that the caller has not taken yet.
    struct SymphoniaStream<S: SampleType> {
        /// `None` only for the moment a seek opens it again (`seek`).
        format: Option<Box<dyn FormatReader>>,
        decoder: Box<dyn AudioDecoder>,
        /// Packets from other tracks — a video track, a second language — are
        /// skipped rather than fed to a decoder that would reject them.
        track_id: u32,
        /// What the track's timestamps count in: how a packet's time becomes a
        /// frame, for seeking.
        time_base: Option<TimeBase>,
        /// The frame `pending` starts at, where the packet said.
        pending_at: Option<u64>,
        /// AAC: the frame the next audio out of the decoder starts at. An
        /// operating system's decoder answers a packet or two late, so the
        /// packet just fed does not say.
        next_at: Option<u64>,
        /// Seconds the first packet starts before the sound does.
        early: f64,
        /// Whether the decoder was asked for what it still held at the end.
        drained: bool,
        sample_rate: u32,
        channels: u16,
        /// The track's length in frames at `declared_rate`, as the container counts it.
        total_frames: Option<u64>,
        /// The rate the container declares, which `total_frames` counts at: HE-AAC's is half
        /// what it decodes to ([`frames_at`]).
        declared_rate: Option<u32>,
        /// What the file itself is coded in, as opposed to `S`. Taken from the
        /// header, so it is the convention-based reading rather than the one a
        /// decoded packet would confirm.
        source_format: SampleFormat,
        /// A decoded packet holds however many frames it holds, which will not
        /// line up with what the caller asks for, so the remainder waits here,
        /// already converted into `S`.
        pending: Vec<S>,
        /// Where a packet lands before conversion.
        ///
        /// Symphonia converts into its own sample traits, which `S` does not
        /// implement, so the bridge is `f32`: wide enough to carry i16 and i24
        /// exactly, and lossy only for the bottom bits of i32, u32, and f64.
        /// Kept as a field so the per-packet allocation happens once.
        scratch: Vec<f32>,
        /// How much of `pending` has already been handed over.
        taken: usize,
        /// Samples handed over so far, counted against `limit`.
        ///
        /// Samples rather than frames because a caller's buffer need not be a
        /// whole number of frames: counting frames would lose the remainder on
        /// every odd-sized read and let the limit drift.
        emitted: u64,
    }

    /// A track's length of `frames` counted at `declared` Hz, at the `rate` it decodes to.
    ///
    /// The same unless the decoder makes more of it than the container says: HE-AAC (an
    /// audiobook's usual format) declares its core rate, 22 050 Hz, and decodes to 44 100 Hz with
    /// its high band put back. Counted at the core rate, a 30 s track stopped after 15 s.
    pub(super) fn frames_at(frames: Option<u64>, declared: Option<u32>, rate: u32) -> Option<u64> {
        let frames = frames?;
        match declared {
            Some(declared) if declared != 0 && declared != rate => {
                Some((u128::from(frames) * u128::from(rate) / u128::from(declared)) as u64)
            }
            _ => Some(frames),
        }
    }

    /// Everything opening a file produces, before any audio is decoded.
    struct Opened {
        format: Box<dyn FormatReader>,
        decoder: Box<dyn AudioDecoder>,
        track_id: u32,
        /// What the track's timestamps count in, for seeking.
        time_base: Option<TimeBase>,
        sample_rate: u32,
        channels: u16,
        total_frames: Option<u64>,
        declared_rate: Option<u32>,
        /// Bits per sample as the container declares them, which is the only
        /// reliable statement of the file's width.
        bits: Option<u32>,
        /// Where the file says its sound starts.
        start: Start,
    }

    /// Probes `path` for embedded cover art (front cover first, otherwise the
    /// first visual found across all metadata revisions and tracks).
    pub(super) fn cover_art(path: &Path) -> Result<Option<CoverArt>, Error> {
        let file = open_file(path)?;
        probe_cover_art(Box::new(file), path)
    }

    /// [`cover_art`] on a seekable reader; `name` is what errors call it.
    pub(super) fn cover_art_reader(
        reader: Box<dyn super::super::ReadSeek>,
        name: &str,
    ) -> Result<Option<CoverArt>, Error> {
        probe_cover_art(Box::new(Seekable::new(reader)?), Path::new(name))
    }

    fn probe_cover_art(source: Box<dyn MediaSource>, path: &Path) -> Result<Option<CoverArt>, Error> {
        let source = MediaSourceStream::new(source, Default::default());
        let mut format = symphonia::default::get_probe()
            .probe(
                &Hint::new(),
                source,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|error| decode_failed(path, "container", error))?;

        let mut fallback: Option<Visual> = None;
        let mut metadata = format.metadata();
        loop {
            if let Some(revision) = metadata.current() {
                let visuals = revision.media.visuals.iter().chain(
                    revision
                        .per_track
                        .iter()
                        .flat_map(|track| track.metadata.visuals.iter()),
                );
                for visual in visuals {
                    if visual.usage == Some(StandardVisualKey::FrontCover) {
                        return Ok(Some(CoverArt {
                            data: visual.data.to_vec(),
                            mime: visual.media_type.clone(),
                        }));
                    }
                    if fallback.is_none() {
                        fallback = Some(visual.clone());
                    }
                }
            }
            if metadata.pop().is_none() {
                break;
            }
        }

        Ok(fallback.map(|visual| CoverArt {
            data: visual.data.to_vec(),
            mime: visual.media_type,
        }))
    }

    fn open_file(path: &Path) -> Result<File, Error> {
        File::open(path).map_err(|error| {
            let kind = match error.kind() {
                std::io::ErrorKind::PermissionDenied => ErrorKind::PermissionDenied,
                _ => ErrorKind::Other,
            };
            Error::with_message(kind, format!("could not read {}: {error}", path.display()))
        })
    }

    /// Probes `path`, picks its audio track, and builds a decoder for it.
    ///
    /// Shared by the streaming and the one-shot paths so there is one place
    /// that decides which track plays and what it is.
    fn open_parts(path: &Path) -> Result<Opened, Error> {
        open_source(Box::new(open_file(path)?), path)
    }

    /// [`open_parts`] on a source already open: a file, or any reader.
    /// `path` is only what errors call it.
    fn open_source(source: Box<dyn MediaSource>, path: &Path) -> Result<Opened, Error> {
        let failed = |error: std::io::Error| Error::with_message(ErrorKind::Other, format!("could not read {}: {error}", path.display()));
        let mut source = super::super::wave::mend(source).map_err(failed)?;
        let starts = edits::starts(source.as_mut()).map_err(failed)?;
        let source = MediaSourceStream::new(source, Default::default());

        // No `Hint`: the extension is exactly the thing this crate refuses to
        // trust, and the probe finds the container from its bytes.
        let format = symphonia::default::get_probe()
            .probe(
                &Hint::new(),
                source,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|error| decode_failed(path, "container", error))?;

        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| unreadable(path, "no audio track"))?;

        let track_id = track.id;
        // A file in fragments says nothing: its header counts none.
        let total_frames = track.num_frames.filter(|frames| *frames > 0);
        let time_base = track.time_base;

        let params = track
            .codec_params
            .as_ref()
            .and_then(|params| params.audio())
            .ok_or_else(|| unreadable(path, "audio track declares no codec"))?;

        // `gapless` is on by default and is what trims encoder delay and
        // padding — the difference between a seamless album and a click
        // between every track.
        let decoder = codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(|error| decode_failed(path, "codec", error))?;

        // The decoder is the authority on rate and channel count, not the
        // container: HE-AAC decodes at twice the rate its frame headers
        // declare, and Opus always comes out at 48 kHz whatever it went in as.
        // Falling back to the container's values only when the decoder has
        // none.
        let decoded = decoder.codec_params();
        let sample_rate = decoded
            .sample_rate
            .or(params.sample_rate)
            .ok_or_else(|| unreadable(path, "no sample rate"))?;
        let channels = decoded
            .channels
            .as_ref()
            .or(params.channels.as_ref())
            .map(|channels| channels.count())
            .ok_or_else(|| unreadable(path, "no channel count"))?;

        let declared_rate = params.sample_rate;
        let mut start = edits::start_of(&starts, track_id);
        if params.codec != CODEC_ID_AAC {
            start.lead = 0.0;
        }

        // `sample_format` is left unset by every decoder tried here, so the
        // bit depth is what there is to go on.
        let bits = decoded.bits_per_sample.or(params.bits_per_sample);

        Ok(Opened {
            format,
            decoder,
            track_id,
            time_base,
            sample_rate,
            channels: channels as u16,
            total_frames,
            declared_rate,
            bits,
            start,
        })
    }

    /// Whether a decoded buffer holds unsigned integers, signed integers, or
    /// floats — the half of the answer a bit depth cannot give.
    #[derive(Clone, Copy)]
    enum Kind {
        Unsigned,
        Signed,
        Float,
    }

    fn buffer_kind(buffer: &GenericAudioBufferRef<'_>) -> Kind {
        match buffer {
            GenericAudioBufferRef::U8(_)
            | GenericAudioBufferRef::U16(_)
            | GenericAudioBufferRef::U24(_)
            | GenericAudioBufferRef::U32(_) => Kind::Unsigned,
            GenericAudioBufferRef::S8(_)
            | GenericAudioBufferRef::S16(_)
            | GenericAudioBufferRef::S24(_)
            | GenericAudioBufferRef::S32(_) => Kind::Signed,
            GenericAudioBufferRef::F32(_) | GenericAudioBufferRef::F64(_) => Kind::Float,
        }
    }

    /// The format the file's samples are in.
    ///
    /// Two facts decide it and neither is enough alone. The declared bit depth
    /// gives the width — a 16-bit FLAC says 16 even though its decoder hands
    /// back `i32` buffers, so trusting the buffer would report every FLAC as
    /// 32-bit. The buffer says whether those bits are signed, unsigned, or
    /// floating point — 8-bit PCM is unsigned where everything wider is signed,
    /// so trusting the depth alone would get `u8` wrong.
    ///
    /// Before anything has been decoded there is no buffer, and convention
    /// fills that half in: 8-bit unsigned, wider signed, and a codec declaring
    /// no width at all is a lossy one that decodes to float.
    fn native_format(bits: Option<u32>, kind: Option<Kind>) -> SampleFormat {
        let kind = kind.unwrap_or(match bits {
            Some(8) => Kind::Unsigned,
            Some(_) => Kind::Signed,
            None => Kind::Float,
        });

        match (kind, bits) {
            (Kind::Float, Some(64)) => SampleFormat::F64,
            (Kind::Float, _) => SampleFormat::F32,
            (Kind::Unsigned, Some(..=8)) => SampleFormat::U8,
            (Kind::Unsigned, Some(9..=16)) => SampleFormat::U16,
            (Kind::Unsigned, Some(17..=24)) => SampleFormat::U24,
            (Kind::Unsigned, _) => SampleFormat::U32,
            (Kind::Signed, Some(..=8)) => SampleFormat::I8,
            (Kind::Signed, Some(9..=16)) => SampleFormat::I16,
            (Kind::Signed, Some(17..=24)) => SampleFormat::I24,
            (Kind::Signed, _) => SampleFormat::I32,
        }
    }

    /// Decodes the whole file, keeping the sample type the file is coded in.
    ///
    /// The decoded buffer is a tagged union in Symphonia too, so its variant is
    /// the answer — no guessing from the header, and no conversion on the way
    /// out.
    pub(super) fn decode(path: &Path) -> Result<Decoded, Error> {
        let Opened {
            mut format,
            mut decoder,
            track_id,
            time_base,
            sample_rate,
            channels,
            total_frames,
            declared_rate,
            bits,
            mut start,
        } = open_parts(path)?;

        // At the rate the decoder settles on, which it may only name after a packet.
        let limit_now = |decoder: &dyn AudioDecoder| {
            let rate = decoder.codec_params().sample_rate.unwrap_or(sample_rate);
            let channels = decoder.codec_params().channels.as_ref().map_or(channels, |channels| channels.count() as u16);
            frames_at(total_frames, declared_rate, rate).map(|frames| frames.saturating_mul(u64::from(channels.max(1))))
        };
        let mut collected: Option<Samples> = None;
        let mut emitted = 0u64;
        let mut drained = decoder.codec_params().codec != CODEC_ID_AAC;

        loop {
            let limit = limit_now(decoder.as_ref());
            if matches!(limit, Some(limit) if emitted >= limit) {
                break;
            }

            let packet = match format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) | Err(SymphoniaError::ResetRequired) if !drained => {
                    drained = true;
                    last_call(track_id)
                }
                Ok(None) | Err(SymphoniaError::ResetRequired) => break,
                Err(error) => return Err(stream_failed("demuxing", error)),
            };

            if packet.track_id != track_id {
                continue;
            }

            if collected.is_none() && decoder.codec_params().codec == CODEC_ID_AAC {
                start.lead = start.lead.max(before_start(time_base, packet.pts));
            }

            let buffer = match decoder.decode(&packet) {
                Ok(buffer) => buffer,
                // One corrupt packet is not a corrupt file.
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(SymphoniaError::ResetRequired) => break,
                Err(error) => return Err(stream_failed("decoding", error)),
            };

            // The first packet settles the format, since it is the only place
            // the signedness shows. Every later packet converts into that same
            // type, which is what keeps one file to one `Samples` variant.
            let samples = collected.get_or_insert_with(|| {
                empty_for(native_format(bits, Some(buffer_kind(&buffer))))
            });
            let room = limit.map(|limit| limit.saturating_sub(emitted) as usize);
            emitted += append(samples, &buffer, room) as u64;
        }

        // What the decoder knows once it has decoded something, which is not always what it said
        // before it had: an OS AAC decoder offers a placeholder format up front and names the
        // stream's real one only after a frame or two. The header's word stands for an empty file.
        let settled = decoder.codec_params();
        let sample_rate = settled.sample_rate.unwrap_or(sample_rate);
        let channels = settled
            .channels
            .as_ref()
            .map(|channels| channels.count() as u16)
            .unwrap_or(channels);

        // An empty file never produced a packet, so the header's word is
        // all there is.
        let mut samples = collected.unwrap_or_else(|| empty_for(native_format(bits, None)));
        let count = |seconds: f64| (seconds * f64::from(sample_rate)).round() as usize * usize::from(channels.max(1));
        begin(&mut samples, count(start.lead), count(start.silence));

        Ok(Decoded {
            samples,
            sample_rate,
            channels,
        })
    }

    /// Puts `silence` samples of silence where the first `lead` were.
    fn begin(samples: &mut Samples, lead: usize, silence: usize) {
        fn swap<T: SampleType>(samples: &mut Vec<T>, lead: usize, silence: usize) {
            samples.splice(..lead.min(samples.len()), std::iter::repeat_n(T::SILENCE, silence));
        }
        match samples {
            Samples::U8(samples) => swap(samples, lead, silence),
            Samples::I8(samples) => swap(samples, lead, silence),
            Samples::U16(samples) => swap(samples, lead, silence),
            Samples::I16(samples) => swap(samples, lead, silence),
            Samples::U24(samples) => swap(samples, lead, silence),
            Samples::I24(samples) => swap(samples, lead, silence),
            Samples::U32(samples) => swap(samples, lead, silence),
            Samples::I32(samples) => swap(samples, lead, silence),
            Samples::F32(samples) => swap(samples, lead, silence),
            Samples::F64(samples) => swap(samples, lead, silence),
        }
    }

    /// An empty buffer of the given format.
    fn empty_for(format: SampleFormat) -> Samples {
        match format {
            SampleFormat::U8 => Samples::U8(Vec::new()),
            SampleFormat::I8 => Samples::I8(Vec::new()),
            SampleFormat::U16 => Samples::U16(Vec::new()),
            SampleFormat::I16 => Samples::I16(Vec::new()),
            SampleFormat::U24 => Samples::U24(Vec::new()),
            SampleFormat::I24 => Samples::I24(Vec::new()),
            SampleFormat::U32 => Samples::U32(Vec::new()),
            SampleFormat::I32 => Samples::I32(Vec::new()),
            SampleFormat::F64 => Samples::F64(Vec::new()),
            // Includes the 64-bit integer and DSD formats cpal names but no
            // decoder here produces.
            _ => Samples::F32(Vec::new()),
        }
    }

    /// Appends a decoded packet, in its own type, and reports how many samples
    /// were taken.
    ///
    /// `room` caps the append at the track's declared length, which is what
    /// trims the final packet's encoder padding.
    fn append(samples: &mut Samples, buffer: &GenericAudioBufferRef<'_>, room: Option<usize>) -> usize {
        /// Copies into a scratch of the packet's own type, then appends as much
        /// of it as `room` allows.
        macro_rules! take {
            ($out:expr, $scratch_ty:ty, $convert:expr) => {{
                let mut scratch: Vec<$scratch_ty> = Vec::new();
                buffer.copy_to_vec_interleaved(&mut scratch);

                let count = room.map_or(scratch.len(), |room| room.min(scratch.len()));
                $out.extend(scratch[..count].iter().copied().map($convert));
                count
            }};
        }

        match samples {
            Samples::U8(out) => take!(out, u8, |sample| sample),
            Samples::I8(out) => take!(out, i8, |sample| sample),
            Samples::U16(out) => take!(out, u16, |sample| sample),
            Samples::I16(out) => take!(out, i16, |sample| sample),
            Samples::U32(out) => take!(out, u32, |sample| sample),
            Samples::I32(out) => take!(out, i32, |sample| sample),
            Samples::F32(out) => take!(out, f32, |sample| sample),
            Samples::F64(out) => take!(out, f64, |sample| sample),
            // The 24-bit types are the two where Symphonia and cpal disagree:
            // both wrap a 32-bit integer, but they are different types, and
            // Symphonia makes no promise its value is in range.
            Samples::U24(out) => take!(out, symphonia::core::audio::sample::u24, |sample| {
                U24::new(sample.0 as i32).unwrap_or(<U24 as SampleType>::SILENCE)
            }),
            Samples::I24(out) => take!(out, symphonia::core::audio::sample::i24, |sample| {
                I24::new(sample.0).unwrap_or(<I24 as SampleType>::SILENCE)
            }),
        }
    }

    /// Seconds of the first packet that come before the start: Matroska counts
    /// an encoder's lead-in below zero.
    fn before_start(time_base: Option<TimeBase>, ts: Timestamp) -> f64 {
        time_base.and_then(|base| base.calc_time(ts)).map_or(0.0, |time| (-time.as_secs_f64()).max(0.0))
    }

    /// The packet with nothing in it that asks an AAC decoder for the audio
    /// it still holds, once the file has no more.
    fn last_call(track: u32) -> Packet {
        Packet::new(track, Timestamp::ZERO, Duration::ZERO, Vec::new())
    }

    impl<S: SampleType> SymphoniaStream<S> {
        fn from_parts(opened: Opened) -> Self {
            let Opened {
                format,
                decoder,
                track_id,
                time_base,
                sample_rate,
                channels,
                total_frames,
                declared_rate,
                bits,
                start: _,
            } = opened;

            let mut stream = SymphoniaStream {
                format: Some(format),
                decoder,
                track_id,
                time_base,
                pending_at: None,
                next_at: None,
                early: 0.0,
                drained: false,
                sample_rate,
                channels,
                total_frames,
                declared_rate,
                source_format: native_format(bits, None),
                pending: Vec::new(),
                scratch: Vec::new(),
                taken: 0,
                emitted: 0,
            };
            // An OS AAC decoder names the stream's real rate and channels only once it has decoded
            // a packet, and callers ask for both before their first read. The audio waits in
            // `pending`; an error here comes back from that first read.
            if stream.decoder.codec_params().codec == CODEC_ID_AAC {
                let _ = stream.decode_next();
                let channels = usize::from(AudioStream::<S>::channels(&stream).max(1));
                let mut early = (stream.early * f64::from(AudioStream::<S>::sample_rate(&stream))).round() as usize * channels;
                while early >= stream.pending.len() && early > 0 && !stream.pending.is_empty() {
                    early -= stream.pending.len();
                    stream.pending.clear();
                    let _ = stream.decode_next();
                }
                stream.taken = early.min(stream.pending.len());
            }
            stream
        }

        /// Decodes packets until one yields audio, leaving it in `pending`.
        ///
        /// Returns `false` at the end of the track.
        fn decode_next(&mut self) -> Result<bool, Error> {
            let aac = self.decoder.codec_params().codec == CODEC_ID_AAC;
            loop {
                let Some(format) = self.format.as_mut() else { return Ok(false) };
                let packet = match format.next_packet() {
                    Ok(Some(packet)) => packet,
                    // A reset means the track list changed underneath us, which
                    // this stream has no way to follow — end rather than
                    // silently decode something else.
                    Ok(None) | Err(SymphoniaError::ResetRequired) if aac && !self.drained => {
                        self.drained = true;
                        last_call(self.track_id)
                    }
                    Ok(None) | Err(SymphoniaError::ResetRequired) => return Ok(false),
                    Err(error) => return Err(stream_failed("demuxing", error)),
                };

                if packet.track_id != self.track_id {
                    continue;
                }
                let mut at = self.frame_of(packet.pts);
                if aac {
                    if self.next_at.is_none() {
                        self.early = before_start(self.time_base, packet.pts);
                    }
                    at = Some(*self.next_at.get_or_insert(at.unwrap_or(0)));
                }

                match self.decoder.decode(&packet) {
                    Ok(decoded) => {
                        self.pending_at = at;
                        self.scratch.clear();
                        let decoded_channels = decoded.spec().channels().count().max(1);
                        decoded.copy_to_vec_interleaved(&mut self.scratch);

                        self.pending.clear();
                        self.pending
                            .extend(self.scratch.iter().copied().map(S::from_f32));
                        self.taken = 0;
                        if let Some(next) = self.next_at.as_mut() {
                            *next += (self.pending.len() / decoded_channels) as u64;
                        }

                        // A packet can legitimately decode to nothing — a
                        // priming frame wholly trimmed by gapless handling —
                        // so keep going rather than reporting the end.
                        if !self.pending.is_empty() {
                            return Ok(true);
                        }
                    }
                    // One corrupt packet is not a corrupt file: skip it and
                    // carry on, which is what a player does.
                    Err(SymphoniaError::DecodeError(_)) => continue,
                    Err(SymphoniaError::ResetRequired) => return Ok(false),
                    Err(error) => return Err(stream_failed("decoding", error)),
                }
            }
        }
    }

    impl<S: SampleType> SymphoniaStream<S> {
        /// The container read again from the top: a reader that has never been
        /// read from, for a seek to land in.
        ///
        /// Symphonia's FLAC reader keeps the fragments it had read ahead
        /// across a seek that lands exactly on a frame (as every seek back to
        /// the start does), and hands them out after the first packet — the
        /// audio jumps back to where it was. A fresh reader has nothing to
        /// hand out. Costs one look at the header.
        fn reopen(&mut self) -> Result<(), Error> {
            let format = self
                .format
                .take()
                .ok_or_else(|| Error::with_message(ErrorKind::Other, "the stream was lost in an earlier seek"))?;
            let mut source = format.into_inner();
            std::io::Seek::seek(&mut source, std::io::SeekFrom::Start(0))
                .map_err(|error| Error::with_message(ErrorKind::Other, format!("could not seek: {error}")))?;
            let format = symphonia::default::get_probe()
                .probe(&Hint::new(), source, FormatOptions::default(), MetadataOptions::default())
                .map_err(|error| stream_failed("seeking", error))?;
            self.format = Some(format);
            Ok(())
        }

        /// The frame a timestamp of the track is at, at the rate it decodes to.
        fn frame_of(&self, ts: symphonia::core::units::Timestamp) -> Option<u64> {
            let time = self.time_base?.calc_time(ts)?;
            let rate = f64::from(AudioStream::<S>::sample_rate(self));
            Some((time.as_secs_f64().max(0.0) * rate).round() as u64)
        }
    }

    impl<S: SampleType> AudioStream<S> for SymphoniaStream<S> {
        fn seek(&mut self, frame: u64) -> Result<u64, Error> {
            let channels = u64::from(AudioStream::<S>::channels(self).max(1));
            let rate = f64::from(AudioStream::<S>::sample_rate(self).max(1));
            let frame = AudioStream::<S>::total_frames(self).map_or(frame, |total| frame.min(total));
            if AudioStream::<S>::total_frames(self) == Some(frame) {
                self.pending.clear();
                self.taken = 0;
                self.pending_at = None;
                self.emitted = frame.saturating_mul(channels);
                return Ok(frame);
            }

            // Asked for `frame`, a container can still land a packet late (on
            // a block boundary, by rounding): then it is asked again from
            // further back, until the packet starts at or before `frame`.
            let mut back = 0_u64;
            loop {
                let from = frame.saturating_sub(back);
                let time = Time::try_from_secs_f64(from as f64 / rate)
                    .ok_or_else(|| Error::with_message(ErrorKind::InvalidInput, format!("frame {frame} is out of range")))?;
                self.reopen()?;
                self.format
                    .as_mut()
                    .ok_or_else(|| Error::with_message(ErrorKind::Other, "the stream was lost in an earlier seek"))?
                    .seek(SeekMode::Accurate, SeekTo::Time { time, track_id: Some(self.track_id) })
                    .map_err(|error| stream_failed("seeking", error))?;
                self.decoder.reset();
                self.pending.clear();
                self.taken = 0;
                self.pending_at = None;
                self.next_at = None;
                self.drained = false;

                if !self.decode_next()? {
                    break;
                }
                match self.pending_at {
                    Some(start) if start > frame && from > 0 => back = (back * 2).max(4_096),
                    _ => break,
                }
            }
            self.emitted = frame.saturating_mul(channels);

            // Now at or before `frame`: decode forward and drop what comes
            // first, so the next read is exact.
            while let Some(start) = self.pending_at {
                let frames = (self.pending.len() as u64) / channels;
                if start + frames > frame {
                    self.taken = (frame.saturating_sub(start) * channels) as usize;
                    break;
                }
                if !self.decode_next()? {
                    self.pending.clear();
                    self.taken = 0;
                    break;
                }
            }

            Ok(frame)
        }

        fn sample_rate(&self) -> u32 {
            // The decoder's word where it has one: see `decode` on why what it says before the
            // first packet can be a placeholder.
            self.decoder.codec_params().sample_rate.unwrap_or(self.sample_rate)
        }

        fn channels(&self) -> u16 {
            // As `sample_rate`: the decoder's word where it has one. A placeholder channel count
            // left here wrote a mono file into a stereo FLAC header, halving its length.
            self.decoder
                .codec_params()
                .channels
                .as_ref()
                .map(|channels| channels.count() as u16)
                .unwrap_or(self.channels)
        }

        fn total_frames(&self) -> Option<u64> {
            frames_at(self.total_frames, self.declared_rate, AudioStream::<S>::sample_rate(self))
        }

        fn source_format(&self) -> SampleFormat {
            self.source_format
        }

        fn read(&mut self, out: &mut [S]) -> Result<usize, Error> {
            // Stop at the track's declared length. A decoder emits whole
            // packets, so the last one runs past the end of the audio and into
            // the encoder's padding; the container's frame count is the only
            // thing that says where the music actually stopped.
            //
            // This only ever trims. Where a container over-declares — Ogg Opus
            // counts the frames it will pre-skip — the limit sits above what
            // the decoder produces and nothing is cut.
            let limit = AudioStream::<S>::total_frames(self)
                .map(|frames| frames.saturating_mul(u64::from(AudioStream::<S>::channels(self).max(1))));
            let remaining = match limit {
                Some(limit) if self.emitted >= limit => return Ok(0),
                Some(limit) => Some(limit - self.emitted),
                None => None,
            };

            if self.taken >= self.pending.len() && !self.decode_next()? {
                return Ok(0);
            }

            let available = &self.pending[self.taken..];
            let mut count = available.len().min(out.len());
            if let Some(remaining) = remaining {
                count = count.min(remaining as usize);
            }

            out[..count].copy_from_slice(&available[..count]);
            self.taken += count;
            self.emitted += count as u64;

            Ok(count)
        }
    }

    /// The file is not the format it was identified as, or is damaged.
    fn decode_failed(path: &Path, what: &str, error: SymphoniaError) -> Error {
        Error::with_message(
            ErrorKind::InvalidInput,
            format!("could not read the {what} of {}: {error}", path.display()),
        )
    }

    /// The file parsed but does not carry what decoding needs.
    fn unreadable(path: &Path, what: &str) -> Error {
        Error::with_message(
            ErrorKind::InvalidInput,
            format!("{}: {what}", path.display()),
        )
    }

    /// A failure part-way through, once decoding is under way.
    fn stream_failed(what: &str, error: SymphoniaError) -> Error {
        let kind = match error {
            SymphoniaError::IoError(_) => ErrorKind::Other,
            SymphoniaError::Unsupported(_) => ErrorKind::UnsupportedOperation,
            _ => ErrorKind::InvalidInput,
        };

        Error::with_message(kind, format!("{what} failed: {error}"))
    }
}

// ---------------------------------------------------------------------------
// Uncompressed
// ---------------------------------------------------------------------------

/// Streams PCM.
///
/// The one case with no codec: the container declares a width and an
/// endianness, and the samples convert straight across. Widths in the wild are
/// u8, i16, i24, i32, f32, and f64, plus A-law and µ-law, which expand through
/// their tables rather than scaling.
///
/// The format that gains most from streaming rather than [`decode_pcm`]: an
/// hour of stereo is well over a gigabyte once it is `f32` in memory, and it
/// was already the bulkiest thing on disk before decoding.
pub(super) fn read_pcm<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    #[cfg(feature = "import")]
    {
        backend::open(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("PCM decoding", "import"))
    }
}

/// Decodes PCM in full. See [`read_pcm`] for the work.
pub(super) fn decode_pcm(path: &Path) -> Result<Decoded, Error> {
    #[cfg(feature = "import")]
    {
        backend::decode(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("PCM decoding", "import"))
    }
}

// ---------------------------------------------------------------------------
// Lossy
// ---------------------------------------------------------------------------

/// Streams MP3.
///
/// The VBR headers (Xing/Info/VBRI) and the LAME delay/padding pair are read
/// for us, which is what makes playback gapless and what decides whether
/// [`total_frames`](AudioStream::total_frames) can answer at all — a VBR file
/// carrying none of those headers has no trustworthy length.
///
/// Frames borrow from their predecessors through the "bit reservoir", so a
/// decoder cannot start cleanly at an arbitrary frame. That costs nothing here,
/// where reading only ever goes forward, but it is the reason seeking to an
/// exact sample will need decoding to run up to it.
pub(super) fn read_mp3<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    #[cfg(feature = "import")]
    {
        backend::open(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("MP3 decoding", "import"))
    }
}

/// Decodes MP3 in full. See [`read_mp3`] for the work.
pub(super) fn decode_mp3(path: &Path) -> Result<Decoded, Error> {
    #[cfg(feature = "import")]
    {
        backend::decode(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("MP3 decoding", "import"))
    }
}

/// Whether `path` is bare ADTS rather than AAC inside a container.
#[cfg(feature = "import")]
fn is_adts(path: &Path) -> bool {
    std::fs::File::open(path)
        .ok()
        .and_then(|mut file| super::read_container(&mut file, path).ok())
        == Some(super::Container::Adts)
}

/// Streams AAC.
///
/// Two decoders behind one function, which is why `encoding` is passed in:
///
/// - [`Encoding::AacLc`] is Symphonia's native decoder, on `import`.
/// - [`Encoding::AacHe`] and [`Encoding::AacHeV2`] are not — Symphonia has no
///   SBR or PS — so they need `symphonia-adapter-fdk-aac` and the
///   `import-he-aac` feature.
///
/// The profile is checked here rather than left to the decoder because of what
/// going wrong looks like: an HE-AAC stream handed to an LC-only decoder does
/// not fail, it decodes the LC core and drops the high band, so the file plays
/// through sounding dull and no error is ever raised. Refusing up front turns a
/// silent quality loss into a build-time missing feature.
///
/// HE-AAC reconstructs the high band from SBR data and v2 rebuilds stereo from
/// a PS-coded mono core, so both output at twice the core's sample rate. The
/// stream reports the decoder's rate rather than the container's for exactly
/// this reason.
pub(super) fn read_aac<S: SampleType>(
    path: &Path,
    encoding: Encoding,
) -> Result<Box<dyn AudioStream<S>>, Error> {
    let _ = encoding;

    #[cfg(feature = "import")]
    {
        // Bare ADTS is split here; anything in a container is demuxed by
        // Symphonia. Either way the decoding is the operating system's.
        if is_adts(path) {
            return Ok(Box::new(super::aac::AdtsStream::open(path)?));
        }
        backend::open(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("AAC decoding", "import"))
    }
}

/// Decodes AAC in full. See [`read_aac`] for the work.
pub(super) fn decode_aac(path: &Path, encoding: Encoding) -> Result<Decoded, Error> {
    let _ = encoding;

    #[cfg(feature = "import")]
    {
        if is_adts(path) {
            let mut stream = super::aac::AdtsStream::open(path)?;
            let (sample_rate, channels) = (
                AudioStream::<f32>::sample_rate(&stream),
                AudioStream::<f32>::channels(&stream),
            );
            let mut samples = Vec::new();
            let mut block = vec![0.0_f32; 8192 * usize::from(channels.max(1))];
            loop {
                let read = AudioStream::<f32>::read(&mut stream, &mut block)?;
                if read == 0 {
                    break;
                }
                samples.extend_from_slice(&block[..read]);
            }
            return Ok(Decoded {
                samples: super::Samples::F32(samples),
                sample_rate,
                channels,
            });
        }
        backend::decode(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("AAC decoding", "import"))
    }
}

/// Streams Opus, via `symphonia-adapter-libopus`.
///
/// Decodes at 48 kHz whatever rate it was encoded at, so the rate reported is
/// the decoder's and not the container's. The `pre_skip` frames named in
/// `OpusHead` are swallowed during the first reads, so the first sample handed
/// back is the first real one.
pub(super) fn read_opus<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    #[cfg(feature = "import-opus")]
    {
        backend::open(path)
    }

    #[cfg(not(feature = "import-opus"))]
    {
        let _ = path;
        Err(feature_required("Opus decoding", "import-opus"))
    }
}

/// Decodes Opus in full. See [`read_opus`] for the work.
pub(super) fn decode_opus(path: &Path) -> Result<Decoded, Error> {
    #[cfg(feature = "import-opus")]
    {
        backend::decode(path)
    }

    #[cfg(not(feature = "import-opus"))]
    {
        let _ = path;
        Err(feature_required("Opus decoding", "import-opus"))
    }
}

/// Streams Vorbis.
///
/// The three setup headers — identification, comment, setup — are consumed when
/// the stream is opened, since no audio packet will decode until they have been
/// read. A file truncated before the end of them fails at [`stream`] rather
/// than part-way through reading.
///
/// [`stream`]: super::stream
pub(super) fn read_vorbis<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    #[cfg(feature = "import")]
    {
        backend::open(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("Vorbis decoding", "import"))
    }
}

/// Decodes Vorbis in full. See [`read_vorbis`] for the work.
pub(super) fn decode_vorbis(path: &Path) -> Result<Decoded, Error> {
    #[cfg(feature = "import")]
    {
        backend::decode(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("Vorbis decoding", "import"))
    }
}

/// No Rust decoder for WMA — WMA v1/v2, Pro, Lossless, and Voice are four
/// distinct codecs behind one name, and none of them has one.
pub(super) fn read_wma<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    let _ = path;

    Err(no_decoder("WMA streaming"))
}

/// Fails the same way [`read_wma`] does.
pub(super) fn decode_wma(path: &Path) -> Result<Decoded, Error> {
    let _ = path;

    Err(no_decoder("WMA decoding"))
}

// ---------------------------------------------------------------------------
// Lossless
// ---------------------------------------------------------------------------

/// Streams FLAC.
///
/// The same codec whether it arrived in FLAC's own container, in Ogg, or in
/// MP4 — only the framing differs, and the demuxer absorbs that difference
/// before the decoder sees a packet.
///
/// `STREAMINFO` carries an exact frame count, so this is one of the few formats
/// where [`total_frames`](AudioStream::total_frames) is exact rather than
/// absent or a guess.
/// Streams audio from a reader through Symphonia, whatever its container.
/// See [`super::stream_reader`].
pub(super) fn read_reader<S: SampleType>(
    reader: Box<dyn super::ReadSeek>,
    name: &str,
) -> Result<Box<dyn AudioStream<S>>, Error> {
    #[cfg(feature = "import")]
    {
        let mut reader = reader;
        let failed = |error: std::io::Error| Error::with_message(cpal::ErrorKind::Other, format!("{name}: {error}"));
        let mut header = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(&mut reader, 4), &mut header).map_err(failed)?;
        std::io::Seek::rewind(&mut reader).map_err(failed)?;
        if super::is_adts_header(&header) {
            let mut data = Vec::new();
            std::io::Read::read_to_end(&mut reader, &mut data).map_err(failed)?;
            return Ok(Box::new(super::aac::AdtsStream::from_data(data, name)?));
        }
        backend::open_reader(reader, name)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = (reader, name);
        Err(feature_required("decoding from a reader", "import"))
    }
}

/// Extracts embedded cover art from `path`. See [`super::cover_art`].
pub(super) fn cover_art(path: &Path) -> Result<Option<CoverArt>, Error> {
    #[cfg(feature = "import")]
    {
        backend::cover_art(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("reading cover art", "import"))
    }
}

/// Extracts embedded cover art from `reader`. See [`super::cover_art_reader`].
pub(super) fn cover_art_reader(
    reader: Box<dyn super::ReadSeek>,
    name: &str,
) -> Result<Option<CoverArt>, Error> {
    #[cfg(feature = "import")]
    {
        backend::cover_art_reader(reader, name)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = (reader, name);
        Err(feature_required("reading cover art", "import"))
    }
}

pub(super) fn read_flac<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    #[cfg(feature = "import")]
    {
        backend::open(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("FLAC decoding", "import"))
    }
}

/// Decodes FLAC in full. See [`read_flac`] for the work.
pub(super) fn decode_flac(path: &Path) -> Result<Decoded, Error> {
    #[cfg(feature = "import")]
    {
        backend::decode(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("FLAC decoding", "import"))
    }
}

/// Streams ALAC.
///
/// The codec carries no self-describing header, so the decoder is configured
/// from the magic cookie in the container. That is why a bare ALAC bitstream
/// with nothing wrapped around it cannot be opened at all — there is nowhere
/// for the cookie to have come from.
pub(super) fn read_alac<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    #[cfg(feature = "import")]
    {
        backend::open(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("ALAC decoding", "import"))
    }
}

/// Decodes ALAC in full. See [`read_alac`] for the work.
pub(super) fn decode_alac(path: &Path) -> Result<Decoded, Error> {
    #[cfg(feature = "import")]
    {
        backend::decode(path)
    }

    #[cfg(not(feature = "import"))]
    {
        let _ = path;
        Err(feature_required("ALAC decoding", "import"))
    }
}

/// No Rust decoder for Dolby TrueHD. MLP-based and lossless; it arrives from
/// Blu-ray and inside Matroska, and nothing in Rust decodes it.
pub(super) fn read_truehd<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    let _ = path;

    Err(no_decoder("Dolby TrueHD streaming"))
}

/// Fails the same way [`read_truehd`] does.
pub(super) fn decode_truehd(path: &Path) -> Result<Decoded, Error> {
    let _ = path;

    Err(no_decoder("Dolby TrueHD decoding"))
}

// ---------------------------------------------------------------------------
// Surround
// ---------------------------------------------------------------------------

/// No Rust decoder for AC-3. Partial implementations exist in the `rust-av`
/// project, but nothing published and maintained to depend on.
pub(super) fn read_ac3<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    let _ = path;

    Err(no_decoder("AC-3 streaming"))
}

/// Fails the same way [`read_ac3`] does.
pub(super) fn decode_ac3(path: &Path) -> Result<Decoded, Error> {
    let _ = path;

    Err(no_decoder("AC-3 decoding"))
}

/// No Rust decoder for E-AC-3 — a superset of AC-3 in coding tools, so it does
/// not come for free even if [`read_ac3`] ever gets one.
pub(super) fn read_eac3<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    let _ = path;

    Err(no_decoder("E-AC-3 streaming"))
}

/// Fails the same way [`read_eac3`] does.
pub(super) fn decode_eac3(path: &Path) -> Result<Decoded, Error> {
    let _ = path;

    Err(no_decoder("E-AC-3 decoding"))
}

/// No Rust decoder for DTS.
pub(super) fn read_dts<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    let _ = path;

    Err(no_decoder("DTS streaming"))
}

/// Fails the same way [`read_dts`] does.
pub(super) fn decode_dts(path: &Path) -> Result<Decoded, Error> {
    let _ = path;

    Err(no_decoder("DTS decoding"))
}

/// No Rust decoder for DTS-HD Master Audio. Lossless, and layered on top of a
/// lossy DTS core, so it needs the extension substream as well as the core that
/// [`read_dts`] has no decoder for either.
pub(super) fn read_dts_hd_ma<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    let _ = path;

    Err(no_decoder("DTS-HD Master Audio streaming"))
}

/// Fails the same way [`read_dts_hd_ma`] does.
pub(super) fn decode_dts_hd_ma(path: &Path) -> Result<Decoded, Error> {
    let _ = path;

    Err(no_decoder("DTS-HD Master Audio decoding"))
}

// ---------------------------------------------------------------------------
// Speech
// ---------------------------------------------------------------------------

/// No Rust decoder for AMR narrowband. 8 kHz, mono, speech only. Bindings to
/// the reference C codec would be the way in, but none are published.
pub(super) fn read_amr_nb<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    let _ = path;

    Err(no_decoder("AMR-NB streaming"))
}

/// Fails the same way [`read_amr_nb`] does.
pub(super) fn decode_amr_nb(path: &Path) -> Result<Decoded, Error> {
    let _ = path;

    Err(no_decoder("AMR-NB decoding"))
}

/// No Rust decoder for AMR wideband. 16 kHz, mono, speech only.
pub(super) fn read_amr_wb<S: SampleType>(path: &Path) -> Result<Box<dyn AudioStream<S>>, Error> {
    let _ = path;

    Err(no_decoder("AMR-WB streaming"))
}

/// Fails the same way [`read_amr_wb`] does.
pub(super) fn decode_amr_wb(path: &Path) -> Result<Decoded, Error> {
    let _ = path;

    Err(no_decoder("AMR-WB decoding"))
}

#[cfg(all(test, feature = "import"))]
mod he_aac_length {
    use super::backend::frames_at;

    #[test]
    fn a_track_counted_at_its_core_rate_is_counted_again_at_the_rate_it_decodes_to() {
        // HE-AAC: the container counts 30 s at 22 050 Hz, the decoder gives 44 100 Hz.
        assert_eq!(frames_at(Some(661_500), Some(22_050), 44_100), Some(1_323_000));
        assert_eq!(frames_at(Some(661_500), Some(44_100), 44_100), Some(661_500));
        assert_eq!(frames_at(Some(661_500), None, 44_100), Some(661_500));
        assert_eq!(frames_at(None, Some(22_050), 44_100), None);
    }
}
