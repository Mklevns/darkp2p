//! Keeps the computer awake while a transfer runs.
//!
//! * Windows: `SetThreadExecutionState(ES_SYSTEM_REQUIRED)`. The request
//!   belongs to the thread that made it, so a dedicated thread makes it,
//!   holds it, and clears it.
//! * Linux: a logind `Inhibit("sleep:idle")` lock over D-Bus. Without one,
//!   `systemd-inhibit` holds the same lock for as long as its child runs.
//!
//! The display may still turn off; only sleep is held back.

use std::io;
use std::sync::mpsc;
use std::thread;

const WHY: &str = "A file transfer is running";

/// Something that can take the lock; the lock is released when dropped.
pub trait Backend {
    type Lock;
    fn acquire(&mut self) -> io::Result<Self::Lock>;
}

/// Holds the lock while at least one transfer is active.
pub struct Inhibitor<B: Backend> {
    backend: B,
    lock: Option<B::Lock>,
}

impl<B: Backend> std::fmt::Debug for Inhibitor<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Inhibitor(held: {})", self.lock.is_some())
    }
}

impl<B: Backend> Inhibitor<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            lock: None,
        }
    }

    /// Takes the lock when `active` becomes true and releases it when false.
    /// A failure leaves the lock not held: asked again on the next change.
    pub fn set_active(&mut self, active: bool) -> io::Result<()> {
        match (active, self.lock.is_some()) {
            (true, false) => {
                self.lock = Some(self.backend.acquire()?);
                Ok(())
            }
            (false, true) => {
                self.lock = None;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub fn is_held(&self) -> bool {
        self.lock.is_some()
    }
}

/// The lock on this OS.
#[derive(Debug, Default)]
pub struct SystemBackend;

/// Released when dropped: the holding thread ends and lets go.
#[derive(Debug)]
pub struct SystemLock {
    _release: mpsc::Sender<()>,
}

impl Backend for SystemBackend {
    type Lock = SystemLock;

    fn acquire(&mut self) -> io::Result<SystemLock> {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<io::Result<()>>(1);
        thread::Builder::new()
            .name("darkp2p-awake".into())
            .spawn(move || {
                let held = match hold() {
                    Ok(h) => {
                        let _ = ready_tx.send(Ok(()));
                        h
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                // Returns once the sender is dropped.
                let _ = release_rx.recv();
                drop(held);
            })?;
        ready_rx
            .recv()
            .map_err(|_| io::Error::other("the sleep lock thread ended"))??;
        Ok(SystemLock {
            _release: release_tx,
        })
    }
}

#[allow(dead_code)] // Each OS holds one of these.
enum Held {
    Awake(keepawake::KeepAwake),
    Child(std::process::Child),
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Self::Child(child) = self {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn hold() -> io::Result<Held> {
    let awake = keepawake::Builder::default()
        .idle(true)
        // On Windows "sleep" is away mode, which is not wanted; on Linux it
        // adds logind's "sleep" to "idle".
        .sleep(cfg!(target_os = "linux"))
        .reason(WHY)
        .app_name("darkp2p")
        .app_reverse_domain("com.darkp2p.desktop")
        .create();
    match awake {
        Ok(a) => Ok(Held::Awake(a)),
        #[cfg(target_os = "linux")]
        Err(_) => systemd_inhibit().map(Held::Child),
        #[cfg(not(target_os = "linux"))]
        Err(e) => Err(io::Error::other(e.to_string())),
    }
}

/// `systemd-inhibit` holds the lock while `cat` waits on a pipe nobody writes to.
/// When logind is missing or refuses the lock, it exits at once instead: a
/// helper that has not exited after [`INHIBIT_SETTLE`] counts as holding it.
#[cfg(target_os = "linux")]
fn systemd_inhibit() -> io::Result<std::process::Child> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("systemd-inhibit")
        .args([
            "--what=sleep:idle",
            "--who=darkp2p",
            &format!("--why={WHY}"),
            "--mode=block",
            "cat",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    settle(&mut child, INHIBIT_SETTLE)?;
    Ok(child)
}

/// How long `systemd-inhibit` gets to fail before its lock counts as held.
#[cfg(target_os = "linux")]
const INHIBIT_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// Err if `child` exits within `limit` (it did not take the lock).
#[cfg(any(target_os = "linux", all(test, unix)))]
fn settle(child: &mut std::process::Child, limit: std::time::Duration) -> io::Result<()> {
    let start = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "the sleep lock helper exited ({status})"
            )));
        }
        if start.elapsed() >= limit {
            return Ok(());
        }
        thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Fake {
        held: Arc<AtomicUsize>,
        fail: bool,
    }

    struct FakeLock(Arc<AtomicUsize>);

    impl Drop for FakeLock {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Backend for Fake {
        type Lock = FakeLock;
        fn acquire(&mut self) -> io::Result<FakeLock> {
            if self.fail {
                return Err(io::Error::other("no logind"));
            }
            self.held.fetch_add(1, Ordering::SeqCst);
            Ok(FakeLock(self.held.clone()))
        }
    }

    #[test]
    fn one_lock_while_active() {
        let held = Arc::new(AtomicUsize::new(0));
        let mut i = Inhibitor::new(Fake {
            held: held.clone(),
            fail: false,
        });
        i.set_active(true).unwrap();
        i.set_active(true).unwrap();
        assert_eq!(held.load(Ordering::SeqCst), 1);
        i.set_active(false).unwrap();
        assert_eq!(held.load(Ordering::SeqCst), 0);
        i.set_active(true).unwrap();
        drop(i);
        assert_eq!(held.load(Ordering::SeqCst), 0);
    }

    /// A helper that exits at once did not take the lock; one still running did.
    #[cfg(unix)]
    #[test]
    fn a_helper_that_exits_holds_no_lock() {
        use std::process::{Command, Stdio};
        use std::time::Duration;
        let mut quits = Command::new("sh").args(["-c", "exit 1"]).spawn().unwrap();
        assert!(settle(&mut quits, Duration::from_secs(5)).is_err());
        let mut stays = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        assert!(settle(&mut stays, Duration::from_millis(100)).is_ok());
        let _ = stays.kill();
        let _ = stays.wait();
    }

    #[test]
    fn a_failure_is_retried_on_the_next_change() {
        let mut i = Inhibitor::new(Fake {
            fail: true,
            ..Fake::default()
        });
        assert!(i.set_active(true).is_err());
        assert!(!i.is_held());
        i.backend.fail = false;
        i.set_active(true).unwrap();
        assert!(i.is_held());
    }
}
