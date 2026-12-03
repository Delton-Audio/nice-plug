//! Used by the other [`EventLoop`][super::EventLoop] implementations to spawn threads for running
//! tasks in the background without blocking the GUI thread.
//!
//! This is essentially a slimmed down version of the `LinuxEventLoop`.

use anymap3::Entry;
use nice_plug_core::nice_trace;
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock, Weak};
use std::thread::{self, JoinHandle};

use super::{LifetimeGate, MainThreadExecutor};
use crate::util::permit_alloc;

/// See the module's documentation. This is a background thread that can be used to run tasks on.
/// The implementation shares a single thread between all of a plugin's instances hosted in the same
/// process.
pub(crate) struct BackgroundThread<T, E> {
    /// The object that actually executes the task `T`. We'll send a weak reference to this to the
    /// worker thread whenever a task needs to be executed. This allows multiple plugin instances to
    /// share the same worker thread.
    executor: Weak<E>,
    /// The executor's gate. It travels with every task: the worker enters it before it upgrades the
    /// executor, so the worker never holds the last strong reference to a closing instance.
    // DELTON FORK DELTA: npgate-1
    gate: Arc<LifetimeGate>,
    /// A thread that act as our worker thread. When [`schedule()`][Self::schedule()] is called,
    /// this thread will be woken up to execute the task on the executor. When the last worker
    /// thread handle gets dropped the thread is shut down.
    worker_thread: Arc<WorkerThread<T, E>>,
}

/// A handle for the singleton worker thread. This lets multiple instances of the same plugin share
/// a worker thread, and when the last instance gets dropped the worker thread gets terminated.
struct WorkerThread<T, E> {
    tasks_sender: crossbeam::channel::Sender<Message<T, E>>,
    /// The thread's join handle. Joined when the WorkerThread is dropped.
    join_handle: Option<JoinHandle<()>>,
}

/// A message for communicating with the worker thread.
enum Message<T, E> {
    /// A new task for the event loop to execute along with the executor that should execute the
    /// task. A reference to the executor is sent alongside because multiple plugin instances may
    /// share the same background thread.
    // DELTON FORK DELTA: npgate-1: the gate of the executor, entered before it is upgraded
    Task((T, Weak<E>, Arc<LifetimeGate>)),
    /// Shut down the worker thread. Send when the last reference to the thread is dropped.
    Shutdown,
}

impl<T, E> BackgroundThread<T, E>
where
    T: Send + 'static,
    E: MainThreadExecutor<T> + 'static,
{
    pub fn get_or_create(executor: Weak<E>, gate: Arc<LifetimeGate>) -> Self {
        Self {
            executor,
            gate,
            // The same worker thread can be shared by multiple instances. Lifecycle management
            // happens through reference counting.
            worker_thread: get_or_create_worker_thread(),
        }
    }

    pub fn schedule(&self, task: T) -> bool {
        // NOTE: This may check the current thread ID, which involves an allocation whenever this
        //       first happens on a new thread because of the way thread local storage works
        permit_alloc(|| {
            self.worker_thread
                .tasks_sender
                .try_send(Message::Task((
                    task,
                    self.executor.clone(),
                    self.gate.clone(),
                )))
                .is_ok()
        })
    }
}

// Rust does not allow us to use the `T` and `E` type variable in statics, so this is a
// workaround to have a singleton that also works if for whatever reason there are multiple `T`
// and `E`s in a single process (won't happen with normal plugin usage, but who knows).
static HANDLE_MAP: LazyLock<Mutex<anymap3::Map<dyn std::any::Any + Send>>> =
    LazyLock::new(|| Mutex::new(anymap3::Map::new()));

impl<T: Send + 'static, E: MainThreadExecutor<T> + 'static> WorkerThread<T, E> {
    fn spawn() -> Self {
        let (tasks_sender, tasks_receiver) =
            crossbeam::channel::bounded(super::TASK_QUEUE_CAPACITY);
        let join_handle = thread::Builder::new()
            .name(String::from("bg-worker"))
            .spawn(move || worker_thread(tasks_receiver))
            .expect("Could not spawn background worker thread");

        Self {
            join_handle: Some(join_handle),
            tasks_sender,
        }
    }
}

// DELTON FORK DELTA: vst3fix-1 (DEFECTS 180): this runs inside host calls, where a panic aborts the
// host, so nothing here may panic.
impl<T, E> Drop for WorkerThread<T, E> {
    fn drop(&mut self) {
        let Some(join_handle) = self.join_handle.take() else {
            return;
        };

        // The last handle can be dropped on the worker thread itself, by a task that held the last
        // reference to its plugin instance. A thread cannot join itself: dropping `tasks_sender`
        // (right after this) disconnects the channel, and the worker exits once it has drained it.
        if join_handle.thread().id() == thread::current().id() {
            return;
        }

        // A failed send means the thread has already exited. A failed join means a task panicked
        // and ended the thread. Either way there is nothing left to stop.
        let _ = self.tasks_sender.send(Message::Shutdown);
        let _ = join_handle.join();
    }
}

/// Either acquire a handle for an existing worker thread or create one if it does not yet exists.
/// This allows multiple plugin instances to share a worker thread. Reference counting happens
/// automatically as part of this function and `WorkerThreadHandle`'s lifecycle.
fn get_or_create_worker_thread<T, E>() -> Arc<WorkerThread<T, E>>
where
    T: Send + 'static,
    E: MainThreadExecutor<T> + 'static,
{
    let mut handle_map = HANDLE_MAP.lock();

    match handle_map.entry::<Weak<WorkerThread<T, E>>>() {
        Entry::Occupied(mut entry) => {
            let weak = entry.get_mut();
            if let Some(arc) = weak.upgrade() {
                arc
            } else {
                let arc = Arc::new(WorkerThread::spawn());
                *weak = Arc::downgrade(&arc);
                arc
            }
        }
        Entry::Vacant(entry) => {
            let arc = Arc::new(WorkerThread::spawn());
            entry.insert(Arc::downgrade(&arc));
            arc
        }
    }
}

/// The worker thread used in [`EventLoop`] that executes incoming tasks on the event loop's
/// executor.
fn worker_thread<T, E>(tasks_receiver: crossbeam::channel::Receiver<Message<T, E>>)
where
    T: Send,
    E: MainThreadExecutor<T> + 'static,
{
    loop {
        match tasks_receiver.recv() {
            Ok(Message::Task((task, executor, gate))) => {
                // DELTON FORK DELTA: npgate-1: the gate is entered before the upgrade and left
                // after the strong reference is gone (locals drop in reverse order), so a closing
                // instance is never dropped here. Close waits for this task to finish.
                let Some(_guard) = gate.enter() else {
                    nice_trace!("Received a task for a closed instance, dropping it");
                    continue;
                };
                match executor.upgrade() {
                    Some(e) => e.execute(task, true),
                    // DELTON FORK DELTA: vst3fix-1 (DEFECTS 180): the worker is shared by every
                    // instance, so a task left behind by a dropped instance is dropped; the thread
                    // keeps serving the others.
                    None => {
                        nice_trace!(
                            "Received a task for an executor that is no longer alive, dropping it"
                        );
                    }
                }
            }
            Ok(Message::Shutdown) => return,
            Err(err) => {
                nice_trace!(
                    "Worker thread got disconnected unexpectedly, shutting down: {}",
                    err
                );
                return;
            }
        }
    }
}

// DELTON FORK DELTA: vst3fix-1 (DEFECTS 180)
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    type Task = Box<dyn FnOnce() + Send>;

    struct SharedWorkerExecutor;

    impl MainThreadExecutor<Task> for SharedWorkerExecutor {
        fn execute(&self, task: Task, _is_gui_thread: bool) {
            task()
        }
    }

    struct SelfDropExecutor;

    impl MainThreadExecutor<Task> for SelfDropExecutor {
        fn execute(&self, task: Task, _is_gui_thread: bool) {
            task()
        }
    }

    const TIMEOUT: Duration = Duration::from_secs(10);

    #[test]
    fn a_dead_instances_task_is_dropped_and_the_worker_keeps_serving_the_others() {
        let live = Arc::new(SharedWorkerExecutor);
        let dead = Arc::new(SharedWorkerExecutor);
        let live_bg =
            BackgroundThread::get_or_create(Arc::downgrade(&live), Arc::new(LifetimeGate::new()));
        let dead_bg =
            BackgroundThread::get_or_create(Arc::downgrade(&dead), Arc::new(LifetimeGate::new()));
        assert!(Arc::ptr_eq(&live_bg.worker_thread, &dead_bg.worker_thread));

        // Hold the worker in a task so the dead instance's task is still queued when it dies
        let (release_tx, release_rx) = mpsc::channel::<()>();
        assert!(live_bg.schedule(Box::new(move || release_rx.recv().unwrap())));

        let (ran_tx, ran_rx) = mpsc::channel::<&'static str>();
        let dead_ran_tx = ran_tx.clone();
        assert!(dead_bg.schedule(Box::new(move || dead_ran_tx.send("dead").unwrap())));
        drop(dead);
        release_tx.send(()).unwrap();

        assert!(live_bg.schedule(Box::new(move || ran_tx.send("live").unwrap())));
        assert_eq!(ran_rx.recv_timeout(TIMEOUT), Ok("live"));

        // Dropping the last handles joins the worker; it must not panic
        drop(dead_bg);
        drop(live_bg);
    }

    #[test]
    fn the_last_handle_dropped_on_the_worker_thread_does_not_hang_or_panic() {
        let executor = Arc::new(SelfDropExecutor);
        let holder = Arc::new(Mutex::new(Some(BackgroundThread::get_or_create(
            Arc::downgrade(&executor),
            Arc::new(LifetimeGate::new()),
        ))));

        let (done_tx, done_rx) = mpsc::channel();
        let task_holder = holder.clone();
        let scheduled = holder.lock().as_ref().unwrap().schedule(Box::new(move || {
            // The last handle to the worker, dropped on the worker itself
            drop(task_holder.lock().take());
            done_tx.send(thread::current().id()).unwrap();
        }));
        assert!(scheduled);

        let worker_id = done_rx
            .recv_timeout(TIMEOUT)
            .expect("the task did not finish");
        assert_ne!(worker_id, thread::current().id());

        // The map's handle is dead now, so this spawns a fresh worker, which runs tasks
        let fresh = BackgroundThread::get_or_create(
            Arc::downgrade(&executor),
            Arc::new(LifetimeGate::new()),
        );
        let (ran_tx, ran_rx) = mpsc::channel();
        assert!(fresh.schedule(Box::new(move || ran_tx.send(()).unwrap())));
        assert_eq!(ran_rx.recv_timeout(TIMEOUT), Ok(()));
    }
}
