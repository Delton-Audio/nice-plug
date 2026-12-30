//! A context passed during the process function.

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::{
    // DELTON FORK DELTA
    audio_setup::ProcessMode,
    midi::{MidiConfig, PluginNoteEvent},
    // DELTON FORK DELTA
    params::internals::ParamPtr,
    plugin::Plugin,
};

use super::PluginApi;

// DELTON FORK DELTA: au-4a
/// The host's audio workgroup for this plugin instance: a macOS `os_workgroup_t`. Only Audio Unit
/// hosts on macOS 11 and later provide one. Threads the plugin runs realtime work on should join
/// it (`os_workgroup_join`), so the OS schedules them with the host's render thread.
///
/// The pointer stays valid until the plugin instance is dropped: the wrapper retains every
/// workgroup it hands out until then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioWorkgroup(NonNull<c_void>);

// SAFETY: An `os_workgroup_t` is a reference-counted OS object that may be used from any thread.
unsafe impl Send for AudioWorkgroup {}
// SAFETY: See above.
unsafe impl Sync for AudioWorkgroup {}

impl AudioWorkgroup {
    /// # Safety
    ///
    /// `workgroup` must be an `os_workgroup_t` that stays valid as described on the type.
    pub unsafe fn from_raw(workgroup: NonNull<c_void>) -> Self {
        Self(workgroup)
    }

    /// The `os_workgroup_t`.
    pub fn as_ptr(self) -> *mut c_void {
        self.0.as_ptr()
    }
}

/// Contains both context data and callbacks the plugin can use during processing. Most notably this
/// is how a plugin sends and receives note events, gets transport information, and accesses
/// sidechain inputs and auxiliary outputs. This is passed to the plugin during as part of
/// [`Plugin::process()`][crate::plugin::Plugin::process()].
//
// # Safety
//
// The implementing wrapper needs to be able to handle concurrent requests, and it should perform
// the actual callback within [MainThreadQueue::post_gui].
pub trait ProcessContext<P: Plugin> {
    /// The host's parameter automation for this process call, as points sorted by `timing`
    /// (stable: points with equal timing keep the host's order). Empty unless
    /// [`Plugin::RAW_PARAM_AUTOMATION`] is set, and always empty in the standalone wrapper.
    ///
    /// `timing` is relative to the buffer passed to this `process()` call. Whenever the wrapper
    /// splits a host buffer into several `process()` calls ([`Plugin::SAMPLE_ACCURATE_AUTOMATION`],
    /// or a transport change in the middle of a CLAP buffer), each call sees only the points that
    /// fall inside its sub-buffer, rebased to it.
    // DELTON FORK DELTA
    fn param_automation(&self) -> &[ParamAutomationPoint] {
        &[]
    }

    /// The host's modulation of whole parameters for this process call, as points sorted by
    /// `timing` (stable, as [`param_automation()`][Self::param_automation], and with the same
    /// capacity, rebasing and conditions). Modulation of one voice (an event with a note id, key or
    /// channel) is not in it but in [`voice_modulation()`][Self::voice_modulation]. Empty in every
    /// wrapper but CLAP.
    // DELTON FORK DELTA: hmod-1
    fn param_modulation(&self) -> &[ParamModulationPoint] {
        &[]
    }

    /// Whether this process call had more modulation points than
    /// [`Plugin::RAW_PARAM_AUTOMATION_CAPACITY`]; the excess was dropped (the parameters
    /// themselves were still modulated).
    // DELTON FORK DELTA: hmod-1
    fn param_modulation_overflowed(&self) -> bool {
        false
    }

    /// The host's modulation of single voices for this process call, as points sorted by `timing`
    /// (stable, and with the capacity, rebasing and conditions of
    /// [`param_automation()`][Self::param_automation]). A point is an event with a note id, key or
    /// channel for a parameter with a
    /// [poly modulation ID][crate::params::Param::poly_modulation_id]; such a plugin gets no
    /// [`NoteEvent::PolyModulation`][crate::midi::NoteEvent::PolyModulation] for it. Empty in every
    /// wrapper but CLAP.
    // DELTON FORK DELTA: hmod-2
    fn voice_modulation(&self) -> &[VoiceModulationPoint] {
        &[]
    }

    /// Whether this process call had more voice modulation points than
    /// [`Plugin::RAW_PARAM_AUTOMATION_CAPACITY`]; the excess was dropped.
    // DELTON FORK DELTA: hmod-2
    fn voice_modulation_overflowed(&self) -> bool {
        false
    }

    /// Whether this process call had more points than
    /// [`Plugin::RAW_PARAM_AUTOMATION_CAPACITY`]; the excess was dropped (the parameters
    /// themselves were still updated).
    // DELTON FORK DELTA
    fn param_automation_overflowed(&self) -> bool {
        false
    }

    /// Get the current plugin API.
    fn plugin_api(&self) -> PluginApi;

    /// Execute a task on a background thread using `[Plugin::task_executor]`. This allows you to
    /// defer expensive tasks for later without blocking either the process function or the GUI
    /// thread. As long as creating the `task` is realtime-safe, this operation is too.
    ///
    /// # Note
    ///
    /// Scheduling the same task multiple times will cause those duplicate tasks to pile up. Try to
    /// either prevent this from happening, or check whether the task still needs to be completed in
    /// your task executor.
    fn execute_background(&self, task: P::BackgroundTask);

    /// Execute a task on the main thread using `[Plugin::task_executor]`. As long as creating
    /// the `task` is realtime-safe, this operation is too.
    ///
    // DELTON FORK DELTA: dfix-fork-1
    /// The task runs on a later turn of the main thread, never inside this call, also when the
    /// host calls `process` on its main thread (an offline render).
    ///
    /// # Note
    ///
    /// Scheduling the same task multiple times will cause those duplicate tasks to pile up. Try to
    /// either prevent this from happening, or check whether the task still needs to be completed in
    /// your task executor.
    fn execute_gui(&self, task: P::BackgroundTask);

    /// Get information about the current transport position and status.
    fn transport(&self) -> &Transport;

    /// The host's current processing mode, read for this process call. Unlike
    /// [`BufferConfig::process_mode`][crate::audio_setup::BufferConfig], which is fixed at
    /// activation, this follows a CLAP render mode change made while the plugin is active (see
    /// [`Plugin::RESTART_ON_PROCESS_MODE_CHANGE`]).
    // DELTON FORK DELTA: render mode without a restart (offered upstream).
    fn process_mode(&self) -> ProcessMode {
        ProcessMode::Realtime
    }

    /// Returns the next note event, if there is one. Use
    /// [`NoteEvent::timing()`][crate::midi::NoteEvent::timing()] to get the event's timing
    /// within the buffer. Only available when [`Plugin::MIDI_INPUT`] is set.
    ///
    /// # Usage
    ///
    /// You will likely want to use this with a loop, since there may be zero, one, or more events
    /// for a sample:
    ///
    /// ```ignore
    /// let mut next_event = context.next_event();
    /// for (sample_id, channel_samples) in buffer.iter_samples().enumerate() {
    ///     while let Some(event) = next_event {
    ///         if event.timing() != sample_id as u32 {
    ///             break;
    ///         }
    ///
    ///         match event {
    ///             NoteEvent::NoteOn { note, velocity, .. } => { ... },
    ///             NoteEvent::NoteOff { note, .. } if note == 69 => { ... },
    ///             NoteEvent::PolyPressure { note, pressure, .. } { ... },
    ///             _ => (),
    ///         }
    ///
    ///         next_event = context.next_event();
    ///     }
    ///
    ///     // Do something with `channel_samples`...
    /// }
    ///
    /// ProcessStatus::Normal
    /// ```
    fn next_event(&mut self) -> Option<PluginNoteEvent<P>>;

    /// Try to send an event to the host's output event buffer. Only available when
    /// [`Plugin::MIDI_OUTPUT`] is set.
    fn try_send_event(
        &mut self,
        event: PluginNoteEvent<P>,
    ) -> Result<(), (PluginNoteEvent<P>, SendEventError)>;

    /// The SysEx messages the host sent for this process call, as `(timing, bytes)` sorted by
    /// `timing` (stable), each a whole message from `0xF0` to `0xF7`. `timing` is relative to the
    /// buffer of this call, as for [`param_automation()`][Self::param_automation]. Empty unless
    /// [`Plugin::RAW_SYSEX_CAPACITY`] is not 0 and [`Plugin::MIDI_INPUT`] is set; such a plugin
    /// gets no [`NoteEvent::MidiSysEx`][crate::midi::NoteEvent::MidiSysEx] for them. A message
    /// that is not framed so, or has a byte over `0x7F` between the two, is dropped. Always empty
    /// in the standalone wrapper.
    // DELTON FORK DELTA: mout-2
    fn raw_sysex(&self) -> RawSysEx<'_> {
        RawSysEx::default()
    }

    /// Whether a message of this process call did not fit
    /// [`Plugin::RAW_SYSEX_CAPACITY`] and was dropped whole.
    // DELTON FORK DELTA: mout-2
    fn raw_sysex_overflowed(&self) -> bool {
        false
    }

    /// Sends one whole SysEx message, `0xF0` to `0xF7`, to the host at sample `timing` of this
    /// call. The bytes are copied before this returns. `false` when nothing was sent: the plugin
    /// has no [`Plugin::RAW_SYSEX_CAPACITY`] or no [`Plugin::MIDI_OUTPUT`], the message is not
    /// framed so or has a byte over `0x7F` inside, it does not fit what is left of the capacity,
    /// or the host refused it.
    // DELTON FORK DELTA: mout-2
    fn try_send_sysex(&mut self, _timing: u32, _bytes: &[u8]) -> bool {
        false
    }

    /// Update the current latency of the plugin. If the plugin is currently processing audio, then
    /// this may cause audio playback to be restarted.
    fn set_latency_samples(&self, samples: u32);

    /// Request the plugin to be restarted.
    fn request_restart(&self);

    /// Set the current voice **capacity** for this plugin (so not the number of currently active
    /// voices). This may only be called if `ClapPlugin::CLAP_POLY_MODULATION_CONFIG` is set.
    /// `capacity` must be between 1 and the configured maximum capacity. Changing this at runtime
    /// allows the host to better optimize polyphonic modulation, or to switch to strictly monophonic
    /// modulation when dropping the capacity down to 1.
    fn set_current_voice_capacity(&self, capacity: u32);

    // DELTON FORK DELTA: au-4a
    /// The host's audio workgroup, when the host provides one (Audio Unit hosts on macOS 11 and
    /// later). `None` in every other format. See [`AudioWorkgroup`].
    fn audio_workgroup(&self) -> Option<AudioWorkgroup>;

    // TODO: Add this, this works similar to [GuiContext::set_parameter] but it adds the parameter
    //       change to a queue (or directly to the VST3 plugin's parameter output queues) instead of
    //       using main thread host automation (and all the locks involved there).
    // fn set_parameter<P: Param>(&self, param: &P, value: P::Plain);
}

/// One change of the host's modulation offset of a whole parameter within the current process call.
/// See [`ProcessContext::param_modulation()`]. The offset replaces the one before it, and 0 ends it.
// DELTON FORK DELTA: hmod-1
#[derive(Debug, Clone, Copy)]
pub struct ParamModulationPoint {
    /// Relative to the buffer of this process call.
    pub timing: u32,
    pub param: ParamPtr,
    /// The offset from here on, normalized as
    /// [`ParamAutomationPoint::normalized_value`] is. Not clamped.
    pub normalized_offset: f32,
    /// The offset in force up to this point.
    pub previous_normalized_offset: f32,
    /// The parameter's unmodulated normalized value when the host sent this event.
    pub normalized_value: f32,
}

/// The host's modulation offset of one parameter for the voices an event names, within the current
/// process call. See [`ProcessContext::voice_modulation()`]. For those voices the offset is on top
/// of the unmodulated value and replaces the whole parameter's offset; it stays until another
/// point for them, or until their note ends.
// DELTON FORK DELTA: hmod-2
#[derive(Debug, Clone, Copy)]
pub struct VoiceModulationPoint {
    /// Relative to the buffer of this process call.
    pub timing: u32,
    pub param: ParamPtr,
    /// The voice's note id, or -1 for any.
    pub note_id: i32,
    /// The note's channel, or -1 for any.
    pub channel: i16,
    /// The note's key, or -1 for any.
    pub key: i16,
    /// The offset from here on, normalized as
    /// [`ParamAutomationPoint::normalized_value`] is. Not clamped.
    pub normalized_offset: f32,
}

/// One host parameter automation point within the current process call.
/// See [`ProcessContext::param_automation()`].
// DELTON FORK DELTA
#[derive(Debug, Clone, Copy)]
pub struct ParamAutomationPoint {
    /// Sample offset within the current buffer.
    pub timing: u32,
    /// The parameter this point targets.
    pub param: ParamPtr,
    /// The normalized value (0..=1) at that offset.
    pub normalized_value: f32,
}

/// Whether `bytes` are one whole SysEx message: `0xF0`, any number of data bytes (`0x7F` at
/// most), `0xF7`.
// DELTON FORK DELTA: mout-2
pub fn is_whole_sysex(bytes: &[u8]) -> bool {
    match bytes {
        [0xf0, data @ .., 0xf7] => data.iter().all(|byte| *byte < 0x80),
        _ => false,
    }
}

/// The messages of [`ProcessContext::raw_sysex()`], as `(timing, bytes)`.
// DELTON FORK DELTA: mout-2
#[derive(Debug, Clone, Default)]
pub struct RawSysEx<'a> {
    entries: std::slice::Iter<'a, (u32, u32, u32)>,
    bytes: &'a [u8],
}

// DELTON FORK DELTA: mout-2
impl<'a> RawSysEx<'a> {
    /// The messages `entries` describe, each as `(timing, start, length)` into `bytes`. For the
    /// wrappers; an entry outside `bytes` gives an empty message.
    pub fn new(entries: &'a [(u32, u32, u32)], bytes: &'a [u8]) -> Self {
        Self {
            entries: entries.iter(),
            bytes,
        }
    }
}

// DELTON FORK DELTA: mout-2
impl<'a> Iterator for RawSysEx<'a> {
    type Item = (u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let &(timing, start, length) = self.entries.next()?;
        let range = start as usize..start as usize + length as usize;
        Some((timing, self.bytes.get(range).unwrap_or(&[])))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.entries.size_hint()
    }
}

// DELTON FORK DELTA: mout-2
impl ExactSizeIterator for RawSysEx<'_> {}

/// An error occurred while sending an event with [`ProcessContext::try_send_event()`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SendEventError {
    /// The host's output event buffer is full.
    #[error("Failed to send output event: Host output event buffer is full")]
    HostBufferFull,
    /// The host does not have an output event buffer.
    #[error("Failed to send output event: Host does not have output event buffer")]
    NoOutputBuffer,
    /// Invalid event type for the plugin's [`Plugin::MIDI_OUTPUT`] configuration.
    #[error(
        "Failed to send output event: Invalid event type for output config {midi_output_config:?}"
    )]
    InvalidEvent { midi_output_config: MidiConfig },
}

// DELTON FORK DELTA: tinfo-1
/// A private bit of `clap_event_transport::flags` between a plugin that hosts another one of this
/// library (a hot reload proxy) and that one: the outer host did not say whether it is in its
/// pre-roll, so the clear CLAP pre-roll flag is not an answer. CLAP has no way to say it.
pub const CLAP_TRANSPORT_DELTON_NO_PREROLL: u32 = 1 << 31;

/// Information about the plugin's transport. Depending on the plugin API and the host not all
/// fields may be available.
#[derive(Debug)]
pub struct Transport {
    /// Whether the transport is currently running.
    pub playing: bool,
    /// Whether recording is enabled in the project.
    pub recording: bool,
    /// Whether the pre-roll is currently active, if the plugin API reports this information.
    pub preroll_active: Option<bool>,

    /// The sample rate in Hertz. Also passed in
    /// [`Plugin::activate()`][crate::plugin::Plugin::activate()], so if you need this then you
    /// can also store that value.
    pub sample_rate: f32,
    /// The project's tempo in beats per minute.
    pub tempo: Option<f64>,
    /// The tempo's linear change in beats per minute per sample within this process call, if the
    /// plugin API reports it (CLAP's `tempo_inc`). `None` when unknown.
    pub tempo_inc: Option<f64>,
    /// The time signature's numerator.
    pub time_sig_numerator: Option<i32>,
    /// The time signature's denominator.
    pub time_sig_denominator: Option<i32>,

    // XXX: VST3 also has a continuous time in samples that ignores loops, but we can't reconstruct
    //      something similar in CLAP so it may be best to just ignore that so you can't rely on it
    /// The position in the song in samples. Can be used to calculate the time in seconds if needed.
    pub pos_samples: Option<i64>,
    /// The position in the song in seconds. Can be used to calculate the time in samples if needed.
    pub pos_seconds: Option<f64>,
    /// The position in the song in quarter notes. Can be calculated from the time in seconds and
    /// the tempo if needed.
    pub pos_beats: Option<f64>,
    /// The last bar's start position in beats. Can be calculated from the beat position and time
    /// signature if needed.
    pub bar_start_pos_beats: Option<f64>,
    /// The number of the bar at `bar_start_pos_beats`. This starts at 0 for the very first bar at
    /// the start of the song. Can be calculated from the beat position and time signature if
    /// needed.
    pub bar_number: Option<i32>,

    /// The loop range in samples, if the loop is active and this information is available. None of
    /// the plugin API docs mention whether this is exclusive or inclusive, but just assume that the
    /// end is exclusive. Can be calculated from the other loop range information if needed.
    pub loop_range_samples: Option<(i64, i64)>,
    /// The loop range in seconds, if the loop is active and this information is available. None of
    /// the plugin API docs mention whether this is exclusive or inclusive, but just assume that the
    /// end is exclusive. Can be calculated from the other loop range information if needed.
    pub loop_range_seconds: Option<(f64, f64)>,
    /// The loop range in quarter notes, if the loop is active and this information is available.
    /// None of the plugin API docs mention whether this is exclusive or inclusive, but just assume
    /// that the end is exclusive. Can be calculated from the other loop range information if
    /// needed.
    pub loop_range_beats: Option<(f64, f64)>,
}

impl Transport {
    /// Initialize the transport struct without any information.
    pub fn new(sample_rate: f32) -> Self {
        Self {
            playing: false,
            recording: false,
            preroll_active: None,

            sample_rate,
            tempo: None,
            tempo_inc: None,
            time_sig_numerator: None,
            time_sig_denominator: None,

            pos_samples: None,
            pos_seconds: None,
            pos_beats: None,
            bar_start_pos_beats: None,
            bar_number: None,

            loop_range_samples: None,
            loop_range_seconds: None,
            loop_range_beats: None,
        }
    }

    /// The position in the song in samples. Will be calculated from other information if needed.
    pub fn pos_samples(&self) -> Option<i64> {
        match (
            self.pos_samples,
            self.pos_seconds,
            self.pos_beats,
            self.tempo,
        ) {
            (Some(pos_samples), _, _, _) => Some(pos_samples),
            (_, Some(pos_seconds), _, _) => {
                Some((pos_seconds * self.sample_rate as f64).round() as i64)
            }
            (_, _, Some(pos_beats), Some(tempo)) => {
                Some((pos_beats / tempo * 60.0 * self.sample_rate as f64).round() as i64)
            }
            (_, _, _, _) => None,
        }
    }

    /// The position in the song in seconds. Can be used to calculate the time in samples if needed.
    pub fn pos_seconds(&self) -> Option<f64> {
        match (
            self.pos_samples,
            self.pos_seconds,
            self.pos_beats,
            self.tempo,
        ) {
            (_, Some(pos_seconds), _, _) => Some(pos_seconds),
            (Some(pos_samples), _, _, _) => Some(pos_samples as f64 / self.sample_rate as f64),
            (_, _, Some(pos_beats), Some(tempo)) => Some(pos_beats / tempo * 60.0),
            (_, _, _, _) => None,
        }
    }

    /// The position in the song in quarter notes. Will be calculated from other information if
    /// needed.
    pub fn pos_beats(&self) -> Option<f64> {
        match (
            self.pos_samples,
            self.pos_seconds,
            self.pos_beats,
            self.tempo,
        ) {
            (_, _, Some(pos_beats), _) => Some(pos_beats),
            (_, Some(pos_seconds), _, Some(tempo)) => Some(pos_seconds / 60.0 * tempo),
            (Some(pos_samples), _, _, Some(tempo)) => {
                Some(pos_samples as f64 / self.sample_rate as f64 / 60.0 * tempo)
            }
            (_, _, _, _) => None,
        }
    }

    /// The last bar's start position in beats. Will be calculated from other information if needed.
    pub fn bar_start_pos_beats(&self) -> Option<f64> {
        if self.bar_start_pos_beats.is_some() {
            return self.bar_start_pos_beats;
        }

        match (
            self.time_sig_numerator,
            self.time_sig_denominator,
            self.pos_beats(),
        ) {
            (Some(time_sig_numerator), Some(time_sig_denominator), Some(pos_beats)) => {
                let quarter_note_bar_length =
                    time_sig_numerator as f64 / time_sig_denominator as f64 * 4.0;
                Some((pos_beats / quarter_note_bar_length).floor() * quarter_note_bar_length)
            }
            (_, _, _) => None,
        }
    }

    /// The number of the bar at `bar_start_pos_beats`. This starts at 0 for the very first bar at
    /// the start of the song. Will be calculated from other information if needed.
    pub fn bar_number(&self) -> Option<i32> {
        if self.bar_number.is_some() {
            return self.bar_number;
        }

        match (
            self.time_sig_numerator,
            self.time_sig_denominator,
            self.pos_beats(),
        ) {
            (Some(time_sig_numerator), Some(time_sig_denominator), Some(pos_beats)) => {
                let quarter_note_bar_length =
                    time_sig_numerator as f64 / time_sig_denominator as f64 * 4.0;
                Some((pos_beats / quarter_note_bar_length).floor() as i32)
            }
            (_, _, _) => None,
        }
    }

    /// The loop range in samples, if the loop is active and this information is available. None of
    /// the plugin API docs mention whether this is exclusive or inclusive, but just assume that the
    /// end is exclusive. Will be calculated from other information if needed.
    pub fn loop_range_samples(&self) -> Option<(i64, i64)> {
        match (
            self.loop_range_samples,
            self.loop_range_seconds,
            self.loop_range_beats,
            self.tempo,
        ) {
            (Some(loop_range_samples), _, _, _) => Some(loop_range_samples),
            (_, Some((start_seconds, end_seconds)), _, _) => Some((
                ((start_seconds * self.sample_rate as f64).round() as i64),
                ((end_seconds * self.sample_rate as f64).round() as i64),
            )),
            (_, _, Some((start_beats, end_beats)), Some(tempo)) => Some((
                (start_beats / tempo * 60.0 * self.sample_rate as f64).round() as i64,
                (end_beats / tempo * 60.0 * self.sample_rate as f64).round() as i64,
            )),
            (_, _, _, _) => None,
        }
    }

    /// The loop range in seconds, if the loop is active and this information is available. None of
    /// the plugin API docs mention whether this is exclusive or inclusive, but just assume that the
    /// end is exclusive. Will be calculated from other information if needed.
    pub fn loop_range_seconds(&self) -> Option<(f64, f64)> {
        match (
            self.loop_range_samples,
            self.loop_range_seconds,
            self.loop_range_beats,
            self.tempo,
        ) {
            (_, Some(loop_range_seconds), _, _) => Some(loop_range_seconds),
            (Some((start_samples, end_samples)), _, _, _) => Some((
                start_samples as f64 / self.sample_rate as f64,
                end_samples as f64 / self.sample_rate as f64,
            )),
            (_, _, Some((start_beats, end_beats)), Some(tempo)) => {
                Some((start_beats / tempo * 60.0, end_beats / tempo * 60.0))
            }
            (_, _, _, _) => None,
        }
    }

    /// The loop range in quarter notes, if the loop is active and this information is available.
    /// None of the plugin API docs mention whether this is exclusive or inclusive, but just assume
    /// that the end is exclusive. Will be calculated from other information if needed.
    pub fn loop_range_beats(&self) -> Option<(f64, f64)> {
        match (
            self.loop_range_samples,
            self.loop_range_seconds,
            self.loop_range_beats,
            self.tempo,
        ) {
            (_, _, Some(loop_range_beats), _) => Some(loop_range_beats),
            (_, Some((start_seconds, end_seconds)), _, Some(tempo)) => {
                Some((start_seconds / 60.0 * tempo, end_seconds / 60.0 * tempo))
            }
            (Some((start_samples, end_samples)), _, _, Some(tempo)) => Some((
                start_samples as f64 / self.sample_rate as f64 / 60.0 * tempo,
                end_samples as f64 / self.sample_rate as f64 / 60.0 * tempo,
            )),
            (_, _, _, _) => None,
        }
    }
}
