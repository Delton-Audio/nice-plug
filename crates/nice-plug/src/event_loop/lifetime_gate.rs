//! A gate that keeps an instance's last strong reference on the thread that destroys it.
//!
//! Off-thread paths (executors, the shared background worker, host callbacks) hold a `Weak` to the
//! wrapper and `upgrade()` it. If the host destroys the instance on the main thread while such a
//! path holds an upgraded reference, that thread ends up holding the last strong reference and the
//! whole wrapper (plugin, editor, parameters) is dropped on it. The gate closes that window: a path
//! calls [`LifetimeGate::enter()`] *before* it upgrades and keeps the guard until the upgraded
//! reference is gone, and the destruction path calls [`LifetimeGate::close()`] *before* it drops
//! its own strong reference.
//!
//! `close()` blocks until every guard is gone, so work done under a guard must never wait for the
//! thread that is destroying the instance. nice-plug's own tasks do not, and a plugin's background
//! task must not block on the host's main thread.

// DELTON FORK DELTA: npgate-1

use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::Duration;

/// See the module's documentation.
pub(crate) struct LifetimeGate {
    alive: AtomicBool,
    in_flight: AtomicUsize,
}

/// Proof that the instance was alive at [`LifetimeGate::enter()`] and cannot finish closing while
/// this exists.
pub(crate) struct GateGuard<'a> {
    gate: &'a LifetimeGate,
}

/// A `Weak` that can only be upgraded through its instance's gate. For every holder that may run
/// off the thread that destroys the instance.
pub(crate) struct GatedWeak<T> {
    weak: Weak<T>,
    gate: Arc<LifetimeGate>,
}

/// An upgraded [`GatedWeak`]: the strong reference and the gate guard that keeps the instance from
/// finishing its destruction. The reference is dropped before the guard is released.
pub(crate) struct Gated<T> {
    // Field order is drop order: the reference goes first
    arc: Arc<T>,
    _guard: OwnedGateGuard,
}

struct OwnedGateGuard {
    gate: Arc<LifetimeGate>,
}

impl<T> GatedWeak<T> {
    pub(crate) fn new(weak: Weak<T>, gate: Arc<LifetimeGate>) -> Self {
        Self { weak, gate }
    }

    /// `None` once the instance is closing or gone.
    pub(crate) fn upgrade(&self) -> Option<Gated<T>> {
        if !self.gate.enter_raw() {
            return None;
        }
        let guard = OwnedGateGuard {
            gate: self.gate.clone(),
        };
        let arc = self.weak.upgrade()?;
        Some(Gated { arc, _guard: guard })
    }
}

impl<T> Clone for GatedWeak<T> {
    fn clone(&self) -> Self {
        Self {
            weak: self.weak.clone(),
            gate: self.gate.clone(),
        }
    }
}

impl<T> Deref for Gated<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.arc
    }
}

impl Drop for OwnedGateGuard {
    fn drop(&mut self) {
        self.gate.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

impl LifetimeGate {
    pub(crate) fn new() -> Self {
        Self {
            alive: AtomicBool::new(true),
            in_flight: AtomicUsize::new(0),
        }
    }

    /// Enter the gate, or `None` if it has been closed. Never blocks.
    pub(crate) fn enter(&self) -> Option<GateGuard<'_>> {
        self.enter_raw().then(|| GateGuard { gate: self })
    }

    fn enter_raw(&self) -> bool {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        if self.alive.load(Ordering::SeqCst) {
            true
        } else {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            false
        }
    }

    /// Refuse every later [`enter()`][Self::enter()] and wait until the guards taken before this
    /// are gone. Returns only once none exists.
    pub(crate) fn close(&self) {
        self.alive.store(false, Ordering::SeqCst);

        let started = std::time::Instant::now();
        while self.in_flight.load(Ordering::SeqCst) != 0 {
            if started.elapsed() < Duration::from_millis(1) {
                thread::yield_now();
            } else {
                thread::sleep(Duration::from_micros(50));
            }
        }
    }
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        self.gate.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::mpsc;
    use std::time::Instant;

    const TIMEOUT: Duration = Duration::from_secs(10);

    #[test]
    fn enter_after_close_is_none() {
        let gate = LifetimeGate::new();
        assert!(gate.enter().is_some());
        gate.close();
        assert!(gate.enter().is_none());
    }

    #[test]
    fn a_dropped_guard_lets_close_return_at_once() {
        let gate = LifetimeGate::new();
        drop(gate.enter().unwrap());
        gate.close();
    }

    #[test]
    fn close_waits_for_a_guard_taken_before_it() {
        let gate = Arc::new(LifetimeGate::new());
        let held = Arc::new(Barrier::new(2));
        let holder = {
            let (gate, held) = (gate.clone(), held.clone());
            thread::spawn(move || {
                let guard = gate.enter().unwrap();
                held.wait();
                thread::sleep(Duration::from_millis(100));
                let released_at = Instant::now();
                drop(guard);
                released_at
            })
        };

        held.wait();
        gate.close();
        let closed_at = Instant::now();
        let released_at = holder.join().unwrap();
        assert!(
            closed_at >= released_at,
            "close() returned before the guard was released"
        );
    }

    #[test]
    fn no_guard_is_issued_once_close_began() {
        let gate = Arc::new(LifetimeGate::new());
        let guard = gate.enter().unwrap();
        let (done_tx, done_rx) = mpsc::channel();
        let closer = {
            let gate = gate.clone();
            thread::spawn(move || {
                gate.close();
                done_tx.send(()).unwrap();
            })
        };

        // close() has begun once alive is false; it cannot finish while the guard lives
        let deadline = Instant::now() + TIMEOUT;
        while gate.alive.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "close() never began");
            thread::yield_now();
        }
        assert!(gate.enter().is_none());
        assert!(
            done_rx.try_recv().is_err(),
            "close() returned under a guard"
        );

        drop(guard);
        done_rx
            .recv_timeout(TIMEOUT)
            .expect("close() never returned");
        closer.join().unwrap();
        assert_eq!(gate.in_flight.load(Ordering::SeqCst), 0);
    }

    /// The race itself. A stand-in wrapper records the thread that drops it. Thread B enters the
    /// gate and upgrades; the destroying thread closes the gate and drops its own strong reference
    /// while B still holds its upgrade.
    fn run_the_race(close_before_drop: bool) -> (thread::ThreadId, thread::ThreadId) {
        struct Wrapper {
            dropped_on: Arc<std::sync::Mutex<Option<thread::ThreadId>>>,
        }
        impl Drop for Wrapper {
            fn drop(&mut self) {
                *self.dropped_on.lock().unwrap() = Some(thread::current().id());
            }
        }

        let dropped_on = Arc::new(std::sync::Mutex::new(None));
        let gate = Arc::new(LifetimeGate::new());
        let strong = Arc::new(Wrapper {
            dropped_on: dropped_on.clone(),
        });
        let weak = Arc::downgrade(&strong);

        let upgraded = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let b = {
            let (gate, upgraded, release) = (gate.clone(), upgraded.clone(), release.clone());
            thread::spawn(move || {
                let _guard = gate.enter();
                let wrapper = weak.upgrade();
                upgraded.wait();
                release.wait();
                drop(wrapper);
                thread::current().id()
            })
        };

        upgraded.wait();
        // `close()` blocks until B is done, so release B from another thread once close began
        let releaser = {
            let (gate, release) = (gate.clone(), release.clone());
            thread::spawn(move || {
                while gate.alive.load(Ordering::SeqCst) {
                    thread::yield_now();
                }
                // Give a missing close() no help: B is released a moment after the drop below
                thread::sleep(Duration::from_millis(50));
                release.wait();
            })
        };
        if close_before_drop {
            let gate = gate.clone();
            let closer = thread::spawn(move || gate.close());
            // close() is blocked on B's guard: it is the destroying thread's side, so the strong
            // reference is dropped only after it returns
            closer.join().unwrap();
            drop(strong);
        } else {
            // The mutation: no close() on the destroy path
            gate.alive.store(false, Ordering::SeqCst);
            drop(strong);
        }
        let b_id = b.join().unwrap();
        releaser.join().unwrap();
        let dropped = dropped_on
            .lock()
            .unwrap()
            .expect("the wrapper was never dropped");
        (dropped, b_id)
    }

    #[test]
    fn the_wrapper_is_dropped_on_the_destroying_thread_never_on_the_poster() {
        let (dropped_on, poster) = run_the_race(true);
        assert_eq!(dropped_on, thread::current().id());
        assert_ne!(dropped_on, poster);
    }

    #[test]
    fn without_close_the_poster_holds_the_last_reference() {
        // Pins what the test above guards against: the same sequence with no close() drops the
        // wrapper on the poster.
        let (dropped_on, poster) = run_the_race(false);
        assert_eq!(dropped_on, poster);
    }
}
