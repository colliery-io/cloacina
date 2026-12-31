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

//! The `admin cleanup-events` command.
//!
//! It deletes old execution events from the database, by a retention period.

use anyhow::{Context, Result, anyhow};
use chrono::{Duration, Utc};
use cloacina::Database;
use cloacina::dal::DAL;
use cloacina::database::universal_types::UniversalTimestamp;
use tracing::info;

/// Parse a duration such as "90d", "30d", "7d", "24h" or "1h30m" into a
/// chrono::Duration.
///
/// The units:
/// - `d` - days
/// - `h` - hours
/// - `m` - minutes
/// - `s` - seconds
///
/// Examples:
/// - "90d" -> 90 days
/// - "24h" -> 24 hours
/// - "7d12h" -> 7 days and 12 hours
fn parse_duration(s: &str) -> Result<Duration> {
    let s = s.trim().to_lowercase();
    if s.is_empty() {
        return Err(anyhow!("Duration string cannot be empty"));
    }

    let mut total = Duration::zero();
    let mut current_num = String::new();

    for c in s.chars() {
        if c.is_ascii_digit() {
            current_num.push(c);
        } else {
            if current_num.is_empty() {
                return Err(anyhow!(
                    "Invalid duration format: expected number before '{}'",
                    c
                ));
            }

            let num: i64 = current_num
                .parse()
                .with_context(|| format!("Invalid number in duration: {}", current_num))?;
            current_num.clear();

            let duration = match c {
                'd' => Duration::days(num),
                'h' => Duration::hours(num),
                'm' => Duration::minutes(num),
                's' => Duration::seconds(num),
                _ => return Err(anyhow!("Unknown duration unit: '{}'. Use d, h, m, or s", c)),
            };

            total += duration;
        }
    }

    // If there are remaining digits without a unit, that's an error
    if !current_num.is_empty() {
        return Err(anyhow!(
            "Duration '{}' is missing a unit. Use d (days), h (hours), m (minutes), or s (seconds)",
            s
        ));
    }

    if total == Duration::zero() {
        return Err(anyhow!("Duration must be greater than zero"));
    }

    Ok(total)
}

/// The tenant of the schema to clean: `None` for the default schema.
/// `public` is the default schema (CLOACINA-T-1223).
fn schema_tenant(tenant: Option<&str>) -> Option<&str> {
    tenant.filter(|t| *t != "public")
}

/// The pool of the schema to clean. It is the pool of the tenant, as the
/// server opens it (the schema of the tenant and its server role). Else it is
/// the pool of the default schema.
async fn open_database(
    database_url: &str,
    tenant: Option<&str>,
    max_size: u32,
) -> Result<Database> {
    match tenant {
        None => Database::try_new_with_schema(database_url, "", max_size, None)
            .context("Failed to connect to database"),
        #[cfg(feature = "postgres")]
        Some(tenant) => cloacina::database::open_tenant_database(database_url, tenant, max_size)
            .await
            .with_context(|| format!("Failed to open the schema of tenant '{tenant}'")),
        #[cfg(not(feature = "postgres"))]
        Some(tenant) => Err(anyhow!(
            "--tenant {tenant}: a tenant schema needs the postgres backend"
        )),
    }
}

/// Run the cleanup-events command.
///
/// # Arguments
///
/// * `database_url` - The database connection URL.
/// * `older_than` - A duration, for example "90d" or "30d".
/// * `dry_run` - When true, report what the command would delete, and delete
///   nothing.
/// * `tenant` - The tenant of the schema to clean (CLOACINA-T-1223). `None` or
///   `public` means the default schema.
// Cognitive complexity 41 (limit 25), 6 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub(crate) async fn run(
    database_url: &str,
    older_than: &str,
    dry_run: bool,
    tenant: Option<&str>,
) -> Result<()> {
    let duration = parse_duration(older_than)
        .with_context(|| format!("Invalid duration: '{}'", older_than))?;

    let cutoff = Utc::now() - duration;
    let cutoff_ts = UniversalTimestamp(cutoff);

    let tenant = schema_tenant(tenant);
    info!(
        "Cleaning up execution events older than {} (cutoff: {}) in {}",
        older_than,
        cutoff,
        tenant.map_or("the default schema".to_string(), |t| format!(
            "tenant '{t}'"
        ))
    );

    // Use a default pool size of 4 for CLI operations
    let database = open_database(database_url, tenant, 4).await?;

    let dal = DAL::new(database);

    if dry_run {
        let count = dal
            .execution_event()
            .count_older_than(cutoff_ts)
            .await
            .context("Failed to count events")?;

        if count == 0 {
            info!("No execution events found older than {}", cutoff);
        } else {
            info!(
                "[DRY RUN] Would delete {} execution event(s) older than {}",
                count, cutoff
            );
        }
    } else {
        let deleted = dal
            .execution_event()
            .delete_older_than(cutoff_ts)
            .await
            .context("Failed to delete events")?;

        if deleted == 0 {
            info!("No execution events found older than {}", cutoff);
        } else {
            info!(
                "Deleted {} execution event(s) older than {}",
                deleted, cutoff
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_duration_days() {
        let d = parse_duration("90d").unwrap();
        assert_eq!(d, Duration::days(90));
    }

    #[test]
    fn test_parse_duration_hours() {
        let d = parse_duration("24h").unwrap();
        assert_eq!(d, Duration::hours(24));
    }

    #[test]
    fn test_parse_duration_minutes() {
        let d = parse_duration("30m").unwrap();
        assert_eq!(d, Duration::minutes(30));
    }

    #[test]
    fn test_parse_duration_seconds() {
        let d = parse_duration("60s").unwrap();
        assert_eq!(d, Duration::seconds(60));
    }

    #[test]
    fn test_parse_duration_combined() {
        let d = parse_duration("7d12h").unwrap();
        assert_eq!(d, Duration::days(7) + Duration::hours(12));
    }

    #[test]
    fn test_parse_duration_complex() {
        let d = parse_duration("1d2h30m45s").unwrap();
        assert_eq!(
            d,
            Duration::days(1) + Duration::hours(2) + Duration::minutes(30) + Duration::seconds(45)
        );
    }

    #[test]
    fn test_parse_duration_case_insensitive() {
        let d = parse_duration("30D").unwrap();
        assert_eq!(d, Duration::days(30));
    }

    #[test]
    fn test_parse_duration_empty() {
        assert!(parse_duration("").is_err());
    }

    #[test]
    fn test_parse_duration_missing_unit() {
        assert!(parse_duration("90").is_err());
    }

    #[test]
    fn test_parse_duration_invalid_unit() {
        assert!(parse_duration("90x").is_err());
    }

    #[test]
    fn test_parse_duration_zero() {
        assert!(parse_duration("0d").is_err());
    }

    /// CLOACINA-T-1223: `public` and no tenant are the default schema.
    #[test]
    fn public_and_no_tenant_are_the_default_schema() {
        assert_eq!(schema_tenant(None), None);
        assert_eq!(schema_tenant(Some("public")), None);
        assert_eq!(schema_tenant(Some("acme")), Some("acme"));
    }

    /// CLOACINA-T-1223: the command refuses a tenant name that is not a schema
    /// name, before it connects.
    #[cfg(feature = "postgres")]
    #[tokio::test]
    async fn a_bad_tenant_name_is_refused() {
        let err = open_database("postgres://u:p@localhost:1/db", Some("no;drop"), 1)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("no;drop"), "{err:#}");
    }
}
