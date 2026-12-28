### Changed

- **The rotation of an agent key does not stop running tasks**
  (CLOACINA-T-1488). An agent that the Kubernetes actuator runs renews its key
  when the key is due, and does not restart. Before, a rotation rolled the
  pods of each pool, and a task that ran longer than the drain time started
  again from the beginning. The new route is `POST /v1/agent/key`. The pods of
  a pool with an agent of an older release still roll at the rotation.
- **A revoke of an agent key also revokes the keys renewed from it**
  (CLOACINA-T-1488).
