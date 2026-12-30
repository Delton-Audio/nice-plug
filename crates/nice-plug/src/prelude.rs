// Used in [`AudioIOLayout`]
pub use std::num::NonZeroU32;

// Re-export the macros, derive macros are already re-exported from their respective modules
pub use crate::debug::*;

pub use crate::nice_export_clap;
// DELTON FORK DELTA (au-1): cfg-gated because the macro lives in the feature-gated `auv2` module.
#[cfg(feature = "auv2")]
pub use crate::nice_export_auv2;
#[cfg(feature = "vst3")]
pub use crate::nice_export_vst3;
#[cfg(feature = "standalone")]
pub use crate::wrapper::standalone::{nice_export_standalone, nice_export_standalone_with_args};

pub use crate::formatters;
pub use crate::util;

pub use crate::audio_setup::{
    AudioIOLayout, AuxiliaryBuffers, BufferConfig, PortNames, ProcessMode, new_nonzero_u32,
};
pub use crate::buffer::Buffer;
pub use crate::context::PluginApi;
pub use crate::context::activate::ActivateContext;
#[cfg(feature = "editor")]
pub use crate::context::gui::{AsyncExecutor, GuiContextInner, ParamSetter};
// DELTON FORK DELTA: au-4a
pub use crate::context::process::{
    AudioWorkgroup, ParamAutomationPoint, ParamModulationPoint, ProcessContext, RawSysEx,
    Transport, VoiceModulationPoint,
};
pub use crate::context::remote_controls::{
    RemoteControlsContext, RemoteControlsPage, RemoteControlsSection,
};
#[cfg(feature = "editor")]
pub use crate::editor::{
    Editor, Modifiers, OffscreenEditor, ParentWindowHandle, ResizeHint, VirtualKeyCode,
};
// DELTON FORK DELTA: fpass-host
pub use crate::host_info::HostInfo;
// DELTON FORK DELTA: hpre-1
pub use crate::host_notices::{HostNoticeSink, HostNotices};
// DELTON FORK DELTA: hpre-2
pub use crate::host_presets::{HostPresets, ProgramList};
pub use crate::midi::sysex::SysExMessage;
pub use crate::midi::{MidiConfig, NoteEvent, PluginNoteEvent, control_change};
// DELTON FORK DELTA: keylab-1
pub use crate::note_names::{NoteName, NoteNames};
pub use crate::params::Params;
pub use crate::params::enums::{Enum, EnumParam};
pub use crate::params::internals::ParamPtr;
pub use crate::params::range::{FloatRange, IntRange};
pub use crate::params::smoothing::{AtomicF32, Smoothable, Smoother, SmoothingStyle};
pub use crate::params::{BoolParam, FloatParam, IntParam, Param, ParamFlags};
pub use crate::plugin::PluginState;
pub use crate::plugin::{Plugin, ProcessStatus, TaskExecutor};
// DELTON FORK DELTA: tinfo-1
pub use crate::plugin::{PluginLocation, TrackColor, TrackFlags, TrackInfo, TrackInfoSink};
pub use crate::wrapper::clap::features::ClapFeature;
pub use crate::wrapper::clap::{ClapPlugin, PolyModulationConfig};
// DELTON FORK DELTA: hpre-2
pub use crate::wrapper::clap::{PresetContent, PresetDiscovery, PresetLocation, PresetMetadata};
#[cfg(feature = "vst3")]
pub use crate::wrapper::vst3::Vst3Plugin;
// DELTON FORK DELTA (au-1)
#[cfg(feature = "auv2")]
pub use crate::wrapper::auv2::{AuPlugin, AuType};
#[cfg(feature = "vst3")]
pub use crate::wrapper::vst3::subcategories::Vst3SubCategory;
