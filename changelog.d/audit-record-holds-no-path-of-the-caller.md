### Security

- **The audit record and the request log of the server do not hold the URL path
  of the caller.** Before, a key that a caller put in the path by mistake went
  into the `denied` row and into each log line of the request. Now the two hold
  the template of the route. The audit row also has the tenant when it exists,
  and each ID that is a UUID. The server does not change the old rows
  (CLOACINA-T-1789).

### Changed

- The `path` field of the `request` span in the server log and in OpenTelemetry
  is the template of the route, for example
  `/v1/tenants/{tenant_id}/keys/{key_id}`. Change a log query that looks for a
  name or an ID in that field (CLOACINA-T-1789).

### Fixed

- **The audit record of the server shows a refused change of a secret, a limit,
  an agent pool or a package source.** The row has the outcome `denied` and the
  error code of the response as the reason. It holds no value of a secret
  (CLOACINA-T-1789).
