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

// Waiting for an uploaded workflow before running it (CLOACINA-T-1314).
//
// A package builds after its upload, and the server loads it after the
// build. Until then the execute route answers 404 `workflow_not_found` (no
// version in service yet) or 404 `workflow_not_loaded` (in service, not yet
// loaded by this server) — CLOACINA-T-1312. A server before that answered
// 400 with the runner's text "Workflow not found in registry".

/** The codes of a workflow that is not built or not loaded yet. */
const NOT_READY_CODES = new Set(["workflow_not_found", "workflow_not_loaded"]);

/** True for an execute error that means "not built or not loaded yet". Duck-
 *  typed on `.status` and `.code`: the SDK error class can differ by realm
 *  across the package symlink. */
export function isNotReady(err) {
  if (err && err.status === 404 && NOT_READY_CODES.has(err.code)) return true;
  const msg = err && err.message ? String(err.message) : String(err);
  return /not found in registry/i.test(msg);
}

/**
 * Runs `execute()` until the workflow is ready. Retries while the answer is
 * "not built or not loaded yet", for at most `timeoutMs`; then the last
 * answer is thrown. Any other error is thrown at once.
 *
 * `buildFailure()`, when given, is asked on each wait: it returns the build
 * error of a package of this workflow whose build failed, or null. A failed
 * build stops the wait at once with that error.
 */
export async function executeWhenReady({
  execute,
  buildFailure = async () => null,
  timeoutMs,
  sleep,
  now = Date.now,
  intervalMs = 2000,
}) {
  const deadline = now() + timeoutMs;
  for (;;) {
    try {
      return await execute();
    } catch (err) {
      if (!isNotReady(err)) throw err;
      const failed = await buildFailure();
      if (failed) {
        throw new Error(`build failed: ${failed} (the run answered: ${err.message ?? err})`);
      }
      if (now() > deadline) throw err;
      await sleep(intervalMs);
    }
  }
}

/**
 * The build error of an uploaded package of `workflow` whose build failed, or
 * null. `packageIds` are the ids the uploads answered; a package still
 * building, built, or not readable is not a failure.
 */
export async function failedBuildOf(client, packageIds, workflow) {
  for (const id of packageIds) {
    let detail;
    try {
      detail = await client.getWorkflow(id);
    } catch {
      continue;
    }
    if (detail.workflow_name !== workflow && detail.package_name !== workflow) continue;
    if (String(detail.build_status).toLowerCase() === "failed") {
      return `${detail.package_name} ${detail.version}: ${detail.build_error ?? "no build error given"}`;
    }
  }
  return null;
}
