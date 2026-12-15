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

//! The build limits of a package (CLOACINA-T-1485): `[metadata.build]` of
//! `package.toml`, and the operator's default and cap.
//!
//! ```toml
//! [metadata.build]
//! cpu_request = "2"
//! cpu_limit = "4"
//! memory_request = "8Gi"
//! memory_limit = "12Gi"
//! timeout_s = 1800
//! ```
//!
//! Each value is optional. A value the package does not declare takes the
//! operator's default. The server refuses at upload a package over the
//! operator's cap. It refuses the build when the cap went down after the
//! upload. It never clamps a value.

use cloacina_api_types::{parse_cpu_millis, parse_memory_bytes};
use serde::{Deserialize, Serialize};

/// `[metadata.build]` of `package.toml`: what the package declares.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildLimits {
    /// CPU request of the build, a Kubernetes quantity (`2`, `1500m`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_request: Option<String>,
    /// CPU limit of the build. `CARGO_BUILD_JOBS` is this limit, rounded up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_limit: Option<String>,
    /// Memory request of the build, a Kubernetes quantity (`8Gi`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_request: Option<String>,
    /// Memory limit of the build. The address space limit of each build
    /// process follows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit: Option<String>,
    /// Build timeout in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u64>,
}

impl BuildLimits {
    /// True when the package declares nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Check the declared values alone. Each quantity follows the Kubernetes
    /// grammar and is above zero. A timeout is above zero. A request is no
    /// larger than its limit when the package declares both. The error names
    /// the value.
    ///
    /// # Errors
    ///
    /// Returns a message that names the value in these cases:
    ///
    /// - A quantity does not parse, or is zero.
    /// - `timeout_s` is zero.
    /// - A request is above its limit.
    pub fn validate(&self) -> Result<(), String> {
        let cpu = |name: &str, raw: &Option<String>| {
            raw.as_deref()
                .map(|r| parse_cpu_millis(r).map_err(|e| format!("[metadata.build] {name}: {e}")))
                .transpose()
        };
        let memory = |name: &str, raw: &Option<String>| {
            raw.as_deref()
                .map(|r| parse_memory_bytes(r).map_err(|e| format!("[metadata.build] {name}: {e}")))
                .transpose()
        };
        let cpu_request = cpu("cpu_request", &self.cpu_request)?;
        let cpu_limit = cpu("cpu_limit", &self.cpu_limit)?;
        let memory_request = memory("memory_request", &self.memory_request)?;
        let memory_limit = memory("memory_limit", &self.memory_limit)?;
        if self.timeout_s == Some(0) {
            return Err("[metadata.build] timeout_s: it is zero".to_string());
        }
        if let (Some(request), Some(limit)) = (cpu_request, cpu_limit)
            && request > limit
        {
            return Err(format!(
                "[metadata.build] cpu_request '{}' is above cpu_limit '{}'",
                self.cpu_request.as_deref().unwrap_or_default(),
                self.cpu_limit.as_deref().unwrap_or_default()
            ));
        }
        if let (Some(request), Some(limit)) = (memory_request, memory_limit)
            && request > limit
        {
            return Err(format!(
                "[metadata.build] memory_request '{}' is above memory_limit '{}'",
                self.memory_request.as_deref().unwrap_or_default(),
                self.memory_limit.as_deref().unwrap_or_default()
            ));
        }
        Ok(())
    }
}

/// One value of each kind: the operator's default, the operator's cap, or
/// the values of one build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildValues {
    /// The CPU request, a Kubernetes quantity.
    pub cpu_request: String,
    /// The CPU limit, a Kubernetes quantity.
    pub cpu_limit: String,
    /// The memory request, a Kubernetes quantity.
    pub memory_request: String,
    /// The memory limit, a Kubernetes quantity.
    pub memory_limit: String,
    /// The time limit of the build, in seconds.
    pub timeout_s: u64,
}

/// The parsed amounts of a [`BuildValues`], to compare.
struct Amounts {
    cpu_request: u64,
    cpu_limit: u64,
    memory_request: u64,
    memory_limit: u64,
}

impl BuildValues {
    fn amounts(&self, what: &str) -> Result<Amounts, String> {
        let cpu = |name: &str, raw: &str| {
            parse_cpu_millis(raw).map_err(|e| format!("the {what} {name}: {e}"))
        };
        let memory = |name: &str, raw: &str| {
            parse_memory_bytes(raw).map_err(|e| format!("the {what} {name}: {e}"))
        };
        Ok(Amounts {
            cpu_request: cpu("cpu_request", &self.cpu_request)?,
            cpu_limit: cpu("cpu_limit", &self.cpu_limit)?,
            memory_request: memory("memory_request", &self.memory_request)?,
            memory_limit: memory("memory_limit", &self.memory_limit)?,
        })
    }
}

/// The operator's default and cap of each build value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildPolicy {
    default: BuildValues,
    cap: BuildValues,
}

impl BuildPolicy {
    /// The policy of `default` and `cap`. An error when a value does not
    /// parse, a default is above its cap, or a default request is above its
    /// default limit.
    ///
    /// # Errors
    ///
    /// Returns a message in these cases:
    ///
    /// - A value does not parse.
    /// - A default is above its cap.
    /// - The cap `timeout_s` is zero.
    /// - A default request is above its default limit.
    pub fn new(default: BuildValues, cap: BuildValues) -> Result<Self, String> {
        let d = default.amounts("default")?;
        let c = cap.amounts("cap")?;
        let pairs = [
            ("cpu_request", d.cpu_request, c.cpu_request),
            ("cpu_limit", d.cpu_limit, c.cpu_limit),
            ("memory_request", d.memory_request, c.memory_request),
            ("memory_limit", d.memory_limit, c.memory_limit),
            ("timeout_s", default.timeout_s, cap.timeout_s),
        ];
        let text = |values: &BuildValues, name: &str| match name {
            "cpu_request" => values.cpu_request.clone(),
            "cpu_limit" => values.cpu_limit.clone(),
            "memory_request" => values.memory_request.clone(),
            "memory_limit" => values.memory_limit.clone(),
            _ => values.timeout_s.to_string(),
        };
        for (name, d_amount, c_amount) in pairs {
            if d_amount > c_amount {
                return Err(format!(
                    "the default {name} '{}' is above its cap '{}'",
                    text(&default, name),
                    text(&cap, name)
                ));
            }
        }
        if cap.timeout_s == 0 {
            return Err("the cap timeout_s is zero".to_string());
        }
        if d.cpu_request > d.cpu_limit {
            return Err(format!(
                "the default cpu_request '{}' is above the default cpu_limit '{}'",
                default.cpu_request, default.cpu_limit
            ));
        }
        if d.memory_request > d.memory_limit {
            return Err(format!(
                "the default memory_request '{}' is above the default memory_limit '{}'",
                default.memory_request, default.memory_limit
            ));
        }
        Ok(Self { default, cap })
    }

    /// The operator's default.
    pub fn default_values(&self) -> &BuildValues {
        &self.default
    }

    /// The operator's cap.
    pub fn cap(&self) -> &BuildValues {
        &self.cap
    }

    /// The values of one build: each declared value, or else the default.
    /// An error when a declared value is over its cap: the error names the
    /// cap. An error too when the request of the build is above its limit. A package
    /// that declares nothing gets the default.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`BuildLimits::validate`], and a message that
    /// names the cap when a declared value is over its cap.
    pub fn resolve(&self, declared: &BuildLimits) -> Result<BuildValues, String> {
        declared.validate()?;
        let cap = self.cap.amounts("cap")?;
        let pick = |value: &Option<String>, default: &str| {
            value.clone().unwrap_or_else(|| default.to_string())
        };
        let values = BuildValues {
            cpu_request: pick(&declared.cpu_request, &self.default.cpu_request),
            cpu_limit: pick(&declared.cpu_limit, &self.default.cpu_limit),
            memory_request: pick(&declared.memory_request, &self.default.memory_request),
            memory_limit: pick(&declared.memory_limit, &self.default.memory_limit),
            timeout_s: declared.timeout_s.unwrap_or(self.default.timeout_s),
        };
        let amounts = values.amounts("build")?;
        let over = |name: &str, asked: &str, cap: &str| {
            format!("[metadata.build] {name} = '{asked}' is over the server's cap of '{cap}'")
        };
        if declared.cpu_request.is_some() && amounts.cpu_request > cap.cpu_request {
            return Err(over(
                "cpu_request",
                &values.cpu_request,
                &self.cap.cpu_request,
            ));
        }
        if declared.cpu_limit.is_some() && amounts.cpu_limit > cap.cpu_limit {
            return Err(over("cpu_limit", &values.cpu_limit, &self.cap.cpu_limit));
        }
        if declared.memory_request.is_some() && amounts.memory_request > cap.memory_request {
            return Err(over(
                "memory_request",
                &values.memory_request,
                &self.cap.memory_request,
            ));
        }
        if declared.memory_limit.is_some() && amounts.memory_limit > cap.memory_limit {
            return Err(over(
                "memory_limit",
                &values.memory_limit,
                &self.cap.memory_limit,
            ));
        }
        if declared.timeout_s.is_some() && values.timeout_s > self.cap.timeout_s {
            return Err(over(
                "timeout_s",
                &values.timeout_s.to_string(),
                &self.cap.timeout_s.to_string(),
            ));
        }
        // A request above its limit: one of the two is the server's default.
        if amounts.cpu_request > amounts.cpu_limit {
            return Err(format!(
                "the build's cpu_request '{}' is above its cpu_limit '{}' (the server's default \
                 gives the one the package does not declare): declare both",
                values.cpu_request, values.cpu_limit
            ));
        }
        if amounts.memory_request > amounts.memory_limit {
            return Err(format!(
                "the build's memory_request '{}' is above its memory_limit '{}' (the server's \
                 default gives the one the package does not declare): declare both",
                values.memory_request, values.memory_limit
            ));
        }
        Ok(values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(cpu_req: &str, cpu_lim: &str, mem_req: &str, mem_lim: &str, t: u64) -> BuildValues {
        BuildValues {
            cpu_request: cpu_req.into(),
            cpu_limit: cpu_lim.into(),
            memory_request: mem_req.into(),
            memory_limit: mem_lim.into(),
            timeout_s: t,
        }
    }

    fn policy() -> BuildPolicy {
        BuildPolicy::new(
            values("1", "2", "4Gi", "6Gi", 600),
            values("8", "8", "16Gi", "16Gi", 3600),
        )
        .unwrap()
    }

    #[test]
    fn a_package_that_declares_nothing_gets_the_default() {
        assert_eq!(
            policy().resolve(&BuildLimits::default()).unwrap(),
            values("1", "2", "4Gi", "6Gi", 600)
        );
    }

    #[test]
    fn declared_values_win_and_the_rest_is_the_default() {
        let declared = BuildLimits {
            cpu_request: Some("4".into()),
            cpu_limit: Some("4".into()),
            memory_limit: Some("12Gi".into()),
            ..Default::default()
        };
        assert_eq!(
            policy().resolve(&declared).unwrap(),
            values("4", "4", "4Gi", "12Gi", 600)
        );
    }

    #[test]
    fn a_value_over_the_cap_is_refused_and_the_error_names_the_cap() {
        let declared = BuildLimits {
            memory_limit: Some("32Gi".into()),
            ..Default::default()
        };
        let err = policy().resolve(&declared).unwrap_err();
        assert!(err.contains("memory_limit = '32Gi'"), "{err}");
        assert!(err.contains("cap of '16Gi'"), "{err}");

        let declared = BuildLimits {
            timeout_s: Some(7200),
            ..Default::default()
        };
        let err = policy().resolve(&declared).unwrap_err();
        assert!(err.contains("cap of '3600'"), "{err}");

        // The cap compares amounts, not text.
        let declared = BuildLimits {
            cpu_limit: Some("8000m".into()),
            ..Default::default()
        };
        assert!(policy().resolve(&declared).is_ok());
        let declared = BuildLimits {
            cpu_limit: Some("8001m".into()),
            ..Default::default()
        };
        assert!(policy().resolve(&declared).is_err());
    }

    #[test]
    fn a_request_above_the_default_limit_is_refused() {
        let declared = BuildLimits {
            memory_request: Some("8Gi".into()),
            ..Default::default()
        };
        let err = policy().resolve(&declared).unwrap_err();
        assert!(err.contains("memory_request '8Gi'"), "{err}");
        assert!(err.contains("declare both"), "{err}");
    }

    #[test]
    fn validate_refuses_bad_values_and_names_them() {
        let bad = |limits: BuildLimits| limits.validate().unwrap_err();
        let err = bad(BuildLimits {
            cpu_limit: Some("lots".into()),
            ..Default::default()
        });
        assert!(err.starts_with("[metadata.build] cpu_limit:"), "{err}");
        let err = bad(BuildLimits {
            memory_limit: Some("12GB".into()),
            ..Default::default()
        });
        assert!(err.starts_with("[metadata.build] memory_limit:"), "{err}");
        let err = bad(BuildLimits {
            timeout_s: Some(0),
            ..Default::default()
        });
        assert!(err.contains("timeout_s"), "{err}");
        let err = bad(BuildLimits {
            cpu_request: Some("4".into()),
            cpu_limit: Some("2".into()),
            ..Default::default()
        });
        assert!(err.contains("above cpu_limit"), "{err}");
    }

    #[test]
    fn a_default_above_its_cap_is_refused() {
        let err = BuildPolicy::new(
            values("1", "4", "4Gi", "6Gi", 600),
            values("8", "2", "16Gi", "16Gi", 3600),
        )
        .unwrap_err();
        assert!(
            err.contains("default cpu_limit '4' is above its cap '2'"),
            "{err}"
        );
    }

    #[test]
    fn the_section_reads_from_toml_and_refuses_unknown_keys() {
        let limits: BuildLimits =
            toml::from_str("cpu_limit = \"4\"\nmemory_limit = \"12Gi\"\ntimeout_s = 1800\n")
                .unwrap();
        assert_eq!(limits.cpu_limit.as_deref(), Some("4"));
        assert_eq!(limits.timeout_s, Some(1800));
        assert!(toml::from_str::<BuildLimits>("cpus = \"4\"\n").is_err());
        assert_eq!(
            serde_json::to_string(&BuildLimits::default()).unwrap(),
            "{}"
        );
    }
}
