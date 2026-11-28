//! In-memory `Files` port. A behavioral fake: it stores file bytes keyed by
//! path, models atomic writes as a plain insert, and hands out a monotonically
//! increasing mtime so the profile's last-own-write bookkeeping is observable
//! without touching disk. Byte-format and real Win32 sharing semantics are the
//! WindowsFiles adapter's job.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windhawk_core_ports::{DirEntry, FileError, FileErrorKind, Files};

/// A stored file: its bytes and its last-modified mtime (epoch milliseconds).
type StoredFile = (Vec<u8>, f64);

/// Which removals of a file in use fail.
#[derive(Clone, Copy)]
enum InUse {
    /// The next this many.
    Attempts(u32),
    /// Every one before this moment.
    Until(Instant),
}

#[derive(Clone, Default)]
pub struct FakeFiles {
    store: Arc<Mutex<BTreeMap<PathBuf, StoredFile>>>,
    clock: Arc<Mutex<f64>>,
    /// Counter for unique `create_temp_dir` names.
    temp_seq: Arc<AtomicU64>,
    /// When set, the read-side ops (`read`, `list_dir`, `modified_ms`) fail
    /// with this error, so command tests can exercise the file-error -> wire
    /// mapping (`IO_FAILED`) the way `FakeSettings::set_fault` does for the
    /// registry/INI backends.
    read_fault: Arc<Mutex<Option<FileError>>>,
    /// When set, `write_atomic` fails with this error (the profile write is
    /// best effort, so this drives the logged-and-swallowed path).
    write_fault: Arc<Mutex<Option<FileError>>>,
    /// When set, `probe_writable` fails with this error - the folder a caller
    /// asked about will not take a write.
    probe_fault: Arc<Mutex<Option<FileError>>>,
    /// When set, `create_dirs` fails with this error.
    create_dirs_fault: Arc<Mutex<Option<FileError>>>,
    /// Per file, which removals fail as the removal of a file in use does.
    in_use: Arc<Mutex<BTreeMap<PathBuf, InUse>>>,
    /// Per file the access list forbids deleting, how many removals it has
    /// refused.
    undeletable: Arc<Mutex<BTreeMap<PathBuf, u32>>>,
}

impl FakeFiles {
    pub fn new() -> Self {
        Self::default()
    }

    fn next_mtime(&self) -> f64 {
        let mut clock = self.clock.lock().unwrap_or_else(|e| e.into_inner());
        *clock += 1.0;
        *clock
    }

    /// Seed a file (test setup).
    pub fn seed(&self, path: impl AsRef<Path>, contents: impl Into<Vec<u8>>) {
        let mtime = self.next_mtime();
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path.as_ref().to_path_buf(), (contents.into(), mtime));
    }

    /// Make the read-side ops (`read`/`list_dir`/`modified_ms`) fail with
    /// `error` (fault injection).
    pub fn set_fault(&self, error: FileError) {
        *self.read_fault.lock().unwrap_or_else(|e| e.into_inner()) = Some(error);
    }

    /// Make `write_atomic` fail with `error`.
    pub fn set_write_fault(&self, error: FileError) {
        *self.write_fault.lock().unwrap_or_else(|e| e.into_inner()) = Some(error);
    }

    /// Make `probe_writable` fail with `error`, so a command test can drive the
    /// folder-is-not-writable path.
    pub fn set_probe_fault(&self, error: FileError) {
        *self.probe_fault.lock().unwrap_or_else(|e| e.into_inner()) = Some(error);
    }

    /// Make `create_dirs` fail with `error`.
    pub fn set_create_dirs_fault(&self, error: FileError) {
        *self
            .create_dirs_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(error);
    }

    /// Make the next `attempts` removals of the file at `path` fail as Windows
    /// refuses them while a process uses it, with an `InUse` error:
    /// `delete_file` with `ERROR_ACCESS_DENIED`, as for a loaded DLL,
    /// `remove_dir_all` of a folder holding it with `ERROR_SHARING_VIOLATION`,
    /// as for an open file, once the rest of the folder is removed, and
    /// `rename_dir` of a folder holding it with `ERROR_ACCESS_DENIED`, moving
    /// nothing.
    pub fn set_in_use(&self, path: impl AsRef<Path>, attempts: u32) {
        self.in_use
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path.as_ref().to_path_buf(), InUse::Attempts(attempts));
    }

    /// Make every removal of the file at `path` for the next `duration` fail
    /// as `set_in_use` makes them.
    pub fn set_in_use_for(&self, path: impl AsRef<Path>, duration: Duration) {
        self.in_use
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                path.as_ref().to_path_buf(),
                InUse::Until(Instant::now() + duration),
            );
    }

    /// Whether this removal of `path` fails as in use, spending one of its
    /// failing attempts.
    fn take_in_use(&self, path: &Path) -> bool {
        match self
            .in_use
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(path)
        {
            Some(InUse::Attempts(attempts)) if *attempts > 0 => {
                *attempts -= 1;
                true
            }
            Some(InUse::Until(until)) => Instant::now() < *until,
            _ => false,
        }
    }

    /// Make every removal of the file at `path` fail as Windows refuses one its
    /// access list forbids, with an `Other` error: `delete_file`, and
    /// `remove_dir_all` of a folder holding it once the rest of the folder is
    /// removed, with `ERROR_ACCESS_DENIED`.
    pub fn set_undeletable(&self, path: impl AsRef<Path>) {
        self.undeletable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path.as_ref().to_path_buf(), 0);
    }

    /// How many removals of the undeletable file at `path` were refused.
    pub fn refused_removals(&self, path: impl AsRef<Path>) -> u32 {
        self.undeletable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path.as_ref())
            .copied()
            .unwrap_or(0)
    }

    /// Refuse a removal of `path` if it is undeletable, counting the refusal.
    fn refuse_undeletable(&self, path: &Path) -> bool {
        match self
            .undeletable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(path)
        {
            Some(refused) => {
                *refused += 1;
                true
            }
            None => false,
        }
    }

    fn read_fault(&self) -> Option<FileError> {
        self.read_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn write_fault(&self) -> Option<FileError> {
        self.write_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn probe_fault(&self) -> Option<FileError> {
        self.probe_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn create_dirs_fault(&self) -> Option<FileError> {
        self.create_dirs_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The current bytes of a file as UTF-8 text, for assertions.
    pub fn read_text(&self, path: impl AsRef<Path>) -> Option<String> {
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path.as_ref())
            .map(|(bytes, _)| String::from_utf8_lossy(bytes).into_owned())
    }

    /// The raw bytes of a file, for assertions (e.g. the downloaded installer).
    pub fn read_bytes(&self, path: impl AsRef<Path>) -> Option<Vec<u8>> {
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path.as_ref())
            .map(|(bytes, _)| bytes.clone())
    }
}

fn not_found(op: &'static str, path: &Path) -> FileError {
    FileError::new(
        op,
        path.display().to_string(),
        FileErrorKind::NotFound,
        2, // ERROR_FILE_NOT_FOUND
        "no such file or directory",
    )
}

fn access_denied(op: &'static str, path: &Path, kind: FileErrorKind) -> FileError {
    FileError::new(
        op,
        path.display().to_string(),
        kind,
        5, // ERROR_ACCESS_DENIED
        "Access is denied.",
    )
}

impl Files for FakeFiles {
    fn read(&self, path: &Path) -> Result<Vec<u8>, FileError> {
        if let Some(fault) = self.read_fault() {
            return Err(fault);
        }
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
            .map(|(bytes, _)| bytes.clone())
            .ok_or_else(|| not_found("read", path))
    }

    fn write_atomic(&self, path: &Path, contents: &[u8]) -> Result<(), FileError> {
        if let Some(fault) = self.write_fault() {
            return Err(fault);
        }
        let mtime = self.next_mtime();
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path.to_path_buf(), (contents.to_vec(), mtime));
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(path)
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>, FileError> {
        if let Some(fault) = self.read_fault() {
            return Err(fault);
        }
        // No directory modeling: the folders listed are those holding a stored
        // file.
        let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<DirEntry> = Vec::new();
        for file in store.keys() {
            let mut rest = match file.strip_prefix(path) {
                Ok(rest) => rest.components(),
                Err(_) => continue,
            };
            let Some(name) = rest.next() else {
                continue;
            };
            let entry = DirEntry {
                name: name.as_os_str().to_string_lossy().into_owned(),
                is_file: rest.next().is_none(),
            };
            if !out.contains(&entry) {
                out.push(entry);
            }
        }
        Ok(out)
    }

    fn modified_ms(&self, path: &Path) -> Result<f64, FileError> {
        if let Some(fault) = self.read_fault() {
            return Err(fault);
        }
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
            .map(|(_, mtime)| *mtime)
            .ok_or_else(|| not_found("stat", path))
    }

    fn create_temp_dir(&self, prefix: &str) -> Result<PathBuf, FileError> {
        // A synthetic, unique path under a fixed fake temp root; the fake does
        // not model directories, so this just hands back a fresh path the
        // installer write/cleanup can use.
        let seq = self.temp_seq.fetch_add(1, Ordering::Relaxed);
        Ok(PathBuf::from(format!("C:\\fake-temp\\{prefix}{seq}")))
    }

    fn release_temp_dir(&self, dir: &Path) -> Result<(), FileError> {
        // No directory modeling and no access lists: dropping what is stored
        // under `dir` is the whole of it. A folder with nothing left in it is
        // released fine, unlike `remove_dir_all` on a path that never existed.
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|file, _| !file.starts_with(dir));
        Ok(())
    }

    fn delete_file(&self, path: &Path) -> Result<(), FileError> {
        if self.refuse_undeletable(path) {
            return Err(access_denied("delete", path, FileErrorKind::Other));
        }
        if self.take_in_use(path) {
            return Err(access_denied("delete", path, FileErrorKind::InUse));
        }
        if self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(path)
            .is_some()
        {
            Ok(())
        } else {
            Err(not_found("delete", path))
        }
    }

    fn remove_dir_all(&self, path: &Path) -> Result<(), FileError> {
        // No directory modeling: drop every stored file under `path` but the
        // undeletable and in-use ones, as the real recursive remove deletes
        // what it can before it fails. A miss reports NotFound, like the real
        // recursive remove on an absent folder.
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let mut found = false;
        let mut forbidden = false;
        let mut held = false;
        store.retain(|file, _| {
            if !file.starts_with(path) {
                return true;
            }
            found = true;
            if self.refuse_undeletable(file) {
                forbidden = true;
                return true;
            }
            let in_use = self.take_in_use(file);
            held |= in_use;
            in_use
        });
        if forbidden {
            Err(access_denied("remove_dir_all", path, FileErrorKind::Other))
        } else if held {
            Err(FileError::new(
                "remove_dir_all",
                path.display().to_string(),
                FileErrorKind::InUse,
                32, // ERROR_SHARING_VIOLATION
                "The process cannot access the file because it is being used by another process.",
            ))
        } else if found {
            Ok(())
        } else {
            Err(not_found("remove_dir_all", path))
        }
    }

    fn rename_dir(&self, from: &Path, to: &Path) -> Result<(), FileError> {
        // No directory modeling: a folder is the files stored under it, so a
        // folder with none is missing, and the move rekeys them all or none.
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if store.keys().any(|file| file.starts_with(to)) {
            return Err(FileError::new(
                "rename_dir",
                from.display().to_string(),
                FileErrorKind::Other,
                183, // ERROR_ALREADY_EXISTS
                "Cannot create a file when that file already exists.",
            ));
        }
        let moved: Vec<PathBuf> = store
            .keys()
            .filter(|file| file.starts_with(from))
            .cloned()
            .collect();
        if moved.is_empty() {
            return Err(not_found("rename_dir", from));
        }
        let held = moved
            .iter()
            .fold(false, |held, file| self.take_in_use(file) | held);
        if held {
            return Err(access_denied("rename_dir", from, FileErrorKind::InUse));
        }
        for file in moved {
            if let (Some(stored), Ok(rest)) = (store.remove(&file), file.strip_prefix(from)) {
                store.insert(to.join(rest), stored);
            }
        }
        Ok(())
    }

    fn create_dirs(&self, _path: &Path) -> Result<(), FileError> {
        // No directory modeling: files exist independent of their parents.
        match self.create_dirs_fault() {
            Some(fault) => Err(fault),
            None => Ok(()),
        }
    }

    fn probe_writable(&self, _dir: &Path) -> Result<(), FileError> {
        // No permission modeling: a folder takes writes unless a test says
        // otherwise.
        match self.probe_fault() {
            Some(fault) => Err(fault),
            None => Ok(()),
        }
    }
}
