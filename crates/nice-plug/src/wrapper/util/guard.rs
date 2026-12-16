//! The panic guard for every function a host calls. A panic that unwinds out of an `extern "C"` or
//! `extern "system"` function aborts the process, and in a plugin the process is the user's DAW.
// DELTON FORK DELTA: hqk-2

use std::panic::{AssertUnwindSafe, catch_unwind};

/// Runs one host-called entry point. A panic becomes `on_panic`, logged with the entry's name.
pub(crate) fn guard<R>(entry: &'static str, on_panic: R, body: impl FnOnce() -> R) -> R {
    guard_with(entry, move || on_panic, body)
}

/// As [`guard`], with the fallback computed only after a panic (for a fallback that does work, such
/// as silencing the host's buffers).
pub(crate) fn guard_with<R>(
    entry: &'static str,
    on_panic: impl FnOnce() -> R,
    body: impl FnOnce() -> R,
) -> R {
    let result = catch_unwind(AssertUnwindSafe(|| {
        super::panic_probe::fire(entry);
        body()
    }));
    match result {
        Ok(value) => value,
        Err(payload) => {
            crate::nice_error!("{entry}: a panic was caught at the plugin boundary");
            // A payload whose `Drop` panics must not escape either.
            let _ = catch_unwind(AssertUnwindSafe(move || drop(payload)));
            on_panic()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_panic_becomes_the_fallback() {
        assert_eq!(guard("t", 7, || 1), 1);
        assert_eq!(guard("t", 7, || panic!("x")), 7);

        let fallback_calls = Cell::new(0);
        let value = guard_with(
            "t",
            || {
                fallback_calls.set(fallback_calls.get() + 1);
                7
            },
            || 1,
        );
        assert_eq!((value, fallback_calls.get()), (1, 0));
        let value = guard_with(
            "t",
            || {
                fallback_calls.set(fallback_calls.get() + 1);
                7
            },
            || panic!("x"),
        );
        assert_eq!((value, fallback_calls.get()), (7, 1));
    }

    /// The byte index just past the `}` that matches the `{` at `open`. String and character
    /// literals and `//` comments are skipped, so braces inside them do not count.
    fn after_matching_brace(source: &[u8], open: usize) -> usize {
        assert_eq!(source[open], b'{');
        let mut depth = 0usize;
        let mut i = open;
        while i < source.len() {
            match source[i] {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                b'"' => {
                    i += 1;
                    while source[i] != b'"' {
                        if source[i] == b'\\' {
                            i += 1;
                        }
                        i += 1;
                    }
                }
                b'\'' => {
                    // A character literal; anything else with a quote is a lifetime
                    if source[i + 1] == b'\\' {
                        i += 2;
                        while source[i] != b'\'' {
                            i += 1;
                        }
                    } else if source[i + 2] == b'\'' {
                        i += 2;
                    }
                }
                b'/' if source[i + 1] == b'/' => {
                    while source[i] != b'\n' {
                        i += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        panic!("unbalanced braces");
    }

    /// Whether `body` runs inside the guard.
    fn is_guarded(body: &str) -> bool {
        body.contains("guard(") || body.contains("guard_with(")
    }

    /// The part of a source file before its test module.
    fn production_code(source: &str) -> &str {
        source.split("\n#[cfg(test)]").next().unwrap()
    }

    /// Functions this slice leaves unguarded, by name. None.
    const EXEMPT: &[&str] = &[];

    #[test]
    fn every_clap_entry_point_is_guarded() {
        let source = production_code(include_str!("../clap/wrapper.rs"));
        let bytes = source.as_bytes();
        let mut checked = 0;
        let mut search_from = 0;
        while let Some(found) = source[search_from..].find("unsafe extern \"C\" fn ") {
            let name_start = search_from + found + "unsafe extern \"C\" fn ".len();
            search_from = name_start;
            // A function pointer type (`unsafe extern "C" fn(`) has no name
            if bytes[name_start] == b'(' {
                continue;
            }
            let name_end = name_start
                + source[name_start..]
                    .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap();
            let name = &source[name_start..name_end];
            let open = name_end + source[name_end..].find('{').unwrap();
            let body = &source[open..after_matching_brace(bytes, open)];
            checked += 1;
            if EXEMPT.contains(&name) {
                continue;
            }
            assert!(
                is_guarded(body),
                "the CLAP entry point `{name}` does not run its body inside the panic guard"
            );
        }
        assert!(checked >= 50, "found only {checked} CLAP entry points");
    }

    #[test]
    fn every_vst3_entry_point_is_guarded() {
        let mut checked = 0;
        for (file, source) in [
            ("vst3/wrapper.rs", include_str!("../vst3/wrapper.rs")),
            ("vst3/view.rs", include_str!("../vst3/view.rs")),
        ] {
            let source = production_code(source);
            let bytes = source.as_bytes();
            let mut search_from = 0;
            while let Some(found) = source[search_from..].find("\nimpl<P: Vst3Plugin> ") {
                let header_start = search_from + found + 1;
                let open = header_start + source[header_start..].find('{').unwrap();
                let header = &source[header_start..open];
                let block_end = after_matching_brace(bytes, open);
                search_from = block_end;
                let is_entry_impl = [
                    " for Wrapper<P>",
                    " for WrapperView<P>",
                    " for RunLoopEventHandler<P>",
                ]
                .iter()
                .any(|target| header.contains(target))
                    && !["Class for", "Default for", "Drop for"]
                        .iter()
                        .any(|excluded| header.contains(excluded));
                if !is_entry_impl {
                    continue;
                }
                let block = &source[open..block_end];
                for method in block.match_indices("\n    ") {
                    let rest = &block[method.0 + 5..];
                    let Some(rest) = rest
                        .strip_prefix("unsafe fn ")
                        .or_else(|| rest.strip_prefix("fn "))
                    else {
                        continue;
                    };
                    let name = &rest[..rest.find('(').unwrap()];
                    let body_open = method.0
                        + 5
                        + (rest.as_ptr() as usize - block[method.0 + 5..].as_ptr() as usize)
                        + rest.find('{').unwrap();
                    let body = &block[body_open..after_matching_brace(block.as_bytes(), body_open)];
                    checked += 1;
                    if EXEMPT.contains(&name) {
                        continue;
                    }
                    assert!(
                        is_guarded(body),
                        "the VST3 entry point `{name}` in {file} does not run its body inside the panic guard"
                    );
                }
            }
        }
        assert!(checked >= 60, "found only {checked} VST3 entry points");
    }
}
