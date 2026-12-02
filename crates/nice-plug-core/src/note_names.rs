//! Names for the plugin's MIDI keys, as the host's piano roll and drum editor show them.
// DELTON FORK DELTA: keylab-1

/// One named MIDI key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteName {
    /// The MIDI key, 0..=127. A name for a key above 127 is never shown.
    pub key: u8,
    /// The MIDI channel the name applies to, 0..=15, or `None` for every channel. A format that has
    /// no per-channel names (VST3) uses the first name for the key that applies to channel 0.
    pub channel: Option<u8>,
    /// What the host shows for the key.
    pub name: String,
}

impl NoteName {
    /// A name for `key` on every channel.
    pub fn new(key: u8, name: impl Into<String>) -> Self {
        Self {
            key,
            channel: None,
            name: name.into(),
        }
    }

    /// Whether this name applies to `channel`.
    pub fn applies_to(&self, channel: u8) -> bool {
        self.channel.is_none_or(|c| c == channel)
    }
}

/// The plugin's key names as the host asks for them: the CLAP `note-name` extension and the VST3
/// program pitch names. The wrapper asks the plugin for one of these once, through
/// [`Plugin::note_names()`][crate::plugin::Plugin::note_names()], and keeps it, so a host query
/// never locks the plugin (which the audio thread may hold). When the names change, the plugin
/// calls [`HostNotices::note_names_changed()`][crate::host_notices::HostNotices::note_names_changed()]
/// and the host asks again.
///
/// Called on the host's main thread only.
pub trait NoteNames: Send + Sync {
    /// The names now, in any order. A key may have several names on different channels. Empty
    /// when no key has a name at the moment.
    fn note_names(&self) -> Vec<NoteName>;
}

/// The name a format without per-channel names shows for `key`: the first one in `names` that
/// applies to channel 0.
pub fn name_for_key(names: &[NoteName], key: u8) -> Option<&str> {
    names
        .iter()
        .find(|n| n.key == key && n.applies_to(0))
        .map(|n| n.name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_name_on_channel_zero_wins_for_a_key() {
        let names = vec![
            NoteName {
                key: 36,
                channel: Some(1),
                name: "Second channel".into(),
            },
            NoteName::new(36, "Kick"),
            NoteName::new(36, "Later"),
        ];
        assert_eq!(name_for_key(&names, 36), Some("Kick"));
        assert_eq!(name_for_key(&names, 37), None);
    }

    #[test]
    fn a_name_without_a_channel_applies_to_every_channel() {
        let name = NoteName::new(60, "C");
        assert!((0..16).all(|c| name.applies_to(c)));
        let on_three = NoteName {
            channel: Some(3),
            ..name
        };
        assert!(on_three.applies_to(3));
        assert!(!on_three.applies_to(0));
    }
}
