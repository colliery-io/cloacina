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

//! The reactor subscription check of the scheduler loop
//! (COLLIERY-I-0099 / CLOACINA-T-0599).
//!
//! Each `reactor_poll_interval`, the loop drains the new firings of each
//! enabled reactor subscription and hands off one run for each firing. Each
//! `reactor_firings_prune_interval`, it deletes the old firings.

use super::fan_out::StartFailure;
use super::{CachedPredicate, Scheduler};
use crate::context::Context;
use crate::dal::unified::reactor_subscriptions::{
    ReactorFiring, ReactorSubscription, compile_predicate, truncate_predicate_text,
};
use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use crate::execution_planner::RunPriority;
use crate::executor::WorkflowExecutionError;
use chrono::Utc;
use std::sync::Arc;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// CLOACINA-T-0922: how many consecutive CEL evaluation errors on the SAME
/// reactor firing the scheduler tolerates. After that, it dead-letters the
/// firing and force-advances the watermark past it.
///
/// The bound exists because a watermark held forever would wedge the
/// subscription. A firing whose payload shape truly breaks the predicate
/// never becomes evaluable. And every later firing would wait in a queue
/// behind it. Five poll ticks ride out a transient fault (a payload key that
/// is briefly absent, a blip in payload decode). They still let the
/// subscription resume promptly after a structural fault.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const MAX_CONSECUTIVE_PREDICATE_ERRORS: i32 = 5;

impl Scheduler {
    /// Polls the `reactor_trigger_subscriptions` table and dispatches one
    /// workflow execution per unconsumed `reactor_firings` row.
    ///
    /// The watermark advances after dispatch: at-least-once on a crash.
    /// Workflow idempotency is the concern of the user (same as for
    /// cron-triggered workflows).
    ///
    /// Runs one pass over the enabled reactor subscriptions: it drains new
    /// firings and dispatches workflows. It is public, so integration tests can
    /// drive the loop deterministically, with no wait for the background tick.
    /// Operators can also start an immediate poll in ad-hoc scripts.
    ///
    /// # Errors
    /// The current code returns no error. It logs a failed list of the subscriptions, and each
    /// failed subscription.
    pub async fn poll_reactor_subscriptions_once(&self) -> Result<(), WorkflowExecutionError> {
        self.check_and_process_reactor_subscriptions().await
    }

    // Cognitive complexity 26 (limit 25), 5 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn check_and_process_reactor_subscriptions(
        &self,
    ) -> Result<(), WorkflowExecutionError> {
        let subs = match self.dal.reactor_subscriptions().list_all_enabled().await {
            Ok(rows) => rows,
            Err(e) => {
                warn!("Failed to list reactor subscriptions: {}", e);
                return Ok(());
            }
        };

        if subs.is_empty() {
            return Ok(());
        }

        // The firings of a paused workflow wait: the watermark does not move
        // (CLOACINA-T-1698).
        let paused = match self.dal.workflow_packages().paused_workflow_names().await {
            Ok(names) => names,
            Err(e) => {
                warn!("Failed to read the paused workflows: {}", e);
                return Ok(());
            }
        };

        debug!(
            "Polling {} reactor subscription(s) for new firings",
            subs.len()
        );

        for sub in subs {
            if paused.contains(&sub.workflow_name) {
                continue;
            }
            if let Err(e) = self.process_reactor_subscription(&sub).await {
                error!(
                    subscription = %sub.id.0,
                    reactor = %sub.reactor_name,
                    workflow = %sub.workflow_name,
                    "Failed to process reactor subscription: {}",
                    e
                );
            }
        }

        Ok(())
    }

    /// Drains the new firings of one subscription, oldest first. Each firing
    /// that its predicate lets through gets one workflow execution.
    ///
    /// The steps for each firing are:
    /// 1. [`reactor_firing_context`] makes the context of the execution from
    ///    the payload.
    /// 2. When the subscription has a predicate, [`Self::apply_predicate`]
    ///    decides whether the execution starts.
    /// 3. [`Self::dispatch_firing`] hands off the execution.
    /// 4. [`Self::advance_after_dispatch`] moves the watermark.
    ///
    /// # Invariants
    ///
    /// - The watermark moves past a firing only in three cases: the scheduler
    ///   hands off its execution, its predicate is false, or the scheduler
    ///   dead-letters it. So each firing gets its execution at least once.
    /// - The drain takes the firings in `fired_at` order. A step that holds
    ///   the watermark stops the drain. So a later firing never passes an
    ///   earlier one that the watermark holds.
    /// - A drain clears the stored predicate error of the subscription one
    ///   time at most.
    ///
    /// # Errors
    ///
    /// Returns an error when the read of the firings fails, or when a
    /// handoff fails. Then the watermark stays where it is, and the next pass
    /// reads the failed firing again. When a write of the watermark or of the
    /// predicate error state fails, it logs a warning, stops the drain and
    /// returns `Ok`.
    ///
    /// # Locking
    ///
    /// It holds no lock across an `.await`. [`Self::evaluate_predicate`]
    /// holds the lock of the predicate cache only while it finds or compiles
    /// the program. Each database call is separate; the drain keeps no
    /// transaction open between them.
    async fn process_reactor_subscription(
        &self,
        sub: &ReactorSubscription,
    ) -> Result<(), WorkflowExecutionError> {
        let firings = self
            .dal
            .reactor_subscriptions()
            .poll_unconsumed(
                &sub.tenant_id,
                &sub.reactor_name,
                sub.last_seen_fired_at,
                self.config.reactor_poll_batch_limit,
            )
            .await
            .map_err(|e| WorkflowExecutionError::ExecutionFailed {
                message: format!(
                    "reactor poll_unconsumed failed for subscription {}: {}",
                    sub.id.0, e
                ),
            })?;

        // CLOACINA-T-0602 — borrow the CEL predicate string (if any) so we
        // can evaluate it inside the per-firing loop below.
        let predicate_expr = sub.predicate_expression.as_deref();

        // CLOACINA-T-0922 — the recovery write ("this predicate works again")
        // is issued at most once per drain, guarded by this flag plus the
        // row snapshot we already hold.
        let mut predicate_error_cleared = false;

        for firing in firings {
            let (context, hex_sources) = reactor_firing_context(&sub.reactor_name, &firing);

            if let Some(expr) = predicate_expr {
                let hex = hex_source_hint(expr, &sub.reactor_name, &hex_sources);
                match self
                    .apply_predicate(
                        sub,
                        &firing,
                        expr,
                        &context,
                        hex,
                        &mut predicate_error_cleared,
                    )
                    .await
                {
                    PredicateStep::Dispatch => {}
                    PredicateStep::NextFiring => continue,
                    PredicateStep::StopDrain => return Ok(()),
                }
            }

            self.dispatch_firing(sub, &firing, context).await?;

            if !self.advance_after_dispatch(sub, &firing).await {
                return Ok(());
            }
        }

        Ok(())
    }

    /// Evaluates the predicate of a subscription for one firing, and acts on
    /// the result (CLOACINA-T-0602 / CLOACINA-T-0922).
    ///
    /// The three results are different on purpose (CLOACINA-T-0922: before,
    /// there were two):
    ///
    /// - `Ok(true)`: dispatch.
    /// - `Ok(false)`: the filter did its job. Skip the dispatch AND move the
    ///   watermark. The scheduler saw the firing and rejected it.
    /// - `Err(_)`: the filter fails. The scheduler does not dispatch
    ///   (fail-closed). But it also keeps the firing. It HOLDS the watermark,
    ///   and the next tick polls it again. After
    ///   [`MAX_CONSECUTIVE_PREDICATE_ERRORS`] attempts, the scheduler
    ///   dead-letters the firing on the subscription row and moves the
    ///   watermark. So one poison firing cannot stop the subscription for
    ///   good.
    ///
    /// A clean evaluation clears the stored predicate error, at most once in
    /// a drain (`already_cleared`).
    ///
    /// `hex` tells that the predicate reads a source whose value is a hex
    /// string (CLOACINA-T-1737). It goes with the error of the evaluation. When
    /// the predicate is false, it goes to the log one time.
    async fn apply_predicate(
        &self,
        sub: &ReactorSubscription,
        firing: &ReactorFiring,
        expr: &str,
        context: &Context<serde_json::Value>,
        hex: Option<String>,
        already_cleared: &mut bool,
    ) -> PredicateStep {
        match self.evaluate_predicate(sub.id, expr, &sub.tenant_id, context) {
            Ok(true) => {
                self.clear_predicate_error_if_needed(sub, already_cleared)
                    .await;
                PredicateStep::Dispatch
            }
            Ok(false) => {
                if let Some(hex) = hex
                    && self.first_hex_warning(sub.id)
                {
                    warn!(
                        subscription = %sub.id.0,
                        workflow = %sub.workflow_name,
                        predicate = %truncate_predicate_text(expr),
                        "a reactor predicate is false: {}",
                        hex
                    );
                }
                self.clear_predicate_error_if_needed(sub, already_cleared)
                    .await;
                self.skip_filtered_firing(sub, firing).await
            }
            Err(eval_err) => {
                let eval_err = match hex {
                    Some(hex) => format!("{eval_err}: {hex}"),
                    None => eval_err,
                };
                self.hold_failed_predicate(sub, firing, expr, &eval_err)
                    .await
            }
        }
    }

    /// Moves the watermark past a firing that its predicate filtered out.
    /// When the write fails, the drain stops, and the next tick evaluates
    /// the firing again.
    async fn skip_filtered_firing(
        &self,
        sub: &ReactorSubscription,
        firing: &ReactorFiring,
    ) -> PredicateStep {
        debug!(
            subscription = %sub.id.0,
            firing = %firing.id.0,
            "predicate evaluated false; skipping dispatch + advancing watermark",
        );
        if let Err(e) = self
            .dal
            .reactor_subscriptions()
            .advance_watermark(sub.id.0, firing.fired_at)
            .await
        {
            warn!(
                subscription = %sub.id.0,
                firing = %firing.id.0,
                "watermark advance failed for filtered firing; \
                 it may re-evaluate next tick: {}",
                e
            );
            return PredicateStep::StopDrain;
        }
        PredicateStep::NextFiring
    }

    /// Counts a failed evaluation of the predicate on a firing, and holds the
    /// watermark. When the count reaches
    /// [`MAX_CONSECUTIVE_PREDICATE_ERRORS`], it dead-letters the firing
    /// instead.
    async fn hold_failed_predicate(
        &self,
        sub: &ReactorSubscription,
        firing: &ReactorFiring,
        expr: &str,
        eval_err: &str,
    ) -> PredicateStep {
        metrics::counter!(
            "cloacina_reactor_predicate_errors_total",
            "reactor" => sub.reactor_name.clone(),
        )
        .increment(1);
        warn!(
            subscription = %sub.id.0,
            firing = %firing.id.0,
            reactor = %sub.reactor_name,
            predicate = %truncate_predicate_text(expr),
            "reactor predicate evaluation failed; HOLDING the watermark so \
             the firing is retried (not dropped): {}",
            eval_err
        );

        let attempts = match self
            .dal
            .reactor_subscriptions()
            .record_predicate_error(sub.id.0, firing.id, eval_err)
            .await
        {
            Ok(n) => n,
            Err(db_err) => {
                warn!(
                    subscription = %sub.id.0,
                    firing = %firing.id.0,
                    "failed to persist predicate error state; \
                     watermark held, firing retried next tick: {}",
                    db_err
                );
                // Can't count the attempt — hold anyway. Holding is the safe
                // direction: the firing survives, and a persistently broken
                // DB is its own louder alarm.
                return PredicateStep::StopDrain;
            }
        };

        if attempts < MAX_CONSECUTIVE_PREDICATE_ERRORS {
            // Stop draining this subscription: the watermark stays put and
            // this firing is head-of-line again next tick. Ordering is
            // preserved and other subscriptions still progress.
            return PredicateStep::StopDrain;
        }

        self.dead_letter_firing(sub, firing, expr, attempts, eval_err)
            .await
    }

    /// Dead-letters a firing whose predicate failed
    /// [`MAX_CONSECUTIVE_PREDICATE_ERRORS`] times in a row. It marks the
    /// subscription degraded and moves the watermark, so the subscription
    /// continues. When a write fails, it holds the watermark.
    async fn dead_letter_firing(
        &self,
        sub: &ReactorSubscription,
        firing: &ReactorFiring,
        expr: &str,
        attempts: i32,
        eval_err: &str,
    ) -> PredicateStep {
        error!(
            subscription = %sub.id.0,
            firing = %firing.id.0,
            reactor = %sub.reactor_name,
            workflow = %sub.workflow_name,
            predicate = %truncate_predicate_text(expr),
            attempts,
            "reactor predicate failed {} consecutive times; DEAD-LETTERING \
             this firing and advancing the watermark so the subscription \
             resumes. Subscription marked degraded: {}",
            attempts, eval_err
        );
        metrics::counter!(
            "cloacina_reactor_predicate_dead_letters_total",
            "reactor" => sub.reactor_name.clone(),
        )
        .increment(1);

        if let Err(db_err) = self
            .dal
            .reactor_subscriptions()
            .mark_predicate_degraded(sub.id.0, firing.id, eval_err)
            .await
        {
            warn!(
                subscription = %sub.id.0,
                firing = %firing.id.0,
                "failed to persist degraded marker; \
                 holding the watermark instead of advancing blind: {}",
                db_err
            );
            return PredicateStep::StopDrain;
        }

        if let Err(db_err) = self
            .dal
            .reactor_subscriptions()
            .advance_watermark(sub.id.0, firing.fired_at)
            .await
        {
            warn!(
                subscription = %sub.id.0,
                firing = %firing.id.0,
                "watermark advance failed after dead-lettering: {}",
                db_err
            );
            return PredicateStep::StopDrain;
        }
        PredicateStep::NextFiring
    }

    /// Hands off the execution of one firing. Fire-and-forget: the poller
    /// hands off the workflow and moves on. The standard execution audit
    /// shows a failure of the execution, not this tick.
    ///
    /// # Errors
    ///
    /// Returns the error of a failed handoff. The caller then stops the
    /// drain of the subscription, so the watermark stays put and the next
    /// tick retries the firing. Other subscriptions still progress.
    async fn dispatch_firing(
        &self,
        sub: &ReactorSubscription,
        firing: &ReactorFiring,
        context: Context<serde_json::Value>,
    ) -> Result<(), WorkflowExecutionError> {
        match self
            .executor
            // The default priority starts the same run as `execute_async`.
            .execute_async_as(
                Uuid::new_v4(),
                &sub.workflow_name,
                context,
                RunPriority::default(),
                None,
            )
            .await
        {
            Ok(handle) => {
                debug!(
                    subscription = %sub.id.0,
                    firing = %firing.id.0,
                    execution = %handle.execution_id,
                    "dispatched workflow '{}' for reactor '{}'",
                    sub.workflow_name, sub.reactor_name,
                );
                Ok(())
            }
            Err(e) if StartFailure::of(&e) == StartFailure::Held => {
                info!(
                    subscription = %sub.id.0,
                    firing = %firing.id.0,
                    "the firing waits for workflow '{}': {}",
                    sub.workflow_name, e
                );
                Err(e)
            }
            Err(e) => {
                error!(
                    subscription = %sub.id.0,
                    firing = %firing.id.0,
                    "failed to dispatch workflow '{}' for reactor '{}': {}",
                    sub.workflow_name, sub.reactor_name, e
                );
                Err(e)
            }
        }
    }

    /// Moves the watermark past a firing after the handoff of its execution.
    /// Returns `false` when the write fails. Then the drain stops, and the
    /// next tick can dispatch the firing again.
    async fn advance_after_dispatch(
        &self,
        sub: &ReactorSubscription,
        firing: &ReactorFiring,
    ) -> bool {
        if let Err(e) = self
            .dal
            .reactor_subscriptions()
            .advance_watermark(sub.id.0, firing.fired_at)
            .await
        {
            warn!(
                subscription = %sub.id.0,
                firing = %firing.id.0,
                "watermark advance failed; firing may be re-dispatched: {}",
                e
            );
            return false;
        }
        true
    }

    /// CLOACINA-T-0922: clear the stored predicate-error state after a clean
    /// evaluation, at most once per drain.
    ///
    /// `sub` is the snapshot that the poll read at its start. So it tells
    /// whether there is anything to clear, with no extra read. Best effort: a
    /// failure here only means the retry budget is stale. The next successful
    /// evaluation fixes that.
    async fn clear_predicate_error_if_needed(
        &self,
        sub: &ReactorSubscription,
        already_cleared: &mut bool,
    ) {
        if *already_cleared {
            return;
        }
        if sub.predicate_error_count == 0 && sub.predicate_degraded.is_false() {
            return;
        }
        *already_cleared = true;
        match self
            .dal
            .reactor_subscriptions()
            .clear_predicate_error(sub.id.0)
            .await
        {
            Ok(()) => info!(
                subscription = %sub.id.0,
                reactor = %sub.reactor_name,
                "reactor predicate evaluated cleanly again; cleared error count \
                 and degraded marker (last_predicate_error retained as history)",
            ),
            Err(e) => warn!(
                subscription = %sub.id.0,
                "failed to clear predicate error state after recovery: {}",
                e
            ),
        }
    }

    /// Evaluate a CEL predicate for a subscription firing
    /// (CLOACINA-T-0602).
    ///
    /// Compiles `expr` the first time it sees it for a subscription id, and
    /// caches the `Program` for later firings. The expression text can change
    /// (the subscriber subscribes again with a different `when=`). Then a
    /// comparison with the stored expression string invalidates the cache entry.
    ///
    /// Returns:
    /// - `Ok(true)`: the predicate is true; dispatch goes ahead.
    /// - `Ok(false)`: the predicate is false; skip, and advance the watermark.
    /// - `Err(_)`: a compile error or a runtime evaluation error. The
    ///   caller skips dispatch (fail-closed) but HOLDS the watermark and
    ///   retries, up to [`MAX_CONSECUTIVE_PREDICATE_ERRORS`]
    ///   (CLOACINA-T-0922). "Don't dispatch" never meant "drop the event".
    ///
    /// Variables that the CEL expression can read:
    /// - `payload`: a map keyed by boundary source name. The values are the
    ///   JSON-decoded payloads (or hex strings for non-JSON bytes).
    /// - `reactor`: the reactor name (string).
    /// - `tenant`: the tenant id (string).
    fn evaluate_predicate(
        &self,
        sub_id: UniversalUuid,
        expr: &str,
        tenant: &str,
        context: &Context<serde_json::Value>,
    ) -> Result<bool, String> {
        // Cache lookup. Re-compile only when the stored expression
        // string doesn't match — handles "subscriber upserted with a
        // new `when=`" without an explicit invalidation API.
        let program = {
            let mut cache = self.predicate_cache.lock();
            match cache.get(&sub_id) {
                Some(cached) if cached.expression == expr => cached.program.clone(),
                _ => {
                    // CLOACINA-T-0922 — panic-safe compile: the CEL parser
                    // panics on some malformed input, and this runs inside
                    // the scheduler's poll task.
                    let prog = Arc::new(
                        compile_predicate(expr).map_err(|e| format!("compile error: {}", e))?,
                    );
                    cache.insert(
                        sub_id,
                        CachedPredicate {
                            expression: expr.to_string(),
                            program: prog.clone(),
                            warned_of_hex: false,
                        },
                    );
                    prog
                }
            }
        };
        eval_cel_predicate_program(&program, tenant, context)
    }

    /// Whether this is the first time that the predicate of `sub_id` read a hex
    /// string. A new expression counts again.
    fn first_hex_warning(&self, sub_id: UniversalUuid) -> bool {
        self.predicate_cache
            .lock()
            .get_mut(&sub_id)
            .is_some_and(|cached| !std::mem::replace(&mut cached.warned_of_hex, true))
    }

    /// TTL prune of `reactor_firings` (COLLIERY-I-0099 / CLOACINA-T-0601).
    ///
    /// Best effort: it logs an error as a warning and never propagates it. A
    /// subscription whose `last_seen_fired_at` predates the cutoff skips past
    /// firings that the prune deletes. The tutorial documents this gotcha.
    pub(super) async fn prune_reactor_firings(&self) {
        let cutoff_dt = Utc::now()
            - chrono::Duration::from_std(self.config.reactor_firings_retention)
                .unwrap_or(chrono::Duration::days(7));
        let cutoff = UniversalTimestamp(cutoff_dt);

        match self
            .dal
            .reactor_subscriptions()
            .prune_firings_older_than(cutoff)
            .await
        {
            Ok(0) => {
                debug!("reactor_firings prune: no rows older than {}", cutoff_dt);
            }
            Ok(n) => {
                debug!(
                    "reactor_firings prune: deleted {} row(s) older than {}",
                    n, cutoff_dt
                );
                metrics::counter!("cloacina_reactor_firings_pruned_total").increment(n as u64);
            }
            Err(e) => {
                warn!("reactor_firings prune failed: {}", e);
            }
        }
    }
}

/// What the drain of a subscription does after the predicate step of one
/// firing.
enum PredicateStep {
    /// The predicate is true: hand off the execution of the firing.
    Dispatch,
    /// The scheduler filtered out or dead-lettered the firing, and the
    /// watermark is past it. Go on to the next one.
    NextFiring,
    /// Stop the drain and hold the watermark. The next tick reads this
    /// firing again.
    StopDrain,
}

/// The context of the execution of one reactor firing.
///
/// Each source of the payload becomes a key of the context. Its value is a
/// JSON value, or a hex string for bytes that are not JSON
/// ([`firing_payload::decode`](crate::reactor::firing_payload::decode)). A
/// payload that does not decode gives no source keys. The context also gets `reactor_name`,
/// `reactor_firing_id` and `reactor_fired_at`.
///
/// The second value is the names of the sources that are a hex string.
fn reactor_firing_context(
    reactor_name: &str,
    firing: &ReactorFiring,
) -> (Context<serde_json::Value>, Vec<String>) {
    let mut context = Context::<serde_json::Value>::new();
    let mut hex_sources = Vec::new();

    if let Some(payload) = &firing.payload {
        match crate::reactor::firing_payload::decode(payload.as_slice()) {
            Ok(decoded) => {
                hex_sources = decoded.hex_sources;
                for (source, value) in decoded.values {
                    if let Err(e) = context.insert(&source, value) {
                        warn!(
                            "reactor firing {}: failed to insert source '{}' into context: {}",
                            firing.id.0, source, e
                        );
                    }
                }
            }
            Err(e) => {
                warn!(
                    "reactor firing {}: failed to decode payload, dispatching with empty context: {}",
                    firing.id.0, e
                );
            }
        }
    }

    let _ = context.insert("reactor_name", serde_json::json!(reactor_name));
    let _ = context.insert("reactor_firing_id", serde_json::json!(firing.id.0));
    let _ = context.insert(
        "reactor_fired_at",
        serde_json::json!(firing.fired_at.0.to_rfc3339()),
    );
    (context, hex_sources)
}

/// Why the predicate `expr` cannot read the fields of a source, or `None` when
/// it names no source of `hex_sources` (CLOACINA-T-1737).
fn hex_source_hint(expr: &str, reactor: &str, hex_sources: &[String]) -> Option<String> {
    let in_a_name = |c: char| c.is_alphanumeric() || c == '_';
    let names = |source: &str| {
        expr.match_indices(source).any(|(at, _)| {
            !expr[..at].ends_with(in_a_name) && !expr[at + source.len()..].starts_with(in_a_name)
        })
    };
    let source = hex_sources.iter().find(|source| names(source))?;
    Some(format!(
        "the value of the source '{source}' of the reactor '{reactor}' is a hex string, \
         not JSON, so a predicate cannot read its fields. Implement `boundary_to_json` on the \
         `AccumulatorFactory` of the accumulator '{source}'"
    ))
}

/// Evaluate a compiled CEL `Program` against a workflow context, and return
/// the boolean result. A CLOACINA-T-0602 helper, separate so that tests can
/// check the cache and the pure evaluation logic on their own.
fn eval_cel_predicate_program(
    program: &cel_interpreter::Program,
    tenant: &str,
    context: &Context<serde_json::Value>,
) -> Result<bool, String> {
    use cel_interpreter::{Context as CelContext, Value as CelValue};

    let mut cel_ctx = CelContext::default();
    let mut payload = serde_json::Map::new();
    for (k, v) in context.data().iter() {
        if k == "reactor_name" || k == "reactor_firing_id" || k == "reactor_fired_at" {
            continue;
        }
        payload.insert(k.clone(), v.clone());
    }
    cel_ctx
        .add_variable("payload", serde_json::Value::Object(payload))
        .map_err(|e| format!("cel add_variable(payload): {}", e))?;
    cel_ctx
        .add_variable(
            "reactor",
            context.get("reactor_name").cloned().unwrap_or_default(),
        )
        .map_err(|e| format!("cel add_variable(reactor): {}", e))?;
    // CLOACINA-T-0915: bind the real tenant id — this was a `""` stub while
    // the docs advertised the tenant, so any predicate referencing `tenant`
    // silently never matched (and, fail-closed, silently never fired).
    cel_ctx
        .add_variable("tenant", serde_json::Value::String(tenant.to_string()))
        .map_err(|e| format!("cel add_variable(tenant): {}", e))?;

    match program.execute(&cel_ctx) {
        Ok(CelValue::Bool(b)) => Ok(b),
        Ok(other) => Err(format!("predicate must evaluate to bool, got {:?}", other)),
        Err(e) => Err(format!("eval error: {}", e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx_with_payload(items: &[(&str, serde_json::Value)]) -> Context<serde_json::Value> {
        let mut c = Context::<serde_json::Value>::new();
        for (k, v) in items {
            c.insert(*k, v.clone()).unwrap();
        }
        c
    }

    /// CLOACINA-T-1737: the hint names the source that the predicate reads, and
    /// no other source.
    #[test]
    fn a_predicate_on_a_hex_source_gets_a_hint() {
        let hex = ["quote".to_string()];
        let hint = hex_source_hint("payload.quote.price > 100", "pricing", &hex).unwrap();
        assert!(
            hint.contains("'quote' of the reactor 'pricing'") && hint.contains("boundary_to_json"),
            "{hint}"
        );
        assert!(hex_source_hint("payload['quote'].price > 100", "pricing", &hex).is_some());
        assert!(hex_source_hint("payload.quotes.price > 100", "pricing", &hex).is_none());
        assert!(hex_source_hint("payload.quote.price > 100", "pricing", &[]).is_none());
    }

    #[test]
    fn cel_predicate_true_when_payload_matches() {
        let prog = cel_interpreter::Program::compile(
            "payload.quote.price > 100 && payload.quote.region == 'us-east'",
        )
        .unwrap();
        let ctx = ctx_with_payload(&[(
            "quote",
            serde_json::json!({"price": 150, "region": "us-east"}),
        )]);
        assert!(eval_cel_predicate_program(&prog, "public", &ctx).unwrap());
    }

    #[test]
    fn cel_predicate_false_when_payload_does_not_match() {
        let prog = cel_interpreter::Program::compile("payload.quote.price > 100").unwrap();
        let ctx = ctx_with_payload(&[("quote", serde_json::json!({"price": 50}))]);
        assert!(!eval_cel_predicate_program(&prog, "public", &ctx).unwrap());
    }

    #[test]
    fn cel_predicate_skips_bookkeeping_keys_from_payload() {
        // reactor_name / reactor_firing_id / reactor_fired_at are
        // exposed at the top level (`reactor`, no payload access), NOT
        // under `payload.*`. Predicate using `payload.reactor_name`
        // should not see anything.
        let prog = cel_interpreter::Program::compile("has(payload.reactor_name)").unwrap();
        let mut ctx = ctx_with_payload(&[("quote", serde_json::json!({"price": 50}))]);
        ctx.insert("reactor_name", serde_json::json!("pricing"))
            .unwrap();
        // With the bookkeeping keys stripped, payload.reactor_name
        // doesn't exist → has() returns false.
        assert!(!eval_cel_predicate_program(&prog, "public", &ctx).unwrap());
    }

    #[test]
    fn cel_predicate_tenant_binds_real_tenant_id() {
        // CLOACINA-T-0915: `tenant` was a stub bound to "" — any predicate
        // referencing it silently never matched. It must carry the
        // subscription's tenant id.
        let prog = cel_interpreter::Program::compile("tenant == 'acme'").unwrap();
        let ctx = ctx_with_payload(&[("quote", serde_json::json!({"price": 50}))]);
        assert!(eval_cel_predicate_program(&prog, "acme", &ctx).unwrap());
        assert!(!eval_cel_predicate_program(&prog, "public", &ctx).unwrap());
        // The historical stub value must no longer match a real predicate.
        let prog_empty = cel_interpreter::Program::compile("tenant == ''").unwrap();
        assert!(!eval_cel_predicate_program(&prog_empty, "acme", &ctx).unwrap());
    }

    #[test]
    fn cel_predicate_non_bool_result_is_error() {
        let prog = cel_interpreter::Program::compile("payload.quote.price").unwrap();
        let ctx = ctx_with_payload(&[("quote", serde_json::json!({"price": 50}))]);
        let err = eval_cel_predicate_program(&prog, "public", &ctx).unwrap_err();
        assert!(
            err.contains("must evaluate to bool"),
            "expected bool-type error, got: {}",
            err
        );
    }

    #[test]
    fn cel_compile_rejects_malformed_expressions() {
        // Smoke that the upstream compile fails on garbage — this is
        // what `ReactorSubscriptionsDAL::subscribe` relies on to reject
        // bad predicates before the row is written.
        assert!(cel_interpreter::Program::compile("this is &&& not valid").is_err());
    }
}
