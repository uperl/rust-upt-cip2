//! Keeping commands that use the same environment out of each other's way.
//!
//! Each environment has three locks, which are files on the host that stay empty. They
//! are not with the caches, as their place must not depend on a setting that two
//! commands may have different values for.
//!
//! * `run`, for one build, test or removal at a time, from start to finish.
//! * `modules`, for its installed modules. A build or test has this one alone until
//!   it has installed and saved them. `exec` and `shell` share it with each other
//!   for as long as they run, so none can start in the meantime.
//! * `start`, for creating, starting or removing its container. Whoever has one of the
//!   others takes this one last, and only for that long. Sharing `modules` is not
//!   enough, as the container may have been created without being started.
//!
//! A build or test does not wait for an `exec` or `shell` that was there first, as
//! that may be open for hours. It does not cache what it installs then.
//!
//! The system releases the locks of a process that ends, however it does.

use std::cell::Cell;
use std::fs::{File, TryLockError};
use std::io;
use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::image;

struct Lock {
    file: File,
    path: PathBuf,
    id: String,
}

impl Lock {
    fn open(root: &str, id: &str, kind: &str) -> Result<Self> {
        // Only Linux has the first one.
        let dir = dirs::state_dir()
            .or_else(dirs::data_local_dir)
            .context("there is no home directory for the locks of environments")?
            .join("upt-cip2/locks");
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        // Never deleted, as another command may be waiting for it.
        let path = dir.join(format!("{}.{kind}", &image::digest(&[root, id])[..32]));
        let file = File::options()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        Ok(Lock {
            file,
            path,
            id: id.to_string(),
        })
    }

    fn failed(&self) -> String {
        format!("locking {}", self.path.display())
    }

    /// Whether it was free.
    fn try_alone(&self) -> Result<bool> {
        self.acquired(self.file.try_lock())
    }

    fn acquired(&self, result: Result<(), TryLockError>) -> Result<bool> {
        match result {
            Ok(()) => Ok(true),
            Err(TryLockError::WouldBlock) => Ok(false),
            Err(TryLockError::Error(err)) => Err(err).with_context(|| self.failed()),
        }
    }

    fn wait(&self, lock: impl Fn(&File) -> io::Result<()>) -> Result<()> {
        eprintln!(
            "upt-cip2: {}: waiting for another command that uses this environment",
            self.id
        );
        lock(&self.file).with_context(|| self.failed())
    }

    fn alone(&self) -> Result<()> {
        if self.try_alone()? {
            return Ok(());
        }
        self.wait(File::lock)
    }

    fn shared(&self) -> Result<()> {
        if self.acquired(self.file.try_lock_shared())? {
            return Ok(());
        }
        self.wait(File::lock_shared)
    }
}

/// Held by a command that builds, tests or removes an environment.
pub struct Run {
    /// Released when dropped, like the other one.
    _run: Lock,
    modules: Cell<Option<Lock>>,
    alone: bool,
}

impl Run {
    pub fn new(root: &str, id: &str) -> Result<Self> {
        let run = Lock::open(root, id, "run")?;
        run.alone()?;
        let modules = Lock::open(root, id, "modules")?;
        let alone = modules.try_alone()?;
        if !alone {
            // Waits only for one that is still creating the environment.
            modules.shared()?;
        }
        Ok(Run {
            _run: run,
            modules: Cell::new(Some(modules)),
            alone,
        })
    }

    /// Whether no `exec` or `shell` has the environment open, nor can until
    /// [`Self::installed`].
    pub fn alone(&self) -> bool {
        self.alone
    }

    /// Let others in, as no more modules will be installed.
    pub fn installed(&self) {
        self.modules.take();
    }
}

/// Held while a container is created, started and given its modules, or removed.
#[expect(dead_code, reason = "only held")]
pub struct Start(Lock);

impl Start {
    pub fn new(root: &str, id: &str) -> Result<Self> {
        let start = Lock::open(root, id, "start")?;
        start.alone()?;
        Ok(Start(start))
    }
}

/// Held by `exec` and `shell`.
#[cfg_attr(not(unix), expect(dead_code, reason = "only held"))]
pub struct Session(Lock);

impl Session {
    /// Runs `prepare`, which may create the environment. If others are using it
    /// already, then it exists.
    pub fn new<T>(root: &str, id: &str, prepare: impl FnOnce() -> Result<T>) -> Result<(Self, T)> {
        let modules = Lock::open(root, id, "modules")?;
        let alone = modules.try_alone()?;
        if !alone {
            modules.shared()?;
        }
        let prepared = prepare()?;
        if alone {
            modules.file.unlock().with_context(|| modules.failed())?;
            modules.shared()?;
        }
        Ok((Session(modules), prepared))
    }

    /// Have the program that is about to replace this one keep the lock.
    pub fn hand_over(&self) -> Result<()> {
        #[cfg(unix)]
        rustix::io::fcntl_setfd(&self.0.file, rustix::io::FdFlags::empty())
            .with_context(|| self.0.failed())?;
        Ok(())
    }
}
