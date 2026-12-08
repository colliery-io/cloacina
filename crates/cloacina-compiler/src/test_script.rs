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

//! Test support: write a script that a test then runs.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Write an executable script at `path` with a child process, so that this
/// test process never holds a write handle of it. Linux refuses to run a
/// file that a process has open for write ("Text file busy"). A write handle
/// opened here leaks into each child that a parallel test thread forks at
/// that time. The handle stays open in the child until its `exec`. A rename
/// does not help, because the leaked handle still points at the same file
/// (CLOACINA-T-1415).
pub(crate) fn write_script(path: &Path, body: &str) {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn the script writer");
    child
        .stdin
        .take()
        .expect("stdin of the script writer")
        .write_all(body.as_bytes())
        .expect("write the script");
    let status = child.wait().expect("wait for the script writer");
    assert!(status.success(), "write {}", path.display());
}
