# Ledger

Work that is open or put off, and the decisions no design document holds. Designs are in
`docs/`; what was done is in the git log.

- Add a line when something is put off: what, when to take it, and whether it was checked.
- Delete the line when it is fixed or decided.
- Read through it when a milestone closes.
- Add a decision when something is chosen or turned down and no design document says so.

"Read" means checked against the code by reading; "reported" means an auditor's claim that
nobody has checked.

## Decisions

| Date | Decision | Why |
|---|---|---|
| 2026-09-27 | A milestone is released as an annotated tag only, with no GitHub Release. | The tag chain is enough. |
| 2026-10-18 | No broad local `cargo mutants` run without a memory cap: narrow filters, `--in-diff`, or the Mutants workflow. | Looping mutants filled 99% of RAM; only CI caps each run. |
| 2026-11-19 | The weekly full mutation sweep is dropped; pull requests are gated on their changed lines, and the full sweep runs on demand. | 26 of the last 30 weekly runs had failed and nobody took up their findings; each cost 20 shards of up to 2.5 hours. |
| 2026-12-22 | M6's search must find R1–R3, R5, and R8; R6 and R7 pass by their pinned witnesses; a race's search gets at most one 6-hour CI job and 6,000 runs (m6-design §23.9). | The design itself says a budgeted search does not find R7. |

## Before or during M6.4

| Item | State |
|---|---|
| Checkpoints captured during a search round are not held to the memory budget until the round ends | read |
| `OrderReader` keeps every dispatch since the oldest pending wake's scheduling (`runtime/src/orders.rs`) | read, cost unmeasured |
| The search's process memory is several times its encoded budget (`docs/m6-design.md` §23) | measured |
| The guide's coverage stops growing within about 10 runs while the scored queue keeps growing, so half of every round goes to it for no new coverage (§23.10) | measured on R8 |
| No campaign runs m2's or m3's references for false positives (§22) | read |
| A campaign's findings are not located with M4, minimized, or replayed (§22) | read |

## Code

| Item | State |
|---|---|
| `verify`'s state read fails while another event is pending at tick 0; it needs a read-only runtime inspection | read |
| A bundle's undeclared extra file is read into memory before replay refuses it | read |
| `MultiMasterBus` scans its live requests linearly and may schedule extra arbitration wakes; changing the wakes changes goldens | read |
| `SimpleUart` keeps all output and copies it into every snapshot | reported |

## Design and tests

| Item | State |
|---|---|
| Platform builders, projections and state decoders are in test crates; M7 to M9 need them | reported |
| The independent snapshot decoder covers M3 only | reported |
| M7's memory and value-history queries have no state API, and new trace records would change goldens | reported |
| No scheduled full mutation sweep: a change that only weakens tests passes the gate | reported |
| The global `\| with ^` mutant exclusion also covers operators whose bits overlap | reported |
| Observation, golden, xtask and CI code is copied per milestone | reported |
| CI lists each acceptance and rv32 test file, with a step that guards the list | reported |
