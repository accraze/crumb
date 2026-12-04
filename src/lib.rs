//! An 8-bit sampler in the spirit of Amiga trackers.
//!
//! The crunch: each voice reads the sample like the Amiga's Paula chip would. It steps through
//! the sample at one of the 36 ProTracker playback rates, rounds every step to 8 bits and holds that
//! value until the next step (no interpolation, no anti-alias filter). The rate sets how crunchy it
//! is; playing higher notes speeds the steps up, so pitch and crunch move together like on a tracker.
//!
//! Modes:
//! - Sample: the sample is spread across the keyboard around middle C, 16 voices.
//! - Slice: the sample is cut into equal slices, slice 0 on middle C and up from there. Mono.

use nih_plug::prelude::*;
use nih_plug_egui::EguiState;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

mod editor;

const VOICES: usize = 16;
const ROOT: i32 = 60;
/// Note number for the browser's audition voice; MIDI never sends it, so no note-off can cut it
const AUDITION_NOTE: u8 = 255;
/// Columns of min/max pairs kept for drawing the waveform
const PEAKS: usize = 1024;
/// Gate fade-in floor in seconds, so a zero Attack still doesn't click
const MIN_ATTACK: f32 = 0.001;
const ENV_FLOOR: f32 = 1e-5;

/// Paula's PAL clock; a period of N gives a playback rate of PAL_CLOCK / N
const PAL_CLOCK: f32 = 3_546_895.0;
/// ProTracker note periods, C-1 to B-3
#[rustfmt::skip]
const PERIODS: [u16; 36] = [
    856, 808, 762, 720, 678, 640, 604, 570, 538, 508, 480, 453,
    428, 404, 381, 360, 339, 320, 302, 285, 269, 254, 240, 226,
    214, 202, 190, 180, 170, 160, 151, 143, 135, 127, 120, 113,
];
const NOTE_NAMES: [&str; 12] = [
    "C-", "C#", "D-", "D#", "E-", "F-", "F#", "G-", "G#", "A-", "A#", "B-",
];

fn paula_rate(index: i32) -> f32 {
    PAL_CLOCK / PERIODS[index.clamp(0, 35) as usize] as f32
}

/// Tracker name of a rate, "C-1" to "B-3".
fn rate_note(index: i32) -> String {
    let i = index.clamp(0, 35) as usize;
    format!("{}{}", NOTE_NAMES[i % 12], i / 12 + 1)
}

/// Reads typed Rate text: a tracker note ("C-3", also the displayed "C-3 16574 Hz") or a number
/// in Hz, which picks the nearest rate.
fn parse_rate(text: &str) -> Option<i32> {
    let text = text.trim();
    let first = text.split_whitespace().next()?.to_uppercase();
    if let Some(i) = (0..36).find(|&i| rate_note(i) == first) {
        return Some(i);
    }
    let hz: f32 = text
        .trim_end_matches(|c: char| c.is_alphabetic() || c == ' ')
        .parse()
        .ok()?;
    (0..36).min_by(|&a, &b| {
        (paula_rate(a) - hz)
            .abs()
            .total_cmp(&(paula_rate(b) - hz).abs())
    })
}

#[derive(Enum, PartialEq, Clone, Copy, Debug)]
pub enum SliceBy {
    Equal,
    Hits,
}

#[derive(Enum, PartialEq, Clone, Copy, Debug)]
enum Mode {
    Sample,
    Slice,
}

/// A loaded sample, mixed to mono at its file's own rate.
pub struct Sample {
    pub path: String,
    pub data: Vec<f32>,
    pub rate: f32,
    /// (min, max) per drawing column
    pub peaks: Vec<(f32, f32)>,
    /// Hit candidates found at load time: (start, how many dB the level jumped), in order
    pub hits: Vec<(usize, f32)>,
}

/// Decodes a WAV file. Runs on the GUI thread or in `initialize()`, never on the audio thread.
// shortcut: WAV only (hound), add symphonia if mp3/flac/8svx loading is wanted
pub fn load_wav(path: &Path) -> Result<Sample, String> {
    let mut reader = hound::WavReader::open(path).map_err(|e| e.to_string())?;
    let spec = reader.spec();
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>(),
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()
        }
    }
    .map_err(|e| e.to_string())?;
    let ch = spec.channels.max(1) as usize;
    let data: Vec<f32> = raw
        .chunks(ch)
        .map(|f| f.iter().sum::<f32>() / ch as f32)
        .collect();
    if data.is_empty() {
        return Err("the file has no audio".into());
    }
    let peaks = (0..PEAKS)
        .map(|i| {
            let a = i * data.len() / PEAKS;
            let b = ((i + 1) * data.len() / PEAKS).max(a + 1).min(data.len());
            data[a.min(b - 1)..b]
                .iter()
                .fold((0.0f32, 0.0f32), |(lo, hi), &x| (lo.min(x), hi.max(x)))
        })
        .collect();
    Ok(Sample {
        path: path.to_string_lossy().into_owned(),
        rate: spec.sample_rate as f32,
        peaks,
        hits: find_hits(&data, spec.sample_rate as f32),
        data,
    })
}

/// Rounds to signed 8 bits, like a sample stored for Paula.
fn crunch(x: f32) -> f32 {
    (x * 128.0).round().clamp(-128.0, 127.0) / 128.0
}

/// Start and end (in samples) of slice `index` of `count` equal slices.
fn slice_range(len: usize, index: usize, count: usize) -> (usize, usize) {
    (len * index / count, len * (index + 1) / count)
}

/// Loudness is measured in chunks of this many samples (about 6 ms at 44.1 kHz)
const HOP: usize = 256;
/// Hits closer together than this count as one
const MIN_GAP: f32 = 0.05;
/// Quietest jump kept as a candidate, and the jump needed at Sensitivity 0
const MIN_JUMP_DB: f32 = 2.0;
const MAX_JUMP_DB: f32 = 24.0;
const MAX_SLICES: usize = 64;

/// Finds places where the level jumps up: each chunk's dB rise over the chunk before, kept where
/// it's the biggest rise within `MIN_GAP` either side.
// shortcut: broadband energy only, so soft hats under a loud pad can be missed; add spectral flux if so
fn find_hits(data: &[f32], rate: f32) -> Vec<(usize, f32)> {
    let db: Vec<f32> = data
        .chunks(HOP)
        .map(|c| {
            let power = c.iter().map(|x| x * x).sum::<f32>() / c.len() as f32;
            (10.0 * power.max(1e-12).log10()).max(-60.0)
        })
        .collect();
    let rise: Vec<f32> = (0..db.len())
        .map(|i| {
            if i == 0 {
                0.0
            } else {
                (db[i] - db[i - 1]).max(0.0)
            }
        })
        .collect();
    let gap = ((MIN_GAP * rate) as usize / HOP).max(1);
    (1..rise.len())
        .filter(|&i| {
            rise[i] >= MIN_JUMP_DB
                && rise[i.saturating_sub(gap)..i].iter().all(|&r| r < rise[i])
                && rise[i + 1..(i + gap + 1).min(rise.len())]
                    .iter()
                    .all(|&r| r <= rise[i])
        })
        // A hit starting mid-chunk is split over two chunks: start at the first so the attack stays,
        // and measure the whole jump across the neighbours
        .map(|i| {
            let start = if rise[i - 1] >= 1.0 { i - 1 } else { i };
            (
                start * HOP,
                rise[i - 1..(i + 2).min(rise.len())].iter().sum(),
            )
        })
        // The sample start is always slice 1, so drop hits right on top of it
        .filter(|&(pos, _)| pos >= gap * HOP)
        .collect()
}

/// Sensitivity 0..1 to the dB jump a candidate needs to become a slice.
pub fn hit_threshold(sensitivity: f32) -> f32 {
    MAX_JUMP_DB - (MAX_JUMP_DB - MIN_JUMP_DB) * sensitivity
}

/// Slice starts in Hits mode: the sample start, then every hit at least `threshold` dB strong.
pub fn hit_starts(hits: &[(usize, f32)], threshold: f32) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(0)
        .chain(hits.iter().filter(move |h| h.1 >= threshold).map(|h| h.0))
        .take(MAX_SLICES)
}

/// Start and end of slice `index` in Hits mode, if there are that many slices.
fn hit_range(
    hits: &[(usize, f32)],
    threshold: f32,
    len: usize,
    index: usize,
) -> Option<(usize, usize)> {
    let mut starts = hit_starts(hits, threshold).skip(index);
    let a = starts.next()?;
    Some((a, starts.next().unwrap_or(len)))
}

/// Hands samples from the GUI to the audio thread without the audio thread ever freeing one.
#[derive(Default)]
pub struct Shared {
    /// Set by the GUI, taken by the audio thread
    pending: Mutex<Option<Arc<Sample>>>,
    /// The sample the audio thread replaced; the GUI frees it on the next load
    trash: Mutex<Option<Arc<Sample>>>,
    /// What the GUI draws
    pub display: Mutex<Option<Arc<Sample>>>,
    /// Play the pending sample once when it's swapped in (browser auto-play)
    audition: AtomicBool,
}

impl Shared {
    /// Called from the GUI after loading a file.
    pub fn offer(&self, sample: Sample, audition: bool) {
        let sample = Arc::new(sample);
        self.trash.lock().unwrap().take();
        let mut pending = self.pending.lock().unwrap();
        *pending = Some(sample.clone());
        self.audition.store(audition, Ordering::Relaxed);
        drop(pending);
        *self.display.lock().unwrap() = Some(sample);
    }
}

#[derive(Clone, Copy, Default)]
struct Voice {
    active: bool,
    gate: bool,
    note: u8,
    /// Semitones from the root, before the Pitch knob
    semis: f32,
    env: f32,
    /// Read position in the sample's own samples
    pos: f64,
    end: f64,
    /// Fraction of the way to the next Paula step
    tick: f32,
    hold: f32,
}

impl Voice {
    fn start(&mut self, note: u8, semis: f32, start: usize, end: usize) {
        *self = Voice {
            active: true,
            gate: true,
            note,
            semis,
            // Keep the level when retriggering a sounding voice; attack ramps on from there
            env: if self.active { self.env } else { 0.0 },
            pos: start as f64,
            end: end as f64,
            tick: 1.0,
            hold: 0.0,
        };
    }

    /// `tick_inc`: Paula steps per output sample at this voice's pitch. `step`: sample
    /// positions per Paula step.
    fn next(&mut self, data: &[f32], tick_inc: f32, step: f64, attack: f32, release: f32) -> f32 {
        if !self.active {
            return 0.0;
        }
        // Read first, then advance, so every step is held for exactly 1 / tick_inc samples
        while self.tick >= 1.0 {
            self.tick -= 1.0;
            if self.pos >= self.end {
                self.active = false;
                return 0.0;
            }
            self.hold = crunch(data[self.pos as usize]);
            self.pos += step;
        }
        self.tick += tick_inc;
        if self.gate {
            self.env = (self.env + attack).min(1.0);
        } else {
            self.env *= release;
            if self.env < ENV_FLOOR {
                self.active = false;
            }
        }
        self.hold * self.env
    }
}

#[derive(Params)]
struct CrumbParams {
    // Renamed from "editor-state" so instances saved at the old 640x420 size open at the new one
    #[persist = "editor-size"]
    editor_state: Arc<EguiState>,
    #[persist = "sample-path"]
    sample_path: RwLock<String>,
    /// Folder the browser shows
    #[persist = "browse-dir"]
    browse_dir: RwLock<String>,

    #[id = "mode"]
    mode: EnumParam<Mode>,
    #[id = "rate"]
    rate: IntParam,
    #[id = "pitch"]
    pitch: IntParam,
    #[id = "slice-by"]
    slice_by: EnumParam<SliceBy>,
    #[id = "sensitivity"]
    sensitivity: FloatParam,
    #[id = "slices"]
    slices: IntParam,
    #[id = "attack"]
    attack: FloatParam,
    #[id = "release"]
    release: FloatParam,
    #[id = "volume"]
    volume: FloatParam,
}

impl Default for CrumbParams {
    fn default() -> Self {
        let time = |name, default, max| {
            FloatParam::new(
                name,
                default,
                FloatRange::Skewed {
                    min: 0.0,
                    max,
                    factor: FloatRange::skew_factor(-2.0),
                },
            )
            .with_unit(" s")
            .with_value_to_string(formatters::v2s_f32_rounded(3))
        };
        Self {
            editor_state: EguiState::from_size(editor::WIDTH, editor::HEIGHT),
            sample_path: RwLock::new(String::new()),
            browse_dir: RwLock::new(String::new()),
            mode: EnumParam::new("Mode", Mode::Sample),
            // C-3, the usual tracker sampling rate
            rate: IntParam::new("Rate", 24, IntRange::Linear { min: 0, max: 35 })
                .with_value_to_string(Arc::new(|i| {
                    format!("{} {:.0} Hz", rate_note(i), paula_rate(i))
                }))
                .with_string_to_value(Arc::new(parse_rate)),
            pitch: IntParam::new("Pitch", 0, IntRange::Linear { min: -24, max: 24 })
                .with_unit(" st"),
            slice_by: EnumParam::new("Slice by", SliceBy::Equal),
            sensitivity: FloatParam::new(
                "Sensitivity",
                0.6,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            )
            .with_unit("%")
            .with_value_to_string(formatters::v2s_f32_percentage(0))
            .with_string_to_value(formatters::s2v_f32_percentage()),
            slices: IntParam::new("Slices", 8, IntRange::Linear { min: 1, max: 64 }),
            attack: time("Attack", 0.0, 2.0),
            release: time("Release", 0.05, 5.0),
            volume: FloatParam::new(
                "Volume",
                util::db_to_gain(0.0),
                FloatRange::Skewed {
                    min: util::db_to_gain(-30.0),
                    max: util::db_to_gain(6.0),
                    factor: FloatRange::gain_skew_factor(-30.0, 6.0),
                },
            )
            .with_smoother(SmoothingStyle::Logarithmic(50.0))
            .with_unit(" dB")
            .with_value_to_string(formatters::v2s_f32_gain_to_db(1))
            .with_string_to_value(formatters::s2v_f32_gain_to_db()),
        }
    }
}

struct Crumb {
    params: Arc<CrumbParams>,
    shared: Arc<Shared>,
    sample: Option<Arc<Sample>>,
    voices: [Voice; VOICES],
    sample_rate: f32,
}

impl Default for Crumb {
    fn default() -> Self {
        Self {
            params: Arc::new(CrumbParams::default()),
            shared: Arc::new(Shared::default()),
            sample: None,
            voices: [Voice::default(); VOICES],
            sample_rate: 48000.0,
        }
    }
}

impl Crumb {
    /// Takes a sample the GUI loaded, if any. Never frees memory: the old sample goes to `trash`.
    fn take_pending(&mut self) {
        let Ok(mut pending) = self.shared.pending.try_lock() else {
            return;
        };
        if pending.is_none() {
            return;
        }
        let Ok(mut trash) = self.shared.trash.try_lock() else {
            return;
        };
        if trash.is_some() {
            return; // GUI hasn't freed the last one yet; try again next block
        }
        *trash = std::mem::replace(&mut self.sample, pending.take());
        // Positions belong to the old sample
        self.voices = [Voice::default(); VOICES];
        if self.shared.audition.swap(false, Ordering::Relaxed) {
            let len = self.sample.as_ref().map_or(0, |s| s.data.len());
            self.voices[0].start(AUDITION_NOTE, 0.0, 0, len);
        }
    }

    fn note_on(&mut self, note: u8) {
        let Some(sample) = &self.sample else { return };
        let len = sample.data.len();
        match self.params.mode.value() {
            Mode::Sample => {
                let v = self
                    .voices
                    .iter()
                    .position(|v| !v.active)
                    .unwrap_or_else(|| {
                        // Steal the quietest voice
                        (0..VOICES)
                            .min_by(|&a, &b| self.voices[a].env.total_cmp(&self.voices[b].env))
                            .unwrap()
                    });
                self.voices[v].start(note, note as f32 - ROOT as f32, 0, len);
            }
            Mode::Slice => {
                let Ok(index) = usize::try_from(note as i32 - ROOT) else {
                    return;
                };
                let range = match self.params.slice_by.value() {
                    SliceBy::Equal => {
                        let count = self.params.slices.value() as usize;
                        (index < count).then(|| slice_range(len, index, count))
                    }
                    SliceBy::Hits => hit_range(
                        &sample.hits,
                        hit_threshold(self.params.sensitivity.value()),
                        len,
                        index,
                    ),
                };
                if let Some((a, b)) = range {
                    self.voices[0].start(note, 0.0, a, b);
                }
            }
        }
    }

    fn note_off(&mut self, note: u8) {
        for v in self.voices.iter_mut().filter(|v| v.note == note) {
            v.gate = false;
        }
    }
}

impl Plugin for Crumb {
    const NAME: &'static str = "Crumb";
    const VENDOR: &'static str = "accraze";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: None,
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: None,
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    const MIDI_INPUT: MidiConfig = MidiConfig::Basic;
    const SAMPLE_ACCURATE_AUTOMATION: bool = true;

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        editor::create(self.params.clone(), self.shared.clone())
    }

    fn initialize(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        _context: &mut impl InitContext<Self>,
    ) -> bool {
        self.sample_rate = buffer_config.sample_rate;
        // nih-plug runs this again after restoring state, so the saved sample loads here
        let path = self.params.sample_path.read().unwrap().clone();
        let loaded = self.sample.as_ref().map(|s| s.path.as_str());
        if !path.is_empty() && loaded != Some(path.as_str()) {
            match load_wav(Path::new(&path)) {
                Ok(s) => {
                    let s = Arc::new(s);
                    self.sample = Some(s.clone());
                    *self.shared.display.lock().unwrap() = Some(s);
                }
                Err(e) => nih_log!("couldn't load {path}: {e}"),
            }
        }
        true
    }

    fn reset(&mut self) {
        self.voices = [Voice::default(); VOICES];
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        self.take_pending();
        let p = self.params.clone();
        let fs = self.sample_rate;
        let paula = paula_rate(p.rate.value());
        let pitch = p.pitch.value() as f32;
        let attack = 1.0 / (p.attack.value().max(MIN_ATTACK) * fs);
        // Exponential release reaching -100 dB after the Release time
        let release = ENV_FLOOR.powf(1.0 / (p.release.value().max(MIN_ATTACK) * fs));
        let step = self
            .sample
            .as_ref()
            .map_or(1.0, |s| (s.rate / paula) as f64);
        // Per-voice step rate, worked out again only after notes change
        let mut tick_inc = [0.0f32; VOICES];
        let mut notes_changed = true;
        let mut next_event = context.next_event();

        for (i, mut frame) in buffer.iter_samples().enumerate() {
            while let Some(event) = next_event {
                if event.timing() > i as u32 {
                    break;
                }
                match event {
                    NoteEvent::NoteOn { note, .. } => self.note_on(note),
                    NoteEvent::NoteOff { note, .. } => self.note_off(note),
                    _ => {}
                }
                notes_changed = true;
                next_event = context.next_event();
            }
            if std::mem::take(&mut notes_changed) {
                for (t, v) in tick_inc.iter_mut().zip(&self.voices) {
                    *t = paula / fs * 2f32.powf((v.semis + pitch) / 12.0);
                }
            }

            let mut y = 0.0;
            if let Some(sample) = &self.sample {
                for (v, &t) in self.voices.iter_mut().zip(&tick_inc) {
                    y += v.next(&sample.data, t, step, attack, release);
                }
            }
            let y = y * p.volume.smoothed.next();
            for s in frame.iter_mut() {
                *s = y;
            }
        }
        ProcessStatus::Normal
    }
}

impl ClapPlugin for Crumb {
    const CLAP_ID: &'static str = "com.accraze.crumb";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("8-bit tracker-style sampler");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::Instrument,
        ClapFeature::Sampler,
        ClapFeature::Stereo,
        ClapFeature::Mono,
    ];
}

impl Vst3Plugin for Crumb {
    const VST3_CLASS_ID: [u8; 16] = *b"CrumbSampler8bit";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Instrument, Vst3SubCategory::Sampler];
}

nih_export_clap!(Crumb);
nih_export_vst3!(Crumb);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_text_roundtrips() {
        for i in 0..36 {
            let shown = format!("{} {:.0} Hz", rate_note(i), paula_rate(i));
            assert_eq!(parse_rate(&shown), Some(i), "{shown}");
        }
        assert_eq!(parse_rate("c-3"), Some(24));
        assert_eq!(parse_rate("16500 Hz"), Some(24));
        assert_eq!(parse_rate("8287"), Some(12));
        assert_eq!(parse_rate("loud"), None);
    }

    #[test]
    fn crunch_is_8_bit() {
        let mut levels: Vec<i32> = (-3000..=3000)
            .map(|i| (crunch(i as f32 / 2000.0) * 128.0) as i32)
            .collect();
        levels.dedup();
        assert_eq!(levels.len(), 256);
        assert_eq!(crunch(crunch(0.3)), crunch(0.3));
    }

    #[test]
    fn slices_cover_the_sample() {
        let (len, n) = (1001, 7);
        let mut at = 0;
        for i in 0..n {
            let (a, b) = slice_range(len, i, n);
            assert_eq!(a, at);
            at = b;
        }
        assert_eq!(at, len);
    }

    #[test]
    fn hits_are_found_and_sensitivity_filters_them() {
        let rate = 44100.0;
        // Quiet tone with a loud burst at 0.25 s and 0.75 s and a soft one at 0.5 s (off-chunk starts)
        let bursts = [(11025 + 100, 1.0), (22050 + 37, 0.1), (33075 + 200, 1.0)];
        let data: Vec<f32> = (0..44100)
            .map(|i| {
                let amp = bursts
                    .iter()
                    .find(|&&(at, _)| i >= at && i < at + 2205)
                    .map_or(0.03, |b| b.1);
                amp * (i as f32 * 0.0628).sin()
            })
            .collect();
        let hits = find_hits(&data, rate);
        assert_eq!(hits.len(), 3, "{hits:?}");
        for (&(pos, _), &(at, _)) in hits.iter().zip(&bursts) {
            assert!(
                pos <= at && at - pos < 2 * HOP,
                "hit at {pos}, burst at {at}"
            );
        }
        let count = |s| hit_starts(&hits, hit_threshold(s)).count();
        assert_eq!(count(1.0), 4, "sample start + 3 hits");
        assert_eq!(count(0.0), 3, "soft hit dropped");
        assert_eq!(
            hit_range(&hits, hit_threshold(0.0), 44100, 2),
            Some((hits[2].0, 44100))
        );
        assert_eq!(hit_range(&hits, hit_threshold(0.0), 44100, 3), None);
    }

    fn test_sample(len: usize) -> Sample {
        Sample {
            path: "test.wav".into(),
            data: vec![0.5; len],
            rate: 44100.0,
            peaks: vec![],
            hits: vec![],
        }
    }

    #[test]
    fn audition_plays_the_new_sample_once() {
        let mut crumb = Crumb::default();
        crumb.shared.offer(test_sample(1000), true);
        crumb.take_pending();
        assert_eq!(crumb.sample.as_ref().unwrap().data.len(), 1000);
        assert!(crumb.voices[0].active && crumb.voices[0].note == AUDITION_NOTE);
        crumb.note_off(60); // a real note-off doesn't stop it
        assert!(crumb.voices[0].gate);

        crumb.shared.offer(test_sample(500), false);
        crumb.take_pending();
        assert!(
            crumb.voices.iter().all(|v| !v.active),
            "no auto-play when off"
        );
    }

    #[test]
    fn voice_plays_to_the_end_and_holds_steps() {
        let data: Vec<f32> = (0..1000).map(|i| 0.1 + i as f32 / 2000.0).collect();
        let mut v = Voice::default();
        v.start(60, 0.0, 0, data.len());
        // 4 output samples per Paula step, 2 sample positions per step
        let out: Vec<f32> = (0..3000)
            .map(|_| v.next(&data, 0.25, 2.0, 1.0, 0.5))
            .collect();
        assert!(!v.active, "voice should stop at the end");
        assert_eq!(out.iter().filter(|&&x| x != 0.0).count(), 4 * 500);
        assert!(out[4..8].iter().all(|&x| x == out[4]), "steps are held");
        // Very fast playback must not read past the end
        v.start(60, 0.0, 0, data.len());
        for _ in 0..100 {
            v.next(&data, 50.0, 3.0, 1.0, 0.5);
        }
    }

    #[test]
    fn wav_loads_as_mono() {
        let path = std::env::temp_dir().join(format!("crumb-test-{}.wav", std::process::id()));
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 22050,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..100 {
            w.write_sample(16384i16).unwrap();
            w.write_sample(0i16).unwrap();
        }
        w.finalize().unwrap();
        let s = load_wav(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(s.data.len(), 100);
        assert_eq!(s.rate, 22050.0);
        assert!((s.data[0] - 0.25).abs() < 1e-6);
        assert_eq!(s.peaks.len(), PEAKS);
    }
}
