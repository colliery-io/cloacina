/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import type { Page } from "@playwright/test";

/**
 * Give the page the ops snapshot of another server. The page's ops socket
 * gets a `welcome` frame and one `push` frame from the test, not from the
 * server. Each other request goes to the server.
 *
 * `server` is the `server` object of the snapshot. The snapshot has no
 * agents, an idle compiler and a healthy reconciler.
 */
export async function feedOpsSnapshot(page: Page, server: Record<string, unknown>): Promise<void> {
  const snapshot = {
    server,
    compiler: {
      status: "idle",
      pending: 0,
      building: 0,
      seconds_since_heartbeat: null,
      last_success_at: null,
      last_failure_at: null,
    },
    fleet: [],
    reconciler: { status: "ok", built: 0, failed: 0, last_built_at: null },
    ts: new Date().toISOString(),
  };
  await page.routeWebSocket(/\/v1\/ws\/delivery\/ops_metrics/, (ws) => {
    ws.send(JSON.stringify({ type: "welcome", protocol_version: 1, max_known_id: 0 }));
    ws.send(
      JSON.stringify({
        type: "push",
        protocol_version: 1,
        id: 1,
        kind: "ops_metrics",
        recipient: "ops_metrics:global",
        tenant_id: null,
        payload_b64: Buffer.from(JSON.stringify(snapshot)).toString("base64"),
      }),
    );
  });
}
