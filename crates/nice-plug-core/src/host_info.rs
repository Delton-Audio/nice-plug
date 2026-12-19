//! What a plugin may learn about the program hosting it.
// DELTON FORK DELTA: fpass-host

use std::ffi::{CStr, c_char};

/// The name of the program hosting a plugin, plus its vendor and version where the plugin format
/// gives them. Every field is `None` when the host does not say.
///
/// Handed to the plugin once, through
/// [`Plugin::attach_host_info()`][crate::plugin::Plugin::attach_host_info()]:
///
/// - **CLAP** gives all three (`clap_host.name`, `.vendor` and `.version`).
/// - **VST3** gives the name only (`IHostApplication::getName`); `vendor` and `version` are `None`.
/// - **AU** and the **standalone** wrapper give nothing, and the method is not called.
///
/// A text is trimmed, and one that is empty (or only whitespace) is `None`, never `Some("")`.
// DELTON FORK DELTA: fpass-host
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostInfo {
    /// The host's name, such as `"Ableton Live"`.
    pub name: Option<String>,
    /// The host's vendor, where the format reports one.
    pub vendor: Option<String>,
    /// The host's version string, where the format reports one.
    pub version: Option<String>,
}

impl HostInfo {
    /// Whether the host said nothing at all.
    pub fn is_empty(&self) -> bool {
        self.name.is_none() && self.vendor.is_none() && self.version.is_none()
    }

    /// A text the host gave as bytes: invalid UTF-8 is replaced lossily, the result is trimmed, and
    /// an empty result is `None`.
    pub fn text_from_bytes(bytes: &[u8]) -> Option<String> {
        let text = String::from_utf8_lossy(bytes);
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    /// A text the host gave as a C string pointer. A null pointer is `None`; the rest is as for
    /// [`text_from_bytes()`][Self::text_from_bytes()].
    ///
    /// # Safety
    ///
    /// A non-null `ptr` must point to a NUL-terminated string that is valid for the call.
    pub unsafe fn text_from_c_ptr(ptr: *const c_char) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        Self::text_from_bytes(unsafe { CStr::from_ptr(ptr) }.to_bytes())
    }

    /// A text the host gave as UTF-16 units (VST3's `String128`): read up to the first NUL, or to
    /// the end when there is none. Unpaired surrogates are replaced; the result is trimmed, and an
    /// empty result is `None`.
    pub fn text_from_utf16(units: &[u16]) -> Option<String> {
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        let text = String::from_utf16_lossy(&units[..end]);
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_null_c_string_is_none() {
        assert_eq!(unsafe { HostInfo::text_from_c_ptr(std::ptr::null()) }, None);
    }

    #[test]
    fn an_empty_or_blank_c_string_is_none() {
        for text in [&b"\0"[..], b"   \0", b"\t \n\0"] {
            let got = unsafe { HostInfo::text_from_c_ptr(text.as_ptr().cast()) };
            assert_eq!(got, None, "{text:?}");
        }
    }

    #[test]
    fn a_c_string_is_trimmed() {
        let got = unsafe { HostInfo::text_from_c_ptr(c"  Ableton Live \n".as_ptr()) };
        assert_eq!(got.as_deref(), Some("Ableton Live"));
    }

    #[test]
    fn invalid_utf8_is_read_lossily() {
        let got = unsafe { HostInfo::text_from_c_ptr(c"Host \xFF\xFE end".as_ptr()) };
        assert_eq!(got.as_deref(), Some("Host \u{FFFD}\u{FFFD} end"));
        assert_eq!(
            HostInfo::text_from_bytes(&[0xFF]).as_deref(),
            Some("\u{FFFD}")
        );
        assert_eq!(HostInfo::text_from_bytes(b""), None);
    }

    #[test]
    fn utf16_stops_at_the_first_nul() {
        let mut units = [0u16; 128];
        for (slot, unit) in units.iter_mut().zip("Reaper".encode_utf16()) {
            *slot = unit;
        }
        // Text after the NUL is not part of the name.
        units[10] = u16::from(b'x');
        assert_eq!(HostInfo::text_from_utf16(&units).as_deref(), Some("Reaper"));
    }

    #[test]
    fn utf16_without_a_nul_reads_all_128_units() {
        let units = [u16::from(b'a'); 128];
        let got = HostInfo::text_from_utf16(&units).unwrap();
        assert_eq!(got.len(), 128);
    }

    #[test]
    fn an_empty_or_blank_utf16_name_is_none() {
        assert_eq!(HostInfo::text_from_utf16(&[0u16; 128]), None);
        assert_eq!(HostInfo::text_from_utf16(&[]), None);
        let mut blank = [0u16; 128];
        blank[0] = u16::from(b' ');
        assert_eq!(HostInfo::text_from_utf16(&blank), None);
    }

    #[test]
    fn utf16_keeps_non_ascii_and_replaces_a_lone_surrogate() {
        let units: Vec<u16> = "Rêve ♪".encode_utf16().collect();
        assert_eq!(HostInfo::text_from_utf16(&units).as_deref(), Some("Rêve ♪"));
        assert_eq!(
            HostInfo::text_from_utf16(&[0xD800, u16::from(b'a')]).as_deref(),
            Some("\u{FFFD}a")
        );
    }

    #[test]
    fn a_default_host_info_is_empty() {
        assert!(HostInfo::default().is_empty());
        let named = HostInfo {
            name: Some("x".into()),
            ..HostInfo::default()
        };
        assert!(!named.is_empty());
    }
}
