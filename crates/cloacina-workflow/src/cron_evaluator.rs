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

//! Timezone-aware cron expression evaluator
//!
//! This module parses and evaluates cron expressions, with correct timezone
//! support. It uses the `croner` crate to parse cron expressions, and `chrono-tz`
//! for timezones.
//!
//! # Examples
//!
//! ```rust
//! use cloacina_workflow::cron_evaluator::CronEvaluator;
//! use chrono::{DateTime, Utc};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! // Create evaluator for daily 9 AM EST/EDT
//! let evaluator = CronEvaluator::new("0 9 * * *", "America/New_York")?;
//!
//! // Find next execution after current time
//! let now = Utc::now();
//! let next = evaluator.next_execution(now)?;
//!
//! println!("Next execution: {}", next);
//! # Ok(())
//! # }
//! ```

use chrono::{DateTime, Duration, Offset, TimeZone, Utc};
use chrono_tz::Tz;
use croner::Cron;
use croner::parser::{CronParser, Seconds, Year};

/// Optional seconds field, no year field: the syntax croner 2 accepted
/// (CLOACINA-T-0964).
fn parse_cron(cron_expr: &str) -> Result<Cron, croner::errors::CronError> {
    CronParser::builder()
        .seconds(Seconds::Optional)
        .year(Year::Disallowed)
        .build()
        .parse(cron_expr)
}
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use thiserror::Error;

/// Errors that can occur when Cloacina evaluates a cron expression.
#[derive(Error, Debug, Clone, Serialize, Deserialize)]
pub enum CronError {
    /// Invalid cron expression format.
    #[error("Invalid cron expression: {0}")]
    InvalidExpression(String),

    /// Invalid timezone string.
    #[error("Invalid timezone: {0}")]
    InvalidTimezone(String),

    /// No next execution time found (e.g., end of time range).
    #[error("No next execution time found")]
    NoNextExecution,

    /// Error from the croner crate.
    #[error("Cron parsing error: {0}")]
    CronParsingError(String),
}

/// How many occurrences [`CronEvaluator::previous_execution`] goes back with
/// croner's backward search before it walks forward.
const PREVIOUS_SEARCH_STEPS_BACK: usize = 3;

/// The maximum number of forward moves of [`CronEvaluator::previous_execution`]
/// from its start point. The start point is a few occurrences back. Thus a
/// normal search makes about `PREVIOUS_SEARCH_STEPS_BACK` moves. A two-hour
/// margin can add 7200 moves for an every-second expression.
const PREVIOUS_SEARCH_MAX_WALK: usize = 10_000;

/// Timezone-aware cron expression evaluator.
///
/// This struct evaluates cron expressions in specific timezones. It handles
/// daylight saving time changes automatically.
///
/// # Examples
///
/// ```rust
/// use cloacina_workflow::cron_evaluator::CronEvaluator;
/// use chrono::Utc;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// // Daily at 2 AM Eastern Time (handles EST/EDT automatically)
/// let evaluator = CronEvaluator::new("0 2 * * *", "America/New_York")?;
/// let next = evaluator.next_execution(Utc::now())?;
///
/// // Hourly during business hours in London
/// let evaluator = CronEvaluator::new("0 9-17 * * 1-5", "Europe/London")?;
/// let next = evaluator.next_execution(Utc::now())?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct CronEvaluator {
    /// Parsed cron expression
    cron: Cron,
    /// Timezone for interpreting the cron expression
    timezone: Tz,
    /// Original cron expression string, for debug output
    expression: String,
    /// Original timezone string, for debug output
    timezone_str: String,
}

impl CronEvaluator {
    /// Creates a new cron evaluator with the specified expression and timezone.
    ///
    /// # Arguments
    /// * `cron_expr` - Standard cron expression (5 fields: minute hour day month weekday;
    ///   an optional seconds field can come first)
    /// * `timezone_str` - IANA timezone name (e.g., "America/New_York", "Europe/London", "UTC")
    ///
    /// # Returns
    /// * `Result<Self, CronError>` - New evaluator instance or error
    ///
    /// # Errors
    ///
    /// Returns [`CronError::CronParsingError`] when `cron_expr` is not a valid
    /// cron expression, and [`CronError::InvalidTimezone`] when `timezone_str`
    /// is not an IANA timezone name.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::cron_evaluator::CronEvaluator;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// // Daily at 9 AM Eastern Time
    /// let evaluator = CronEvaluator::new("0 9 * * *", "America/New_York")?;
    ///
    /// // Every 15 minutes during UTC business hours
    /// let evaluator = CronEvaluator::new("*/15 9-17 * * 1-5", "UTC")?;
    ///
    /// // Monthly on the 1st at midnight Pacific Time
    /// let evaluator = CronEvaluator::new("0 0 1 * *", "America/Los_Angeles")?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn new(cron_expr: &str, timezone_str: &str) -> Result<Self, CronError> {
        let cron = parse_cron(cron_expr).map_err(|e| CronError::CronParsingError(e.to_string()))?;

        // Parse the timezone
        let timezone: Tz = timezone_str
            .parse()
            .map_err(|_| CronError::InvalidTimezone(timezone_str.to_string()))?;

        Ok(Self {
            cron,
            timezone,
            expression: cron_expr.to_string(),
            timezone_str: timezone_str.to_string(),
        })
    }

    /// Finds the next execution time after the given timestamp.
    ///
    /// This method converts the UTC timestamp to the timezone of the evaluator.
    /// It finds the next cron match in that timezone, then converts it back to UTC.
    ///
    /// # Arguments
    /// * `after` - UTC timestamp to find the next execution after
    ///
    /// # Returns
    /// * `Result<DateTime<Utc>, CronError>` - Next execution time in UTC
    ///
    /// # Errors
    ///
    /// Returns [`CronError::NoNextExecution`] when the expression has no fire
    /// time after `after`, and [`CronError::CronParsingError`] when the cron
    /// library fails.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::cron_evaluator::CronEvaluator;
    /// use chrono::Utc;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let evaluator = CronEvaluator::new("0 14 * * *", "America/New_York")?;
    /// let now = Utc::now();
    /// let next = evaluator.next_execution(now)?;
    ///
    /// // Next execution will be at 2 PM Eastern Time, converted to UTC
    /// // During EST: 7 PM UTC, During EDT: 6 PM UTC
    /// # Ok(())
    /// # }
    /// ```
    pub fn next_execution(&self, after: DateTime<Utc>) -> Result<DateTime<Utc>, CronError> {
        // Convert UTC time to the target timezone
        let local_time = self.timezone.from_utc_datetime(&after.naive_utc());

        // Find the next execution in the local timezone, skipping the extra
        // spring-forward runs croner 3+ adds (see `is_real_fire_time`).
        let mut from = local_time;
        for _ in 0..4 {
            let next_local = self
                .cron
                .find_next_occurrence(&from, false)
                .map_err(|e| CronError::CronParsingError(e.to_string()))?;
            if self.is_real_fire_time(&next_local)? {
                // Convert back to UTC for storage and comparison
                return Ok(next_local.with_timezone(&Utc));
            }
            from = next_local;
        }
        Err(CronError::NoNextExecution)
    }

    /// croner 3+ can return the first instant after a spring-forward gap. It does
    /// this also when the expression has no wall-clock time inside the gap. Thus
    /// a schedule at 01:30 in New York runs again at 03:00 EDT on the change day
    /// (CLOACINA-T-0964). A time that is not a wall-clock match is a gap shift.
    /// Keep it only when the expression has a match inside the skipped interval.
    /// croner 2 shifted such times in this way.
    fn is_real_fire_time(&self, t: &DateTime<Tz>) -> Result<bool, CronError> {
        let to_err = |e: croner::errors::CronError| CronError::CronParsingError(e.to_string());
        let wall = t.naive_local();
        if self.cron.is_time_matching(&wall).map_err(to_err)? {
            return Ok(true);
        }
        let before = *t - Duration::seconds(1);
        let jump = t.offset().fix().local_minus_utc() - before.offset().fix().local_minus_utc();
        if jump <= 0 {
            // Not the end of a gap: keep croner's answer.
            return Ok(true);
        }
        let gap_start = wall - Duration::seconds(i64::from(jump));
        let first_in_gap = self
            .cron
            .find_next_occurrence(&gap_start, true)
            .map_err(to_err)?;
        Ok(first_in_gap < wall)
    }

    /// Finds the last execution time strictly before the given timestamp.
    ///
    /// This is the start of the interval that a fire at `before` covers
    /// (CLOACINA-T-1020). The answer agrees with [`next_execution`] by
    /// construction: `next_execution(previous_execution(t)) >= t`, and when
    /// `t` is itself a fire time, `next_execution(previous_execution(t)) == t`.
    /// So the interval of one fire starts where the interval of the fire
    /// before it ends, across daylight saving changes too.
    ///
    /// # Arguments
    /// * `before` - UTC timestamp to find the previous execution before
    ///
    /// # Returns
    /// * `Result<DateTime<Utc>, CronError>` - Previous execution time in UTC
    ///
    /// # Errors
    ///
    /// Returns [`CronError::NoNextExecution`] when the expression has no fire
    /// time before `before`, and [`CronError::CronParsingError`] when the cron
    /// library fails.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::cron_evaluator::CronEvaluator;
    /// use chrono::{DateTime, Utc};
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let evaluator = CronEvaluator::new("0 * * * *", "UTC")?; // Hourly
    /// let fire: DateTime<Utc> = "2026-01-01T05:00:00Z".parse()?;
    /// let previous = evaluator.previous_execution(fire)?;
    /// assert_eq!(previous.to_rfc3339(), "2026-01-01T04:00:00+00:00");
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// [`next_execution`]: Self::next_execution
    pub fn previous_execution(&self, before: DateTime<Utc>) -> Result<DateTime<Utc>, CronError> {
        let to_err = |e: croner::errors::CronError| CronError::CronParsingError(e.to_string());

        // croner's backward search gives candidates only: near a daylight
        // saving change its answers can differ from the forward search that
        // the scheduler fires on. Step back a few occurrences to get a point
        // that is before the answer, then walk forward with `next_execution`
        // and keep the last fire time before `before`.
        let mut anchor = self.timezone.from_utc_datetime(&before.naive_utc());
        for _ in 0..PREVIOUS_SEARCH_STEPS_BACK {
            anchor = self
                .cron
                .find_previous_occurrence(&anchor, false)
                .map_err(to_err)?;
        }
        // A candidate at the end of a spring-forward gap can be later than
        // the real fire time by the size of the gap; two hours covers every
        // offset change in the tz database.
        let mut cursor = anchor.with_timezone(&Utc) - Duration::hours(2);

        let mut last = None;
        for _ in 0..PREVIOUS_SEARCH_MAX_WALK {
            let next = self.next_execution(cursor)?;
            if next >= before {
                return last.ok_or(CronError::NoNextExecution);
            }
            last = Some(next);
            cursor = next;
        }
        Err(CronError::NoNextExecution)
    }

    /// Finds multiple next execution times after the given timestamp.
    ///
    /// Catch-up policies use it to run more than one missed execution.
    ///
    /// # Arguments
    /// * `after` - UTC timestamp to find executions after
    /// * `limit` - Maximum number of executions to return
    ///
    /// # Returns
    /// * `Result<Vec<DateTime<Utc>>, CronError>` - List of next execution times in UTC
    ///
    /// # Errors
    ///
    /// Returns [`CronError::CronParsingError`] when the cron library fails. The
    /// end of the fire times is not an error: the list is then shorter.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::cron_evaluator::CronEvaluator;
    /// use chrono::Utc;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let evaluator = CronEvaluator::new("0 */6 * * *", "UTC").unwrap();
    /// let now = Utc::now();
    /// let next_executions = evaluator.next_executions(now, 5)?;
    ///
    /// // Returns next 5 executions every 6 hours
    /// # Ok(())
    /// # }
    /// ```
    pub fn next_executions(
        &self,
        after: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<DateTime<Utc>>, CronError> {
        let mut executions = Vec::with_capacity(limit);
        let mut current_time = after;

        for _ in 0..limit {
            match self.next_execution(current_time) {
                Ok(next_time) => {
                    executions.push(next_time);
                    current_time = next_time;
                }
                Err(CronError::NoNextExecution) => break,
                Err(e) => return Err(e),
            }
        }

        Ok(executions)
    }

    /// Finds all execution times between two timestamps.
    ///
    /// Catch-up policies use it to execute all missed schedules in a time range.
    ///
    /// # Arguments
    /// * `start` - Start of the time range (exclusive)
    /// * `end` - End of the time range (exclusive)
    /// * `max_executions` - Maximum number of executions, to prevent a runaway loop
    ///
    /// # Returns
    /// * `Result<Vec<DateTime<Utc>>, CronError>` - List of execution times in the range
    ///
    /// # Errors
    ///
    /// Returns [`CronError::CronParsingError`] when the cron library fails. The
    /// end of the fire times is not an error: the list is then shorter.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::cron_evaluator::CronEvaluator;
    /// use chrono::{Duration, Utc};
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let evaluator = CronEvaluator::new("0 * * * *", "UTC")?; // Hourly
    /// let start = Utc::now() - Duration::hours(6);
    /// let end = Utc::now();
    /// let missed = evaluator.executions_between(start, end, 10)?;
    ///
    /// // Returns up to 6 hourly executions from the past 6 hours
    /// # Ok(())
    /// # }
    /// ```
    pub fn executions_between(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        max_executions: usize,
    ) -> Result<Vec<DateTime<Utc>>, CronError> {
        let mut executions = Vec::new();
        let mut current_time = start;

        for _ in 0..max_executions {
            match self.next_execution(current_time) {
                Ok(next_time) => {
                    if next_time >= end {
                        break;
                    }
                    executions.push(next_time);
                    current_time = next_time;
                }
                Err(CronError::NoNextExecution) => break,
                Err(e) => return Err(e),
            }
        }

        Ok(executions)
    }

    /// Returns the original cron expression string.
    pub fn expression(&self) -> &str {
        &self.expression
    }

    /// Returns the timezone string.
    pub fn timezone_str(&self) -> &str {
        &self.timezone_str
    }

    /// Returns the timezone object.
    pub fn timezone(&self) -> Tz {
        self.timezone
    }

    /// Validates a cron expression without creating an evaluator.
    ///
    /// # Arguments
    /// * `cron_expr` - Cron expression to validate
    ///
    /// # Returns
    /// * `Result<(), CronError>` - Success or validation error
    ///
    /// # Errors
    ///
    /// Returns [`CronError::CronParsingError`] when `cron_expr` is not a valid
    /// cron expression.
    pub fn validate_expression(cron_expr: &str) -> Result<(), CronError> {
        parse_cron(cron_expr).map_err(|e| CronError::CronParsingError(e.to_string()))?;
        Ok(())
    }

    /// Validates a timezone string.
    ///
    /// # Arguments
    /// * `timezone_str` - Timezone string to validate
    ///
    /// # Returns
    /// * `Result<(), CronError>` - Success or validation error
    ///
    /// # Errors
    ///
    /// Returns [`CronError::InvalidTimezone`] when `timezone_str` is not an
    /// IANA timezone name.
    pub fn validate_timezone(timezone_str: &str) -> Result<(), CronError> {
        timezone_str
            .parse::<Tz>()
            .map_err(|_| CronError::InvalidTimezone(timezone_str.to_string()))?;
        Ok(())
    }

    /// Validates both cron expression and timezone.
    ///
    /// # Arguments
    /// * `cron_expr` - Cron expression to validate
    /// * `timezone_str` - Timezone string to validate
    ///
    /// # Returns
    /// * `Result<(), CronError>` - Success or validation error
    ///
    /// # Errors
    ///
    /// Returns the error of [`CronEvaluator::validate_expression`] or of
    /// [`CronEvaluator::validate_timezone`].
    pub fn validate(cron_expr: &str, timezone_str: &str) -> Result<(), CronError> {
        Self::validate_expression(cron_expr)?;
        Self::validate_timezone(timezone_str)?;
        Ok(())
    }
}

impl FromStr for CronEvaluator {
    type Err = CronError;

    /// Creates a CronEvaluator from a string in the format "expression@timezone"
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::cron_evaluator::CronEvaluator;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let evaluator: CronEvaluator = "0 9 * * *@America/New_York".parse()?;
    /// let evaluator: CronEvaluator = "*/15 * * * *@UTC".parse()?;
    /// # Ok(())
    /// # }
    /// ```
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = s.split('@').collect();
        if parts.len() != 2 {
            return Err(CronError::InvalidExpression(
                "Format should be 'expression@timezone'".to_string(),
            ));
        }

        Self::new(parts[0], parts[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, TimeZone, Timelike};

    #[test]
    fn test_cron_evaluator_creation() {
        let evaluator = CronEvaluator::new("0 9 * * *", "America/New_York").unwrap();
        assert_eq!(evaluator.expression(), "0 9 * * *");
        assert_eq!(evaluator.timezone_str(), "America/New_York");
    }

    #[test]
    fn test_invalid_cron_expression() {
        let result = CronEvaluator::new("invalid", "UTC");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            CronError::CronParsingError(_)
        ));
    }

    #[test]
    fn test_invalid_timezone() {
        let result = CronEvaluator::new("0 9 * * *", "Invalid/Timezone");
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), CronError::InvalidTimezone(_)));
    }

    #[test]
    fn test_next_execution_utc() {
        let evaluator = CronEvaluator::new("0 12 * * *", "UTC").unwrap(); // Daily at noon UTC
        let start = Utc.with_ymd_and_hms(2025, 1, 1, 10, 0, 0).unwrap(); // 10 AM UTC
        let next = evaluator.next_execution(start).unwrap();

        // Should be noon on the same day
        assert_eq!(next.hour(), 12);
        assert_eq!(next.minute(), 0);
        assert_eq!(next.day(), 1);
    }

    #[test]
    fn test_next_execution_timezone() {
        let evaluator = CronEvaluator::new("0 9 * * *", "America/New_York").unwrap(); // 9 AM Eastern
        let start = Utc.with_ymd_and_hms(2025, 1, 1, 10, 0, 0).unwrap(); // 10 AM UTC (5 AM EST)

        let next = evaluator.next_execution(start).unwrap();

        // Should be 9 AM Eastern, which is 2 PM UTC in January (EST)
        assert_eq!(next.hour(), 14); // 2 PM UTC
        assert_eq!(next.minute(), 0);
    }

    #[test]
    fn test_next_executions() {
        let evaluator = CronEvaluator::new("0 */6 * * *", "UTC").unwrap(); // Every 6 hours
        let start = Utc.with_ymd_and_hms(2025, 1, 1, 1, 0, 0).unwrap();

        let executions = evaluator.next_executions(start, 3).unwrap();

        assert_eq!(executions.len(), 3);
        assert_eq!(executions[0].hour(), 6);
        assert_eq!(executions[1].hour(), 12);
        assert_eq!(executions[2].hour(), 18);
    }

    #[test]
    fn test_executions_between() {
        let evaluator = CronEvaluator::new("0 * * * *", "UTC").unwrap(); // Hourly
        let start = Utc.with_ymd_and_hms(2025, 1, 1, 10, 30, 0).unwrap(); // 10:30 AM UTC
        let end = Utc.with_ymd_and_hms(2025, 1, 1, 14, 0, 0).unwrap(); // 2:00 PM UTC

        let executions = evaluator.executions_between(start, end, 10).unwrap();

        // Should get executions at 11:00, 12:00, 13:00 (3 total)
        assert_eq!(executions.len(), 3);
        assert_eq!(executions[0].hour(), 11);
        assert_eq!(executions[1].hour(), 12);
        assert_eq!(executions[2].hour(), 13);
    }

    #[test]
    fn test_validation_functions() {
        assert!(CronEvaluator::validate_expression("0 9 * * *").is_ok());
        assert!(CronEvaluator::validate_expression("invalid").is_err());

        assert!(CronEvaluator::validate_timezone("UTC").is_ok());
        assert!(CronEvaluator::validate_timezone("Invalid/Zone").is_err());

        assert!(CronEvaluator::validate("0 9 * * *", "UTC").is_ok());
        assert!(CronEvaluator::validate("invalid", "UTC").is_err());
        assert!(CronEvaluator::validate("0 9 * * *", "Invalid/Zone").is_err());
    }

    #[test]
    fn test_from_str() {
        let evaluator: CronEvaluator = "0 9 * * *@America/New_York".parse().unwrap();
        assert_eq!(evaluator.expression(), "0 9 * * *");
        assert_eq!(evaluator.timezone_str(), "America/New_York");

        let result: Result<CronEvaluator, _> = "invalid format".parse();
        assert!(result.is_err());
    }

    #[test]
    fn test_executions_between_respects_max_limit() {
        let evaluator = CronEvaluator::new("* * * * *", "UTC").unwrap(); // Every minute
        let start = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2025, 1, 2, 0, 0, 0).unwrap(); // 24 hours = 1440 minutes

        let executions = evaluator.executions_between(start, end, 5).unwrap();
        assert_eq!(executions.len(), 5, "Should cap at max_executions");
    }

    #[test]
    fn test_executions_between_empty_range() {
        let evaluator = CronEvaluator::new("0 12 * * *", "UTC").unwrap(); // Daily at noon
        let start = Utc.with_ymd_and_hms(2025, 1, 1, 13, 0, 0).unwrap(); // 1 PM
        let end = Utc.with_ymd_and_hms(2025, 1, 1, 14, 0, 0).unwrap(); // 2 PM

        let executions = evaluator.executions_between(start, end, 10).unwrap();
        assert!(
            executions.is_empty(),
            "No noon execution between 1PM and 2PM"
        );
    }

    #[test]
    fn test_executions_between_multiple_days() {
        let evaluator = CronEvaluator::new("0 9 * * *", "UTC").unwrap(); // Daily at 9 AM
        let start = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2025, 1, 4, 0, 0, 0).unwrap(); // 3 days

        let executions = evaluator.executions_between(start, end, 100).unwrap();
        assert_eq!(executions.len(), 3, "Should find 3 daily executions");
        assert_eq!(executions[0].day(), 1);
        assert_eq!(executions[1].day(), 2);
        assert_eq!(executions[2].day(), 3);
    }

    #[test]
    fn test_executions_between_timezone_aware() {
        // 9 AM Eastern = 2 PM UTC (EST, January)
        let evaluator = CronEvaluator::new("0 9 * * *", "America/New_York").unwrap();
        let start = Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2025, 1, 2, 0, 0, 0).unwrap();

        let executions = evaluator.executions_between(start, end, 10).unwrap();
        assert_eq!(executions.len(), 1);
        assert_eq!(executions[0].hour(), 14, "9 AM EST = 2 PM UTC");
    }
}

/// Fire times pinned from croner 2 (CLOACINA-T-0964). They cover DST gaps and
/// overlaps, seconds fields, `L`, `?`, and day-of-month OR day-of-week. They also
/// cover Sunday as 0 and 7, shorthands, and expressions that the parser must reject.
#[cfg(test)]
mod pinned_fire_times {
    use super::*;

    /// Spring-forward day in New York (2026-03-08, 02:00 -> 03:00). A schedule at
    /// 01:30 runs once. A schedule at 02:30 (inside the gap) runs at 03:00 EDT.
    #[test]
    fn spring_forward_runs_each_job_once() {
        let start: DateTime<Utc> = "2026-03-08T05:00:00Z".parse().unwrap(); // 00:00 EST
        let early = CronEvaluator::new("30 1 * * *", "America/New_York").unwrap();
        let runs: Vec<String> = early
            .next_executions(start, 2)
            .unwrap()
            .iter()
            .map(|d| d.to_rfc3339())
            .collect();
        assert_eq!(
            runs,
            ["2026-03-08T06:30:00+00:00", "2026-03-09T05:30:00+00:00"]
        );

        let in_gap = CronEvaluator::new("30 2 * * *", "America/New_York").unwrap();
        let runs: Vec<String> = in_gap
            .next_executions(start, 2)
            .unwrap()
            .iter()
            .map(|d| d.to_rfc3339())
            .collect();
        assert_eq!(
            runs,
            ["2026-03-08T07:00:00+00:00", "2026-03-09T06:30:00+00:00"]
        );
    }

    /// CLOACINA-T-1020: the previous fire time is the start of the interval
    /// of an execution. Spring-forward day in New York (2026-03-08): a schedule
    /// at 02:30 (inside the gap) runs at 03:00 EDT that day. Thus the intervals
    /// around it are 23.5 h and 23.5 h long, not 24 h.
    #[test]
    fn previous_execution_across_spring_forward() {
        let in_gap = CronEvaluator::new("30 2 * * *", "America/New_York").unwrap();
        let prev = |t: &str| {
            in_gap
                .previous_execution(t.parse().unwrap())
                .unwrap()
                .to_rfc3339()
        };
        // The fire after the change day starts where the gap fire was.
        assert_eq!(prev("2026-03-09T06:30:00Z"), "2026-03-08T07:00:00+00:00");
        // The gap fire starts at the fire of the day before (02:30 EST).
        assert_eq!(prev("2026-03-08T07:00:00Z"), "2026-03-07T07:30:00+00:00");
        // A time that is not a fire time: the last fire before it.
        assert_eq!(prev("2026-03-08T12:00:00Z"), "2026-03-08T07:00:00+00:00");
        // Strictly before: one second after a fire gives that fire.
        assert_eq!(prev("2026-03-08T07:00:01Z"), "2026-03-08T07:00:00+00:00");
    }

    /// Fall-back day in New York (2026-11-01, 02:00 EDT -> 01:00 EST): a daily
    /// schedule at 00:30 has one 25 hour interval.
    #[test]
    fn previous_execution_across_fall_back() {
        let daily = CronEvaluator::new("30 0 * * *", "America/New_York").unwrap();
        let after_change: DateTime<Utc> = "2026-11-02T05:30:00Z".parse().unwrap(); // 00:30 EST
        let start = daily.previous_execution(after_change).unwrap();
        assert_eq!(start.to_rfc3339(), "2026-11-01T04:30:00+00:00"); // 00:30 EDT
        assert_eq!((after_change - start).num_hours(), 25);
    }

    /// For each pair of fire times in a row, the previous fire of the second
    /// is the first. Runs over both 2026 changes in two timezones (one in the
    /// southern hemisphere, one with a 30 minute change) and UTC.
    #[test]
    fn previous_execution_agrees_with_next_execution() {
        let cases = [
            ("0 * * * *", "America/New_York"),
            ("30 1 * * *", "America/New_York"),
            ("30 2 * * *", "America/New_York"),
            ("*/15 * * * *", "America/New_York"),
            ("0 0 * * *", "America/New_York"),
            ("0 */6 * * *", "Australia/Sydney"),
            ("15 2 * * *", "Australia/Lord_Howe"),
            ("0 3 * * 1", "Europe/London"),
            ("0 * * * *", "UTC"),
        ];
        let starts = ["2026-03-06T00:00:00Z", "2026-10-30T00:00:00Z"];
        let mut checked = 0;
        for (expr, tz) in cases {
            let ev = CronEvaluator::new(expr, tz).unwrap();
            for start in starts {
                let fires = ev.next_executions(start.parse().unwrap(), 150).unwrap();
                for pair in fires.windows(2) {
                    assert_eq!(
                        ev.previous_execution(pair[1]).unwrap(),
                        pair[0],
                        "{expr} @ {tz}: previous of {}",
                        pair[1]
                    );
                    // A time inside the interval gives the same start.
                    assert_eq!(
                        ev.previous_execution(pair[1] - Duration::seconds(1))
                            .unwrap(),
                        pair[0],
                        "{expr} @ {tz}: previous of one second before {}",
                        pair[1]
                    );
                    checked += 1;
                }
            }
        }
        assert_eq!(checked, 9 * 2 * 149);
    }

    #[test]
    fn schedules_fire_at_the_pinned_times() {
        let fixture = include_str!("../tests/fixtures/cron_fire_times.txt");
        let mut checked = 0;
        for line in fixture
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
        {
            let mut parts = line.splitn(4, '|');
            let (start, expr, tz, expected) = (
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap(),
            );
            let start: DateTime<Utc> = start.parse().unwrap();
            let got = match CronEvaluator::new(expr, tz) {
                Err(_) => "INVALID".to_string(),
                Ok(ev) => match ev.next_executions(start, 40) {
                    Ok(v) => v
                        .iter()
                        .map(|d| d.to_rfc3339())
                        .collect::<Vec<_>>()
                        .join(","),
                    Err(_) => "ERR".to_string(),
                },
            };
            assert_eq!(got, expected, "{expr} @ {tz} from {start}");
            checked += 1;
        }
        assert_eq!(checked, 40);
    }
}
