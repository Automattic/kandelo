//! One build per cache key at a time.
//!
//! Every checkout on a machine shares the package cache, so two worktrees
//! that miss the same key would otherwise both compile it, each in its own
//! stage, and every build but the first to publish would be thrown away. A
//! build therefore holds an exclusive `flock(2)` on a per-key lock file
//! beside the cache entry (`.<generation>.kandelo-build-lock`) from just
//! before it compiles until after it publishes. A second build of the same
//! key blocks on the lock, then checks the cache again and reuses what the
//! first one published.
//!
//! * **No timeout.** The kernel drops a `flock` when the last descriptor of
//!   its holder closes, including when the holder crashes or is killed, so a
//!   dead builder never wedges the others.
//! * **Lock ordering.** A build takes the cache's shared GC lock
//!   (`cache_gc::CacheUseLock`) first and this lock second. Collection takes
//!   the GC lock exclusive and never waits for it, so no cycle exists.
//! * **Reclaiming lock files.** The files are empty and are never rewritten.
//!   `cache_gc` may move one aside only when its generation is gone and it
//!   can take the lock itself without waiting. Because a collector can move
//!   the file between a builder's `open` and its `flock`, [`KeyBuildLock`]
//!   confirms after locking that the path still names the locked file and
//!   retries otherwise; two builders can never hold different files for one
//!   key.
//!
//! See `docs/package-management.md` ("Concurrent builds of one cache key").

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Suffix after `.<generation>.` in a lock file's name.
pub(crate) const BUILD_LOCK_SUFFIX: &str = "kandelo-build-lock";

/// The lock file guarding builds of the cache entry at `canonical`.
pub(crate) fn build_lock_path(canonical: &Path) -> Result<PathBuf, String> {
    let parent = canonical.parent().ok_or_else(|| {
        format!(
            "canonical cache path has no parent for its build lock: {}",
            canonical.display()
        )
    })?;
    let basename = canonical
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            format!(
                "canonical cache path has no UTF-8 name: {}",
                canonical.display()
            )
        })?;
    Ok(parent.join(format!(".{basename}.{BUILD_LOCK_SUFFIX}")))
}

/// An exclusive hold on one cache key. Dropping it closes the descriptor,
/// which releases the lock.
pub(crate) struct KeyBuildLock {
    _file: fs::File,
}

impl KeyBuildLock {
    /// Block until no other build holds the key of `canonical`, then hold it.
    /// `on_wait` runs once, before blocking, only when another build holds
    /// the key. The second value is whether this call had to wait.
    pub(crate) fn acquire(
        canonical: &Path,
        on_wait: impl FnOnce(&Path),
    ) -> Result<(Self, bool), String> {
        let path = build_lock_path(canonical)?;
        let mut on_wait = Some(on_wait);
        let mut waited = false;
        loop {
            let file = open_lock_file(&path, true)
                .map_err(|error| format!("open cache key lock {}: {error}", path.display()))?;
            match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => {}
                Err(rustix::io::Errno::WOULDBLOCK) => {
                    if let Some(on_wait) = on_wait.take() {
                        #[cfg(test)]
                        test_hooks::notify_waiting(&path);
                        on_wait(&path);
                    }
                    waited = true;
                    loop {
                        match rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive) {
                            Ok(()) => break,
                            Err(rustix::io::Errno::INTR) => continue,
                            Err(error) => {
                                return Err(format!(
                                    "lock cache key {} exclusive: {error}",
                                    path.display()
                                ));
                            }
                        }
                    }
                }
                Err(error) => {
                    return Err(format!(
                        "lock cache key {} exclusive: {error}",
                        path.display()
                    ));
                }
            }
            if still_names(&path, &file)
                .map_err(|error| format!("inspect cache key lock {}: {error}", path.display()))?
            {
                return Ok((Self { _file: file }, waited));
            }
            // Collection moved the file aside after we opened it. Our lock
            // is on a file no other build can find; start over on the path.
        }
    }
}

/// For a collector about to move the lock file at `path` aside: the file,
/// locked exclusive, when no build holds it. `None` when a build holds it or
/// the path no longer names a regular lock file. The caller moves the file
/// while holding the returned descriptor.
pub(crate) fn try_hold_for_removal(path: &Path) -> io::Result<Option<fs::File>> {
    let file = match open_lock_file(path, false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => {}
        Err(rustix::io::Errno::WOULDBLOCK) => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    if !still_names(path, &file)? {
        return Ok(None);
    }
    Ok(Some(file))
}

fn open_lock_file(path: &Path, create: bool) -> io::Result<fs::File> {
    // CLOEXEC: build scripts run as children of the builder. A lock they
    // inherited would outlive a builder that crashed and keep its key locked
    // until every descendant exited.
    let mut flags = rustix::fs::OFlags::RDWR
        | rustix::fs::OFlags::NOFOLLOW
        | rustix::fs::OFlags::CLOEXEC;
    if create {
        flags |= rustix::fs::OFlags::CREATE;
    }
    let fd = rustix::fs::open(path, flags, rustix::fs::Mode::from_raw_mode(0o644))?;
    let file = fs::File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(format!(
            "cache key lock must be a regular file: {}",
            path.display()
        )));
    }
    Ok(file)
}

/// Whether `path` still names the file open as `file`.
fn still_names(path: &Path, file: &fs::File) -> io::Result<bool> {
    let held = file.metadata()?;
    match fs::symlink_metadata(path) {
        Ok(current) => Ok(current.dev() == held.dev() && current.ino() == held.ino()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Lets a test learn, without polling or sleeping, that a builder has found
/// its key held and is about to block on it.
#[cfg(test)]
pub(crate) mod test_hooks {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{Receiver, channel};
    use std::sync::{Mutex, OnceLock};

    type Callback = Box<dyn Fn() + Send>;

    fn waiters() -> &'static Mutex<BTreeMap<PathBuf, Callback>> {
        static WAITERS: OnceLock<Mutex<BTreeMap<PathBuf, Callback>>> = OnceLock::new();
        WAITERS.get_or_init(|| Mutex::new(BTreeMap::new()))
    }

    /// Run `callback` each time a builder starts waiting on `lock`.
    pub(crate) fn on_wait(lock: &Path, callback: impl Fn() + Send + 'static) {
        waiters()
            .lock()
            .unwrap()
            .insert(lock.to_path_buf(), Box::new(callback));
    }

    /// Receives one message each time a builder starts waiting on `lock`.
    pub(crate) fn watch(lock: &Path) -> Receiver<()> {
        let (sender, receiver) = channel();
        on_wait(lock, move || {
            let _ = sender.send(());
        });
        receiver
    }

    pub(super) fn notify_waiting(lock: &Path) {
        if let Some(callback) = waiters().lock().unwrap().get(lock) {
            callback();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    const HOLDER_ENV: &str = "KANDELO_TEST_CACHE_KEY_LOCK_HOLDER";

    fn canonical_in(dir: &Path) -> PathBuf {
        dir.join(format!("zlib-1.3-rev1-wasm32-abi56-{}", "c".repeat(64)))
    }

    #[test]
    fn lock_file_sits_beside_the_entry() {
        let canonical = Path::new("/cache/libs/zlib-1.3-rev1-wasm32-abi56-abc");
        assert_eq!(
            build_lock_path(canonical).unwrap(),
            Path::new("/cache/libs/.zlib-1.3-rev1-wasm32-abi56-abc.kandelo-build-lock")
        );
    }

    #[test]
    fn a_second_build_waits_until_the_first_releases() {
        let dir = tempfile::TempDir::new().unwrap();
        let canonical = canonical_in(dir.path());
        let lock_path = build_lock_path(&canonical).unwrap();
        let waiting = test_hooks::watch(&lock_path);

        let (first, waited) = KeyBuildLock::acquire(&canonical, |_| {}).unwrap();
        assert!(!waited);
        let second = std::thread::spawn({
            let canonical = canonical.clone();
            move || KeyBuildLock::acquire(&canonical, |_| {}).map(|(_, waited)| waited)
        });
        waiting.recv().unwrap();
        assert!(
            try_hold_for_removal(&lock_path).unwrap().is_none(),
            "a held key must not be reclaimable"
        );
        drop(first);
        assert!(second.join().unwrap().unwrap(), "the second build must wait");
    }

    #[test]
    fn a_builder_retries_when_collection_moves_the_lock_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let canonical = canonical_in(dir.path());
        let lock_path = build_lock_path(&canonical).unwrap();
        fs::write(&lock_path, b"").unwrap();
        let waiting = test_hooks::watch(&lock_path);

        // A collector holds the old file and moves it aside while a builder
        // is blocked on it.
        let held = try_hold_for_removal(&lock_path).unwrap().unwrap();
        let builder = std::thread::spawn({
            let canonical = canonical.clone();
            move || KeyBuildLock::acquire(&canonical, |_| {}).map(|(lock, _)| lock)
        });
        waiting.recv().unwrap();
        let moved = dir.path().join("moved-lock");
        fs::rename(&lock_path, &moved).unwrap();
        drop(held);

        let lock = builder.join().unwrap().unwrap();
        assert!(lock_path.is_file(), "the builder recreates the lock file");
        assert!(
            try_hold_for_removal(&lock_path).unwrap().is_none(),
            "the builder holds the file the path now names"
        );
        drop(lock);
        assert!(try_hold_for_removal(&lock_path).unwrap().is_some());
    }

    /// Not a test on its own: the child process for
    /// `a_dead_holder_releases_its_key`. It takes the lock, reports that on
    /// stdout, and blocks until it is killed.
    #[test]
    fn cache_key_lock_holder_child() {
        let Some(canonical) = std::env::var_os(HOLDER_ENV) else {
            return;
        };
        let (_lock, _) = KeyBuildLock::acquire(Path::new(&canonical), |_| {}).unwrap();
        println!("kandelo-lock-held");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        // Exiting normally would also release the lock; the parent kills us
        // first, so reaching here means the parent never did.
        panic!("lock holder child was not killed");
    }

    #[test]
    fn a_dead_holder_releases_its_key() {
        let dir = tempfile::TempDir::new().unwrap();
        let canonical = canonical_in(dir.path());
        let lock_path = build_lock_path(&canonical).unwrap();
        let waiting = test_hooks::watch(&lock_path);

        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cache_key_lock::tests::cache_key_lock_holder_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(HOLDER_ENV, &canonical)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(
                stdout.read_line(&mut line).unwrap(),
                0,
                "lock holder child exited before taking the lock"
            );
            // libtest prints `test <name> ... ` without a newline before
            // running the test, so the marker ends that line.
            if line.trim_end().ends_with("kandelo-lock-held") {
                break;
            }
        }

        let builder = std::thread::spawn({
            let canonical = canonical.clone();
            move || KeyBuildLock::acquire(&canonical, |_| {}).map(|(_, waited)| waited)
        });
        waiting.recv().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();

        assert!(
            builder.join().unwrap().unwrap(),
            "the builder waited on the live holder and was released by its death"
        );
    }
}
