# Agent rules

Rules for coding agents working in this repository. `CONTRIBUTING.md` has the checks and the
rules for golden files, fixtures and mutants. `plan.md` and `docs/` have the designs.

## Ledger

`ledger.md` holds the work that is open or put off.

- Read it before starting a milestone step.
- The commit that fixes or decides an item deletes its line.
- The commit that puts something off adds its line.
- Do not close a milestone with a line nobody has reviewed.

## Git

- Commit and push only when the user asks.
- Conventional Commits, a body of `- ` bullets, English, no attribution lines.
- No force push, rebase, squash or merge commits. Merge into `main` only when the user asks,
  and only as a fast-forward.

## Reporting

- Say what was checked and how, and what was not.

## Before a push

- A new or changed `decode` or `restore` gets a broken-input test in the same commit.
- Moving or renaming a function: `grep` the old name in the mutant lists (`.cargo/mutants.toml`,
  the workflows and the `equivalent-mutants` files) and fix them in the same commit.
- Run `cargo mutants --in-diff` on the branch's diff against `main`. It does not see
  `../contracts` from a copy, so add `--in-place`, and check `git status` after it.
- A new CI job that may run long: run it short first and time it.
