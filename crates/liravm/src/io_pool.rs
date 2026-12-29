//! I/O thread pool for offloading blocking syscalls off the single VM thread.
//!
//! Fibers are cooperatively scheduled on one OS thread, so a blocking syscall
//! (HTTP request, disk read, `sleep`, TCP recv, ...) would otherwise stall
//! every other fiber for its whole duration. Instead, a blocking syscall is
//! packaged as an [`IoJob`] — a boxed `Send` closure that owns everything it
//! needs — handed to a pool of worker threads, and the calling fiber is parked
//! (`FiberState::BlockedIo`). Workers run jobs in parallel and return plain,
//! `Send` [`IoValue`]s; the VM thread harvests them, rebuilds the `Value`, and
//! wakes the fiber.
//!
//! Invariant: only owned data crosses the thread boundary — never a `Gc`/`Rc`
//! handle or any VM state. The `+ Send` bound on the job closure enforces this
//! at compile time (an accidentally-captured `Rc`/`Gc` fails to compile). The
//! result `Value` is always reconstructed on the VM thread in `deliver_io`.
//!
//! Stateful handles (`File`/`TcpStream`, both `Send`) are *checked out* of the
//! runtime registry on the VM thread, moved into the job, operated on the pool
//! thread, and ride back inside the [`IoValue`] so the VM thread re-inserts
//! them — so the registry stays single-threaded and lock-free.

use crate::value::FiberId;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

/// Maximum worker thread count — the ceiling on concurrent in-flight blocking
/// calls. Workers are spawned lazily on demand up to this limit so light I/O
/// programs do not reserve dozens of idle thread stacks.
const POOL_SIZE: usize = 32;

/// Explicit stack size per I/O worker (1 MiB). Large enough for blocking
/// syscalls and TLS handshakes in debug builds while avoiding Linux's 8 MiB
/// default stack reservation under tight `RLIMIT_AS` sandboxes.
const WORKER_STACK_SIZE: usize = 1024 * 1024;

/// Plain, `Send` result data produced on a pool thread; the VM thread converts
/// it to a `Value`. Handle-carrying variants ferry a checked-out `File`/
/// `TcpStream` back so the VM thread can re-insert it into the runtime registry.
pub enum IoValue {
    /// No value (`sleep`) → `Value::Null`.
    Unit,
    Int(i64),
    Str(String),
    Bool(bool),
    /// A list of strings (`listdir`) → `Value::Array` of strings.
    Strs(Vec<String>),
    /// An HTTP response → `(status, body)`.
    HttpResponse {
        status: i64,
        body: String,
    },

    /// A freshly opened file: the VM thread allocates an fd, inserts `file`, and
    /// yields `Int(fd)`. The id is allocated on success only (a failed open
    /// yields `Int(-1)` and consumes nothing).
    FileOpened(std::fs::File),
    /// An op on a checked-out file: re-insert `file` at `fd`, then yield `result`.
    FileOp {
        fd: i64,
        file: std::fs::File,
        result: Box<IoValue>,
    },
    /// A freshly connected socket: the VM thread allocates an id, inserts
    /// `stream`, and yields `Int(id)`.
    TcpConnected(std::net::TcpStream),
    /// An op on a checked-out socket: re-insert `stream` at `id`, then `result`.
    TcpOp {
        id: i64,
        stream: std::net::TcpStream,
        result: Box<IoValue>,
    },
}

/// A blocking task to run off the VM thread, tagged with the fiber to wake.
pub struct IoJob {
    pub fiber: FiberId,
    pub run: Box<dyn FnOnce() -> Result<IoValue, String> + Send + 'static>,
}

impl IoJob {
    pub fn new<F>(fiber: FiberId, f: F) -> Self
    where
        F: FnOnce() -> Result<IoValue, String> + Send + 'static,
    {
        IoJob {
            fiber,
            run: Box::new(f),
        }
    }
}

/// The finished result of an [`IoJob`], routed back to its fiber.
pub struct IoCompletion {
    pub fiber: FiberId,
    pub outcome: Result<IoValue, String>,
}

fn run_job(job: IoJob) -> IoCompletion {
    let fiber = job.fiber;
    let run = job.run;
    // A panic inside an arbitrary job closure must not kill the worker (which
    // would silently shrink the pool) or strand the parked fiber. Convert it
    // to an error the VM thread can surface via the syscall's error contract.
    let outcome = match catch_unwind(AssertUnwindSafe(run)) {
        Ok(result) => result,
        Err(_) => Err("I/O task panicked".to_string()),
    };
    IoCompletion { fiber, outcome }
}

struct PoolState {
    queue: VecDeque<IoJob>,
    workers: usize,
    /// Workers spawned but not yet inside the dequeue loop.
    starting: usize,
    idle: usize,
    shutting_down: bool,
}

/// A bounded pool of lazily spawned worker threads plus the channels to feed
/// them jobs and collect completions. Created lazily on first use, so programs
/// that never do blocking I/O spawn no threads, and programs with modest I/O
/// spawn only as many workers as they have concurrent blocking calls.
pub struct IoPool {
    shared: Arc<(Mutex<PoolState>, Condvar)>,
    comp_tx: Sender<IoCompletion>,
    completion_rx: Receiver<IoCompletion>,
    /// Jobs submitted but not yet harvested; drives the scheduler's decision to
    /// wait for I/O vs. declare a deadlock / finish.
    pending: usize,
}

impl IoPool {
    pub fn new() -> Self {
        let (comp_tx, completion_rx) = channel::<IoCompletion>();
        let shared = Arc::new((
            Mutex::new(PoolState {
                queue: VecDeque::new(),
                workers: 0,
                starting: 0,
                idle: 0,
                shutting_down: false,
            }),
            Condvar::new(),
        ));

        IoPool {
            shared,
            comp_tx,
            completion_rx,
            pending: 0,
        }
    }

    fn spawn_worker(&self) -> bool {
        let shared = Arc::clone(&self.shared);
        let comp_tx = self.comp_tx.clone();
        thread::Builder::new()
            .name("lira-io-worker".to_string())
            .stack_size(WORKER_STACK_SIZE)
            .spawn(move || {
                let (lock, condvar) = &*shared;
                let mut first_iteration = true;
                loop {
                    // Hold the lock only to dequeue; the blocking work runs
                    // outside it so all workers can be in-flight simultaneously.
                    let job = {
                        let mut state = match lock.lock() {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                        if first_iteration {
                            state.starting = state.starting.saturating_sub(1);
                            first_iteration = false;
                        }
                        loop {
                            if let Some(job) = state.queue.pop_front() {
                                break job;
                            }
                            if state.shutting_down {
                                state.workers = state.workers.saturating_sub(1);
                                return;
                            }
                            state.idle += 1;
                            state = match condvar.wait(state) {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                            state.idle = state.idle.saturating_sub(1);
                        }
                    };
                    if comp_tx.send(run_job(job)).is_err() {
                        if let Ok(mut state) = lock.lock() {
                            state.workers = state.workers.saturating_sub(1);
                        }
                        return; // VM gone
                    }
                }
            })
            .is_ok()
    }

    /// Submit a job. Spawns a worker lazily if queued work exceeds the number
    /// of currently idle/starting workers and the pool has not reached
    /// `POOL_SIZE`. On failure (zero workers available and thread creation
    /// refused), hands the job back so the caller can run it inline rather than
    /// parking a fiber that would never be woken.
    pub fn submit(&mut self, job: IoJob) -> Result<(), IoJob> {
        let (lock, condvar) = &*self.shared;
        let mut state = match lock.lock() {
            Ok(g) => g,
            Err(_) => return Err(job),
        };
        if state.shutting_down {
            return Err(job);
        }

        state.queue.push_back(job);
        let available = state.idle.saturating_add(state.starting);
        let need_worker = state.queue.len() > available && state.workers < POOL_SIZE;
        if need_worker {
            state.workers += 1;
            state.starting += 1;
        }
        drop(state);

        if need_worker && !self.spawn_worker() {
            if let Ok(mut state) = lock.lock() {
                state.workers = state.workers.saturating_sub(1);
                state.starting = state.starting.saturating_sub(1);
                if state.workers == 0 {
                    // No live workers exist to service the queue; return the
                    // job so the VM executes it inline instead of deadlocking.
                    if let Some(job) = state.queue.pop_back() {
                        return Err(job);
                    }
                }
            }
        }

        self.pending += 1;
        condvar.notify_one();
        Ok(())
    }

    pub fn pending(&self) -> usize {
        self.pending
    }

    /// Harvest every already-completed job without blocking.
    pub fn drain_completed(&mut self) -> Vec<IoCompletion> {
        let mut out = Vec::new();
        while let Ok(c) = self.completion_rx.try_recv() {
            self.pending = self.pending.saturating_sub(1);
            out.push(c);
        }
        out
    }

    /// Block until one job completes. Called only when the VM thread has nothing
    /// else to run but I/O is still in flight.
    pub fn wait_one(&mut self) -> Option<IoCompletion> {
        match self.completion_rx.recv() {
            Ok(c) => {
                self.pending = self.pending.saturating_sub(1);
                Some(c)
            }
            Err(_) => None,
        }
    }

    #[cfg(test)]
    fn worker_count(&self) -> usize {
        self.shared.0.lock().map(|s| s.workers).unwrap_or(0)
    }
}

impl Drop for IoPool {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.shared;
        if let Ok(mut state) = lock.lock() {
            state.shutting_down = true;
        }
        condvar.notify_all();
    }
}

impl Default for IoPool {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn spawns_workers_lazily_and_reuses_idle_workers() {
        let mut pool = IoPool::new();
        assert_eq!(pool.worker_count(), 0);

        assert!(pool.submit(IoJob::new(1, || Ok(IoValue::Int(42)))).is_ok());
        let comp = pool.wait_one().expect("first completion");
        assert_eq!(comp.fiber, 1);
        assert!(matches!(comp.outcome, Ok(IoValue::Int(42))));
        assert_eq!(pool.worker_count(), 1);
        assert_eq!(pool.pending(), 0);

        // Sequential jobs reuse the already-spawned worker instead of growing
        // the pool for non-overlapping work.
        for i in 2..=6 {
            assert!(pool
                .submit(IoJob::new(i, move || Ok(IoValue::Int(i as i64))))
                .is_ok());
            let comp = pool.wait_one().expect("sequential completion");
            assert_eq!(comp.fiber, i);
        }
        assert!(
            pool.worker_count() <= 2,
            "sequential jobs should reuse existing workers, got {}",
            pool.worker_count()
        );
    }

    #[test]
    fn runs_concurrent_jobs_in_parallel_and_catches_panics() {
        let mut pool = IoPool::new();
        // Prime one idle worker first so the burst below also exercises growing
        // past an existing idle worker without serializing queued jobs.
        assert!(pool.submit(IoJob::new(0, || Ok(IoValue::Unit))).is_ok());
        let _ = pool.wait_one().expect("primer completion");
        assert_eq!(pool.worker_count(), 1);

        let barrier = Arc::new(Barrier::new(4));
        for fiber in 1..=4 {
            let b = Arc::clone(&barrier);
            assert!(pool
                .submit(IoJob::new(fiber, move || {
                    b.wait();
                    if fiber == 4 {
                        panic!("simulated worker panic");
                    }
                    Ok(IoValue::Int(fiber as i64))
                }))
                .is_ok());
        }
        assert_eq!(pool.worker_count(), 4);

        let mut ok_count = 0;
        let mut err_count = 0;
        while pool.pending() > 0 {
            let comp = pool.wait_one().expect("completion");
            match comp.outcome {
                Ok(IoValue::Int(_)) => ok_count += 1,
                Err(msg) => {
                    assert!(msg.contains("panicked"), "unexpected error: {msg}");
                    err_count += 1;
                }
                _ => panic!("unexpected io value"),
            }
        }
        assert_eq!(ok_count, 3);
        assert_eq!(err_count, 1);
    }
}
