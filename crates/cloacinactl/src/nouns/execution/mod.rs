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

//! `cloacinactl execution <verb>`.

use clap::{Args, Subcommand};
use futures_util::StreamExt;

use crate::nouns::config::CloacinaConfig;
use crate::shared::client::CliClient;
use crate::shared::client_ctx::ClientContext;
use crate::shared::error::CliError;
use crate::shared::render;
use crate::{GlobalOpts, OutputFormat};

#[derive(Args)]
pub(crate) struct ExecutionCmd {
    #[command(subcommand)]
    verb: ExecutionVerb,
}

#[derive(Subcommand)]
enum ExecutionVerb {
    /// Recent executions.
    List {
        #[arg(long)]
        workflow: Option<String>,
        #[arg(long)]
        status: Option<String>,
        /// Maximum number of rows to return (server-side cap: 1000).
        #[arg(long, default_value = "50")]
        limit: u32,
        /// Offset into the result set for pagination.
        #[arg(long, default_value = "0")]
        offset: u32,
    },
    /// Current state of a single execution.
    Status { id: String },
    /// Cancel a run. Its waiting tasks never start; its tasks on agents are
    /// told to stop. A run that has ended is left as it is, and the answer says
    /// so (`cancelled: false`).
    Cancel { id: String },
    /// Event trail for an execution.
    Events {
        id: String,
        /// Follow live events over a WebSocket until Ctrl-C.
        #[arg(long)]
        follow: bool,
        /// Only events since this duration ago (e.g. "5m").
        #[arg(long)]
        since: Option<String>,
    },
    /// The end of what each attempt of a task wrote on stdout and stderr. Kept
    /// for tasks that ran in an agent's worker process. In the table format the
    /// text is printed as it is, under one header line per attempt.
    Output {
        /// The execution.
        id: String,
        /// The task execution id: the `id` of the task in the execution's
        /// task list.
        task: String,
        /// Only this attempt.
        #[arg(long)]
        attempt: Option<i32>,
    },
    /// The context values of an execution, and the context that each task
    /// returned. The server redacts secret values and gives no values for a
    /// context over 1 MiB. The table format prints each context as JSON,
    /// under one header line.
    Context {
        /// The execution.
        id: String,
        /// Only the contexts of tasks whose name ends with this text.
        #[arg(long)]
        task: Option<String>,
    },
}

impl ExecutionCmd {
    pub(crate) async fn run(self, globals: &GlobalOpts) -> Result<(), CliError> {
        let config = CloacinaConfig::load(&globals.home.join("config.toml"))?;
        let ctx = ClientContext::resolve(globals, &config).map_err(CliError::Other)?;
        let output = ctx.output;
        let client = CliClient::new(ctx)?;
        let tenant = client.ctx().tenant_segment().to_string();
        match self.verb {
            ExecutionVerb::List {
                workflow,
                status,
                limit,
                offset,
            } => {
                let mut query = format!("?limit={limit}&offset={offset}");
                if let Some(w) = workflow {
                    query.push_str(&format!("&workflow={w}"));
                }
                if let Some(s) = status {
                    query.push_str(&format!("&status={s}"));
                }
                let body: serde_json::Value = client
                    .get(&format!("/v1/tenants/{tenant}/executions{query}"))
                    .await?;
                render::list(&body, output)
            }
            ExecutionVerb::Status { id } => {
                let body: serde_json::Value = client
                    .get(&format!("/v1/tenants/{tenant}/executions/{id}"))
                    .await?;
                render::object(&body, output)
            }
            ExecutionVerb::Cancel { id } => {
                let body: serde_json::Value = client
                    .post(
                        &format!("/v1/tenants/{tenant}/executions/{id}/cancel"),
                        &serde_json::json!({}),
                    )
                    .await?;
                render::object(&body, output)
            }
            ExecutionVerb::Events { id, follow, since } => {
                if follow {
                    // CLOACINA-T-0629: live event streaming over the interservice
                    // communication substrate (CLOACINA-D-0012). Mint a single-use WS
                    // ticket, connect to the `delivery_outbox`-backed WS
                    // endpoint addressed at `exec_events:<execution_id>`,
                    // decode incoming `Push` frames, print each event, ack.
                    if since.is_some() {
                        return Err(CliError::UserError(
                            "--since cannot be combined with --follow yet (cursor support \
                             is OQ-C future work); pass --since on a non-follow call to get \
                             the historical snapshot, then run --follow for the live tail."
                                .into(),
                        ));
                    }
                    return follow_execution_events(client.as_ref(), &id, output).await;
                }
                let mut path = format!("/v1/tenants/{tenant}/executions/{id}/events");
                if let Some(s) = since {
                    path.push_str(&format!("?since={s}"));
                }
                let body: serde_json::Value = client.get(&path).await?;
                // CLOACINA-T-0893: this route answers with an `ExecutionEventsResponse`
                // — `{execution_id, tenant_id, events: [..]}` — not the `items`
                // envelope or bare array `render::list` understands. Passing the
                // whole body straight through made the command fail 100% of the
                // time with "list response is neither an `items` envelope nor a
                // bare array", even though the server had returned every event
                // correctly. Unwrap to the rows before rendering.
                let rows = body.get("events").cloned().unwrap_or(body);
                render::list(&rows, output)
            }
            ExecutionVerb::Output { id, task, attempt } => {
                let mut path = format!("/v1/tenants/{tenant}/executions/{id}/tasks/{task}/output");
                if let Some(attempt) = attempt {
                    path.push_str(&format!("?attempt={attempt}"));
                }
                let body: serde_json::Value = client.get(&path).await?;
                match output {
                    OutputFormat::Table => {
                        print!("{}", output_text(&body));
                        Ok(())
                    }
                    _ => render::object(&body, output),
                }
            }
            ExecutionVerb::Context { id, task } => {
                let mut body: serde_json::Value = client
                    .get(&format!("/v1/tenants/{tenant}/executions/{id}/context"))
                    .await?;
                if let Some(task) = &task {
                    keep_tasks_named(&mut body, task);
                }
                match output {
                    OutputFormat::Table => {
                        print!("{}", context_text(&body, task.is_none()));
                        Ok(())
                    }
                    _ => render::object(&body, output),
                }
            }
        }
    }
}

/// Keep the task contexts whose task name ends with `task` (CLOACINA-T-1507),
/// and drop the context of the execution.
fn keep_tasks_named(body: &mut serde_json::Value, task: &str) {
    if let Some(tasks) = body.get_mut("tasks").and_then(|t| t.as_array_mut()) {
        tasks.retain(|t| {
            t.get("task_name")
                .and_then(|n| n.as_str())
                .is_some_and(|n| n.ends_with(task))
        });
    }
    if let Some(map) = body.as_object_mut() {
        map.remove("context");
    }
}

/// The table form of a context answer (CLOACINA-T-1507): a header line for
/// each context, then its values as JSON.
fn context_text(body: &serde_json::Value, with_execution: bool) -> String {
    let mut out = String::new();
    if with_execution {
        out.push_str(&context_block("execution", body.get("context")));
    }
    let tasks = body
        .get("tasks")
        .and_then(|t| t.as_array())
        .cloned()
        .unwrap_or_default();
    if tasks.is_empty() {
        out.push_str("no task context is stored for this execution\n");
    }
    for task in tasks {
        let name = task
            .get("task_name")
            .and_then(|n| n.as_str())
            .unwrap_or("?");
        out.push_str(&context_block(&format!("task {name}"), task.get("context")));
    }
    out
}

fn context_block(label: &str, context: Option<&serde_json::Value>) -> String {
    let Some(context) = context.filter(|c| !c.is_null()) else {
        return format!("--- {label}: no context ---\n");
    };
    let size = context
        .get("size_bytes")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if context.get("truncated").and_then(|v| v.as_bool()) == Some(true) {
        return format!("--- {label} ({size} bytes): too large, values not given ---\n");
    }
    let redacted = context
        .get("redacted")
        .and_then(|v| v.as_array())
        .map(Vec::len)
        .unwrap_or(0);
    let mut out = if redacted > 0 {
        format!("--- {label} ({size} bytes, {redacted} redacted) ---\n")
    } else {
        format!("--- {label} ({size} bytes) ---\n")
    };
    let value = context.get("value").cloned().unwrap_or_default();
    out.push_str(&serde_json::to_string_pretty(&value).unwrap_or_default());
    out.push('\n');
    out
}

/// The table form of a task output answer (CLOACINA-T-1091): a header line
/// for each attempt, then its text with no change.
fn output_text(body: &serde_json::Value) -> String {
    let attempts = body
        .get("attempts")
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();
    if attempts.is_empty() {
        return "no output is stored for this task\n".to_string();
    }
    let mut out = String::new();
    for attempt in attempts {
        let number = attempt.get("attempt").and_then(|v| v.as_i64()).unwrap_or(0);
        let total = attempt
            .get("total_bytes")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let text = attempt.get("output").and_then(|v| v.as_str()).unwrap_or("");
        let cut = attempt
            .get("cut")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if cut {
            out.push_str(&format!(
                "--- attempt {number} (the last {} of {total} bytes) ---\n",
                text.len()
            ));
        } else {
            out.push_str(&format!("--- attempt {number} ({total} bytes) ---\n"));
        }
        out.push_str(text);
        if !text.is_empty() && !text.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

// ────────────────────────────────────────────────────────────────────────────
// CLOACINA-T-0629: --follow over the interservice communication substrate.
// ────────────────────────────────────────────────────────────────────────────

/// Stream the events of the execution until the connection closes or the
/// user presses Ctrl-C. Print each event in the output format of the user.
///
/// CLOACINA-T-0646: the published `cloacina-client` crate holds the WebSocket steps.
/// They are the ticket mint, the connect, the hello, the push decode and the
/// ack. So the CLI reads the same stream as third parties. With
/// `reconnect: false`, the CLI exits when the server closes the connection,
/// as it did before.
async fn follow_execution_events(
    client: &CliClient,
    exec_id: &str,
    output: OutputFormat,
) -> Result<(), CliError> {
    let options = cloacina_client::SubscribeOptions {
        reconnect: false,
        ..Default::default()
    };
    let stream = client
        .inner()
        .follow_execution_events_with(exec_id, options);
    let mut stream = std::pin::pin!(stream);
    while let Some(event) = stream.next().await {
        let event = event.map_err(CliError::from)?;
        render::object(&event, output)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ExecutionCmd, ExecutionVerb, context_text, keep_tasks_named, output_text};
    use clap::Parser;

    #[derive(Parser)]
    struct TestCli {
        #[command(flatten)]
        cmd: ExecutionCmd,
    }

    /// CLOACINA-T-1166: `execution cancel <ID>`.
    #[test]
    fn cancel_takes_the_execution_id() {
        let cli = TestCli::try_parse_from(["execution", "cancel", "an-id"]).unwrap();
        assert!(matches!(cli.cmd.verb, ExecutionVerb::Cancel { id } if id == "an-id"));
        assert!(TestCli::try_parse_from(["execution", "cancel"]).is_err());
    }

    #[test]
    fn the_table_form_has_a_header_per_attempt_and_the_text_as_it_is() {
        let body = serde_json::json!({
            "attempts": [
                {"attempt": 1, "output": "a\nb", "total_bytes": 900, "cut": true},
                {"attempt": 2, "output": "done\n", "total_bytes": 5, "cut": false},
            ]
        });
        assert_eq!(
            output_text(&body),
            "--- attempt 1 (the last 3 of 900 bytes) ---\na\nb\n\
             --- attempt 2 (5 bytes) ---\ndone\n"
        );
        assert_eq!(
            output_text(&serde_json::json!({"attempts": []})),
            "no output is stored for this task\n"
        );
    }

    /// CLOACINA-T-1507: `execution context <ID> [--task NAME]`.
    #[test]
    fn context_takes_the_execution_id_and_a_task() {
        let cli =
            TestCli::try_parse_from(["execution", "context", "an-id", "--task", "load"]).unwrap();
        assert!(matches!(
            cli.cmd.verb,
            ExecutionVerb::Context { id, task } if id == "an-id" && task.as_deref() == Some("load")
        ));
        assert!(TestCli::try_parse_from(["execution", "context"]).is_err());
    }

    #[test]
    fn the_context_table_form_has_a_header_per_context() {
        let mut body = serde_json::json!({
            "context": {"value": {"a": 1}, "size_bytes": 7, "truncated": false, "redacted": []},
            "tasks": [
                {"task_name": "t::p::w::load", "context": {"value": {"pw": {"$redacted": "secret"}},
                 "size_bytes": 20, "truncated": false, "redacted": ["/pw"]}},
                {"task_name": "t::p::w::big", "context": {"value": null, "size_bytes": 2000000,
                 "truncated": true, "redacted": []}},
                {"task_name": "t::p::w::none", "context": null},
            ]
        });
        assert_eq!(
            context_text(&body, true),
            "--- execution (7 bytes) ---\n{\n  \"a\": 1\n}\n\
             --- task t::p::w::load (20 bytes, 1 redacted) ---\n\
             {\n  \"pw\": {\n    \"$redacted\": \"secret\"\n  }\n}\n\
             --- task t::p::w::big (2000000 bytes): too large, values not given ---\n\
             --- task t::p::w::none: no context ---\n"
        );
        keep_tasks_named(&mut body, "load");
        assert!(body.get("context").is_none());
        assert_eq!(body["tasks"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            context_text(&serde_json::json!({"tasks": []}), false),
            "no task context is stored for this execution\n"
        );
    }
}
