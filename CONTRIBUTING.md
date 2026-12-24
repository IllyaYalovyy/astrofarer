# Contributing

Human-written, AI-assisted, and AI-generated contributions meet the same bar.
Authoring tools neither qualify nor disqualify a contribution. Contributors own
their changes, must understand them, and must be able to address review findings.

## Process

The repository owner pushes verified changes directly to `main`. Other
contributors can submit changes from their forks. GitHub Actions runs the
same checks for pushes to `main` and for proposed changes.

1. **Open an issue first** for any non-trivial work, using the bug report or
   feature request form. Align on scope before writing code.
2. **Keep each change focused.** Group related commits around one concern.
3. **Branch from `main`** with a short descriptive name and a type prefix:
   `feat/`, `fix/`, `refactor/`, `test/`, `docs/`, `build/` or `chore/`, for
   example `fix/rename-collision`.
4. **Commit with [Conventional Commits](https://www.conventionalcommits.org/):**
   `<type>: <imperative summary>` (72 characters at most, no trailing period),
   using the same types as the branch prefixes. The footer references the
   issue: `Fixes #N` if the commit completes it, `Refs #N` for partial work.
   One logical change per commit; do not rewrite pushed history.
   Increase the root `astrofarer` package version in `Cargo.toml` and its
   `Cargo.lock` entry in every commit, including documentation and ktask
   changes. Follow [semantic versioning](https://semver.org/): a new major
   version for a breaking change (`feat!:` or a `BREAKING CHANGE:` footer), a new
   minor version for `feat:`, a patch bump for anything else. ktask checks the candidate
   for an increase, and CI checks each new commit against its first parent and
   its type. Both version checks use Python 3.11 or newer.
5. **Record verification** in the linked issue or proposed change. Include the
   tests, evidence, and limitations described below.
6. **User-visible changes add an entry** to the `Unreleased` section of
   [CHANGELOG.md](CHANGELOG.md). Internal refactors, tests, CI, and
   documentation need none.

## Standards and evidence

- Define the user problem and observable acceptance criteria before coding.
- Keep changes focused and consistent with surrounding code. Preserve attribution
  and only contribute material compatible with the project's license.
- Provide a regression test for a behavior change where feasible, including a
  meaningful failure or boundary case. Explain any testing gap.
- Record the exact revision, commands, enabled features, environment, results,
  and known limitations. Evidence must exercise the claimed behavior; a mock,
  screenshot, or successful build proves only what it actually tests.
- For UI changes, include before/after images and exercise the actual interaction,
  selection target, keyboard path, and affected windows or dialogs.
- For file mutations, use disposable fixtures and verify contents and metadata,
  cancellation, collisions, partial failure, and source preservation as relevant.
  When changing or reviewing copy and move operations, see
  [Unsupported states](src/operation/source_removal.md#unsupported-states).
- Performance claims need comparable before/after measurements.

Run `./scripts/check.sh` and the affected cases in [TESTING.md](TESTING.md).
All core safety CI jobs must pass before release. See [DEVELOPMENT.md](DEVELOPMENT.md).
Changes to coordination must extend the relevant property or schedule tests.
Preserve minimized failing inputs and replay seeds. Do not suppress a finding
without an explained, reviewed reason or claim these checks cover untested code.
Documentation-only changes need link/content review rather than application tests.
Keep evidence concise and remove secrets and personal paths from shared artifacts.

The repository owner decides which changes to integrate and release. Unresolved
correctness or data-loss risks block release. Do not weaken tests or acceptance
criteria merely to obtain a pass. Record untested cases as untested.
