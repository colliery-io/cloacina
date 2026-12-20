/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 */

import type { Page } from "@playwright/test";

/** The ops socket of the page, as `page.routeWebSocket` matches it. */
export const OPS_SOCKET = /\/v1\/ws\/delivery\/ops_metrics/;

/**
 * The frames that open an ops socket: a `welcome` frame and one `push` frame
 * with the snapshot. `server` is the `server` object of the snapshot. The
 * snapshot has no agents, an idle compiler and a healthy reconciler.
 */
export function opsFrames(server: Record<string, unknown>): string[] {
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
  return [
    JSON.stringify({ type: "welcome", protocol_version: 1, max_known_id: 0 }),
    JSON.stringify({
      type: "push",
      protocol_version: 1,
      id: 1,
      kind: "ops_metrics",
      recipient: "ops_metrics:global",
      tenant_id: null,
      payload_b64: Buffer.from(JSON.stringify(snapshot)).toString("base64"),
    }),
  ];
}

/**
 * Give the page the ops snapshot of another server. The page's ops socket
 * gets a `welcome` frame and one `push` frame from the test, not from the
 * server. Each other request goes to the server.
 */
export async function feedOpsSnapshot(page: Page, server: Record<string, unknown>): Promise<void> {
  await page.routeWebSocket(OPS_SOCKET, (ws) => {
    for (const frame of opsFrames(server)) ws.send(frame);
  });
}
