# Changelog entries

Each pull request writes its changelog entry in a file of its own in this
folder, not in `CHANGELOG.md`. Two pull requests then never change the same
lines.

Name the file after the change, with the `.md` suffix: `retry-tool-downloads.md`.
Write the section heading, then the entry, as they go in the changelog:

```markdown
### Fixed

- **A failed download is tried again** (#123). One sentence or more that
  says what a user sees.
```

The sections are `Added`, `Changed`, `Changed (breaking)`, `Deprecated`,
`Removed`, `Fixed`, `Security` and `Upgrade notes`. One file can have more
than one section.

The release gate reads these files with `## [Unreleased]` of `CHANGELOG.md`.
`angreal release bump X.Y.Z` moves each entry into `CHANGELOG.md`, under its
section of the new version, and removes the files. See
[The Release Gate](https://colliery-io.github.io/cloacina/contributing/release-gate/).
