// DELTON FORK DELTA: mout-2, storage for raw SysEx messages.
use nice_plug_core::context::process::{RawSysEx, is_whole_sysex};

/// The SysEx messages of a block: one byte arena and an index into it. Never grows.
pub(crate) struct RawSysExList {
    /// `(timing, start, length)` into `bytes`.
    entries: Vec<(u32, u32, u32)>,
    bytes: Vec<u8>,
    max_entries: usize,
    capacity: usize,
    overflowed: bool,
}

impl RawSysExList {
    /// Preallocates room for `capacity` bytes. 0 is valid (off: nothing is stored).
    pub fn new(capacity: usize) -> Self {
        let max_entries = if capacity == 0 {
            0
        } else {
            (capacity / 8).max(16)
        };
        Self {
            entries: Vec::with_capacity(max_entries),
            bytes: Vec::with_capacity(capacity),
            max_entries,
            capacity,
            overflowed: false,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes.clear();
        self.overflowed = false;
    }

    /// Appends a whole message. One that is not whole is dropped, one that does not fit is
    /// dropped and sets the overflow flag.
    pub fn push(&mut self, timing: u32, message: &[u8]) {
        if is_whole_sysex(message) {
            self.push_checked(timing, message);
        }
    }

    fn push_checked(&mut self, timing: u32, message: &[u8]) {
        if self.entries.len() >= self.max_entries || message.len() > self.capacity - self.bytes.len()
        {
            self.overflowed = true;
            return;
        }
        let start = self.bytes.len() as u32;
        self.bytes.extend_from_slice(message);
        self.entries.push((timing, start, message.len() as u32));
    }

    /// Stable in-place insertion sort by time. No allocation.
    pub fn sort_by_timing(&mut self) {
        for i in 1..self.entries.len() {
            let mut j = i;
            while j > 0 && self.entries[j - 1].0 > self.entries[j].0 {
                self.entries.swap(j - 1, j);
                j -= 1;
            }
        }
    }

    pub fn iter(&self) -> RawSysEx<'_> {
        RawSysEx::new(&self.entries, &self.bytes)
    }

    pub fn overflowed(&self) -> bool {
        self.overflowed
    }

    /// Appends every message of `source`, in its order.
    #[cfg_attr(not(all(feature = "auv2", target_os = "macos")), allow(dead_code))]
    pub fn extend_from(&mut self, source: &Self) {
        self.overflowed |= source.overflowed;
        for (timing, message) in source.iter() {
            self.push_checked(timing, message);
        }
    }

    /// Moves every message at or past `end` to the sample before it.
    #[cfg_attr(not(all(feature = "auv2", target_os = "macos")), allow(dead_code))]
    pub fn clamp_timing(&mut self, end: u32) {
        let last = end.saturating_sub(1);
        for entry in &mut self.entries {
            entry.0 = entry.0.min(last);
        }
    }

    /// Clears `self`, then copies every message of `source` timed in `start..end`, with
    /// `timing - start`. `source` must be sorted.
    #[cfg_attr(not(feature = "vst3"), allow(dead_code))]
    pub fn fill_rebased_window(&mut self, source: &Self, start: u32, end: u32) {
        self.clear();
        self.overflowed = source.overflowed;
        for (timing, message) in source.iter() {
            if timing >= start && timing < end {
                self.push_checked(timing - start, message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(data: usize) -> Vec<u8> {
        let mut message = vec![0x11; data + 2];
        message[0] = 0xf0;
        message[data + 1] = 0xf7;
        message
    }

    fn held(list: &RawSysExList) -> Vec<(u32, usize)> {
        list.iter()
            .map(|(timing, bytes)| (timing, bytes.len()))
            .collect()
    }

    #[test]
    fn a_full_list_refuses_whole_messages_only() {
        let mut list = RawSysExList::new(32);
        list.push(0, &message(18));
        list.push(1, &message(18));
        list.push(2, &message(8));
        assert_eq!(held(&list), [(0, 20), (2, 10)]);
        assert!(list.overflowed());
        list.clear();
        list.push(0, &message(30));
        assert_eq!(held(&list), [(0, 32)]);
        assert!(!list.overflowed());
    }

    #[test]
    fn only_whole_messages_are_held() {
        let mut list = RawSysExList::new(64);
        let refused: [&[u8]; 6] = [
            &[],
            &[0xf0],
            &[0xf0, 1],
            &[1, 0xf7],
            &[0xf0, 0x80, 0xf7],
            &[0x90, 60, 100],
        ];
        for bytes in refused {
            list.push(0, bytes);
        }
        assert_eq!(held(&list), []);
        assert!(!list.overflowed());
        list.push(0, &[0xf0, 0xf7]);
        assert_eq!(held(&list), [(0, 2)]);
    }

    #[test]
    fn a_window_holds_its_messages_in_order_and_rebased() {
        let mut source = RawSysExList::new(64);
        source.push(9, &message(1));
        source.push(4, &message(2));
        source.push(4, &message(3));
        source.push(20, &message(4));
        source.sort_by_timing();
        assert_eq!(held(&source), [(4, 4), (4, 5), (9, 3), (20, 6)]);
        let mut window = RawSysExList::new(64);
        window.fill_rebased_window(&source, 4, 20);
        assert_eq!(held(&window), [(0, 4), (0, 5), (5, 3)]);
    }
}
