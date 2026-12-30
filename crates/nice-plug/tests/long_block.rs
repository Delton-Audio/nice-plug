// DELTON FORK DELTA: dfix-fork-2
//! A block longer than the `max_buffer_size` of the activation reaches the plugin in pieces no
//! longer than that, with everything (events, transport, buffers) where it belongs in its piece.
//! The test is the host, for CLAP and for VST3.
//!
//! Also here, as it takes the same host: a legal block that is short of channels logs nothing, since
//! logging allocates on the audio thread.

use std::cell::RefCell;
use std::ffi::{c_char, c_void};
use std::num::NonZeroU32;
use std::ptr;
use std::sync::Arc;

use nice_plug::prelude::*;

const MAX: usize = 64;
/// Two and a half times the maximum.
const LONG: usize = 160;
const SAMPLE_RATE: f64 = 48_000.0;
const DEFAULT_GAIN: f32 = 0.5;

/// What one `process` call saw.
#[derive(Debug, Clone, Default)]
struct Call {
    frames: usize,
    notes: Vec<u32>,
    gain: f32,
    raw: Vec<u32>,
    // DELTON FORK DELTA: hmod-1
    mods: Vec<(u32, f32)>,
    // DELTON FORK DELTA: hmod-2: time, note id, channel, key, offset.
    voice_mods: Vec<(u32, i32, i16, i16, f32)>,
    tempo: f64,
    pos_beats: f64,
    pos_seconds: f64,
    pos_samples: i64,
    bar_start: f64,
    bar_number: i32,
    aux_frames: usize,
    aux_peak: f32,
    // DELTON FORK DELTA: mout-2: the raw SysEx of the call, whether each was sent back, and the
    // times of the SysEx that came as note events.
    sysex: Vec<(u32, Vec<u8>)>,
    sysex_sent: Vec<bool>,
    sysex_events: Vec<u32>,
    sysex_overflowed: bool,
}

thread_local! {
    static CALLS: RefCell<Vec<Call>> = const { RefCell::new(Vec::new()) };
    /// DELTON FORK DELTA: hmod-2: whether the probes made on this thread give their gain a poly
    /// modulation ID.
    static POLY_GAIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Params)]
struct GainParams {
    #[id = "gain"]
    gain: FloatParam,
}

// DELTON FORK DELTA: mout-2: a SysEx type, so that the note event form can be seen
#[derive(Debug, Clone, PartialEq)]
struct Dump;

// DELTON FORK DELTA: mout-2
impl SysExMessage for Dump {
    type Buffer = [u8; 3];

    fn from_buffer(buffer: &[u8]) -> Option<Self> {
        (buffer.first() == Some(&0xf0)).then_some(Dump)
    }

    fn as_buffer(&self) -> (Self::Buffer, usize) {
        ([0xf0, 1, 0xf7], 3)
    }
}

/// `SYSEX` is the probe's raw SysEx capacity; 0 is off.
struct Probe<const ACCURATE: bool, const SYSEX: usize = 0> {
    params: Arc<GainParams>,
}

impl<const ACCURATE: bool, const SYSEX: usize> Default for Probe<ACCURATE, SYSEX> {
    fn default() -> Self {
        let mut gain = FloatParam::new(
            "Gain",
            DEFAULT_GAIN,
            FloatRange::Linear { min: 0.0, max: 1.0 },
        );
        // DELTON FORK DELTA: hmod-2
        if POLY_GAIN.get() {
            gain = gain.with_poly_modulation_id(1);
        }
        Self {
            params: Arc::new(GainParams { gain }),
        }
    }
}

impl<const ACCURATE: bool, const SYSEX: usize> Plugin for Probe<ACCURATE, SYSEX> {
    const NAME: &'static str = "Long Block Probe";
    const VENDOR: &'static str = "Nice";
    const URL: &'static str = "https://example.com";
    const EMAIL: &'static str = "info@example.com";
    const VERSION: &'static str = "1.0.0";

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: NonZeroU32::new(2),
        main_output_channels: NonZeroU32::new(2),
        aux_input_ports: &[NonZeroU32::new(1).unwrap()],
        ..AudioIOLayout::const_default()
    }];
    const MIDI_INPUT: MidiConfig = MidiConfig::Basic;
    const SAMPLE_ACCURATE_AUTOMATION: bool = ACCURATE;
    const RAW_PARAM_AUTOMATION: bool = true;
    // DELTON FORK DELTA: mout-2
    const MIDI_OUTPUT: MidiConfig = MidiConfig::Basic;
    const RAW_SYSEX_CAPACITY: usize = SYSEX;

    type Editor = ();
    type SysExMessage = Dump;
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let mut call = Call {
            frames: buffer.samples(),
            gain: self.params.gain.value(),
            ..Call::default()
        };
        while let Some(event) = context.next_event() {
            // DELTON FORK DELTA: mout-2
            if let NoteEvent::MidiSysEx { timing, .. } = event {
                call.sysex_events.push(timing);
                continue;
            }
            call.notes.push(event.timing());
        }
        // DELTON FORK DELTA: mout-2: send each message back
        call.sysex = context
            .raw_sysex()
            .map(|(time, bytes)| (time, bytes.to_vec()))
            .collect();
        call.sysex_overflowed = context.raw_sysex_overflowed();
        call.sysex_sent = call
            .sysex
            .iter()
            .map(|(time, bytes)| context.try_send_sysex(*time, bytes))
            .collect();
        call.raw = context
            .param_automation()
            .iter()
            .map(|p| p.timing)
            .collect();
        // DELTON FORK DELTA: hmod-1
        call.mods = context
            .param_modulation()
            .iter()
            .map(|p| (p.timing, p.normalized_offset))
            .collect();
        // DELTON FORK DELTA: hmod-2
        call.voice_mods = context
            .voice_modulation()
            .iter()
            .map(|p| (p.timing, p.note_id, p.channel, p.key, p.normalized_offset))
            .collect();
        let transport = context.transport();
        call.tempo = transport.tempo.unwrap_or(-1.0);
        call.pos_beats = transport.pos_beats.unwrap_or(-1.0);
        call.pos_seconds = transport.pos_seconds.unwrap_or(-1.0);
        call.pos_samples = transport.pos_samples.unwrap_or(-1);
        call.bar_start = transport.bar_start_pos_beats.unwrap_or(-1.0);
        call.bar_number = transport.bar_number.unwrap_or(-1);

        // The sidechain is added to every main channel: an unconnected one is silence
        let sidechain = &aux.inputs[0].as_slice_immutable()[0];
        call.aux_frames = sidechain.len();
        call.aux_peak = sidechain.iter().fold(0.0, |peak, x| peak.max(x.abs()));
        for channel in buffer.as_slice() {
            for (sample, add) in channel.iter_mut().zip(sidechain.iter()) {
                *sample += *add;
            }
        }
        CALLS.with_borrow_mut(|calls| calls.push(call));
        ProcessStatus::Normal
    }
}

impl<const ACCURATE: bool, const SYSEX: usize> ClapPlugin for Probe<ACCURATE, SYSEX> {
    const CLAP_ID: &'static str = "com.example.long-block-probe";
    const CLAP_DESCRIPTION: Option<&'static str> = None;
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect];
}

impl<const ACCURATE: bool, const SYSEX: usize> Vst3Plugin for Probe<ACCURATE, SYSEX> {
    const VST3_CLASS_ID: [u8; 16] = *b"LongBlockProbe!!";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx];
}

macro_rules! exports {
    ($name:ident, $accurate:literal, $sysex:literal) => {
        mod $name {
            use super::*;
            nice_plug::nice_export_clap!(@unexported Probe<$accurate, $sysex>);
            nice_plug::nice_export_vst3!(@unexported Probe<$accurate, $sysex>);

            pub fn clap_factory() -> *const c_void {
                assert!(self::clap::init(c"probe".as_ptr()));
                self::clap::get_factory(
                    clap_sys::factory::plugin_factory::CLAP_PLUGIN_FACTORY_ID.as_ptr(),
                )
            }

            #[cfg(target_os = "windows")]
            pub fn vst3_factory() -> *mut c_void {
                self::vst3_entry::GetPluginFactory().cast()
            }
        }
    };
}

exports!(plain, false, 0);
exports!(accurate, true, 0);
// DELTON FORK DELTA: mout-2
exports!(raw, false, 64);
exports!(raw_accurate, true, 64);

/// Planar storage for one port, and the pointer array a host hands over.
struct Port {
    samples: Vec<Vec<f32>>,
    pointers: Vec<*mut f32>,
}

impl Port {
    fn new(channels: usize, frames: usize, fill: impl Fn(usize) -> f32) -> Self {
        let mut samples: Vec<Vec<f32>> = (0..channels)
            .map(|_| (0..frames).map(&fill).collect())
            .collect();
        let pointers = samples.iter_mut().map(|c| c.as_mut_ptr()).collect();
        Self { samples, pointers }
    }
}

fn ramp(i: usize) -> f32 {
    (i + 1) as f32
}

#[derive(Clone, Copy)]
enum Event {
    Note(u32),
    Gain(u32, f64),
    /// A transport event: time, beats, seconds, tempo, whether it plays.
    Transport(u32, f64, f64, f64, bool),
    /// DELTON FORK DELTA: hmod-1: a modulation of the gain: time, amount, note id, channel, key.
    GainMod(u32, f64, i32, i16, i16),
    /// DELTON FORK DELTA: mout-2: a SysEx message.
    SysEx(u32, &'static [u8]),
}

struct Block {
    frames: usize,
    events: Vec<Event>,
    /// The channels of the main output the host delivers.
    out_channels: usize,
    /// Whether the host delivers a main output bus at all.
    output_bus: bool,
    /// The channels of the sidechain bus, or `None` for no bus.
    aux_channels: Option<u32>,
    /// Whether the transport of the block is playing.
    playing: bool,
    /// Whether it has a tempo.
    has_tempo: bool,
    /// DELTON FORK DELTA: mout-2: whether the plugin takes SysEx raw.
    raw_sysex: bool,
    /// DELTON FORK DELTA: tinfo-1: a bar other than 4/4 from [`BAR_START`].
    bar: Option<Bar>,
}

// DELTON FORK DELTA: tinfo-1
/// Where the process transport says the song is, in bars of `numerator`/4.
#[derive(Clone, Copy)]
struct Bar {
    beats: f64,
    start: f64,
    number: i32,
    numerator: u16,
    /// Whether the transport has the beats timeline.
    timeline: bool,
}

impl Block {
    fn of(events: Vec<Event>) -> Self {
        Self {
            frames: LONG,
            events,
            out_channels: 2,
            output_bus: true,
            aux_channels: None,
            playing: true,
            has_tempo: true,
            raw_sysex: false,
            bar: None,
        }
    }
}

/// Beats, seconds and tempo at sample 0 of the block the process transport describes.
const BEATS: f64 = 8.0;
const SECONDS: f64 = 4.0;
const TEMPO: f64 = 120.0;
const TEMPO_INC: f64 = 0.001;
/// The bar the host names. Not the one that follows from [`BEATS`] in 4/4, so that a position that
/// is worked out again shows.
const BAR_START: f64 = 4.0;
const BAR_NUMBER: i32 = 7;

fn clap_transport(
    time: u32,
    beats: f64,
    seconds: f64,
    tempo: f64,
    tempo_inc: f64,
) -> clap_sys::events::clap_event_transport {
    use clap_sys::events::*;
    use clap_sys::fixedpoint::{CLAP_BEATTIME_FACTOR, CLAP_SECTIME_FACTOR};

    clap_event_transport {
        header: clap_event_header {
            size: size_of::<clap_event_transport>() as u32,
            time,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: CLAP_EVENT_TRANSPORT,
            flags: 0,
        },
        flags: CLAP_TRANSPORT_HAS_TEMPO
            | CLAP_TRANSPORT_HAS_BEATS_TIMELINE
            | CLAP_TRANSPORT_HAS_SECONDS_TIMELINE
            | CLAP_TRANSPORT_HAS_TIME_SIGNATURE
            | CLAP_TRANSPORT_IS_PLAYING,
        song_pos_beats: (beats * CLAP_BEATTIME_FACTOR as f64).round() as i64,
        song_pos_seconds: (seconds * CLAP_SECTIME_FACTOR as f64).round() as i64,
        tempo,
        tempo_inc,
        loop_start_beats: 0,
        loop_end_beats: 0,
        loop_start_seconds: 0,
        loop_end_seconds: 0,
        bar_start: (BAR_START * CLAP_BEATTIME_FACTOR as f64).round() as i64,
        bar_number: BAR_NUMBER,
        tsig_num: 4,
        tsig_denom: 4,
    }
}

enum Stored {
    Note(clap_sys::events::clap_event_note),
    Value(clap_sys::events::clap_event_param_value),
    Transport(clap_sys::events::clap_event_transport),
    // DELTON FORK DELTA: hmod-1
    Mod(clap_sys::events::clap_event_param_mod),
    // DELTON FORK DELTA: mout-2
    SysEx(clap_sys::events::clap_event_midi_sysex),
}

unsafe extern "C" fn events_size(list: *const clap_sys::events::clap_input_events) -> u32 {
    unsafe { (*((*list).ctx as *const Vec<Stored>)).len() as u32 }
}

unsafe extern "C" fn events_get(
    list: *const clap_sys::events::clap_input_events,
    index: u32,
) -> *const clap_sys::events::clap_event_header {
    match unsafe { &(&*((*list).ctx as *const Vec<Stored>))[index as usize] } {
        Stored::Note(e) => &e.header,
        Stored::Value(e) => &e.header,
        Stored::Transport(e) => &e.header,
        Stored::Mod(e) => &e.header,
        Stored::SysEx(e) => &e.header,
    }
}

// DELTON FORK DELTA: mout-2
thread_local! {
    /// The SysEx the plugin sent: its time in the host's block and its bytes.
    static SENT: RefCell<Vec<(u32, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "C" fn try_push(
    _: *const clap_sys::events::clap_output_events,
    event: *const clap_sys::events::clap_event_header,
) -> bool {
    use clap_sys::events::{CLAP_EVENT_MIDI_SYSEX, clap_event_midi_sysex};

    // DELTON FORK DELTA: mout-2
    if unsafe { (*event).type_ } == CLAP_EVENT_MIDI_SYSEX {
        let sysex = unsafe { &*event.cast::<clap_event_midi_sysex>() };
        let bytes = unsafe { std::slice::from_raw_parts(sysex.buffer, sysex.size as usize) };
        SENT.with_borrow_mut(|sent| sent.push((sysex.header.time, bytes.to_vec())));
    }
    true
}

/// Runs one block through a freshly activated CLAP instance. The sidechain port is not connected.
/// Returns the calls and the main output.
fn run_clap(accurate: bool, block: &Block) -> (Vec<Call>, Vec<Vec<f32>>) {
    use clap_sys::audio_buffer::clap_audio_buffer;
    use clap_sys::events::*;
    use clap_sys::ext::params::{CLAP_EXT_PARAMS, clap_param_info, clap_plugin_params};
    use clap_sys::factory::plugin_factory::clap_plugin_factory;
    use clap_sys::host::clap_host;
    use clap_sys::process::clap_process;
    use clap_sys::version::CLAP_VERSION;

    unsafe extern "C" fn get_extension(_: *const clap_host, _: *const c_char) -> *const c_void {
        ptr::null()
    }
    unsafe extern "C" fn request(_: *const clap_host) {}

    let host = clap_host {
        clap_version: CLAP_VERSION,
        host_data: ptr::null_mut(),
        name: c"test".as_ptr(),
        vendor: c"test".as_ptr(),
        url: c"test".as_ptr(),
        version: c"1".as_ptr(),
        get_extension: Some(get_extension),
        request_restart: Some(request),
        request_process: Some(request),
        request_callback: Some(request),
    };
    // DELTON FORK DELTA: mout-2: a block with SysEx has the probe that takes it raw
    let factory = match (accurate, block.raw_sysex) {
        (false, false) => plain::clap_factory(),
        (true, false) => self::accurate::clap_factory(),
        (false, true) => raw::clap_factory(),
        (true, true) => raw_accurate::clap_factory(),
    }
    .cast::<clap_plugin_factory>();
    let plugin = unsafe {
        ((*factory).create_plugin.unwrap())(
            factory,
            &host,
            c"com.example.long-block-probe".as_ptr(),
        )
    };
    assert!(!plugin.is_null());
    let p = unsafe { &*plugin };
    let mut input = Port::new(2, block.frames, ramp);
    let mut output = Port::new(block.out_channels, block.frames, |_| -1.0);
    unsafe {
        assert!(p.init.unwrap()(plugin));
        let params =
            p.get_extension.unwrap()(plugin, CLAP_EXT_PARAMS.as_ptr()).cast::<clap_plugin_params>();
        let mut info: clap_param_info = std::mem::zeroed();
        assert!((*params).get_info.unwrap()(plugin, 0, &mut info));

        assert!(p.activate.unwrap()(plugin, SAMPLE_RATE, 1, MAX as u32));
        assert!(p.start_processing.unwrap()(plugin));
        CALLS.with_borrow_mut(Vec::clear);
        SENT.with_borrow_mut(Vec::clear);

        let stored: Vec<Stored> = block
            .events
            .iter()
            .map(|event| match *event {
                Event::Note(time) => Stored::Note(clap_event_note {
                    header: clap_event_header {
                        size: size_of::<clap_event_note>() as u32,
                        time,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_NOTE_ON,
                        flags: 0,
                    },
                    note_id: -1,
                    port_index: 0,
                    channel: 0,
                    key: 60,
                    velocity: 1.0,
                }),
                Event::Gain(time, value) => Stored::Value(clap_event_param_value {
                    header: clap_event_header {
                        size: size_of::<clap_event_param_value>() as u32,
                        time,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_PARAM_VALUE,
                        flags: 0,
                    },
                    param_id: info.id,
                    cookie: ptr::null_mut(),
                    note_id: -1,
                    port_index: -1,
                    channel: -1,
                    key: -1,
                    value,
                }),
                Event::Transport(time, beats, seconds, tempo, playing) => {
                    let mut transport = clap_transport(time, beats, seconds, tempo, 0.0);
                    if !playing {
                        transport.flags &= !CLAP_TRANSPORT_IS_PLAYING;
                    }
                    Stored::Transport(transport)
                }
                Event::SysEx(time, bytes) => Stored::SysEx(clap_event_midi_sysex {
                    header: clap_event_header {
                        size: size_of::<clap_event_midi_sysex>() as u32,
                        time,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_MIDI_SYSEX,
                        flags: 0,
                    },
                    port_index: 0,
                    buffer: bytes.as_ptr(),
                    size: bytes.len() as u32,
                }),
                Event::GainMod(time, amount, note_id, channel, key) => {
                    Stored::Mod(clap_event_param_mod {
                        header: clap_event_header {
                            size: size_of::<clap_event_param_mod>() as u32,
                            time,
                            space_id: CLAP_CORE_EVENT_SPACE_ID,
                            type_: CLAP_EVENT_PARAM_MOD,
                            flags: 0,
                        },
                        param_id: info.id,
                        cookie: ptr::null_mut(),
                        note_id,
                        port_index: -1,
                        channel,
                        key,
                        amount,
                    })
                }
            })
            .collect();
        let in_events = clap_input_events {
            ctx: (&stored as *const Vec<Stored>).cast_mut().cast(),
            size: Some(events_size),
            get: Some(events_get),
        };
        let out_events = clap_output_events {
            ctx: ptr::null_mut(),
            try_push: Some(try_push),
        };
        let mut transport = clap_transport(0, BEATS, SECONDS, TEMPO, TEMPO_INC);
        if !block.playing {
            transport.flags &= !CLAP_TRANSPORT_IS_PLAYING;
        }
        if !block.has_tempo {
            transport.flags &= !CLAP_TRANSPORT_HAS_TEMPO;
        }
        // DELTON FORK DELTA: tinfo-1
        if let Some(bar) = block.bar {
            use clap_sys::fixedpoint::CLAP_BEATTIME_FACTOR;
            let fixed = |beats: f64| (beats * CLAP_BEATTIME_FACTOR as f64).round() as i64;
            transport.song_pos_beats = fixed(bar.beats);
            transport.bar_start = fixed(bar.start);
            transport.bar_number = bar.number;
            transport.tsig_num = bar.numerator;
            if !bar.timeline {
                transport.flags &= !CLAP_TRANSPORT_HAS_BEATS_TIMELINE;
            }
        }
        let mut aux = Port::new(1, block.frames, ramp);
        let buffer = |pointers: *mut *mut f32, channel_count: u32| clap_audio_buffer {
            data32: pointers.cast(),
            data64: ptr::null_mut(),
            channel_count,
            latency: 0,
            constant_mask: 0,
        };
        let input_buffers = [
            buffer(input.pointers.as_mut_ptr(), 2),
            buffer(aux.pointers.as_mut_ptr(), block.aux_channels.unwrap_or(0)),
        ];
        let mut output_buffer = clap_audio_buffer {
            data32: output.pointers.as_mut_ptr().cast(),
            data64: ptr::null_mut(),
            channel_count: block.out_channels as u32,
            latency: 0,
            constant_mask: 0,
        };
        let process = clap_process {
            steady_time: -1,
            frames_count: block.frames as u32,
            transport: &transport,
            audio_inputs: input_buffers.as_ptr(),
            audio_outputs: &mut output_buffer,
            audio_inputs_count: 1 + u32::from(block.aux_channels.is_some()),
            audio_outputs_count: u32::from(block.output_bus),
            in_events: &in_events,
            out_events: &out_events,
        };
        logging_to_the_test(|| p.process.unwrap()(plugin, &process));

        p.stop_processing.unwrap()(plugin);
        p.deactivate.unwrap()(plugin);
        p.destroy.unwrap()(plugin);
    }
    (CALLS.with_borrow(Clone::clone), output.samples)
}

thread_local! {
    /// What was logged while `process` ran.
    static LOGGED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Keeps every log message in [`LOGGED`].
struct Capture;

impl tracing::Subscriber for Capture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, _: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0 += &format!("{value:?}");
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        LOGGED.with_borrow_mut(|logged| logged.push(message.0));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

fn logging_to_the_test<R>(f: impl FnOnce() -> R) -> R {
    LOGGED.with_borrow_mut(Vec::clear);
    tracing::subscriber::with_default(Capture, f)
}

/// The legal blocks that are short of channels, and whether the plugin processes each: a sidechain
/// bus without its channel, a main output bus without channels, and no output bus.
fn short_blocks() -> [(&'static str, Block, usize); 3] {
    let block = || Block {
        frames: MAX,
        ..Block::of(Vec::new())
    };
    [
        (
            "short sidechain",
            Block {
                aux_channels: Some(0),
                ..block()
            },
            1,
        ),
        (
            "output without channels",
            Block {
                out_channels: 0,
                ..block()
            },
            0,
        ),
        (
            "no output bus",
            Block {
                output_bus: false,
                ..block()
            },
            0,
        ),
    ]
}

#[test]
fn clap_a_block_short_of_channels_logs_nothing() {
    for (name, block, processed) in short_blocks() {
        let (calls, _) = run_clap(false, &block);
        assert_eq!(calls.len(), processed, "{name}");
        assert_eq!(LOGGED.with_borrow(Clone::clone), [""; 0], "{name}");
    }
}

#[cfg(target_os = "windows")]
#[test]
fn vst3_a_block_short_of_channels_logs_nothing() {
    for (name, block, processed) in short_blocks() {
        let (calls, _) = vst3_host::run(false, &block);
        // A VST3 host without output buses flushes parameters: nothing to process either
        assert_eq!(calls.len(), processed, "{name}");
        assert_eq!(LOGGED.with_borrow(Clone::clone), [""; 0], "{name}");
    }
}

fn column<T>(calls: &[Call], of: impl Fn(&Call) -> T) -> Vec<T> {
    calls.iter().map(of).collect()
}

fn assert_main_passes_through(calls: &[Call], output: &[Vec<f32>]) {
    for (channel, samples) in output.iter().enumerate() {
        let expected: Vec<f32> = (0..samples.len()).map(ramp).collect();
        assert_eq!(samples, &expected, "main output channel {channel}");
    }
    for call in calls {
        assert_eq!(
            call.aux_frames, call.frames,
            "the sidechain has its storage"
        );
        assert_eq!(call.aux_peak, 0.0, "an unconnected sidechain is silence");
    }
}

fn events() -> Vec<Event> {
    vec![
        Event::Note(5),
        Event::Note(63),
        Event::Note(64),
        Event::Note(140),
        Event::Gain(145, 0.75),
    ]
}

// DELTON FORK DELTA: mout-2
const SHORT: &[u8] = &[0xf0, 1, 0xf7];
const LONGER: &[u8] = &[0xf0, 2, 3, 4, 5, 6, 0xf7];
/// Fits no 64 byte capacity.
const HUGE: &[u8] = &{
    let mut bytes = [7; 70];
    bytes[0] = 0xf0;
    bytes[69] = 0xf7;
    bytes
};

/// Messages out of order in time, one that does not fit, and two that are not whole.
// DELTON FORK DELTA: mout-2
fn sysex_events() -> Vec<Event> {
    vec![
        Event::SysEx(140, SHORT),
        Event::SysEx(5, LONGER),
        Event::SysEx(64, HUGE),
        Event::SysEx(64, SHORT),
        Event::SysEx(70, &[0xf0, 1, 2]),
        Event::SysEx(71, &[0xf0, 0x90, 0xf7]),
        Event::SysEx(64, LONGER),
        // For the sample accurate probe to cut at.
        Event::Gain(145, 0.75),
    ]
}

/// The messages of `calls` at their times in the host's block, each sent back.
// DELTON FORK DELTA: mout-2
fn given_sysex(calls: &[Call]) -> Vec<(u32, Vec<u8>)> {
    let mut start = 0;
    let mut all = Vec::new();
    for call in calls {
        assert_eq!(call.sysex_events, [0; 0]);
        assert_eq!(call.sysex_sent, vec![true; call.sysex.len()]);
        for (time, bytes) in &call.sysex {
            assert!((*time as usize) < call.frames);
            all.push((start + time, bytes.clone()));
        }
        start += call.frames as u32;
    }
    all
}

// DELTON FORK DELTA: mout-2
fn assert_raw_sysex(calls: &[Call], frames: &[usize]) {
    let expected = vec![
        (5, LONGER.to_vec()),
        (64, SHORT.to_vec()),
        (64, LONGER.to_vec()),
        (140, SHORT.to_vec()),
    ];
    assert_eq!(column(calls, |c| c.frames), frames);
    assert_eq!(given_sysex(calls), expected);
    assert_eq!(SENT.with_borrow(Clone::clone), expected);
}

// DELTON FORK DELTA: mout-2
fn raw_block(events: Vec<Event>) -> Block {
    Block {
        raw_sysex: true,
        ..Block::of(events)
    }
}

// DELTON FORK DELTA: mout-2
#[test]
fn clap_raw_sysex_is_given_and_sent_piece_by_piece() {
    // The host gives CLAP events in order.
    let mut events = sysex_events();
    events.sort_by_key(|event| match *event {
        Event::SysEx(time, _) | Event::Gain(time, _) => time,
        _ => 0,
    });
    let (calls, _) = run_clap(false, &raw_block(events.clone()));
    assert_raw_sysex(&calls, &[64, 64, 32]);
    assert_eq!(column(&calls, |c| c.sysex_overflowed), [false, true, false]);
    let (calls, _) = run_clap(true, &raw_block(events));
    assert_raw_sysex(&calls, &[64, 64, 17, 15]);
}

// DELTON FORK DELTA: mout-2
#[test]
fn clap_without_a_capacity_sysex_is_a_note_event() {
    let events = vec![Event::SysEx(5, SHORT), Event::SysEx(70, LONGER)];
    let (calls, _) = run_clap(false, &Block::of(events));
    assert_eq!(
        column(&calls, |c| c.sysex_events.clone()),
        [vec![5], vec![6], vec![]]
    );
    assert_eq!(column(&calls, |c| c.sysex.len()), [0, 0, 0]);
    assert_eq!(SENT.with_borrow(Clone::clone), []);
}

// DELTON FORK DELTA: mout-2
#[cfg(target_os = "windows")]
#[test]
fn vst3_raw_sysex_is_given_and_sent_piece_by_piece() {
    // One room for the host's block: HUGE is dropped, the rest is 20 bytes.
    let (calls, _) = vst3_host::run(false, &raw_block(sysex_events()));
    assert_raw_sysex(&calls, &[64, 64, 32]);
    let (calls, _) = vst3_host::run(true, &raw_block(sysex_events()));
    assert_raw_sysex(&calls, &[64, 64, 17, 15]);
}

// DELTON FORK DELTA: mout-2
#[cfg(target_os = "windows")]
#[test]
fn vst3_without_a_capacity_sysex_is_a_note_event() {
    let events = vec![Event::SysEx(5, SHORT), Event::SysEx(70, LONGER)];
    let (calls, _) = vst3_host::run(false, &Block::of(events));
    assert_eq!(
        column(&calls, |c| c.sysex_events.clone()),
        [vec![5], vec![6], vec![]]
    );
    assert_eq!(column(&calls, |c| c.sysex.len()), [0, 0, 0]);
}

// DELTON FORK DELTA: hmod-1
#[test]
fn clap_a_modulation_of_one_voice_leaves_the_parameter() {
    for (note_id, channel, key) in [(5, -1, -1), (-1, 0, -1), (-1, -1, 60)] {
        let events = vec![Event::GainMod(10, 0.25, note_id, channel, key)];
        let (calls, _) = run_clap(false, &Block::of(events));
        assert!(calls.len() > 1);
        for call in &calls {
            assert_eq!(call.gain, DEFAULT_GAIN, "{note_id} {channel} {key}");
            assert_eq!(call.mods, [], "{note_id} {channel} {key}");
        }
    }
    // The same event for the whole parameter does reach it.
    let events = vec![Event::GainMod(10, 0.25, -1, -1, -1)];
    let (calls, _) = run_clap(false, &Block::of(events));
    assert_eq!(calls[0].mods, [(10, 0.25)]);
    assert_eq!(calls.last().unwrap().gain, DEFAULT_GAIN + 0.25);
}

// DELTON FORK DELTA: hmod-2
#[test]
fn clap_a_modulation_of_one_voice_is_given_with_a_poly_modulation_id() {
    let events = || {
        vec![
            Event::GainMod(10, 0.25, 5, -1, -1),
            Event::GainMod(140, -0.5, -1, 2, 60),
            Event::GainMod(141, f64::NAN, 5, -1, -1),
        ]
    };
    let given = |calls: &[Call]| {
        let mut start = 0;
        let mut all = Vec::new();
        for call in calls {
            all.extend(
                call.voice_mods
                    .iter()
                    .map(|&(time, id, channel, key, offset)| {
                        (start + time as usize, id, channel, key, offset)
                    }),
            );
            assert_eq!(call.mods, []);
            assert_eq!(call.gain, DEFAULT_GAIN);
            start += call.frames;
        }
        all
    };
    POLY_GAIN.set(true);
    let (calls, _) = run_clap(false, &Block::of(events()));
    assert!(calls.len() > 1);
    assert_eq!(
        given(&calls),
        [(10, 5, -1, -1, 0.25), (140, -1, 2, 60, -0.5)]
    );
    // Without the ID there is nothing to give.
    POLY_GAIN.set(false);
    let (calls, _) = run_clap(false, &Block::of(events()));
    assert_eq!(given(&calls), []);
}

#[test]
fn clap_a_long_block_is_cut_at_the_maximum() {
    let (calls, output) = run_clap(false, &Block::of(events()));
    assert_eq!(column(&calls, |c| c.frames), [64, 64, 32]);
    assert_eq!(
        column(&calls, |c| c.notes.clone()),
        [vec![5, 63], vec![0], vec![12]]
    );
    assert_eq!(
        column(&calls, |c| c.gain),
        [DEFAULT_GAIN, DEFAULT_GAIN, 0.75]
    );
    assert_eq!(
        column(&calls, |c| c.raw.clone()),
        [vec![], vec![], vec![17]]
    );
    assert_main_passes_through(&calls, &output);
}

#[test]
fn clap_sample_accurate_automation_cuts_the_pieces_further() {
    let (calls, output) = run_clap(true, &Block::of(events()));
    assert_eq!(column(&calls, |c| c.frames), [64, 64, 17, 15]);
    assert_eq!(
        column(&calls, |c| c.notes.clone()),
        [vec![5, 63], vec![0], vec![12], vec![]]
    );
    assert_eq!(
        column(&calls, |c| c.gain),
        [DEFAULT_GAIN, DEFAULT_GAIN, DEFAULT_GAIN, 0.75]
    );
    assert_eq!(
        column(&calls, |c| c.raw.clone()),
        [vec![], vec![], vec![], vec![0]]
    );
    assert_main_passes_through(&calls, &output);
}

/// The position `n` samples after sample 0 of the process transport.
fn ramped(n: f64) -> (f64, f64, f64) {
    (
        TEMPO + TEMPO_INC * n,
        BEATS + (TEMPO * n + TEMPO_INC * n * n / 2.0) / (60.0 * SAMPLE_RATE),
        SECONDS + n / SAMPLE_RATE,
    )
}

fn assert_positions(calls: &[Call], expected: &[(f64, f64, f64)]) {
    assert_eq!(calls.len(), expected.len());
    for (i, (call, (tempo, beats, seconds))) in calls.iter().zip(expected).enumerate() {
        assert!(
            (call.tempo - tempo).abs() < 1e-9,
            "tempo of call {i}: {call:?}"
        );
        assert!(
            (call.pos_beats - beats).abs() < 1e-6,
            "beats of call {i}: {call:?}"
        );
        assert!(
            (call.pos_seconds - seconds).abs() < 1e-6,
            "seconds of call {i}: {call:?}"
        );
    }
}

#[test]
fn clap_every_piece_has_its_own_transport_position() {
    for accurate in [false, true] {
        let (calls, _) = run_clap(accurate, &Block::of(Vec::new()));
        assert_eq!(column(&calls, |c| c.frames), [64, 64, 32]);
        assert_positions(&calls, &[ramped(0.0), ramped(64.0), ramped(128.0)]);
    }
}

/// A transport event describes the moment it is at, so positions count from there.
#[test]
fn clap_positions_after_a_transport_event_count_from_the_event() {
    let event = |n: f64| {
        (
            90.0,
            20.0 + 90.0 * n / (60.0 * SAMPLE_RATE),
            10.0 + n / SAMPLE_RATE,
        )
    };
    for accurate in [false, true] {
        let block = Block::of(vec![Event::Transport(70, 20.0, 10.0, 90.0, true)]);
        let (calls, _) = run_clap(accurate, &block);
        assert_eq!(column(&calls, |c| c.frames), [64, 6, 64, 26], "{accurate}");
        assert_positions(
            &calls,
            &[ramped(0.0), ramped(64.0), event(0.0), event(64.0)],
        );
    }
}

/// A value timed past the block is not lost: it lands in the last piece.
#[test]
fn clap_an_event_timed_past_the_block_lands_in_the_last_piece() {
    for accurate in [false, true] {
        let (calls, _) = run_clap(accurate, &Block::of(vec![Event::Gain(200, 0.75)]));
        assert_eq!(column(&calls, |c| c.frames), [64, 64, 32], "{accurate}");
        assert_eq!(
            column(&calls, |c| c.gain),
            [DEFAULT_GAIN, DEFAULT_GAIN, 0.75]
        );
        assert_eq!(calls[2].raw, [31]);
    }
}

#[test]
fn clap_a_stopped_transport_is_the_same_for_every_piece() {
    for accurate in [false, true] {
        let mut block = Block::of(Vec::new());
        block.playing = false;
        let (calls, _) = run_clap(accurate, &block);
        assert_eq!(column(&calls, |c| c.frames), [64, 64, 32]);
        assert_positions(&calls, &[ramped(0.0); 3]);
        assert_eq!(
            column(&calls, |c| c.bar_start),
            [BAR_START; 3],
            "{accurate}"
        );
        assert_eq!(column(&calls, |c| c.bar_number), [BAR_NUMBER; 3]);
    }
}

// DELTON FORK DELTA: tinfo-1
/// 3/4 bars that start at 7, 10, 13 (the meter changed earlier), a block that starts just before
/// the bar line at 10.
const AFTER_A_METER_CHANGE: Bar = Bar {
    beats: 9.999,
    start: 7.0,
    number: 5,
    numerator: 3,
    timeline: true,
};

// DELTON FORK DELTA: tinfo-1
#[test]
fn clap_pieces_move_on_from_the_hosts_bar_start_and_number() {
    for accurate in [false, true] {
        let mut block = Block::of(Vec::new());
        block.bar = Some(AFTER_A_METER_CHANGE);
        let (calls, _) = run_clap(accurate, &block);
        assert_eq!(
            column(&calls, |c| c.bar_start),
            [7.0, 10.0, 10.0],
            "{accurate}"
        );
        assert_eq!(column(&calls, |c| c.bar_number), [5, 6, 6], "{accurate}");

        block.bar = Some(Bar {
            timeline: false,
            ..AFTER_A_METER_CHANGE
        });
        let (calls, _) = run_clap(accurate, &block);
        assert_eq!(column(&calls, |c| c.bar_start), [-1.0; 3], "{accurate}");
        assert_eq!(column(&calls, |c| c.bar_number), [-1; 3], "{accurate}");

        // A proxy host's mark for a number it was not told.
        block.bar = Some(Bar {
            number: i32::MIN,
            ..AFTER_A_METER_CHANGE
        });
        let (calls, _) = run_clap(accurate, &block);
        assert_eq!(
            column(&calls, |c| c.bar_start),
            [7.0, 10.0, 10.0],
            "{accurate}"
        );
        assert_eq!(column(&calls, |c| c.bar_number), [-1; 3], "{accurate}");
    }
}

// DELTON FORK DELTA: tinfo-1
#[cfg(target_os = "windows")]
#[test]
fn vst3_pieces_move_on_from_the_hosts_bar_start() {
    for accurate in [false, true] {
        let mut block = Block::of(Vec::new());
        block.bar = Some(AFTER_A_METER_CHANGE);
        let (calls, _) = vst3_host::run(accurate, &block);
        assert_eq!(
            column(&calls, |c| c.bar_start),
            [7.0, 10.0, 10.0],
            "{accurate}"
        );
        assert_eq!(column(&calls, |c| c.bar_number), [-1; 3], "{accurate}");

        block.bar = Some(Bar {
            timeline: false,
            ..AFTER_A_METER_CHANGE
        });
        let (calls, _) = vst3_host::run(accurate, &block);
        assert_eq!(column(&calls, |c| c.bar_start), [-1.0; 3], "{accurate}");
    }
}

/// Each piece follows the transport that describes it: the block's, or the last event before it.
#[test]
fn clap_a_transport_event_starts_and_stops_the_position() {
    let event = |n: f64| {
        (
            90.0,
            20.0 + 90.0 * n / (60.0 * SAMPLE_RATE),
            10.0 + n / SAMPLE_RATE,
        )
    };
    for accurate in [false, true] {
        let block = Block::of(vec![Event::Transport(70, 20.0, 10.0, 90.0, false)]);
        let (calls, _) = run_clap(accurate, &block);
        assert_positions(&calls, &[ramped(0.0), ramped(64.0), event(0.0), event(0.0)]);

        let mut block = Block::of(vec![Event::Transport(70, 20.0, 10.0, 90.0, true)]);
        block.playing = false;
        let (calls, _) = run_clap(accurate, &block);
        assert_positions(&calls, &[ramped(0.0), ramped(0.0), event(0.0), event(64.0)]);
    }
}

#[test]
fn clap_seconds_move_without_a_tempo() {
    for accurate in [false, true] {
        let mut block = Block::of(Vec::new());
        block.has_tempo = false;
        let (calls, _) = run_clap(accurate, &block);
        assert_eq!(calls.len(), 3);
        for (call, n) in calls.iter().zip([0.0, 64.0, 128.0]) {
            let seconds = SECONDS + n / SAMPLE_RATE;
            assert!((call.pos_seconds - seconds).abs() < 1e-6, "{call:?}");
        }
    }
}

#[test]
fn clap_a_missing_output_channel_does_not_cost_the_block() {
    let mut block = Block::of(Vec::new());
    block.out_channels = 1;
    let (calls, output) = run_clap(false, &block);
    assert_eq!(column(&calls, |c| c.frames), [64, 64, 32]);
    assert_main_passes_through(&calls, &output);
}

/// The VST3 host's lists. Windows only, like the other VST3 tests here: the wrapper's main thread is
/// served by the message loop there.
#[cfg(target_os = "windows")]
mod vst3_host {
    use super::*;
    use ::vst3::Steinberg::Vst::{
        AudioBusBuffers, AudioBusBuffers__type0, DataEvent, Event as VstEvent, Event__type0,
        IAudioProcessor, IAudioProcessorTrait, IComponent, IComponentTrait, IEditController,
        IEditControllerTrait, IEventList, IEventListTrait, IParamValueQueue, IParamValueQueueTrait,
        IParameterChanges, IParameterChangesTrait, NoteOnEvent, ParameterInfo,
        ProcessContext as VstContext, ProcessData, ProcessSetup,
    };
    use ::vst3::Steinberg::{
        IPluginBaseTrait, IPluginFactory, IPluginFactoryTrait, PClassInfo, int32, kResultFalse,
        kResultOk, tresult,
    };
    use ::vst3::{Class, ComPtr, ComWrapper, Interface};

    // DELTON FORK DELTA: mout-2: and SysEx, after the notes
    struct Notes(Vec<u32>, Vec<(u32, &'static [u8])>);

    impl Class for Notes {
        type Interfaces = (IEventList,);
    }

    impl IEventListTrait for Notes {
        unsafe fn getEventCount(&self) -> int32 {
            (self.0.len() + self.1.len()) as int32
        }

        unsafe fn getEvent(&self, index: int32, e: *mut VstEvent) -> tresult {
            let Some(&time) = self.0.get(index as usize) else {
                // DELTON FORK DELTA: mout-2
                let Some(&(time, bytes)) = self.1.get(index as usize - self.0.len()) else {
                    return kResultFalse;
                };
                unsafe {
                    let mut event: VstEvent = std::mem::zeroed();
                    event.sampleOffset = time as int32;
                    event.r#type = 2; // kDataEvent
                    event.__field0.data = DataEvent {
                        size: bytes.len() as u32,
                        r#type: 0, // kMidiSysEx
                        bytes: bytes.as_ptr(),
                    };
                    e.write(event);
                }
                return kResultOk;
            };
            unsafe {
                e.write(VstEvent {
                    busIndex: 0,
                    sampleOffset: time as int32,
                    ppqPosition: 0.0,
                    flags: 0,
                    r#type: 0,
                    __field0: Event__type0 {
                        noteOn: NoteOnEvent {
                            channel: 0,
                            pitch: 60,
                            tuning: 0.0,
                            velocity: 1.0,
                            length: 0,
                            noteId: -1,
                        },
                    },
                });
            }
            kResultOk
        }

        unsafe fn addEvent(&self, _: *mut VstEvent) -> tresult {
            kResultFalse
        }
    }

    // DELTON FORK DELTA: mout-2
    /// The SysEx the plugin added, its bytes read only after `process`: they must still be there.
    struct Out(RefCell<Vec<(u32, *const u8, u32)>>);

    impl Class for Out {
        type Interfaces = (IEventList,);
    }

    impl IEventListTrait for Out {
        unsafe fn getEventCount(&self) -> int32 {
            0
        }

        unsafe fn getEvent(&self, _: int32, _: *mut VstEvent) -> tresult {
            kResultFalse
        }

        unsafe fn addEvent(&self, e: *mut VstEvent) -> tresult {
            let event = unsafe { &*e };
            if event.r#type == 2 {
                let data = unsafe { event.__field0.data };
                self.0
                    .borrow_mut()
                    .push((event.sampleOffset as u32, data.bytes, data.size));
            }
            kResultOk
        }
    }

    struct Queue {
        id: u32,
        points: Vec<(u32, f64)>,
    }

    impl Class for Queue {
        type Interfaces = (IParamValueQueue,);
    }

    impl IParamValueQueueTrait for Queue {
        unsafe fn getParameterId(&self) -> u32 {
            self.id
        }

        unsafe fn getPointCount(&self) -> int32 {
            self.points.len() as int32
        }

        unsafe fn getPoint(&self, index: int32, offset: *mut int32, value: *mut f64) -> tresult {
            let Some(&(time, point)) = self.points.get(index as usize) else {
                return kResultFalse;
            };
            unsafe {
                offset.write(time as int32);
                value.write(point);
            }
            kResultOk
        }

        unsafe fn addPoint(&self, _: int32, _: f64, _: *mut int32) -> tresult {
            kResultFalse
        }
    }

    struct Changes(Vec<ComPtr<IParamValueQueue>>);

    impl Class for Changes {
        type Interfaces = (IParameterChanges,);
    }

    impl IParameterChangesTrait for Changes {
        unsafe fn getParameterCount(&self) -> int32 {
            self.0.len() as int32
        }

        unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
            self.0
                .get(index as usize)
                .map_or(ptr::null_mut(), |queue| queue.as_ptr())
        }

        unsafe fn addParameterData(&self, _: *const u32, _: *mut int32) -> *mut IParamValueQueue {
            ptr::null_mut()
        }
    }

    pub fn run(accurate: bool, block: &Block) -> (Vec<Call>, Vec<Vec<f32>>) {
        // DELTON FORK DELTA: mout-2
        let raw = match (accurate, block.raw_sysex) {
            (false, false) => plain::vst3_factory(),
            (true, false) => super::accurate::vst3_factory(),
            (false, true) => super::raw::vst3_factory(),
            (true, true) => super::raw_accurate::vst3_factory(),
        };
        let factory = unsafe { ComPtr::<IPluginFactory>::from_raw(raw.cast()) }.unwrap();
        let mut info: PClassInfo = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { factory.getClassInfo(0, &mut info) }, kResultOk);
        let mut object: *mut c_void = ptr::null_mut();
        let created = unsafe {
            factory.createInstance(
                info.cid.as_ptr(),
                IComponent::IID.as_ptr().cast(),
                &mut object,
            )
        };
        assert_eq!(created, kResultOk);
        let component = unsafe { ComPtr::<IComponent>::from_raw(object.cast()) }.unwrap();
        assert_eq!(unsafe { component.initialize(ptr::null_mut()) }, kResultOk);
        let processor = component.cast::<IAudioProcessor>().unwrap();
        let controller = component.cast::<IEditController>().unwrap();
        let mut param: ParameterInfo = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { controller.getParameterInfo(0, &mut param) },
            kResultOk
        );

        let mut setup = ProcessSetup {
            processMode: 0,
            symbolicSampleSize: 0,
            maxSamplesPerBlock: MAX as i32,
            sampleRate: SAMPLE_RATE,
        };
        unsafe {
            assert_eq!(processor.setupProcessing(&mut setup), kResultOk);
            assert_eq!(component.setActive(1), kResultOk);
            processor.setProcessing(1);
        }
        CALLS.with_borrow_mut(Vec::clear);

        let notes: Vec<u32> = block
            .events
            .iter()
            .filter_map(|event| match *event {
                Event::Note(time) => Some(time),
                _ => None,
            })
            .collect();
        let points: Vec<(u32, f64)> = block
            .events
            .iter()
            .filter_map(|event| match *event {
                Event::Gain(time, value) => Some((time, value)),
                _ => None,
            })
            .collect();
        // DELTON FORK DELTA: mout-2
        let sysex: Vec<(u32, &'static [u8])> = block
            .events
            .iter()
            .filter_map(|event| match *event {
                Event::SysEx(time, bytes) => Some((time, bytes)),
                _ => None,
            })
            .collect();
        let sent_list = ComWrapper::new(Out(RefCell::new(Vec::new())));
        let out_events = sent_list.to_com_ptr::<IEventList>().unwrap();
        let events = ComWrapper::new(Notes(notes, sysex))
            .to_com_ptr::<IEventList>()
            .unwrap();
        let queues = if points.is_empty() {
            Vec::new()
        } else {
            vec![
                ComWrapper::new(Queue {
                    id: param.id,
                    points,
                })
                .to_com_ptr::<IParamValueQueue>()
                .unwrap(),
            ]
        };
        let changes = ComWrapper::new(Changes(queues))
            .to_com_ptr::<IParameterChanges>()
            .unwrap();

        let mut input = Port::new(2, block.frames, ramp);
        let mut output = Port::new(block.out_channels, block.frames, |_| -1.0);
        let mut aux = Port::new(1, block.frames, ramp);
        let bus = |pointers: *mut *mut f32, channels: u32| AudioBusBuffers {
            numChannels: channels as int32,
            silenceFlags: 0,
            __field0: AudioBusBuffers__type0 {
                channelBuffers32: pointers,
            },
        };
        let mut inputs = [
            bus(input.pointers.as_mut_ptr(), 2),
            bus(aux.pointers.as_mut_ptr(), block.aux_channels.unwrap_or(0)),
        ];
        let mut outputs = AudioBusBuffers {
            numChannels: block.out_channels as int32,
            silenceFlags: 0,
            __field0: AudioBusBuffers__type0 {
                channelBuffers32: output.pointers.as_mut_ptr(),
            },
        };
        let mut context: VstContext = unsafe { std::mem::zeroed() };
        // kProjectTimeMusicValid, kTempoValid, kBarPositionValid, kTimeSigValid
        context.state = (1 << 9) | (1 << 10) | (1 << 11) | (1 << 13);
        if block.playing {
            context.state |= 1 << 1; // kPlaying
        }
        context.barPositionMusic = BAR_START;
        context.timeSigNumerator = 4;
        context.timeSigDenominator = 4;
        // DELTON FORK DELTA: tinfo-1
        if let Some(bar) = block.bar {
            context.barPositionMusic = bar.start;
            context.timeSigNumerator = i32::from(bar.numerator);
        }
        context.sampleRate = SAMPLE_RATE;
        context.projectTimeSamples = 1000;
        context.projectTimeMusic = block.bar.map_or(BEATS, |bar| bar.beats);
        context.tempo = TEMPO;
        if block.bar.is_some_and(|bar| !bar.timeline) {
            context.state &= !(1 << 11); // kBarPositionValid
        }

        let mut data: ProcessData = unsafe { std::mem::zeroed() };
        data.numSamples = block.frames as i32;
        data.numInputs = 1 + int32::from(block.aux_channels.is_some());
        data.numOutputs = int32::from(block.output_bus);
        data.inputs = inputs.as_mut_ptr();
        data.outputs = &mut outputs;
        data.inputEvents = events.as_ptr();
        data.outputEvents = out_events.as_ptr();
        data.inputParameterChanges = changes.as_ptr();
        data.processContext = &mut context;
        let result = logging_to_the_test(|| unsafe { processor.process(&mut data) });
        assert_eq!(result, kResultOk);
        // DELTON FORK DELTA: mout-2
        SENT.with_borrow_mut(|sent| {
            sent.clear();
            for &(time, bytes, len) in sent_list.0.borrow().iter() {
                let bytes = unsafe { std::slice::from_raw_parts(bytes, len as usize) };
                sent.push((time, bytes.to_vec()));
            }
        });

        unsafe {
            processor.setProcessing(0);
            component.setActive(0);
            component.terminate();
        }
        (CALLS.with_borrow(Clone::clone), output.samples)
    }
}

#[cfg(target_os = "windows")]
#[test]
fn vst3_a_long_block_is_cut_at_the_maximum() {
    let (calls, output) = vst3_host::run(false, &Block::of(events()));
    assert_eq!(column(&calls, |c| c.frames), [64, 64, 32]);
    assert_eq!(
        column(&calls, |c| c.notes.clone()),
        [vec![5, 63], vec![0], vec![12]]
    );
    assert_eq!(
        column(&calls, |c| c.gain),
        [DEFAULT_GAIN, DEFAULT_GAIN, 0.75]
    );
    assert_eq!(
        column(&calls, |c| c.raw.clone()),
        [vec![], vec![], vec![17]]
    );
    assert_main_passes_through(&calls, &output);
}

#[cfg(target_os = "windows")]
#[test]
fn vst3_sample_accurate_automation_cuts_the_pieces_further() {
    let (calls, output) = vst3_host::run(true, &Block::of(events()));
    assert_eq!(column(&calls, |c| c.frames), [64, 64, 17, 15]);
    assert_eq!(
        column(&calls, |c| c.notes.clone()),
        [vec![5, 63], vec![0], vec![12], vec![]]
    );
    assert_eq!(
        column(&calls, |c| c.gain),
        [DEFAULT_GAIN, DEFAULT_GAIN, DEFAULT_GAIN, 0.75]
    );
    assert_eq!(
        column(&calls, |c| c.raw.clone()),
        [vec![], vec![], vec![], vec![0]]
    );
    assert_main_passes_through(&calls, &output);
}

#[cfg(target_os = "windows")]
#[test]
fn vst3_every_piece_has_its_own_transport_position() {
    for accurate in [false, true] {
        let (calls, _) = vst3_host::run(accurate, &Block::of(Vec::new()));
        assert_eq!(column(&calls, |c| c.frames), [64, 64, 32]);
        assert_eq!(column(&calls, |c| c.pos_samples), [1000, 1064, 1128]);
        for (call, n) in calls.iter().zip([0.0, 64.0, 128.0]) {
            let beats = BEATS + n * TEMPO / (60.0 * SAMPLE_RATE);
            assert!((call.pos_beats - beats).abs() < 1e-9, "{call:?}");
        }
    }
}

#[cfg(target_os = "windows")]
#[test]
fn vst3_a_stopped_transport_is_the_same_for_every_piece() {
    for accurate in [false, true] {
        let mut block = Block::of(Vec::new());
        block.playing = false;
        let (calls, _) = vst3_host::run(accurate, &block);
        assert_eq!(column(&calls, |c| c.frames), [64, 64, 32]);
        assert_eq!(column(&calls, |c| c.pos_samples), [1000; 3], "{accurate}");
        assert_eq!(column(&calls, |c| c.pos_beats), [BEATS; 3]);
        assert_eq!(column(&calls, |c| c.bar_start), [BAR_START; 3]);
    }
}

#[cfg(target_os = "windows")]
#[test]
fn vst3_a_missing_output_channel_does_not_cost_the_block() {
    let mut block = Block::of(Vec::new());
    block.out_channels = 1;
    let (calls, output) = vst3_host::run(false, &block);
    assert_eq!(column(&calls, |c| c.frames), [64, 64, 32]);
    assert_main_passes_through(&calls, &output);
}
