# Contributing

Human-written, AI-assisted, and AI-generated contributions meet the same bar.
Authoring tools neither qualify nor disqualify a contribution. Contributors own
their changes, must understand them, and must be able to address review findings.

## Process

After the first local pass, every change goes through a GitHub issue, a branch,
and a pull request into `main` whose required checks run in GitHub Actions.

1. **Open an issue first** for any non-trivial work, using the bug report or
   feature request form. Align on scope before writing code.
2. **One pull request, one concern.** Do not bundle unrelated changes.
3. **Branch from `main`** with a short descriptive name and a type prefix:
   `feat/`, `fix/`, `refactor/`, `test/`, `docs/`, `build/` or `chore/`, for
   example `fix/rename-collision`.
4. **Commit with [Conventional Commits](https://www.conventionalcommits.org/):**
   `<type>: <imperative summary>` (72 characters at most, no trailing period),
   using the same types as the branch prefixes. The footer references the
   issue: `Fixes #N` if the commit completes it, `Refs #N` for partial work.
   One logical change per commit; do not rewrite pushed history.
5. **AI-written commits carry a `Co-Authored-By` trailer** naming the AI model,
   for example `Co-Authored-By: Claude <noreply@anthropic.com>`.
6. **The pull request** fills in the template: what and why, how to verify,
   which tests cover it, the linked issue, and the evidence described below.
   `./scripts/check.sh` passes locally and the required checks pass in GitHub
   Actions.
7. **User-visible changes add an entry** to the `Unreleased` section of
   [CHANGELOG.md](CHANGELOG.md) in the same pull request. Internal refactors,
   tests, CI, and documentation need none.
8. **Every pull request needs an approving review from the repository owner,
   a human, before merge.** AI review never substitutes for it.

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
- Performance claims need comparable before/after measurements.

Run `./scripts/check.sh` and the affected cases in [TESTING.md](TESTING.md).
All core safety CI jobs must pass before merge; see [DEVELOPMENT.md](DEVELOPMENT.md).
Changes to coordination must extend the relevant property or schedule tests.
Preserve minimized failing inputs and replay seeds. Do not suppress a finding
without an explained, reviewed reason or claim these checks cover untested code.
Documentation-only changes need link/content review rather than application tests.
Keep evidence concise and remove secrets and personal paths from shared artifacts.

An independent reviewer must examine the final diff and challenge its evidence.
Automated review helps but never replaces the owner's approval; the human
repository owner decides merges and releases. Unresolved correctness or data-loss risks block release. Do not weaken
tests or acceptance criteria merely to obtain a pass. Record untested cases as
untested; a polished report is not a substitute for verification.
