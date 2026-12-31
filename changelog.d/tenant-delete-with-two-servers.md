### Fixed

- **The delete of a tenant no longer fails while a second server still runs that
  tenant** (CLOACINA-T-1776). The second server stops its runner for the tenant
  at its next pass, up to 30 seconds later. Before that, one of its transactions
  could hold a lock that the delete needed, and the delete answered 500. The
  delete now runs its transaction again, 3 times in all.
