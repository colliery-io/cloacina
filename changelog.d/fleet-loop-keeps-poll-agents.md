### Fixed

- **A failed database read no longer removes the agent of a tenant that polls**
  (CLOACINA-T-1726). When the server could not read the poll triggers of a
  tenant, the fleet loop could scale the tenant to zero agents. Now the loop
  changes no agent of a tenant that it cannot read.
- **The fleet loop, the retention loop and the watch of the tenants file end
  soon when nothing answers** (CLOACINA-T-1726). A tick of the fleet loop could
  hold its lock for more than an hour while the Kubernetes API was down. The two
  other loops had no time limit, so one call with no answer stopped them. Now
  each step has a limit of 5 minutes, and a pass over the tenants ends after 3
  tenants in a row with no answer.
