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

//! CLOACINA-T-1355: `#[config(default = ...)]` puts the default in the
//! member's manifest, as JSON text. Bare `#[config]` has none.

#![allow(unexpected_cfgs)]
// The test reads the manifest only; no code reads the config struct the macro generates.
#![allow(dead_code)]

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::constructor;

#[constructor(kind = trigger, name = "with_defaults", version = "0.1.0")]
pub struct WithDefaults {
    #[config]
    table: String,
    #[config(default = "")]
    filter: String,
    #[config(default = "it's \"quoted\"")]
    note: String,
    #[config(default = 100)]
    max_rows: u64,
    #[config(default = -3)]
    offset: i32,
    #[config(default = 0.5)]
    ratio: f64,
    #[config(default = 2)]
    scale: f64,
    #[config(default = true)]
    enabled: bool,
}

impl WithDefaults {
    fn poll(&self) -> Result<bool, ConstructorError> {
        Ok(false)
    }
}

#[test]
fn the_manifest_carries_each_default_as_json() {
    let m = WithDefaults::__constructor_manifest();
    let defaults: Vec<(String, Option<String>)> = m
        .config_fields
        .into_iter()
        .map(|f| (f.name, f.default))
        .collect();
    let want = |s: &str| Some(s.to_string());
    assert_eq!(
        defaults,
        vec![
            ("table".into(), None),
            ("filter".into(), want("\"\"")),
            ("note".into(), want(r#""it's \"quoted\"""#)),
            ("max_rows".into(), want("100")),
            ("offset".into(), want("-3")),
            ("ratio".into(), want("0.5")),
            ("scale".into(), want("2")),
            ("enabled".into(), want("true")),
        ]
    );
    for (name, d) in &defaults {
        if let Some(d) = d {
            serde_json::from_str::<serde_json::Value>(d)
                .unwrap_or_else(|e| panic!("default of {name} is not JSON: {e}"));
        }
    }
}
