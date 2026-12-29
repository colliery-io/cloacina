/*
 *  Copyright 2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! The unpacked files of a package version, for as long as its code can run
//! (CLOACINA-T-1740).
//!
//! A long time after the load, a function of a package can import a module for
//! the first time. It can also read a file next to its module. So a process
//! that loads packages itself keeps the files of each version. Each object that
//! can run code of the version holds a [`PackageFiles`]: a task, a trigger,
//! the function of a graph and a poll function. The runtime and the
//! reconciler hold those objects while the version is in service, or while a
//! run that started with it is open. When the last one goes, the files go.
//!
//! All folders of a process are in one folder of the temporary folder. The
//! process holds a lock on it. After a kill the lock is free, and the next
//! process that starts removes the folder.
//!
//! An agent does not use this: the files of its packages are in its work
//! folder.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once, OnceLock, Weak};

use pyo3::prelude::*;

/// The start of the name of the folder of a process.
const PREFIX: &str = "cloacina-packages-";

/// The folder of this process. It goes with the last package folder in it.
struct ProcessFolder {
    path: PathBuf,
    /// The lock on the folder. `None` when the file system has no locks: then
    /// no other process can take the lock either.
    _lock: Option<File>,
}

impl ProcessFolder {
    /// The folder of this process. Makes it when there is none.
    fn get() -> std::io::Result<Arc<Self>> {
        static CURRENT: Mutex<Weak<ProcessFolder>> = Mutex::new(Weak::new());
        remove_left_folders();
        let mut current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(folder) = current.upgrade().filter(|folder| folder.path.is_dir()) {
            return Ok(folder);
        }
        let folder = Arc::new(Self::create()?);
        *current = Arc::downgrade(&folder);
        Ok(folder)
    }

    fn create() -> std::io::Result<Self> {
        loop {
            let path = tempfile::Builder::new().prefix(PREFIX).tempdir()?.keep();
            let lock = File::open(&path)?;
            match lock.try_lock() {
                // Another process that starts now can take the new folder for
                // one that was left. Then make another one.
                Err(std::fs::TryLockError::WouldBlock) => {}
                Ok(()) if !path.is_dir() => {}
                locked => {
                    return Ok(Self {
                        path,
                        _lock: locked.is_ok().then_some(lock),
                    });
                }
            }
        }
    }
}

impl Drop for ProcessFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Removes the folders of processes that ended and did not remove them, one
/// time for each process.
pub(crate) fn remove_left_folders() {
    static ONE_TIME: Once = Once::new();
    ONE_TIME.call_once(|| remove_unlocked(&std::env::temp_dir()));
}

fn remove_unlocked(temporary: &Path) {
    let Ok(entries) = std::fs::read_dir(temporary) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(PREFIX)
            && entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !ours {
            continue;
        }
        let path = entry.path();
        // The lock stays until the folder is gone.
        if let Ok(lock) = File::open(&path)
            && lock.try_lock().is_ok()
        {
            match std::fs::remove_dir_all(&path) {
                Ok(()) => tracing::info!(
                    folder = %path.display(),
                    "removed the package files of a process that ended"
                ),
                Err(e) => tracing::warn!(
                    folder = %path.display(),
                    "could not remove the package files of a process that ended: {e}"
                ),
            }
        }
    }
}

/// The folder of the files of one package version. The drop removes it.
pub(crate) struct PackageFiles {
    folder: PathBuf,
    /// `workflow/` and the vendor folder of the package.
    import_folders: OnceLock<(PathBuf, PathBuf)>,
    /// `None` only in the drop.
    process: Option<Arc<ProcessFolder>>,
}

impl PackageFiles {
    /// Names the folders of the package that go on `sys.path`.
    pub(crate) fn unpacked(&self, workflow_dir: &Path, vendor_dir: &Path) {
        let _ = self
            .import_folders
            .set((workflow_dir.to_path_buf(), vendor_dir.to_path_buf()));
    }
}

impl Drop for PackageFiles {
    /// Removes the files on a thread of its own: the drop can be on an async
    /// thread, and the removal waits for the interpreter lock.
    fn drop(&mut self) {
        let folder = std::mem::take(&mut self.folder);
        let import_folders = self.import_folders.take();
        let process = self.process.take();
        // With no thread, the files stay until the process ends.
        let _ = std::thread::Builder::new()
            .name("package-files".to_string())
            .spawn(move || {
                let vendor_in_use = import_folders
                    .and_then(|(workflow, vendor)| leave_interpreter(&folder, &workflow, vendor));
                match vendor_in_use {
                    None => {
                        let _ = std::fs::remove_dir_all(&folder);
                    }
                    Some(vendor) => {
                        remove_all_but(&folder, &vendor);
                        // The folder of the process stays with it.
                        std::mem::forget(process);
                    }
                }
            });
    }
}

/// Takes the folders of a package out of the import system of Python. Gives
/// the vendor folder when it has to stay: Python has a module from it.
///
/// A vendored library has one version for the process, so other packages use
/// the module too. It can import more of its files, or read its data, at any
/// time.
fn leave_interpreter(folder: &Path, workflow: &Path, vendor: PathBuf) -> Option<PathBuf> {
    // An import reads and restores `sys.path`: not at the same time.
    let _no_import = crate::loader::one_import_at_a_time();
    let in_use = Python::try_attach(|py| {
        crate::loader::version_modules(py)?
            .getattr("leave")?
            .call1((folder, workflow, &vendor))?
            .extract::<bool>()
    });
    match in_use {
        Some(Ok(false)) | None => {
            crate::vendor_conflicts::forget(&vendor);
            None
        }
        Some(Ok(true)) => Some(vendor),
        Some(Err(e)) => {
            tracing::warn!("could not take a package out of the Python interpreter: {e}");
            Some(vendor)
        }
    }
}

/// Removes what is in `folder`, and keeps `kept`, a folder below it.
fn remove_all_but(folder: &Path, kept: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == kept {
            continue;
        }
        if kept.starts_with(&path) {
            remove_all_but(&path, kept);
        } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The folders that [`make`] gave out, until the load takes them.
static MADE: Mutex<Option<HashMap<PathBuf, PackageFiles>>> = Mutex::new(None);

/// Makes the folder for the files of one package version.
pub(crate) fn make() -> std::io::Result<PathBuf> {
    let process = ProcessFolder::get()?;
    let folder = process.path.join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&folder)?;
    MADE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_default()
        .insert(
            folder.clone(),
            PackageFiles {
                folder: folder.clone(),
                import_folders: OnceLock::new(),
                process: Some(process),
            },
        );
    Ok(folder)
}

/// Takes the files of a folder that [`make`] gave. `None` for a folder of the
/// caller, who removes it.
pub(crate) fn take(folder: &Path) -> Option<Arc<PackageFiles>> {
    MADE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()?
        .remove(folder)
        .map(Arc::new)
}

thread_local! {
    static IMPORTED_FILES: RefCell<Option<Arc<PackageFiles>>> = const { RefCell::new(None) };
}

/// The files of the package that this thread imports now. A decorator gives
/// them to what it registers. `None` when the files are not ours.
pub(crate) fn imported_files() -> Option<Arc<PackageFiles>> {
    IMPORTED_FILES.with(|slot| slot.borrow().clone())
}

/// An RAII guard that installs the files of an import on its thread.
pub(crate) struct ScopedFiles;

impl ScopedFiles {
    pub(crate) fn new(files: Option<Arc<PackageFiles>>) -> Self {
        IMPORTED_FILES.with(|slot| *slot.borrow_mut() = files);
        Self
    }
}

impl Drop for ScopedFiles {
    fn drop(&mut self) {
        let files = IMPORTED_FILES.with(|slot| slot.borrow_mut().take());
        drop(files);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After a kill of a process, its folder goes at the next start. That of
    /// a process that runs stays, and so does a folder of another name.
    #[test]
    fn a_folder_with_no_lock_is_removed() {
        let temporary = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let path = temporary.path().join(name);
            std::fs::create_dir_all(path.join("package")).unwrap();
            std::fs::write(path.join("package/module.py"), "").unwrap();
            path
        };
        let left = folder("cloacina-packages-left");
        let runs = folder("cloacina-packages-runs");
        let other = folder("other");
        let lock = File::open(&runs).unwrap();
        lock.try_lock().unwrap();

        remove_unlocked(temporary.path());
        assert!(!left.exists());
        assert!(runs.join("package/module.py").exists());
        assert!(other.exists());

        drop(lock);
        remove_unlocked(temporary.path());
        assert!(!runs.exists());
    }

    #[test]
    fn the_vendor_folder_in_use_is_all_that_stays() {
        let temporary = tempfile::tempdir().unwrap();
        for file in [
            "p-1/package.toml",
            "p-1/workflow/p/tasks.py",
            "p-1/vendor/here/lib/data.txt",
            "p-1/vendor/other/lib/data.txt",
        ] {
            let path = temporary.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        remove_all_but(temporary.path(), &temporary.path().join("p-1/vendor/here"));
        assert!(
            temporary
                .path()
                .join("p-1/vendor/here/lib/data.txt")
                .exists()
        );
        for gone in ["package.toml", "workflow", "vendor/other"] {
            assert!(!temporary.path().join("p-1").join(gone).exists(), "{gone}");
        }
    }
}
