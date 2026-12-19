#![cfg_attr(feature = "simd", feature(portable_simd))]
#![allow(clippy::type_complexity)]

pub mod audio_setup;
pub mod buffer;
pub mod context;
pub mod formatters;
// DELTON FORK DELTA: fpass-host
pub mod host_info;
// DELTON FORK DELTA: hpre-1
pub mod host_notices;
// DELTON FORK DELTA: hpre-2
pub mod host_presets;
pub mod midi;
// DELTON FORK DELTA: keylab-1
pub mod note_names;
pub mod params;
pub mod plugin;
pub mod util;

#[cfg(feature = "editor")]
pub mod editor;

// These macros are also in the crate root and in the prelude, but having the module itself be pub
// as well makes it easy to import _just_ the macros without using `#[macro_use] extern crate nice-plug-core;`
#[macro_use]
pub mod debug;

/// A re-export of the `tracing` crate for use in the debug macros. This should not be used directly.
#[doc(no_inline)]
pub use tracing;
