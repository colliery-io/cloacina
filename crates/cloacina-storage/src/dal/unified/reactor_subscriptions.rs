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

//! Reactor-triggered workflow subscriptions: a DB-backed event log and its
//! fan-out.
//!
//! This is the data layer of COLLIERY-I-0099. It has two tables:
//!
//! - `reactor_firings`: an append-only log. The reactor runtime writes a row
//!   each time a reactor fires. Each row holds the same boundary cache that
//!   the in-process computation graph traversal used.
//! - `reactor_trigger_subscriptions`: one row per (reactor, workflow, tenant)
//!   tuple. The poller advances `last_seen_fired_at` as it starts workflows
//!   from new firings.
//!
//! The watermark advance gives the at-least-once contract. If the dispatcher
//! crashes between a dispatch and the watermark advance, the next poll
//! dispatches again. The user makes the workflow idempotent, as for
//! cron-triggered workflows.

use super::DAL;
use crate::database::WriteTransaction;
use crate::database::schema::unified::{reactor_firings, reactor_trigger_subscriptions};
use crate::database::universal_types::{
    UniversalBinary, UniversalBool, UniversalTimestamp, UniversalUuid,
};
use crate::error::ValidationError;
use diesel::prelude::*;
use uuid::Uuid;

/// One reactor firing event. It holds the boundary cache payload that the
/// in-process computation graph traversal used. Subscribers get the same
/// data as the input context of their workflow.
#[derive(Debug, Clone, Queryable)]
pub struct ReactorFiring {
    /// The id of the firing row, a UUID.
    pub id: UniversalUuid,
    /// The name of the reactor that fired.
    pub reactor_name: String,
    /// The tenant of the firing.
    pub tenant_id: String,
    /// The boundary cache bytes, or `None` when the row has no payload.
    pub payload: Option<UniversalBinary>,
    /// The time the reactor fired.
    pub fired_at: UniversalTimestamp,
    /// The time of the insert of the row.
    pub created_at: UniversalTimestamp,
}

/// One subscription binding a workflow to a reactor's firings.
#[derive(Debug, Clone, Queryable)]
pub struct ReactorSubscription {
    /// The id of the subscription, a UUID.
    pub id: UniversalUuid,
    /// The name of the reactor whose firings start the workflow.
    pub reactor_name: String,
    /// The name of the workflow that each firing starts.
    pub workflow_name: String,
    /// The tenant of the subscription.
    pub tenant_id: String,
    /// True when the subscription is on. The list functions return only rows with this flag true.
    pub enabled: UniversalBool,
    /// The watermark: the poll reads only firings newer than this time.
    /// With `None`, the poll reads each firing of the reactor.
    pub last_seen_fired_at: Option<UniversalTimestamp>,
    /// The time of the insert of the row.
    pub created_at: UniversalTimestamp,
    /// The time of the last write to the row.
    pub updated_at: UniversalTimestamp,
    /// CLOACINA-T-0602: an optional CEL filter expression. When `Some`, the
    /// scheduler evaluates it against the firing payload before dispatch.
    /// `Some(_) && false` means "skip and advance the watermark". `None`
    /// keeps the original unfiltered behavior: start the workflow for each
    /// firing.
    pub predicate_expression: Option<String>,
    /// CLOACINA-T-0922: the count of consecutive predicate *evaluation errors*
    /// on the current head-of-line firing. It goes back to 0 when the firing
    /// changes or a later evaluation succeeds.
    pub predicate_error_count: i32,
    /// The firing `predicate_error_count` applies to.
    pub predicate_error_firing_id: Option<UniversalUuid>,
    /// Truncated text of the most recent predicate evaluation error. Recovery
    /// never clears it, because it is the forensic trail.
    pub last_predicate_error: Option<String>,
    /// The time of `last_predicate_error`.
    pub last_predicate_error_at: Option<UniversalTimestamp>,
    /// True after the poller dead-letters a firing. That happens when it goes
    /// over the consecutive-error bound, and the poller forces the watermark
    /// past it.
    /// The next successful predicate evaluation clears it.
    pub predicate_degraded: UniversalBool,
    /// CLOACINA-T-1224: the maker of the row. This is `SOURCE_PACKAGE` (the
    /// reconciler, from the declaration of a workflow) or `SOURCE_API`
    /// (`subscribe`). An unload removes only package rows.
    pub source: String,
}

/// CLOACINA-T-1224: the `source` of a row that the reconciler writes from the
/// `triggers = [reactor(..)]` declaration of a workflow.
pub(crate) const SOURCE_PACKAGE: &str = "package";
/// CLOACINA-T-1224: the `source` of a row made through `subscribe`.
pub(crate) const SOURCE_API: &str = "api";

/// CLOACINA-T-0922: the complete set of variables that the reactor predicate
/// evaluator binds into the CEL context. It lives here, next to the
/// subscribe-time validation that enforces it. Thus the lint and the
/// evaluator cannot drift apart. `cron_trigger_scheduler::
/// reactor_subscriptions::eval_cel_predicate_program` binds exactly these names.
pub(crate) const PREDICATE_VARIABLES: [&str; 3] = ["payload", "reactor", "tenant"];

/// Max characters of predicate or error text that the DAL stores or logs.
/// Users write predicates with no length limit, but log lines and DB columns
/// have a limit.
pub(crate) const PREDICATE_TEXT_TRUNCATE_LEN: usize = 240;

/// Truncate `s` to `PREDICATE_TEXT_TRUNCATE_LEN` characters (char-safe). Adds
/// an ellipsis marker when it drops text.
#[doc(hidden)] // Not API: the engine uses it.
pub fn truncate_predicate_text(s: &str) -> String {
    if s.chars().count() <= PREDICATE_TEXT_TRUNCATE_LEN {
        return s.to_string();
    }
    let head: String = s.chars().take(PREDICATE_TEXT_TRUNCATE_LEN).collect();
    format!("{}…[truncated]", head)
}

/// CLOACINA-T-0922: compile a CEL predicate. Both failure modes of the parser
/// become an error string.
///
/// The docs of `cel_interpreter::Program::compile` say that it returns
/// `Err(ParseErrors)` on malformed input. But its ANTLR-generated parser
/// panics on some inputs (`"payload.x >"` reaches an `unreachable!()` in
/// `antlr4rust`). That panic is older than this change: the CLOACINA-T-0602 subscribe
/// path called `compile` with no guard. A typo in a user predicate then
/// unwinds the task that subscribes or polls. This function catches the
/// panic, so a bad predicate stays a *validation error* and does not crash.
/// CLOACINA-T-0922 applies the same principle to evaluation errors.
#[doc(hidden)] // Not API: the engine uses it.
pub fn compile_predicate(expr: &str) -> Result<cel_interpreter::Program, String> {
    match std::panic::catch_unwind(|| cel_interpreter::Program::compile(expr)) {
        Ok(Ok(program)) => Ok(program),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!(
            "could not parse CEL predicate '{}' (the CEL parser rejected it)",
            truncate_predicate_text(expr)
        )),
    }
}

/// CLOACINA-T-0922 (item 4, deferred from CLOACINA-T-0915): at subscribe time, reject a
/// predicate that refers to identifiers outside the bound set.
///
/// The incident behind this: a predicate that refers to a variable that
/// nothing binds compiles. Then it evaluates to false or to an error each
/// time. The check fails closed, so the subscription never fires and gives
/// no sign. `tennant == 'acme'` must be a loud error at the door, not a
/// silent no-op in production.
///
/// # Why the AST walk instead of `Program::references()`
///
/// `cel_interpreter::Program::references()` does report the variables that
/// an expression refers to. But the parser expands the CEL comprehension
/// macros (`exists`, `all`, `map`, `filter`, `exists_one`) into a
/// `Comprehension` node. Its iteration variable is a bare `Ident` in the
/// loop body. So `references()` reports the iteration variable as a free
/// variable, and a lint on it rejects the valid
/// `payload.items.exists(i, i.price > 100)`.
///
/// This function walks the AST itself, and treats comprehension-bound names
/// (`iter_var`, `iter_var2`, `accu_var`) as bound. It prefers to accept, on
/// purpose: a false rejection is worse than a missed lint.
///
/// Returns `Ok(())` when every free identifier is in
/// [`PREDICATE_VARIABLES`]; otherwise an error naming the offenders and
/// the allowed set.
pub(crate) fn lint_predicate_variables(expr: &str) -> Result<(), String> {
    use cel_parser::ast::{EntryExpr, Expr, IdedExpr};
    use std::collections::BTreeSet;

    // Same panic caveat as `compile_predicate` — this is the same parser.
    let parsed = match std::panic::catch_unwind(|| cel_parser::Parser::default().parse(expr)) {
        Ok(Ok(parsed)) => parsed,
        Ok(Err(e)) => return Err(format!("{}", e)),
        Err(_) => {
            return Err(format!(
                "could not parse CEL predicate '{}' (the CEL parser rejected it)",
                truncate_predicate_text(expr)
            ));
        }
    };

    fn walk(node: &IdedExpr, bound: &mut Vec<String>, free: &mut BTreeSet<String>) {
        match &node.expr {
            Expr::Unspecified | Expr::Literal(_) => {}
            Expr::Ident(name) => {
                // `@`-prefixed names are parser-internal accumulator
                // bindings and are never user-authored.
                if !name.starts_with('@') && !bound.iter().any(|b| b == name) {
                    free.insert(name.clone());
                }
            }
            Expr::Select(select) => walk(&select.operand, bound, free),
            Expr::Call(call) => {
                if let Some(target) = &call.target {
                    walk(target, bound, free);
                }
                for arg in &call.args {
                    walk(arg, bound, free);
                }
            }
            Expr::List(list) => {
                for elem in &list.elements {
                    walk(elem, bound, free);
                }
            }
            Expr::Map(map) => {
                for entry in &map.entries {
                    walk_entry(&entry.expr, bound, free);
                }
            }
            Expr::Struct(s) => {
                for entry in &s.entries {
                    walk_entry(&entry.expr, bound, free);
                }
            }
            Expr::Comprehension(comp) => {
                // The range is evaluated in the OUTER scope.
                walk(&comp.iter_range, bound, free);
                walk(&comp.accu_init, bound, free);
                let depth = bound.len();
                bound.push(comp.iter_var.clone());
                if let Some(v2) = &comp.iter_var2 {
                    bound.push(v2.clone());
                }
                bound.push(comp.accu_var.clone());
                walk(&comp.loop_cond, bound, free);
                walk(&comp.loop_step, bound, free);
                walk(&comp.result, bound, free);
                bound.truncate(depth);
            }
        }
    }

    fn walk_entry(entry: &EntryExpr, bound: &mut Vec<String>, free: &mut BTreeSet<String>) {
        match entry {
            EntryExpr::StructField(field) => walk(&field.value, bound, free),
            EntryExpr::MapEntry(e) => {
                walk(&e.key, bound, free);
                walk(&e.value, bound, free);
            }
        }
    }

    let mut bound: Vec<String> = Vec::new();
    let mut free: BTreeSet<String> = BTreeSet::new();
    walk(&parsed, &mut bound, &mut free);

    let unknown: Vec<String> = free
        .into_iter()
        .filter(|name| !PREDICATE_VARIABLES.contains(&name.as_str()))
        .collect();

    if unknown.is_empty() {
        return Ok(());
    }

    Err(format!(
        "predicate references unknown variable(s): {}. Available variables are: {}. \
         (Did you mean a field of `payload`, e.g. `payload.{}`?)",
        unknown.join(", "),
        PREDICATE_VARIABLES.join(", "),
        unknown[0],
    ))
}

/// Data access layer for reactor subscriptions and firings.
#[derive(Clone)]
pub struct ReactorSubscriptionsDAL<'a> {
    dal: &'a DAL,
}

impl<'a> ReactorSubscriptionsDAL<'a> {
    /// Creates a `ReactorSubscriptionsDAL` that uses the given `DAL`.
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    // ─────────────────────────────────────────────────────────────────
    // Firings
    // ─────────────────────────────────────────────────────────────────

    /// Insert a firing row. The reactor runtime calls this through its state
    /// store each time a reactor fires. The server also calls it for each
    /// firing that an agent reports over the delivery WebSocket. Each caller
    /// logs a failure and continues.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the insert fails.
    pub async fn insert_firing(
        &self,
        reactor: &str,
        tenant: &str,
        payload: Option<Vec<u8>>,
        fired_at: UniversalTimestamp,
    ) -> Result<Uuid, ValidationError> {
        let id = UniversalUuid::new_v4();
        let now = UniversalTimestamp::now();
        let reactor = reactor.to_string();
        let tenant = tenant.to_string();
        let id_for_move = id;
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(reactor_firings::table)
                .values((
                    reactor_firings::id.eq(id_for_move),
                    reactor_firings::reactor_name.eq(reactor),
                    reactor_firings::tenant_id.eq(tenant),
                    reactor_firings::payload.eq(payload.map(UniversalBinary::new)),
                    reactor_firings::fired_at.eq(fired_at),
                    reactor_firings::created_at.eq(now),
                ))
                .execute(conn)
        })?;
        Ok(id.0)
    }

    /// Poll firings for a subscription. Returns rows strictly newer than
    /// `after`, in `fired_at` order, up to `limit` rows. The caller advances
    /// the watermark as it dispatches each row.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn poll_unconsumed(
        &self,
        tenant: &str,
        reactor: &str,
        after: Option<UniversalTimestamp>,
        limit: i64,
    ) -> Result<Vec<ReactorFiring>, ValidationError> {
        let tenant = tenant.to_string();
        let reactor = reactor.to_string();
        let rows: Vec<ReactorFiring> = crate::interact_on_backend!(self.dal, |conn| {
            let mut q = reactor_firings::table
                .filter(reactor_firings::tenant_id.eq(tenant))
                .filter(reactor_firings::reactor_name.eq(reactor))
                .into_boxed();
            if let Some(after) = after {
                q = q.filter(reactor_firings::fired_at.gt(after));
            }
            q.order(reactor_firings::fired_at.asc())
                .limit(limit)
                .load::<ReactorFiring>(conn)
        })?;
        Ok(rows)
    }

    /// TTL prune. Deletes firings whose `fired_at` is older than the cutoff.
    /// Returns the count of deleted rows.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the delete fails.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn prune_firings_older_than(
        &self,
        cutoff: UniversalTimestamp,
    ) -> Result<usize, ValidationError> {
        let n = crate::interact_on_backend!(self.dal, |conn| {
            diesel::delete(reactor_firings::table.filter(reactor_firings::fired_at.lt(cutoff)))
                .execute(conn)
        })?;
        Ok(n)
    }

    // ─────────────────────────────────────────────────────────────────
    // Subscriptions
    // ─────────────────────────────────────────────────────────────────

    /// Create a subscription. Idempotent: a second call with the same
    /// `(reactor, workflow, tenant)` updates the row. The `predicate` of the
    /// second call replaces the stored one, also when it is `None`. The row
    /// then has the source `SOURCE_API`, so an unload does not remove it.
    ///
    /// `predicate` is an optional CEL expression (CLOACINA-T-0602). When it is
    /// `Some(_)`, this call compiles and lints the expression before it
    /// writes the row. It returns each error as a `ValidationError`, so a bad
    /// expression never gets into the DB. The scheduler compiles the
    /// expression again at dispatch time and caches it.
    ///
    /// # Errors
    ///
    /// Returns `ValidationError::InvalidPredicate` when `predicate` does not compile or names an unknown variable.
    /// Also returns an error when it cannot get a database connection, or when the upsert fails.
    pub async fn subscribe(
        &self,
        reactor: &str,
        workflow: &str,
        tenant: &str,
        predicate: Option<&str>,
    ) -> Result<Uuid, ValidationError> {
        if let Some(expr) = predicate {
            // Compile-time validation: reject malformed expressions before
            // they reach the DB. Cheap (single parse), centralizes the
            // error message at the API boundary.
            compile_predicate(expr).map_err(ValidationError::InvalidPredicate)?;
            // CLOACINA-T-0922 — and reject well-formed expressions that
            // reference variables nobody binds. Those compile fine and then
            // silently never fire (fail-closed), which is exactly the class
            // of bug the `tenant` stub incident (CLOACINA-T-0915) produced.
            lint_predicate_variables(expr).map_err(ValidationError::InvalidPredicate)?;
        }
        let predicate = predicate.map(str::to_string);
        crate::dispatch_backend!(
            self.dal.backend(),
            self.subscribe_postgres(reactor, workflow, tenant, predicate.clone())
                .await,
            self.subscribe_sqlite(reactor, workflow, tenant, predicate)
                .await
        )
    }

    #[cfg(feature = "postgres")]
    async fn subscribe_postgres(
        &self,
        reactor: &str,
        workflow: &str,
        tenant: &str,
        predicate: Option<String>,
    ) -> Result<Uuid, ValidationError> {
        let conn = self
            .dal
            .database
            .get_postgres_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let id = UniversalUuid::new_v4();
        let now = UniversalTimestamp::now();
        let reactor = reactor.to_string();
        let workflow = workflow.to_string();
        let tenant = tenant.to_string();
        let predicate_for_update = predicate.clone();
        let row: ReactorSubscription = conn
            .interact(move |conn| {
                diesel::insert_into(reactor_trigger_subscriptions::table)
                    .values((
                        reactor_trigger_subscriptions::id.eq(id),
                        reactor_trigger_subscriptions::reactor_name.eq(&reactor),
                        reactor_trigger_subscriptions::workflow_name.eq(&workflow),
                        reactor_trigger_subscriptions::tenant_id.eq(&tenant),
                        reactor_trigger_subscriptions::enabled.eq(UniversalBool::from(true)),
                        reactor_trigger_subscriptions::created_at.eq(now),
                        reactor_trigger_subscriptions::updated_at.eq(now),
                        reactor_trigger_subscriptions::predicate_expression.eq(&predicate),
                        reactor_trigger_subscriptions::source.eq(SOURCE_API),
                    ))
                    .on_conflict((
                        reactor_trigger_subscriptions::reactor_name,
                        reactor_trigger_subscriptions::workflow_name,
                        reactor_trigger_subscriptions::tenant_id,
                    ))
                    .do_update()
                    .set((
                        reactor_trigger_subscriptions::updated_at.eq(now),
                        reactor_trigger_subscriptions::predicate_expression
                            .eq(&predicate_for_update),
                        // CLOACINA-T-1224: the API takes the row over; an
                        // unload of the package no longer removes it.
                        reactor_trigger_subscriptions::source.eq(SOURCE_API),
                    ))
                    .get_result::<ReactorSubscription>(conn)
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(row.id.0)
    }

    #[cfg(feature = "sqlite")]
    async fn subscribe_sqlite(
        &self,
        reactor: &str,
        workflow: &str,
        tenant: &str,
        predicate: Option<String>,
    ) -> Result<Uuid, ValidationError> {
        let conn = self
            .dal
            .database
            .get_sqlite_connection()
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))?;
        let new_id = UniversalUuid::new_v4();
        let now = UniversalTimestamp::now();
        let reactor = reactor.to_string();
        let workflow = workflow.to_string();
        let tenant = tenant.to_string();
        let row: ReactorSubscription = conn
            .interact(move |conn| {
                // SQLite: try insert; on conflict, update predicate +
                // updated_at and re-read.
                let insert_result = diesel::insert_into(reactor_trigger_subscriptions::table)
                    .values((
                        reactor_trigger_subscriptions::id.eq(new_id),
                        reactor_trigger_subscriptions::reactor_name.eq(&reactor),
                        reactor_trigger_subscriptions::workflow_name.eq(&workflow),
                        reactor_trigger_subscriptions::tenant_id.eq(&tenant),
                        reactor_trigger_subscriptions::enabled.eq(UniversalBool::from(true)),
                        reactor_trigger_subscriptions::created_at.eq(now),
                        reactor_trigger_subscriptions::updated_at.eq(now),
                        reactor_trigger_subscriptions::predicate_expression.eq(&predicate),
                        reactor_trigger_subscriptions::source.eq(SOURCE_API),
                    ))
                    .execute(conn);
                match insert_result {
                    Ok(_) => reactor_trigger_subscriptions::table
                        .filter(reactor_trigger_subscriptions::id.eq(new_id))
                        .first::<ReactorSubscription>(conn),
                    Err(diesel::result::Error::DatabaseError(
                        diesel::result::DatabaseErrorKind::UniqueViolation,
                        _,
                    )) => {
                        // Existing row — overwrite predicate so the
                        // upsert semantics match postgres.
                        diesel::update(
                            reactor_trigger_subscriptions::table
                                .filter(reactor_trigger_subscriptions::reactor_name.eq(&reactor))
                                .filter(reactor_trigger_subscriptions::workflow_name.eq(&workflow))
                                .filter(reactor_trigger_subscriptions::tenant_id.eq(&tenant)),
                        )
                        .set((
                            reactor_trigger_subscriptions::updated_at.eq(now),
                            reactor_trigger_subscriptions::predicate_expression.eq(&predicate),
                            reactor_trigger_subscriptions::source.eq(SOURCE_API),
                        ))
                        .execute(conn)?;
                        reactor_trigger_subscriptions::table
                            .filter(reactor_trigger_subscriptions::reactor_name.eq(&reactor))
                            .filter(reactor_trigger_subscriptions::workflow_name.eq(&workflow))
                            .filter(reactor_trigger_subscriptions::tenant_id.eq(&tenant))
                            .first::<ReactorSubscription>(conn)
                    }
                    Err(e) => Err(e),
                }
            })
            .await
            .map_err(|e| ValidationError::ConnectionPool(e.to_string()))??;
        Ok(row.id.0)
    }

    /// Advance the watermark for a subscription. The dispatcher loop calls
    /// this after it dispatches each row (at-least-once on a crash).
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn advance_watermark(
        &self,
        subscription_id: Uuid,
        new_last_seen: UniversalTimestamp,
    ) -> Result<(), ValidationError> {
        let sid = UniversalUuid(subscription_id);
        let now = UniversalTimestamp::now();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                reactor_trigger_subscriptions::table
                    .filter(reactor_trigger_subscriptions::id.eq(sid)),
            )
            .set((
                reactor_trigger_subscriptions::last_seen_fired_at.eq(Some(new_last_seen)),
                reactor_trigger_subscriptions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;
        Ok(())
    }

    /// CLOACINA-T-0922: record a predicate evaluation error on a subscription.
    /// Returns the new consecutive-error count for `firing_id`.
    ///
    /// The count is per (subscription, firing). If `firing_id` is not the
    /// firing of the stored count, the count restarts at 1. On an error the
    /// watermark does not move. So the same firing stays at the head of the
    /// line until it evaluates cleanly or goes to the dead letters. Thus the
    /// count of consecutive errors is exactly the count of attempts on it.
    ///
    /// The read and the write use one pooled connection. The reactor poller
    /// is the only writer of these columns, and it does one subscription at a
    /// time, so no lock is necessary. With a second poller, a lost update can
    /// make the bound approximate, but never unsafe.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no subscription has this id.
    /// Also returns an error when the update fails.
    pub async fn record_predicate_error(
        &self,
        subscription_id: Uuid,
        firing_id: UniversalUuid,
        error: &str,
    ) -> Result<i32, ValidationError> {
        let sid = UniversalUuid(subscription_id);
        let now = UniversalTimestamp::now();
        let error = truncate_predicate_text(error);
        let count = crate::interact_on_backend!(self.dal, |conn| {
            let (prev_count, prev_firing): (i32, Option<UniversalUuid>) =
                reactor_trigger_subscriptions::table
                    .filter(reactor_trigger_subscriptions::id.eq(sid))
                    .select((
                        reactor_trigger_subscriptions::predicate_error_count,
                        reactor_trigger_subscriptions::predicate_error_firing_id,
                    ))
                    .first(conn)?;
            let next = if prev_firing == Some(firing_id) {
                prev_count.saturating_add(1)
            } else {
                1
            };
            diesel::update(
                reactor_trigger_subscriptions::table
                    .filter(reactor_trigger_subscriptions::id.eq(sid)),
            )
            .set((
                reactor_trigger_subscriptions::predicate_error_count.eq(next),
                reactor_trigger_subscriptions::predicate_error_firing_id.eq(Some(firing_id)),
                reactor_trigger_subscriptions::last_predicate_error.eq(Some(error)),
                reactor_trigger_subscriptions::last_predicate_error_at.eq(Some(now)),
                reactor_trigger_subscriptions::updated_at.eq(now),
            ))
            .execute(conn)?;
            Ok::<i32, diesel::result::Error>(next)
        })?;
        Ok(count)
    }

    /// CLOACINA-T-0922: mark a subscription degraded, because a firing goes to
    /// the dead letters. Its predicate gave more errors than the bound allows.
    /// So the caller then forces the watermark past it. The error text and
    /// `predicate_error_firing_id` stay on the row as the durable record of
    /// the drop.
    ///
    /// Resets the consecutive-error counter so the NEXT firing starts with
    /// a full retry budget.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn mark_predicate_degraded(
        &self,
        subscription_id: Uuid,
        firing_id: UniversalUuid,
        error: &str,
    ) -> Result<(), ValidationError> {
        let sid = UniversalUuid(subscription_id);
        let now = UniversalTimestamp::now();
        let error = truncate_predicate_text(error);
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                reactor_trigger_subscriptions::table
                    .filter(reactor_trigger_subscriptions::id.eq(sid)),
            )
            .set((
                reactor_trigger_subscriptions::predicate_degraded.eq(UniversalBool::from(true)),
                reactor_trigger_subscriptions::predicate_error_count.eq(0),
                reactor_trigger_subscriptions::predicate_error_firing_id.eq(Some(firing_id)),
                reactor_trigger_subscriptions::last_predicate_error.eq(Some(error)),
                reactor_trigger_subscriptions::last_predicate_error_at.eq(Some(now)),
                reactor_trigger_subscriptions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;
        Ok(())
    }

    /// CLOACINA-T-0922: a predicate evaluated cleanly, so clear the retry
    /// counter and the degraded flag.
    ///
    /// This does NOT clear `last_predicate_error` and
    /// `last_predicate_error_at`, on purpose. Recovery must keep the evidence
    /// of dropped firings. `predicate_degraded` tells "degraded now". The
    /// `last_predicate_error*` pair tells "what went wrong last".
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the update fails.
    pub async fn clear_predicate_error(
        &self,
        subscription_id: Uuid,
    ) -> Result<(), ValidationError> {
        let sid = UniversalUuid(subscription_id);
        let now = UniversalTimestamp::now();
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(
                reactor_trigger_subscriptions::table
                    .filter(reactor_trigger_subscriptions::id.eq(sid)),
            )
            .set((
                reactor_trigger_subscriptions::predicate_error_count.eq(0),
                reactor_trigger_subscriptions::predicate_error_firing_id.eq(None::<UniversalUuid>),
                reactor_trigger_subscriptions::predicate_degraded.eq(UniversalBool::from(false)),
                reactor_trigger_subscriptions::updated_at.eq(now),
            ))
            .execute(conn)
        })?;
        Ok(())
    }

    /// Remove a subscription. Returns true if it deleted a row.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the delete fails.
    pub async fn unsubscribe(
        &self,
        reactor: &str,
        workflow: &str,
        tenant: &str,
    ) -> Result<bool, ValidationError> {
        let reactor = reactor.to_string();
        let workflow = workflow.to_string();
        let tenant = tenant.to_string();
        let n = crate::interact_on_backend!(self.dal, |conn| {
            diesel::delete(
                reactor_trigger_subscriptions::table
                    .filter(reactor_trigger_subscriptions::reactor_name.eq(reactor))
                    .filter(reactor_trigger_subscriptions::workflow_name.eq(workflow))
                    .filter(reactor_trigger_subscriptions::tenant_id.eq(tenant)),
            )
            .execute(conn)
        })?;
        Ok(n > 0)
    }

    /// CLOACINA-T-1224: make the package rows of `workflow` in `tenant` the
    /// set `declared`, in one transaction. The reconciler calls this at each
    /// load of a package whose workflow declares reactor subscriptions. For a
    /// workflow that declares none, it calls this with an empty set.
    ///
    /// First, this checks each condition, as `subscribe` checks it. If one
    /// check fails, nothing changes. Then:
    ///
    /// - It removes each package row of the workflow whose reactor is not in
    ///   `declared`.
    /// - A declared reactor with a package row gets the declared condition and
    ///   `enabled = true`. It keeps its watermark, so a new version of the package
    ///   does not start the workflow again for old firings.
    /// - A declared reactor with no row gets a new package row. Its watermark
    ///   is now, so firings from before the load do not start the workflow.
    /// - A row made through `subscribe` for the same reactor and workflow
    ///   stays as it is.
    ///
    /// Returns the count of package rows that the set holds after the call.
    ///
    /// # Errors
    ///
    /// Returns `ValidationError::InvalidPredicate` when a declared condition does not compile or names an unknown variable.
    /// Also returns an error when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn replace_package_subscriptions(
        &self,
        workflow: &str,
        tenant: &str,
        declared: &[cloacina_workflow_plugin::ReactorSubscriptionDecl],
    ) -> Result<usize, ValidationError> {
        for decl in declared {
            if let Some(expr) = decl.when.as_deref() {
                let checked = compile_predicate(expr)
                    .map(|_| ())
                    .and_then(|()| lint_predicate_variables(expr));
                if let Err(e) = checked {
                    return Err(ValidationError::InvalidPredicate(format!(
                        "workflow '{}', reactor '{}': {}",
                        workflow, decl.reactor, e
                    )));
                }
            }
        }
        let workflow = workflow.to_string();
        let tenant = tenant.to_string();
        let declared = declared.to_vec();
        let now = UniversalTimestamp::now();
        let declared_names: Vec<String> = declared.iter().map(|d| d.reactor.clone()).collect();
        let written = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<usize, diesel::result::Error, _>(|conn| {
                // A write first: on SQLite the transaction then takes the
                // write lock at its start (with the busy wait), not on an
                // upgrade from a read, which fails at once when another
                // connection writes.
                diesel::delete(
                    reactor_trigger_subscriptions::table
                        .filter(reactor_trigger_subscriptions::workflow_name.eq(&workflow))
                        .filter(reactor_trigger_subscriptions::tenant_id.eq(&tenant))
                        .filter(reactor_trigger_subscriptions::source.eq(SOURCE_PACKAGE))
                        .filter(
                            reactor_trigger_subscriptions::reactor_name.ne_all(&declared_names),
                        ),
                )
                .execute(conn)?;
                let existing: Vec<(String, String)> = reactor_trigger_subscriptions::table
                    .filter(reactor_trigger_subscriptions::workflow_name.eq(&workflow))
                    .filter(reactor_trigger_subscriptions::tenant_id.eq(&tenant))
                    .select((
                        reactor_trigger_subscriptions::reactor_name,
                        reactor_trigger_subscriptions::source,
                    ))
                    .load(conn)?;
                let mut held = 0usize;
                for decl in &declared {
                    match existing.iter().find(|(r, _)| r == &decl.reactor) {
                        Some((_, source)) if source == SOURCE_PACKAGE => {
                            diesel::update(
                                reactor_trigger_subscriptions::table
                                    .filter(
                                        reactor_trigger_subscriptions::reactor_name
                                            .eq(&decl.reactor),
                                    )
                                    .filter(
                                        reactor_trigger_subscriptions::workflow_name.eq(&workflow),
                                    )
                                    .filter(reactor_trigger_subscriptions::tenant_id.eq(&tenant)),
                            )
                            .set((
                                reactor_trigger_subscriptions::predicate_expression.eq(&decl.when),
                                reactor_trigger_subscriptions::enabled
                                    .eq(UniversalBool::from(true)),
                                reactor_trigger_subscriptions::updated_at.eq(now),
                            ))
                            .execute(conn)?;
                            held += 1;
                        }
                        // A row made through `subscribe`: the operator's.
                        Some(_) => {}
                        None => {
                            diesel::insert_into(reactor_trigger_subscriptions::table)
                                .values((
                                    reactor_trigger_subscriptions::id.eq(UniversalUuid::new_v4()),
                                    reactor_trigger_subscriptions::reactor_name.eq(&decl.reactor),
                                    reactor_trigger_subscriptions::workflow_name.eq(&workflow),
                                    reactor_trigger_subscriptions::tenant_id.eq(&tenant),
                                    reactor_trigger_subscriptions::enabled
                                        .eq(UniversalBool::from(true)),
                                    reactor_trigger_subscriptions::last_seen_fired_at.eq(Some(now)),
                                    reactor_trigger_subscriptions::created_at.eq(now),
                                    reactor_trigger_subscriptions::updated_at.eq(now),
                                    reactor_trigger_subscriptions::predicate_expression
                                        .eq(&decl.when),
                                    reactor_trigger_subscriptions::source.eq(SOURCE_PACKAGE),
                                ))
                                .execute(conn)?;
                            held += 1;
                        }
                    }
                }
                Ok(held)
            })
        })?;
        Ok(written)
    }

    /// CLOACINA-T-1224: remove the package rows of `workflow` in `tenant`.
    /// Rows made through `subscribe` stay. Returns the count of removed rows.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the delete fails.
    pub async fn remove_package_subscriptions(
        &self,
        workflow: &str,
        tenant: &str,
    ) -> Result<usize, ValidationError> {
        let workflow = workflow.to_string();
        let tenant = tenant.to_string();
        let n = crate::interact_on_backend!(self.dal, |conn| {
            diesel::delete(
                reactor_trigger_subscriptions::table
                    .filter(reactor_trigger_subscriptions::workflow_name.eq(workflow))
                    .filter(reactor_trigger_subscriptions::tenant_id.eq(tenant))
                    .filter(reactor_trigger_subscriptions::source.eq(SOURCE_PACKAGE)),
            )
            .execute(conn)
        })?;
        Ok(n)
    }

    /// List all enabled subscriptions across each tenant. The reactor poll
    /// tick of the unified scheduler uses it (COLLIERY-I-0099 / CLOACINA-T-0599).
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn list_all_enabled(&self) -> Result<Vec<ReactorSubscription>, ValidationError> {
        let rows = crate::interact_on_backend!(self.dal, |conn| {
            reactor_trigger_subscriptions::table
                .filter(reactor_trigger_subscriptions::enabled.eq(UniversalBool::from(true)))
                .load::<ReactorSubscription>(conn)
        })?;
        Ok(rows)
    }

    /// List enabled subscriptions for a tenant.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    pub async fn list_subscriptions(
        &self,
        tenant: &str,
    ) -> Result<Vec<ReactorSubscription>, ValidationError> {
        let tenant = tenant.to_string();
        let rows = crate::interact_on_backend!(self.dal, |conn| {
            reactor_trigger_subscriptions::table
                .filter(reactor_trigger_subscriptions::tenant_id.eq(tenant))
                .filter(reactor_trigger_subscriptions::enabled.eq(UniversalBool::from(true)))
                .load::<ReactorSubscription>(conn)
        })?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ─────────────────────────────────────────────────────────────────
    // CLOACINA-T-0922 — subscribe-time unbound-variable lint.
    //
    // The bar is asymmetric on purpose: a FALSE REJECTION breaks a valid
    // production predicate, while a missed lint only restores today's
    // behaviour. Every "accepts" case below is therefore a regression pin.
    // ─────────────────────────────────────────────────────────────────

    #[test]
    fn lint_accepts_the_bound_variables() {
        lint_predicate_variables("payload.x > 1 && tenant == 'acme'").expect("payload + tenant");
        lint_predicate_variables("reactor == 'pricing'").expect("reactor");
        lint_predicate_variables("payload.price > 100 && payload.region == 'us-east'")
            .expect("nested payload selects");
        lint_predicate_variables("tenant == 'acme' || tenant == 'public'").expect("tenant only");
    }

    #[test]
    fn lint_rejects_a_typod_identifier() {
        let err = lint_predicate_variables("payload.x > 1 && tennant == 'acme'")
            .expect_err("typo'd `tennant` must be rejected");
        assert!(
            err.contains("tennant"),
            "error should name the offending variable, got: {}",
            err
        );
        assert!(
            err.contains("payload") && err.contains("reactor") && err.contains("tenant"),
            "error should list the allowed variables, got: {}",
            err
        );
    }

    #[test]
    fn lint_rejects_a_bare_unknown_identifier() {
        assert!(lint_predicate_variables("foo").is_err());
        assert!(lint_predicate_variables("payload.a == bar").is_err());
    }

    /// This is why the lint walks the AST and does not use
    /// `Program::references()`. Comprehension macros bind their iteration
    /// variable as a bare `Ident` in the loop body, and `references()`
    /// reports it as free. The lint MUST accept these.
    #[test]
    fn lint_accepts_comprehension_iteration_variables() {
        lint_predicate_variables("payload.items.exists(i, i.price > 100)").expect("exists");
        lint_predicate_variables("payload.items.all(x, x > 0)").expect("all");
        lint_predicate_variables("payload.items.filter(v, v != 0).size() > 0").expect("filter");
        lint_predicate_variables("payload.items.map(m, m.id).size() > 1").expect("map");
        lint_predicate_variables("payload.a.exists(i, payload.b.exists(j, i == j))")
            .expect("nested comprehensions");
    }

    /// A comprehension binds its iteration variable only INSIDE itself. After
    /// the scope closes, the same name is free again.
    #[test]
    fn lint_rejects_iteration_variable_used_outside_its_scope() {
        assert!(
            lint_predicate_variables("payload.items.exists(i, i > 0) && i > 1").is_err(),
            "`i` outside the comprehension body is a free variable"
        );
    }

    #[test]
    fn lint_accepts_builtin_functions_and_literals() {
        lint_predicate_variables("size(payload.items) > 0").expect("size()");
        lint_predicate_variables("has(payload.price)").expect("has()");
        lint_predicate_variables("payload.name.startsWith('acme')").expect("receiver call");
        lint_predicate_variables("1 > 0").expect("no variables at all");
        lint_predicate_variables("payload.tags == ['a', 'b']").expect("list literal");
        lint_predicate_variables("{'k': payload.v}['k'] == 1").expect("map literal");
    }

    /// The CEL parser panics (it does not return an error) on some malformed
    /// input: `"payload.x >"` hits an `unreachable!()` inside `antlr4rust`.
    /// Both entry points must turn that into an ordinary error. They must not
    /// unwind into the subscriber or poller task.
    #[test]
    fn malformed_predicates_error_instead_of_panicking() {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {})); // keep the test output clean

        let compile = std::panic::catch_unwind(|| compile_predicate("payload.x >"));
        let lint = std::panic::catch_unwind(|| lint_predicate_variables("payload.x >"));

        std::panic::set_hook(previous);

        let compile = compile.expect("compile_predicate must not unwind");
        assert!(compile.is_err(), "malformed predicate must be an error");
        let lint = lint.expect("lint_predicate_variables must not unwind");
        assert!(lint.is_err(), "malformed predicate must be an error");
    }

    #[test]
    fn compile_predicate_accepts_valid_expressions() {
        assert!(compile_predicate("payload.x > 1 && tenant == 'acme'").is_ok());
        assert!(compile_predicate("this is not cel ((").is_err());
    }

    #[test]
    fn lint_allowed_set_matches_the_documented_variables() {
        assert_eq!(PREDICATE_VARIABLES, ["payload", "reactor", "tenant"]);
    }

    /// CLOACINA-T-1224: the replace of the package rows of a workflow. There
    /// is one set per load, and a kept row keeps its watermark. The replace
    /// never touches a row made through the API. A bad condition writes
    /// nothing.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn replace_package_subscriptions_keeps_the_watermark_and_the_api_rows() {
        use cloacina_workflow_plugin::ReactorSubscriptionDecl;
        let url = format!(
            "file:t1224_replace_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        );
        let db = crate::database::Database::new(&url, "", 5);
        db.run_migrations().await.expect("migrations");
        let dal = DAL::new(db);
        let subs = dal.reactor_subscriptions();
        let decl = |reactor: &str, when: Option<&str>| ReactorSubscriptionDecl {
            reactor: reactor.to_string(),
            when: when.map(str::to_string),
        };
        let rows = || async {
            let mut rows: Vec<(String, Option<String>, String)> = dal
                .reactor_subscriptions()
                .list_subscriptions("acme")
                .await
                .unwrap()
                .into_iter()
                .filter(|r| r.workflow_name == "wf")
                .map(|r| (r.reactor_name, r.predicate_expression, r.source))
                .collect();
            rows.sort();
            rows
        };

        // The operator subscribed the workflow to `orders` by the API.
        subs.subscribe("orders", "wf", "acme", Some("payload.n > 1"))
            .await
            .unwrap();

        // Version 1 declares `pricing` and `orders`.
        let held = subs
            .replace_package_subscriptions(
                "wf",
                "acme",
                &[
                    decl("pricing", Some("payload.price > 100")),
                    decl("orders", None),
                ],
            )
            .await
            .unwrap();
        assert_eq!(held, 1, "the API row of `orders` is not taken over");
        assert_eq!(
            rows().await,
            vec![
                (
                    "orders".to_string(),
                    Some("payload.n > 1".to_string()),
                    SOURCE_API.to_string()
                ),
                (
                    "pricing".to_string(),
                    Some("payload.price > 100".to_string()),
                    SOURCE_PACKAGE.to_string()
                ),
            ]
        );
        let pricing = subs
            .list_subscriptions("acme")
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.reactor_name == "pricing")
            .unwrap();
        assert!(
            pricing.last_seen_fired_at.is_some(),
            "a new package row starts at the load, not at old firings"
        );
        let mark = UniversalTimestamp::now();
        let mark_at = mark.0;
        subs.advance_watermark(pricing.id.0, mark).await.unwrap();

        // Version 2 changes the condition: same row, same watermark.
        subs.replace_package_subscriptions(
            "wf",
            "acme",
            &[decl("pricing", Some("payload.price > 200"))],
        )
        .await
        .unwrap();
        let after = subs
            .list_subscriptions("acme")
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.id == pricing.id)
            .unwrap();
        assert_eq!(
            after.predicate_expression.as_deref(),
            Some("payload.price > 200")
        );
        assert_eq!(after.last_seen_fired_at.map(|t| t.0), Some(mark_at));

        // A bad condition writes nothing.
        let err = subs
            .replace_package_subscriptions("wf", "acme", &[decl("audit", Some("tennant == 'x'"))])
            .await
            .expect_err("unknown variable");
        assert!(err.to_string().contains("tennant"), "{err}");
        assert_eq!(rows().await.len(), 2);

        // Version 3 declares none; the unload removes package rows only.
        subs.replace_package_subscriptions("wf", "acme", &[])
            .await
            .unwrap();
        assert_eq!(
            rows().await,
            vec![(
                "orders".to_string(),
                Some("payload.n > 1".to_string()),
                SOURCE_API.to_string()
            )]
        );
        subs.replace_package_subscriptions("wf", "acme", &[decl("pricing", None)])
            .await
            .unwrap();
        assert_eq!(
            subs.remove_package_subscriptions("wf", "acme")
                .await
                .unwrap(),
            1
        );
        assert_eq!(rows().await.len(), 1, "the API row stays");
    }

    #[test]
    fn truncate_predicate_text_is_char_safe_and_marks_truncation() {
        let short = "payload.x > 1";
        assert_eq!(truncate_predicate_text(short), short);

        let long = "é".repeat(PREDICATE_TEXT_TRUNCATE_LEN + 50);
        let out = truncate_predicate_text(&long);
        assert!(out.ends_with("…[truncated]"));
        assert_eq!(
            out.chars().count(),
            PREDICATE_TEXT_TRUNCATE_LEN + "…[truncated]".chars().count()
        );
    }
}
