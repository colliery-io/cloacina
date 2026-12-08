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

//! `cloacinactl daemon start`: writes `daemon.pid` and runs the daemon in
//! this process.

use anyhow::Result;
use std::path::PathBuf;

use crate::GlobalOpts;
use crate::shared::pid;

pub async fn run(
    globals: &GlobalOpts,
    watch_dirs: Vec<PathBuf>,
    poll_interval: Option<u64>,
    log_retention_days: u64,
) -> Result<()> {
    // Write our PID file so `daemon stop` can find us.
    pid::write(&globals.home.join("daemon.pid"))?;

    let result = crate::commands::daemon::run(
        globals.home.clone(),
        watch_dirs,
        poll_interval,
        globals.verbose,
        log_retention_days,
    )
    .await;

    // Best-effort cleanup. If the process was SIGKILL'd we won't reach here.
    let _ = pid::remove(&globals.home.join("daemon.pid"));
    result
}
