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

//! The lock of a cargo target folder that more than one build uses
//! (CLOACINA-T-1759).
//!
//! In a target folder, cargo knows a crate by its name and its version, not by
//! its folder or its content. Thus two builds of one crate name write the same
//! files. Cargo has a lock of its own, but it holds that lock only while it
//! compiles. That is not sufficient, for two reasons:
//!
//! * The caller reads the library after cargo ends. In that time, another build
//!   can replace the library.
//! * Cargo reads a crate as built when its files are older than the last build.
//!   A source that waits for the lock of cargo is older than the build that it
//!   waits for. Cargo then compiles nothing and leaves the library of the other
//!   source.
//!
//! So a build holds this lock from before it marks its source as new until it
//! has its library. Cargo runs one build at a time in a target folder in any
//! case, so the lock costs no time.

use std::fs::{File, TryLockError};
use std::io;
use std::path::Path;
use std::time::Duration;

/// The name of the lock file in the target folder.
const LOCK_FILE: &str = ".cloacina-build.lock";

/// The time between two tries for a lock that another build holds.
pub const LOCK_RETRY: Duration = Duration::from_millis(100);

/// The lock of a target folder. A drop releases it, and so does the end of the
/// process.
#[derive(Debug)]
pub struct TargetFolderLock {
    _file: File,
}

impl TargetFolderLock {
    /// Take the lock of `target_dir`, with no wait. `None` when another build
    /// holds it. The function makes the folder when it does not exist.
    ///
    /// # Errors
    /// Returns an error when the function cannot make the folder or the lock file.
    /// Returns an error when the file system has no file locks.
    pub fn try_take(target_dir: &Path) -> io::Result<Option<Self>> {
        std::fs::create_dir_all(target_dir)?;
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(target_dir.join(LOCK_FILE))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(io::Error::new(
                e.kind(),
                format!(
                    "{e}. Builds that share a target folder need a file system with file locks"
                ),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_build_at_a_time_holds_the_lock_of_a_target_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("not/yet/there");
        let first = TargetFolderLock::try_take(&dir).unwrap();
        assert!(first.is_some());
        assert!(TargetFolderLock::try_take(&dir).unwrap().is_none());
        // Another folder has a lock of its own.
        assert!(TargetFolderLock::try_take(tmp.path()).unwrap().is_some());
        drop(first);
        assert!(TargetFolderLock::try_take(&dir).unwrap().is_some());
    }
}
