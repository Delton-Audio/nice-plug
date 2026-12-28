//! Special handling for note expressions, because VST3 makes this a lot more complicated than it
//! needs to be. We only support the predefined expressions.

use nice_plug_core::midi::{Channel, Key, NoteEvent, VoiceID, sysex::SysExMessage};
use vst3::Steinberg::Vst::{NoteExpressionValueEvent, NoteOnEvent};

type MidiNote = u8;
type MidiChannel = u8;
type NoteId = i32;

/// The number of notes we'll keep track of for mapping note IDs to channel+note combinations.
// DELTON FORK DELTA: nexp-2 (32 upstream: the held notes beyond them lost their expression)
const NOTE_IDS_LEN: usize = 256;

/// No note: VST3's "not available", which a note ID of the ring buffer never is.
const NO_NOTE_ID: NoteId = -1;

/// `kVolumeTypeID`
pub const VOLUME_EXPRESSION_ID: u32 = 0;
/// `kPanTypeId`
pub const PAN_EXPRESSION_ID: u32 = 1;
/// `kTuningTypeID`
pub const TUNING_EXPRESSION_ID: u32 = 2;
/// `kVibratoTypeID`
pub const VIBRATO_EXPRESSION_ID: u32 = 3;
/// `kExpressionTypeID`
pub const EXPRESSION_EXPRESSION_ID: u32 = 4;
/// `kBrightnessTypeID`
pub const BRIGHTNESS_EXPRESSION_ID: u32 = 5;

/// The note expressions we support. It's completely undocumented, but apparently VST3 plugins need
/// to specifically define a custom note expression for the predefined note expressions for them to
/// work.
pub const KNOWN_NOTE_EXPRESSIONS: [NoteExpressionInfo; 6] = [
    NoteExpressionInfo {
        type_id: VOLUME_EXPRESSION_ID,
        title: "Volume",
        unit: "dB",
    },
    NoteExpressionInfo {
        type_id: PAN_EXPRESSION_ID,
        title: "Pan",
        unit: "",
    },
    NoteExpressionInfo {
        type_id: TUNING_EXPRESSION_ID,
        title: "Tuning",
        unit: "semitones",
    },
    NoteExpressionInfo {
        type_id: VIBRATO_EXPRESSION_ID,
        title: "Vibrato",
        unit: "",
    },
    NoteExpressionInfo {
        type_id: EXPRESSION_EXPRESSION_ID,
        title: "Expression",
        unit: "",
    },
    NoteExpressionInfo {
        type_id: BRIGHTNESS_EXPRESSION_ID,
        title: "Brightness",
        unit: "",
    },
];

/// VST3 has predefined note expressions just like CLAP, but unlike the other note events these
/// expressions are identified only with a note ID. To account for that, we'll keep track of the
/// most recent note IDs we've encountered so we can later map those IDs back to a note and channel
/// combination.
#[derive(Debug)]
pub struct NoteExpressionController {
    /// The last `NOTE_IDS_LEN` note IDs we've seen, each once. We'll do a linear search every time we receive a note
    /// expression value event to find the matching note and channel.
    note_ids: [(NoteId, MidiNote, MidiChannel); NOTE_IDS_LEN],
    /// The index in the `note_ids` ring buffer the next event should be inserted at, wraps back
    /// around to 0 when reaching the end.
    note_ids_idx: usize,
}

/// This is used to register a (predefined) note expression in the `INoteExpressionController`. The
/// data is kept in this module to keep everything related to VST3 note expressions in one place.
///
/// This does not contain value descriptions because those are also predefined as normalized `[0,
/// 1]` values.
pub struct NoteExpressionInfo {
    /// The predefined VST3 note expression type ID for this note expression.
    pub type_id: u32,
    /// The title for the note expression. Also used for the short title because why not.
    pub title: &'static str,
    /// The unit for the note expression.
    pub unit: &'static str,
}

impl Default for NoteExpressionController {
    fn default() -> Self {
        Self {
            note_ids: [(NO_NOTE_ID, 0, 0); NOTE_IDS_LEN],
            note_ids_idx: 0,
        }
    }
}

impl NoteExpressionController {
    /// Register the note ID from a note on event so it can later be retrieved when handling a note
    /// expression value event.
    pub fn register_note(&mut self, event: &NoteOnEvent) {
        let pitch = u8::try_from(event.pitch).unwrap_or(0);
        let channel = u8::try_from(event.channel).unwrap_or(0);

        // DELTON FORK DELTA: nexp-2. A host may use an ID again, on another key: the new note
        // takes the old one's place, or the search would keep finding the old key.
        if event.noteId == NO_NOTE_ID {
            return;
        }
        if let Some(known) = self
            .note_ids
            .iter_mut()
            .find(|(note_id, _, _)| *note_id == event.noteId)
        {
            *known = (event.noteId, pitch, channel);
            return;
        }

        self.note_ids[self.note_ids_idx] = (event.noteId, pitch, channel);
        self.note_ids_idx = (self.note_ids_idx + 1) % NOTE_IDS_LEN;
    }

    /// Translate the note expression value event into an internal nice-plug event, if we handle the
    /// expression type from the note expression value event. The timing is provided here because we
    /// may be splitting buffers on inter-buffer parameter changes.
    pub fn translate_event<S: SysExMessage>(
        &self,
        timing: u32,
        event: &NoteExpressionValueEvent,
    ) -> Option<NoteEvent<S>> {
        if event.noteId == NO_NOTE_ID {
            return None;
        }
        // We're calling it a voice ID, VST3 (and CLAP) calls it a note ID
        let (note_id, key, channel) = *self
            .note_ids
            .iter()
            .find(|(note_id, _, _)| *note_id == event.noteId)?;

        match event.typeId {
            VOLUME_EXPRESSION_ID => Some(NoteEvent::PolyVolume {
                timing,
                voice_id: VoiceID::ID(note_id),
                channel: Channel::Number(channel),
                key: Key::Number(key),
                // Because expression values in VST3 are always in the `[0, 1]` range, they added a
                // 4x scaling factor here to allow the values to go from -infinity to +12 dB
                gain: event.value as f32 * 4.0,
            }),
            PAN_EXPRESSION_ID => Some(NoteEvent::PolyPan {
                timing,
                voice_id: VoiceID::ID(note_id),
                channel: Channel::Number(channel),
                key: Key::Number(key),
                // Our panning expressions are symmetrical around 0
                pan: (event.value as f32 * 2.0) - 1.0,
            }),
            TUNING_EXPRESSION_ID => Some(NoteEvent::PolyTuning {
                timing,
                voice_id: VoiceID::ID(note_id),
                channel: Channel::Number(channel),
                key: Key::Number(key),
                // This denormalized to the same [-120, 120] range used by CLAP and our expression
                // events
                tuning: 240.0 * (event.value as f32 - 0.5),
            }),
            VIBRATO_EXPRESSION_ID => Some(NoteEvent::PolyVibrato {
                timing,
                voice_id: VoiceID::ID(note_id),
                channel: Channel::Number(channel),
                key: Key::Number(key),
                vibrato: event.value as f32,
            }),
            // DELTON FORK DELTA: nexp-2 (upstream has these two swapped)
            EXPRESSION_EXPRESSION_ID => Some(NoteEvent::PolyExpression {
                timing,
                voice_id: VoiceID::ID(note_id),
                channel: Channel::Number(channel),
                key: Key::Number(key),
                expression: event.value as f32,
            }),
            BRIGHTNESS_EXPRESSION_ID => Some(NoteEvent::PolyBrightness {
                timing,
                voice_id: VoiceID::ID(note_id),
                channel: Channel::Number(channel),
                key: Key::Number(key),
                brightness: event.value as f32,
            }),
            _ => None,
        }
    }

    /// Translate a nice-plug note expression event a VST3 `NoteExpressionValueEvent`. Will return
    /// `None` if the event is not a polyphonic expression event, i.e. one of the events handled by
    /// `translate_event()`.
    pub fn translate_event_reverse(
        note_id: i32,
        event: &NoteEvent<impl SysExMessage>,
    ) -> Option<NoteExpressionValueEvent> {
        match &event {
            NoteEvent::PolyVolume { gain, .. } => Some(NoteExpressionValueEvent {
                typeId: VOLUME_EXPRESSION_ID,
                noteId: note_id,
                value: *gain as f64 / 4.0,
            }),
            NoteEvent::PolyPan { pan, .. } => Some(NoteExpressionValueEvent {
                typeId: PAN_EXPRESSION_ID,
                noteId: note_id,
                value: (*pan as f64 + 1.0) / 2.0,
            }),
            NoteEvent::PolyTuning { tuning, .. } => Some(NoteExpressionValueEvent {
                typeId: TUNING_EXPRESSION_ID,
                noteId: note_id,
                value: (*tuning as f64 / 240.0) + 0.5,
            }),
            NoteEvent::PolyVibrato { vibrato, .. } => Some(NoteExpressionValueEvent {
                typeId: VIBRATO_EXPRESSION_ID,
                noteId: note_id,
                value: *vibrato as f64,
            }),
            NoteEvent::PolyExpression { expression, .. } => Some(NoteExpressionValueEvent {
                typeId: EXPRESSION_EXPRESSION_ID,
                noteId: note_id,
                value: *expression as f64,
            }),
            NoteEvent::PolyBrightness { brightness, .. } => Some(NoteExpressionValueEvent {
                typeId: BRIGHTNESS_EXPRESSION_ID,
                noteId: note_id,
                value: *brightness as f64,
            }),
            _ => None,
        }
    }
}

// DELTON FORK DELTA: nexp-2
#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: NoteId, pitch: i16) -> NoteOnEvent {
        NoteOnEvent {
            channel: 0,
            pitch,
            tuning: 0.0,
            velocity: 1.0,
            length: 0,
            noteId: id,
        }
    }

    fn expressed(
        controller: &NoteExpressionController,
        id: NoteId,
        type_id: u32,
    ) -> Option<NoteEvent<()>> {
        let event = NoteExpressionValueEvent {
            typeId: type_id,
            noteId: id,
            value: 0.75,
        };
        controller.translate_event(3, &event)
    }

    fn key_of(controller: &NoteExpressionController, id: NoteId) -> Option<Key> {
        match expressed(controller, id, VIBRATO_EXPRESSION_ID)? {
            NoteEvent::PolyVibrato { key, .. } => Some(key),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn expression_and_brightness_are_not_swapped() {
        let mut controller = NoteExpressionController::default();
        controller.register_note(&note(7, 60));
        assert!(matches!(
            expressed(&controller, 7, EXPRESSION_EXPRESSION_ID),
            Some(NoteEvent::PolyExpression { timing: 3, expression, .. }) if expression == 0.75
        ));
        assert!(matches!(
            expressed(&controller, 7, BRIGHTNESS_EXPRESSION_ID),
            Some(NoteEvent::PolyBrightness { timing: 3, brightness, .. }) if brightness == 0.75
        ));
    }

    #[test]
    fn an_id_used_again_means_its_newest_note() {
        let mut controller = NoteExpressionController::default();
        controller.register_note(&note(0, 60));
        controller.register_note(&note(0, 72));
        assert_eq!(key_of(&controller, 0), Some(Key::Number(72)));
    }

    #[test]
    fn an_unknown_or_missing_id_means_no_note() {
        let mut controller = NoteExpressionController::default();
        assert_eq!(key_of(&controller, 0), None);
        controller.register_note(&note(-1, 60));
        assert_eq!(key_of(&controller, -1), None);
    }

    #[test]
    fn two_hundred_held_notes_all_keep_their_expression() {
        let mut controller = NoteExpressionController::default();
        for id in 0..200 {
            controller.register_note(&note(id, (id % 128) as i16));
        }
        for id in 0..200 {
            let key = Key::Number((id % 128) as u8);
            assert_eq!(key_of(&controller, id), Some(key), "{id}");
        }
    }
}
