//! The panic probe: makes one named entry point panic once, for tests of the plugin boundary.
//! Without the `panic-probe` feature both functions do nothing.
// DELTON FORK DELTA: hqk-2

/// Arms the probe: the next guarded entry point named `entry` panics once, inside its guard.
#[cfg(feature = "panic-probe")]
pub fn arm(entry: &'static str) {
    *ARMED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(entry);
    IS_ARMED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Panics once if the probe is armed with `entry`. The guard calls it before an entry point's
/// body; code outside the fork (the backend's editor construction) calls it at its own named
/// points.
#[cfg(feature = "panic-probe")]
pub fn fire(entry: &str) {
    // Nothing armed (nearly always): no lock, so a guarded entry point costs one load
    if !IS_ARMED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let fire = {
        let mut armed = ARMED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *armed == Some(entry) {
            *armed = None;
            IS_ARMED.store(false, std::sync::atomic::Ordering::SeqCst);
            true
        } else {
            false
        }
    };
    // The lock is released before the panic, so the panic does not poison it.
    if fire {
        panic!("panic probe: {entry}");
    }
}

#[cfg(feature = "panic-probe")]
static ARMED: std::sync::Mutex<Option<&'static str>> = std::sync::Mutex::new(None);

/// Whether `ARMED` holds an entry, so `fire` can skip the lock when it does not.
#[cfg(feature = "panic-probe")]
static IS_ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Arms the probe: the next guarded entry point named `entry` panics once, inside its guard.
#[cfg(not(feature = "panic-probe"))]
#[inline(always)]
pub fn arm(_entry: &'static str) {}

/// Panics once if the probe is armed with `entry`. The guard calls it before an entry point's
/// body; code outside the fork (the backend's editor construction) calls it at its own named
/// points.
#[cfg(not(feature = "panic-probe"))]
#[inline(always)]
pub fn fire(_entry: &str) {}

#[cfg(all(test, feature = "panic-probe"))]
mod tests {
    use super::super::guard::guard;

    #[test]
    fn an_armed_probe_fires_once() {
        super::arm("panic_probe.test");
        assert_eq!(guard("other", 0, || 1), 1);
        assert_eq!(guard("panic_probe.test", 0, || 1), 0);
        assert_eq!(guard("panic_probe.test", 0, || 1), 1);
        assert_eq!(guard("other", 0, || 1), 1);
    }
}
