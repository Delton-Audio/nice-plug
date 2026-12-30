//! Information about the track a plugin is placed on, as reported by the host.

use std::sync::Arc;

// DELTON FORK DELTA: tinfo-1
/// A private bit of `clap_track_info::flags` between a plugin that hosts another one of this
/// library (a hot reload proxy) and that one: the outer host did not say what kind of track it is,
/// so the three clear CLAP kind flags are not an answer. CLAP has no way to say it.
pub const CLAP_TRACK_INFO_DELTON_NO_KIND: u64 = 1 << 63;

// DELTON FORK DELTA: tinfo-1
/// What [`Plugin::track_info_sink()`][crate::plugin::Plugin::track_info_sink()] hands the wrapper.
/// Called on the host's main thread, with all of what is known, each time that changes.
pub type TrackInfoSink = Arc<dyn Fn(TrackInfo) + Send + Sync>;

/// Information about the track the plugin is currently placed on. Not all hosts provide this
/// information, and not all fields may be available at once.
///
/// CLAP hosts answer with the whole of it each time. VST3 hosts send parts, which the wrapper
/// collects. Audio Units say the name only.
// DELTON FORK DELTA: tinfo-1
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrackInfo {
    name: Option<String>,
    color: Option<TrackColor>,
    flags: Option<TrackFlags>,
    audio_channels: Option<u32>,
    channel_index: Option<i64>,
    location: Option<PluginLocation>,
}

impl TrackInfo {
    /// An empty `name` is no name.
    pub fn new(name: impl Into<String>, color: Option<TrackColor>) -> Self {
        Self {
            color,
            ..Self::default()
        }
        .with_name(Some(name.into()))
    }

    // DELTON FORK DELTA: tinfo-1
    /// An empty name is no name.
    pub fn with_name(mut self, name: Option<String>) -> Self {
        self.name = name.filter(|name| !name.is_empty());
        self
    }

    // DELTON FORK DELTA: tinfo-1
    pub fn with_color(mut self, color: Option<TrackColor>) -> Self {
        self.color = color;
        self
    }

    // DELTON FORK DELTA: tinfo-1
    pub fn with_flags(mut self, flags: Option<TrackFlags>) -> Self {
        self.flags = flags;
        self
    }

    // DELTON FORK DELTA: tinfo-1
    pub fn with_audio_channels(mut self, channels: Option<u32>) -> Self {
        self.audio_channels = channels;
        self
    }

    // DELTON FORK DELTA: tinfo-1
    pub fn with_channel_index(mut self, index: Option<i64>) -> Self {
        self.channel_index = index;
        self
    }

    // DELTON FORK DELTA: tinfo-1
    pub fn with_location(mut self, location: Option<PluginLocation>) -> Self {
        self.location = location;
        self
    }

    /// The track's name, empty when the host has not said one.
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or("")
    }

    // DELTON FORK DELTA: tinfo-1
    /// The track's name, where the host has said one.
    pub fn track_name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn color(&self) -> Option<TrackColor> {
        self.color
    }

    // DELTON FORK DELTA: tinfo-1
    /// What kind of track it is. CLAP only.
    pub fn flags(&self) -> Option<TrackFlags> {
        self.flags
    }

    // DELTON FORK DELTA: tinfo-1
    /// The track's number of audio channels. CLAP only.
    pub fn audio_channels(&self) -> Option<u32> {
        self.audio_channels
    }

    // DELTON FORK DELTA: tinfo-1
    /// The channel's number in the host's mixer, 1 for the first. VST3 only.
    pub fn channel_index(&self) -> Option<i64> {
        self.channel_index
    }

    // DELTON FORK DELTA: tinfo-1
    /// Where on the channel the plugin sits. VST3 only.
    pub fn location(&self) -> Option<PluginLocation> {
        self.location
    }
}

// DELTON FORK DELTA: tinfo-1
/// The kinds of track CLAP tells apart. All false for an ordinary track.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrackFlags {
    pub return_track: bool,
    pub bus: bool,
    pub master: bool,
}

// DELTON FORK DELTA: tinfo-1
/// Where on its channel a plugin sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginLocation {
    PreFader,
    PostFader,
    UsedAsPanner,
}

/// An RGBA color associated with a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackColor {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
}

impl TrackColor {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgba(self) -> (u8, u8, u8, u8) {
        (self.r, self.g, self.b, self.a)
    }
}
