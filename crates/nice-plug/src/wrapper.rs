//! Wrappers for different plugin types. Each wrapper has an entry point macro that you can pass the
//! name of a type that implements `Plugin` to. The macro will handle the rest.

pub mod clap;
pub(crate) mod state;
pub(crate) mod util;

// DELTON FORK DELTA: module-deinit hooks (offered upstream).
static MODULE_DEINIT_HOOKS: std::sync::Mutex<Vec<fn()>> = std::sync::Mutex::new(Vec::new());

/// Register a function to run when the host deinitializes this plugin module: CLAP's
/// `clap_entry.deinit`, and the VST3 module exit (`ExitDll` on Windows, `bundleExit` on macOS,
/// `ModuleExit` on Linux). This is the last code the library runs before the host may unload the
/// module, so it is where a library layered on nice-plug joins threads it still owns. An Audio
/// Unit has no module exit, so the AUv2 wrapper never runs them.
///
/// Hooks run in registration order when the last entry into the library has left (see
/// [`leave_module`]). The host may enter it again afterwards without unloading it, and leave again,
/// so a hook must be idempotent and whatever it stops must be able to start again. A hook may
/// register another hook; it must not enter or leave the module. Registering the same function
/// twice runs it twice.
pub fn on_module_deinit(hook: fn()) {
    let mut hooks = MODULE_DEINIT_HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    hooks.push(hook);
}

/// Run every registered hook. Called by the export macros; public (but `#[doc(hidden)]`) only so
/// the macro expansion in a plugin crate can reach it.
#[doc(hidden)]
pub fn run_module_deinit_hooks() {
    let hooks = MODULE_DEINIT_HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    for hook in hooks {
        hook();
    }
}

// DELTON FORK DELTA: dfix-fork-1
/// How many entries into this library (CLAP `init`, VST3 `InitDll` / `ModuleEntry` /
/// `bundleEntry`) have no exit yet. One count for both formats, so a library that exports both is
/// entered while either of them is.
static MODULE_USES: std::sync::Mutex<usize> = std::sync::Mutex::new(0);

fn module_uses() -> std::sync::MutexGuard<'static, usize> {
    MODULE_USES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Count one entry into the library. Called by the export macros. Waits while the last exit is
/// running the hooks.
#[doc(hidden)]
pub fn enter_module() {
    let mut uses = module_uses();
    *uses = uses.saturating_add(1);
}

/// Count one exit, and run the module-deinit hooks when no entry is left. An exit with no entry
/// (a host that never called it) runs them too and leaves the count at zero. Called by the export
/// macros. The count stays locked while the hooks run, so a hook must not call
/// [`enter_module`] or this function.
#[doc(hidden)]
pub fn leave_module() {
    let mut uses = module_uses();
    *uses = uses.saturating_sub(1);
    if *uses == 0 {
        run_module_deinit_hooks();
    }
}

// DELTON FORK DELTA: hqk-2
/// Runs one host-called entry point of an export macro's expansion under the panic guard. Public
/// (but `#[doc(hidden)]`) only so the macro expansion in a plugin crate can reach it.
#[doc(hidden)]
pub fn guard_entry<R>(entry: &'static str, on_panic: R, body: impl FnOnce() -> R) -> R {
    util::guard::guard(entry, on_panic, body)
}

#[cfg(feature = "standalone")]
pub mod standalone;
#[cfg(feature = "vst3")]
pub mod vst3;
// DELTON FORK DELTA (au-1)
#[cfg(feature = "auv2")]
pub mod auv2;

// This is used by the wrappers.
pub use util::setup_logger;

// DELTON FORK DELTA
#[cfg(test)]
mod module_deinit_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER_A: AtomicUsize = AtomicUsize::new(0);
    static COUNTER_OTHER: AtomicUsize = AtomicUsize::new(0);
    static ORDER: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn increment_a() {
        COUNTER_A.fetch_add(1, Ordering::SeqCst);
    }

    fn record_one() {
        ORDER.lock().unwrap().push(b'1');
    }

    fn record_two() {
        ORDER.lock().unwrap().push(b'2');
    }

    fn register_other() {
        on_module_deinit(increment_other);
    }

    fn increment_other() {
        COUNTER_OTHER.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn a_registered_hook_runs_on_each_deinit() {
        let _test_lock = TEST_LOCK.lock().unwrap();
        let before = COUNTER_A.load(Ordering::SeqCst);
        on_module_deinit(increment_a);
        run_module_deinit_hooks();
        run_module_deinit_hooks();
        assert_eq!(COUNTER_A.load(Ordering::SeqCst) - before, 2);
    }

    // DELTON FORK DELTA: dfix-fork-1
    static COUNTER_C: AtomicUsize = AtomicUsize::new(0);

    // A counter of its own: the other tests count runs of theirs, and every hook stays registered.
    fn increment_c() {
        COUNTER_C.fetch_add(1, Ordering::SeqCst);
    }

    // DELTON FORK DELTA: dfix-fork-1
    #[test]
    fn hooks_run_only_when_the_last_entry_leaves() {
        let _test_lock = TEST_LOCK.lock().unwrap();
        on_module_deinit(increment_c);
        let added = |since: usize| COUNTER_C.load(Ordering::SeqCst) - since;

        let start = COUNTER_C.load(Ordering::SeqCst);
        enter_module();
        enter_module();
        leave_module();
        assert_eq!(added(start), 0, "an exit with an entry left runs no hook");
        leave_module();
        assert_eq!(added(start), 1, "the last exit runs the hooks once");

        // An exit without an entry runs them, and the count does not wrap.
        let start = COUNTER_C.load(Ordering::SeqCst);
        leave_module();
        assert_eq!(added(start), 1);

        // The next entry counts from one.
        let start = COUNTER_C.load(Ordering::SeqCst);
        enter_module();
        assert_eq!(added(start), 0);
        leave_module();
        assert_eq!(added(start), 1);
    }

    #[test]
    fn hooks_run_in_registration_order() {
        let _test_lock = TEST_LOCK.lock().unwrap();
        on_module_deinit(record_one);
        on_module_deinit(record_two);
        run_module_deinit_hooks();
        let order = ORDER.lock().unwrap();
        assert!(order.windows(2).any(|pair| pair == b"12"));
    }

    #[test]
    fn a_hook_may_register_another_hook_without_deadlock() {
        let _test_lock = TEST_LOCK.lock().unwrap();
        let before = COUNTER_OTHER.load(Ordering::SeqCst);
        on_module_deinit(register_other);
        run_module_deinit_hooks();
        run_module_deinit_hooks();
        assert!(COUNTER_OTHER.load(Ordering::SeqCst) > before);
    }
}

// DELTON FORK DELTA: hqk-1
#[cfg(test)]
mod tests {
    #[test]
    fn no_wrapper_borrows_the_buffer_manager_with_a_panicking_borrow() {
        // A source guard: the race (a host activating on another thread while `process` runs)
        // cannot be made deterministic from a test.
        for (file, source) in [
            ("vst3/wrapper.rs", include_str!("wrapper/vst3/wrapper.rs")),
            ("clap/wrapper.rs", include_str!("wrapper/clap/wrapper.rs")),
            ("auv2/wrapper.rs", include_str!("wrapper/auv2/wrapper.rs")),
        ] {
            assert!(
                !source.contains("buffer_manager.borrow_mut()"),
                "{file} takes the buffer manager with a panicking `borrow_mut()`; use `try_borrow_mut()`"
            );
        }
    }
}
