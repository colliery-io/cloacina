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

// The seed waits for an uploaded workflow before it runs it (CLOACINA-T-1314).
// No server: the client is a fake and the clock is a counter.

import assert from "node:assert/strict";
import { test } from "node:test";

import { executeWhenReady, failedBuildOf, isNotReady } from "../src/ready.mjs";

/** An error shaped like the SDK's CloacinaApiError. */
function apiError(status, code, message) {
  const err = new Error(message);
  err.name = "CloacinaApiError";
  err.status = status;
  err.code = code;
  return err;
}

const notFound = () =>
  apiError(404, "workflow_not_found", "workflow 'demo_slow_workflow' is not registered for tenant 'public'");
const notLoaded = () =>
  apiError(
    404,
    "workflow_not_loaded",
    "workflow 'demo_slow_workflow' of tenant 'public' is in service but this server could not load it",
  );

/** A clock that moves only when the code sleeps. */
function fakeClock() {
  let t = 0;
  return {
    now: () => t,
    sleep: async (ms) => {
      t += ms;
    },
  };
}

/** An execute that fails with each error in turn, then gives `id`. */
function failingThen(errors, id = "exec-1") {
  let calls = 0;
  const execute = async () => {
    calls += 1;
    if (errors.length > 0) throw errors.shift();
    return id;
  };
  return { execute, calls: () => calls };
}

test("a workflow not built or not loaded yet is not ready", () => {
  assert.equal(isNotReady(notFound()), true);
  assert.equal(isNotReady(notLoaded()), true);
  // An older server: 400 with the runner's text.
  assert.equal(
    isNotReady(apiError(400, "execution_failed", "Workflow not found in registry: demo_slow_workflow")),
    true,
  );
});

test("other errors are not a wait", () => {
  assert.equal(isNotReady(apiError(400, "workflow_input_invalid", "invalid execution context")), false);
  assert.equal(isNotReady(apiError(409, "workflow_paused", "workflow 'x' is paused")), false);
  assert.equal(isNotReady(apiError(401, "unauthorized", "no key")), false);
  // A 404 of another kind is not the wait either.
  assert.equal(isNotReady(apiError(404, "tenant_not_found", "no tenant")), false);
  assert.equal(isNotReady(new Error("fetch failed")), false);
});

test("the run starts once the workflow is loaded", async () => {
  const clock = fakeClock();
  const run = failingThen([notFound(), notFound(), notLoaded()]);
  const id = await executeWhenReady({ execute: run.execute, timeoutMs: 120000, ...clock });
  assert.equal(id, "exec-1");
  assert.equal(run.calls(), 4);
});

test("another error stops the seed at once", async () => {
  const clock = fakeClock();
  const run = failingThen([apiError(400, "workflow_input_invalid", "invalid execution context")]);
  await assert.rejects(
    executeWhenReady({ execute: run.execute, timeoutMs: 120000, ...clock }),
    /invalid execution context/,
  );
  assert.equal(run.calls(), 1);
});

test("a workflow that never loads stops the seed after the timeout", async () => {
  const clock = fakeClock();
  const errors = Array.from({ length: 1000 }, notFound);
  const run = failingThen(errors);
  await assert.rejects(
    executeWhenReady({ execute: run.execute, timeoutMs: 10000, ...clock }),
    /is not registered for tenant/,
  );
  assert.ok(clock.now() >= 10000 && clock.now() <= 14000, `waited ${clock.now()} ms`);
});

test("a failed build stops the seed at once, with its error", async () => {
  const clock = fakeClock();
  const errors = Array.from({ length: 1000 }, notFound);
  const run = failingThen(errors);
  const buildFailure = async () => "error[E0425]: cannot find value `x`";
  await assert.rejects(
    executeWhenReady({ execute: run.execute, buildFailure, timeoutMs: 120000, ...clock }),
    /build failed.*E0425/,
  );
  assert.equal(run.calls(), 1);
});

test("a build that is still going on is waited for", async () => {
  const clock = fakeClock();
  const run = failingThen([notFound(), notFound()]);
  const buildFailure = async () => null;
  const id = await executeWhenReady({ execute: run.execute, buildFailure, timeoutMs: 120000, ...clock });
  assert.equal(id, "exec-1");
});

test("the failed build is the one of the package of this workflow", async () => {
  const details = {
    "id-fail": {
      package_name: "demo-fail-rust",
      workflow_name: "demo_fail_workflow",
      version: "1.0.0",
      build_status: "failed",
      build_error: "linker error",
    },
    "id-slow": {
      package_name: "demo-slow-rust",
      workflow_name: "demo_slow_workflow",
      version: "1.0.0",
      build_status: "building",
    },
  };
  const client = {
    getWorkflow: async (id) => {
      if (id in details) return details[id];
      throw apiError(404, "workflow_not_found", "not found");
    },
  };
  const ids = ["id-gone", "id-fail", "id-slow"];
  assert.equal(await failedBuildOf(client, ids, "demo_slow_workflow"), null);
  assert.equal(
    await failedBuildOf(client, ids, "demo_fail_workflow"),
    "demo-fail-rust 1.0.0: linker error",
  );
});
