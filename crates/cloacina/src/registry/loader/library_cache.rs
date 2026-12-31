/*
 *  Copyright 2025-2026 Colliery Software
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

//! The open package libraries of one reconciler (CLOACINA-T-1758).
//!
//! The load of a package reads its library in many steps: its metadata, its
//! tasks, its graphs and its triggers. Each step gets the library here, and
//! the first one opens it. So one version of a package is one library in the
//! process. On macOS a process can open a limited count of libraries
//! ([`super::native_library`]).

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use fidius_host::PluginHandle;
use fidius_host::loader::{LoadedLibrary, LoadedPlugin};
use tempfile::TempDir;

use super::package_loader::{
    LibrarySource, bind_engine_host, check_loaded_interface_against, get_library_extension,
};
use crate::registry::error::LoaderError;

/// The time that the async runtime of an unused library has to stop.
const RUNTIME_STOP_LIMIT_MS: u32 = 5000;

/// The package libraries that a reconciler opened. Its package loader and its
/// task registrar share it.
///
/// A library stays open as long as the cache, also when no package uses it.
/// Code of the package that still runs would crash after a close. On macOS a
/// close also gives nothing back: the system keeps each library that has
/// thread-local values. When a new library opens, the cache stops the async
/// runtime of each library that no package uses. So an old version keeps its
/// memory, and no threads.
///
/// Two tenants never share a cache: the statics of a library are one set for
/// all its users.
#[derive(Clone)]
pub struct PluginHandleCache {
    libraries: Arc<Libraries>,
}

struct Libraries {
    opened: Mutex<Vec<PackageLibrary>>,
    /// The library files. After `opened`, so that the libraries close first.
    folder: TempDir,
}

/// One library file, and its open library.
struct PackageLibrary {
    path: PathBuf,
    /// `None` when the last open failed. The next one tries again with the
    /// same file, so that a retry does not add a library to the process.
    plugin: Option<LoadedPlugin>,
    /// A package got the library after the last stop of its async runtime.
    used: bool,
    /// The stop of the async runtime. The next user of the library waits for it.
    stop: Option<JoinHandle<()>>,
}

impl PluginHandleCache {
    /// Make a cache with no library.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::TempDirectory` when the function cannot make the
    /// temporary folder of the library files.
    pub fn new() -> Result<Self, LoaderError> {
        let folder = TempDir::new().map_err(|e| LoaderError::TempDirectory {
            error: e.to_string(),
        })?;
        Ok(Self {
            libraries: Arc::new(Libraries {
                opened: Mutex::new(Vec::new()),
                folder,
            }),
        })
    }

    /// A handle to the first plugin of `library`. The first call for a content
    /// opens the library and binds the engine to it. Each later call gives a
    /// handle to the same open library.
    ///
    /// # Errors
    ///
    /// Returns `LoaderError::FileSystem` when the library file does not write
    /// or read. Returns `LoaderError::LibraryLoad` when the library does not
    /// open, or its plugin interface is not `plugin_interface`. Returns
    /// `LoaderError::MetadataExtraction` when the library has no plugin.
    pub(crate) fn open(
        &self,
        library: LibrarySource<'_>,
        plugin_interface: u32,
    ) -> Result<PluginHandle, LoaderError> {
        let mut opened = self
            .libraries
            .opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let index = match find(&opened, library)? {
            Some(index) => index,
            None => {
                let path = self.write(library)?;
                for unused in opened.iter_mut() {
                    unused.stop_if_unused();
                }
                opened.push(PackageLibrary {
                    path,
                    plugin: None,
                    used: false,
                    stop: None,
                });
                opened.len() - 1
            }
        };
        opened[index].handle(plugin_interface)
    }

    /// Write the library to a file of its own in the folder of the cache.
    ///
    /// macOS removes files of the temporary folder after 3 days with no use.
    /// So the function makes the folder again when it does not exist.
    fn write(&self, library: LibrarySource<'_>) -> Result<PathBuf, LoaderError> {
        std::fs::create_dir_all(self.folder()).map_err(|e| file_error(self.folder(), &e))?;
        let path = self.folder().join(format!(
            "pkg_{}.{}",
            uuid::Uuid::new_v4(),
            get_library_extension()
        ));
        library.stage(&path).map_err(|e| file_error(&path, &e))?;
        Ok(path)
    }

    /// The folder of the library files.
    pub(crate) fn folder(&self) -> &Path {
        self.libraries.folder.path()
    }
}

impl PackageLibrary {
    fn handle(&mut self, plugin_interface: u32) -> Result<PluginHandle, LoaderError> {
        if let Some(stop) = self.stop.take() {
            // A panic of the stop leaves the library as it was.
            let _ = stop.join();
        }
        let plugin = match &self.plugin {
            Some(plugin) => plugin,
            None => self.plugin.insert(open_plugin(&self.path)?),
        };
        // CLOACINA-T-1085, CLOACINA-T-1209: no call into a library of another
        // interface.
        check_loaded_interface_against(plugin, &self.path, plugin_interface)?;
        self.used = true;
        PluginHandle::from_loaded(LoadedPlugin {
            info: plugin.info.clone(),
            vtable: plugin.vtable,
            free_buffer: plugin.free_buffer,
            method_count: plugin.method_count,
            descriptor: plugin.descriptor,
            library: plugin.library.clone(),
        })
        .map_err(|e| LoaderError::LibraryLoad {
            path: self.path.display().to_string(),
            error: e.to_string(),
        })
    }

    /// Stop the async runtime of the library when only the cache holds it.
    /// Each handle and each call in progress holds the library too. The next
    /// call after a stop starts the runtime again.
    fn stop_if_unused(&mut self) {
        type Stop = unsafe extern "C" fn(u32) -> i32;
        let Some(plugin) = &self.plugin else { return };
        if !self.used || Arc::strong_count(&plugin.library) > 1 {
            return;
        }
        self.used = false;
        // SAFETY: the export has this signature in every fidius 0.7 library
        // (`fidius_plugin_registry!`). A library without it gives an error.
        let Ok(stop) = (unsafe { plugin.library.get::<Stop>(b"fidius_stop_async_runtime") }) else {
            return;
        };
        let stop = *stop;
        let library = plugin.library.clone();
        let path = self.path.clone();
        // The stop waits for the threads of the library, so it has a thread of
        // its own.
        self.stop = std::thread::Builder::new()
            .name("package-runtime-stop".to_string())
            .spawn(move || {
                // SAFETY: `library` keeps the code of the export open.
                let status = unsafe { stop(RUNTIME_STOP_LIMIT_MS) };
                if status != 0 {
                    tracing::warn!(
                        library = %path.display(),
                        "the async runtime of a package that is not in use did not stop in \
                         {RUNTIME_STOP_LIMIT_MS} ms: its code still runs"
                    );
                }
                drop(library);
            })
            .map_err(|e| tracing::warn!("cannot start the stop of a package runtime: {e}"))
            .ok();
    }
}

/// Open the library file, bind the engine to it, and give its first plugin.
fn open_plugin(path: &Path) -> Result<LoadedPlugin, LoaderError> {
    let loaded = super::load_native_library(path).map_err(|e| LoaderError::LibraryLoad {
        path: path.to_string_lossy().to_string(),
        error: e.to_string(),
    })?;
    // CLOACINA-T-0897: before a method of the plugin runs, because a task that
    // calls `defer_until` calls back for its slot.
    bind_engine_host(&loaded, path);
    // CLOACINA-T-1310: before the first async call starts the runtime.
    set_package_async_workers(&loaded, path);
    loaded
        .plugins
        .into_iter()
        .next()
        .ok_or_else(|| LoaderError::MetadataExtraction {
            reason: "Plugin library contains no plugins".to_string(),
        })
}

/// The worker count of the async runtime of a package (CLOACINA-T-1310). It is
/// one per CPU: the number of threads that can run tasks. The fidius default
/// is 1.
fn package_async_workers() -> u32 {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 256) as u32
}

/// Set the worker count of the async runtime of a package that just loaded.
/// The function calls the `fidius_set_async_workers` export of the library. A
/// library without the export (no async entry points) stays as it is. The
/// function logs a refusal, and the package runs with the count it has.
fn set_package_async_workers(loaded: &LoadedLibrary, library_path: &Path) {
    type SetWorkers = unsafe extern "C" fn(u32) -> i32;
    let workers = package_async_workers();
    // SAFETY: the export has this signature in every fidius 0.7 library
    // (`fidius_plugin_registry!`); a library without it gives an error here.
    let set = match unsafe {
        loaded
            .library
            .get::<SetWorkers>(b"fidius_set_async_workers")
    } {
        Ok(set) => set,
        Err(_) => return,
    };
    // SAFETY: the export takes a count and returns a status; no pointers.
    let status = unsafe { set(workers) };
    if status != 0 {
        tracing::debug!(
            library = %library_path.display(),
            workers,
            status,
            "the package's async runtime keeps its worker count"
        );
    }
}

/// The library with the content of `library`. The steps of one load come one
/// after the other, so the search starts at the newest library.
fn find(
    opened: &[PackageLibrary],
    library: LibrarySource<'_>,
) -> Result<Option<usize>, LoaderError> {
    for (index, candidate) in opened.iter().enumerate().rev() {
        let path = &candidate.path;
        if has_content(path, library).map_err(|e| file_error(path, &e))? {
            return Ok(Some(index));
        }
    }
    Ok(None)
}

/// Whether the file at `path` has the content of `library`. It reads the two
/// in parts, because a library can be large (CLOACINA-T-1505). A file that the
/// system removed has no content.
fn has_content(path: &Path, library: LibrarySource<'_>) -> std::io::Result<bool> {
    let file = match File::open(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        file => file?,
    };
    let len = file.metadata()?.len();
    match library {
        LibrarySource::Bytes(bytes) => Ok(len == bytes.len() as u64 && same(file, bytes)?),
        LibrarySource::File(other) => {
            let other = File::open(other)?;
            Ok(len == other.metadata()?.len() && same(file, other)?)
        }
    }
}

fn same(mut a: impl Read, mut b: impl Read) -> std::io::Result<bool> {
    const PART: u64 = 256 * 1024;
    let (mut of_a, mut of_b) = (Vec::new(), Vec::new());
    loop {
        of_a.clear();
        of_b.clear();
        a.by_ref().take(PART).read_to_end(&mut of_a)?;
        b.by_ref().take(PART).read_to_end(&mut of_b)?;
        if of_a != of_b {
            return Ok(false);
        }
        if of_a.is_empty() {
            return Ok(true);
        }
    }
}

fn file_error(path: &Path, error: &std::io::Error) -> LoaderError {
    LoaderError::FileSystem {
        path: path.to_string_lossy().to_string(),
        error: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_compared_by_its_full_content() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("library");
        let content = vec![7u8; 600 * 1024];
        std::fs::write(&path, &content).unwrap();
        assert!(has_content(&path, LibrarySource::Bytes(&content)).unwrap());
        assert!(has_content(&path, LibrarySource::File(&path)).unwrap());

        let mut last_byte = content.clone();
        *last_byte.last_mut().unwrap() = 8;
        assert!(!has_content(&path, LibrarySource::Bytes(&last_byte)).unwrap());
        assert!(!has_content(&path, LibrarySource::Bytes(&content[1..])).unwrap());
    }

    /// Each reconcile tries again to open a package that failed. The tries use
    /// one file.
    #[test]
    fn a_library_that_does_not_open_has_one_file() {
        let cache = PluginHandleCache::new().unwrap();
        for content in [b"no library".as_slice(), b"no library", b"other"] {
            let error = cache
                .open(
                    LibrarySource::Bytes(content),
                    crate::fleet::PLUGIN_INTERFACE_VERSION,
                )
                .err()
                .expect("no library");
            assert!(matches!(error, LoaderError::LibraryLoad { .. }), "{error}");
        }
        assert_eq!(std::fs::read_dir(cache.folder()).unwrap().count(), 2);
    }

    /// macOS removes files of the temporary folder that nothing used for 3
    /// days, also of a process that runs. The next load writes them again.
    #[test]
    fn a_removed_folder_does_not_stop_the_next_load() {
        let cache = PluginHandleCache::new().unwrap();
        let open = |content: &[u8]| {
            cache
                .open(
                    LibrarySource::Bytes(content),
                    crate::fleet::PLUGIN_INTERFACE_VERSION,
                )
                .err()
                .expect("no library")
        };
        open(b"no library");
        std::fs::remove_dir_all(cache.folder()).unwrap();
        for content in [b"no library".as_slice(), b"other"] {
            let error = open(content);
            assert!(matches!(error, LoaderError::LibraryLoad { .. }), "{error}");
        }
    }
}
