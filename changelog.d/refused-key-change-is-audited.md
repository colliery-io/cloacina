### Fixed

- **The audit record of the server shows a refused change of a key, a trusted
  key, an account or a tenant.** Before, it showed a refusal of the
  authorization only. An example is a trusted key that the tenant has already.
  The row has the outcome `denied` and the error code of the response as the
  reason (CLOACINA-T-1773).
