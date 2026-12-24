# Working in Astrofarer

Read README.md and CONTRIBUTING.md first, then only the relevant code and tests.
This fork accepts AI-assisted work under its own contribution policy.

- Preserve existing edits. Inspect Git status and `ktask --json current` before
  editing; never compete with a live ktask attempt for the worktree.
- Increase Astrofarer's version in `Cargo.toml` and `Cargo.lock` in every
  commit, so that every finished task has a new version, including ktask tasks.
  Follow semantic versioning: major for a breaking change (`feat!:`), minor for a
  feature (`feat:`), patch for anything else. CI checks this against the commit type.
- Follow surrounding Rust style. Keep changes focused and documentation brief.
- Document items with doc comments. A comment inside code must state what the
  code cannot: a constraint, an outside fact, a reason. Where a comment would
  explain what the code does, rename or restructure the code instead.
- Validate the real event, target, state change, and rendered result. Use
  disposable fixtures for file operations; never test destructive actions on
  user data. Follow TESTING.md where relevant and report evidence gaps honestly.
- Keep upstream history and notices. Inspect imported patches against current
  code; preserve original authorship when importing existing commits.
- For every new commit you create here, use Illya Yalovyy
  <1623643+IllyaYalovyy@users.noreply.github.com> as author. In this repository
  only, end each AI-written commit message with a Co-Authored-By trailer naming
  the AI model, for example `Co-Authored-By: Claude <noreply@anthropic.com>`.
  A clone needs `git config --local hooks.allowCoAuthoredBy true`. Never bypass
  Git hooks.
- Keep test and evidence data small. Everything a test, benchmark or evidence run
  writes to temporary storage (`TMPDIR`, `/dev/shm`) must stay under 512 MiB and
  20,000 files in total, including `#[ignore]`d tests at their default settings.
  ktask pauses an attempt whose scratch passes 4 GiB or 200,000 entries. To show
  long-running behaviour, slow the work down (throttle it); do not enlarge the data.
- Run scripts/check.sh for code changes. ktask owns commits during its attempts;
  do not start runners, publish releases, or push without task authorization.
