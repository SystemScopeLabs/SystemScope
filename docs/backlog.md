# Backlog

Open items from the 2026-12 audits and the discussion after them. "Read" means checked
against the code by reading; "reported" means an auditor's claim that nobody has checked.
Remove a line when it is fixed or decided.

## Before or during M6.4

| Item | State |
|---|---|
| Fix, before any campaign, which races the search must find under which frozen budget, and which are shown by witness only (`docs/m6-design.md` §22 against §23.7: R7, and R6 unless measured) | read |
| Checkpoints captured during a search round are not held to the memory budget until the round ends | read |
| `OrderReader` keeps every dispatch since the oldest pending wake's scheduling (`runtime/src/orders.rs`) | read, cost unmeasured |
| The search's process memory is several times its encoded budget (`docs/m6-design.md` §23) | measured |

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
