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

//! CLOACINA-T-1155: `cloacinactl` takes its home from `CLOACINA_HOME` when
//! `--home` is not given, and `--home` wins over the variable.
//!
//! `cloacinactl config profile set` writes `<home>/config.toml`, so the file
//! shows which home it took.

use std::path::Path;
use std::process::Command;

const CTL_BIN: &str = env!("CARGO_BIN_EXE_cloacinactl");

/// `fake_home` stands in for `HOME`, so no run writes to the real one.
fn profile_set(fake_home: &Path, env_home: &Path, flag_home: Option<&Path>) {
    let mut cmd = Command::new(CTL_BIN);
    if let Some(home) = flag_home {
        cmd.arg("--home").arg(home);
    }
    let out = cmd
        .args([
            "config",
            "profile",
            "set",
            "ops",
            "http://192.0.2.10:8080",
            "--api-key",
            "test-key",
        ])
        .env("CLOACINA_HOME", env_home)
        .env("HOME", fake_home)
        .env("USERPROFILE", fake_home)
        .output()
        .expect("failed to run cloacinactl");
    assert!(
        out.status.success(),
        "cloacinactl config profile set failed; stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn ctl_home_comes_from_cloacina_home() {
    let tmp = tempfile::tempdir().unwrap();
    let env_home = tmp.path().join("from-env");

    profile_set(tmp.path(), &env_home, None);

    assert!(
        env_home.join("config.toml").is_file(),
        "cloacinactl did not write its config under CLOACINA_HOME"
    );
    assert!(
        !tmp.path().join(".cloacina").exists(),
        "cloacinactl used $HOME/.cloacina though CLOACINA_HOME was set"
    );
}

#[test]
fn ctl_home_flag_wins_over_cloacina_home() {
    let tmp = tempfile::tempdir().unwrap();
    let env_home = tmp.path().join("from-env");
    let flag_home = tmp.path().join("from-flag");

    profile_set(tmp.path(), &env_home, Some(&flag_home));

    assert!(
        flag_home.join("config.toml").is_file(),
        "cloacinactl did not write its config under --home"
    );
    assert!(
        !env_home.exists(),
        "cloacinactl used CLOACINA_HOME though --home was given"
    );
}
