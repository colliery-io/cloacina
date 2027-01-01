### Fixed

- **The page of a package with no build is correct in the web UI**. The link
  after an upload opened a page with the package id as its title, and
  **Delete** on it answered "not found" and removed nothing. The page now
  shows the package name, and **Delete** removes the package. A package with
  no build has no **Run** and no **Pause**, and the Workflows list marks it
  `kind not known yet` when only the build can tell if it is a workflow or a
  graph. The Health page shows the builds by tenant together with the
  component rows.
