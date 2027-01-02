### Fixed

- **A tenant with only poll triggers gets an agent that can run its polls**
  (CLOACINA-T-1878). An agent of a platform with no build of the package was
  enough for the autoscaler, so no other agent started and the tenant missed
  each poll. The autoscaler now keeps one agent more while the platform is
  wrong, when the agent limit of the tenant permits it. When an agent that can
  run the polls registers, that agent stays and the idle agent goes.
