### Fixed

- **A failed operation on a signing key writes an audit event.** Before, only
  a success wrote one. The new events are `key.signing.create_failed`,
  `key.signing.revoke_failed`, `key.trusted.add_failed`,
  `key.trusted.revoke_failed`, `key.trust_acl.grant_failed` and
  `key.trust_acl.revoke_failed`. Each one gives the reason as a fixed word. It
  holds no key name and no error text (CLOACINA-T-1567).
