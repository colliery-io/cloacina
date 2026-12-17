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

//! Unit tests of the packaging module.

#[cfg(test)]
#[allow(clippy::module_inception)]
mod tests {
    use super::super::*;

    #[test]
    fn test_compile_options_builder_pattern() {
        let options = CompileOptions {
            target: Some("aarch64-apple-darwin".to_string()),
            profile: "release".to_string(),
            cargo_flags: vec!["--features".to_string(), "postgres".to_string()],
            jobs: Some(8),
        };

        assert_eq!(options.target.as_ref().unwrap(), "aarch64-apple-darwin");
        assert_eq!(options.profile, "release");
        assert_eq!(options.cargo_flags.len(), 2);
        assert_eq!(options.jobs.unwrap(), 8);
    }

    /// CLOACINA-T-0918: `parse_duration_str` moved here from the deleted
    /// test-only `manifest_schema` module. It was the one part of that module
    /// that production code used: trigger poll intervals.
    #[test]
    fn test_parse_duration_str_units() {
        use std::time::Duration;
        assert_eq!(
            parse_duration_str("100ms").unwrap(),
            Duration::from_millis(100)
        );
        assert_eq!(parse_duration_str("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration_str("5m").unwrap(), Duration::from_secs(300));
        assert_eq!(parse_duration_str("2h").unwrap(), Duration::from_secs(7200));
        assert!(parse_duration_str("").is_err());
        assert!(parse_duration_str("30").is_err());
        assert!(parse_duration_str("abc").is_err());
        assert!(parse_duration_str("5d").is_err());
    }

    /// The parts of `Cargo.toml` that the packaging reads: the crate type
    /// of `[lib]` and the dependencies.
    #[test]
    fn test_cargo_toml_parsing() {
        let cargo_toml: types::CargoToml = toml::from_str(
            r#"
            [package]
            name = "test-workflow"
            version = "1.0.0"

            [lib]
            crate-type = ["cdylib"]

            [dependencies]
            cloacina = "0.1"
            "#,
        )
        .unwrap();

        let crate_types = cargo_toml.lib.unwrap().crate_type.unwrap();
        assert!(crate_types.contains(&"cdylib".to_string()));
        assert!(cargo_toml.dependencies.unwrap().get("cloacina").is_some());
    }
}
