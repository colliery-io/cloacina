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

//! `cloacinactl daemon stop`: send a signal to the process in `daemon.pid`,
//! and wait for it to exit.

use anyhow::{Context, Result};

use crate::GlobalOpts;
use crate::shared::pid;

pub(crate) async fn run(globals: &GlobalOpts, force: bool) -> Result<()> {
    let pid_path = globals.home.join("daemon.pid");
    let p = pid::read(&pid_path).context("no daemon PID file — daemon is not running")?;

    pid::signal_and_wait(p, force, std::time::Duration::from_secs(10))?;
    let _ = pid::remove(&pid_path);
    println!("daemon stopped (pid {p})");
    Ok(())
}
