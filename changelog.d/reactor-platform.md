### Fixed

- **A reactor goes only to an agent whose platform has a build of its packages**
  (CLOACINA-T-1795). The server could give a reactor to an agent of a platform
  with no build. The reactor then never ran, and its events waited. The reactor
  now waits for an agent of the right platform. `GET /v1/health/reactors` gives
  the reason in `wait_reason`, and the log of the server has it too. A reactor
  that already is on such an agent moves. The autoscaler keeps one agent more
  for a tenant while its agents are of the wrong platform, when the agent limit
  permits it. The reason of a missed poll also names the platforms.
