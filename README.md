# SystemScope — Systems Simulation & Observability Platform

SystemScope is a deterministic discrete-event simulation runtime for modeling computer
systems and observing what they do. The same seed and topology always produce the same
events, the same state, and the same trace, on every supported platform.

## Status

**M5: Timing Exploration** is complete and tagged `v0.6.0-m5`; see
[docs/releases/m5-exit-audit.md](docs/releases/m5-exit-audit.md). SystemScope is still an
early system, not a usable simulator of real hardware.

**M6: Systematic Schedule Exploration** is in progress: scripted schedules and the bounded
search over them (M6.0–M6.3) are on `main`; its campaigns, coverage, minimization,
reproducers, and exit audit are not ([docs/m6-design.md](docs/m6-design.md) §21).

| Milestone | Status | Tag |
|---|---|---|
| M0 | complete | `v0.1.0-m0` |
| M1 | complete | `v0.2.0-m1` |
| M2 | complete | `v0.3.0-m2` |
| M3 | complete | `v0.4.0-m3` |
| M4 | complete | `v0.5.0-m4` |
| M5 | complete | `v0.6.0-m5` |

On `m3-reference`, a bare-metal firmware boots a small modeled kernel. The kernel loads
five user programs from a disk image through the DMA block controller. It runs them as
user processes in their own Sv32 address spaces and serves their system calls. Their
output reaches the modeled UART:

```text
Executable → Storage → RAM → Process → CPU → Memory → Syscall → Kernel → Output
```

The whole path runs through models, with page tables in simulated RAM.

On `m5-reference`, the kernel also preempts its processes on a timer interrupt and
completes their block reads by interrupt. Seeded campaigns perturb device latencies,
message delivery, and the order of simultaneous events, and compare every run with the
unperturbed one through the M4 engine.

What each milestone provides:

- **M1** (`v0.2.0-m1`):
  - `Rv32iCpu`: all 40 RV32I instructions at architectural fidelity (no pipeline), with
    every fetch and data access through memory;
  - `AddressBus`, sparse `Ram`, and a TX-only `SimpleUart`, over the fault-capable
    `mem.v1` protocol;
  - a host-side ELF32 loader for a checked subset of RISC-V executables;
  - the `m1-reference` platform.
- **M2** (`v0.3.0-m2`, [docs/releases/m2-exit-audit.md](docs/releases/m2-exit-audit.md)):
  - Zicsr, the machine CSRs, `MRET`, and machine external interrupts;
  - a level-sensitive `SimpleIrqController`;
  - `DmaBlockController` with DMA between RAM and `SimpleBlockMedia`, an abstract block
    store (`block.v0`, `irq.v0`);
  - the `m2-reference` platform.
- **M3** (`v0.4.0-m3`, [docs/releases/m3-exit-audit.md](docs/releases/m3-exit-audit.md)):
  - a documented U/S/M privilege subset with `medeleg` delegation, `SRET`, and Sv32
    translation (Svade: no hardware A/D updates, no TLB);
  - `ModeledKernel`, a Rust kernel model behind a memory-mapped gate: executable-table
    boot from storage, processes, frame allocation, FIFO scheduling with `sched_yield`,
    and a small Linux-numbered syscall subset (`write`, `exit`, `exit_group`,
    `sched_yield`, `getpid`);
  - the `m3-reference` platform.

  The CPU does not know the kernel: the kernel works only through memory accesses and
  the saved trap frame.
- **M4** (`v0.5.0-m4`, [docs/releases/m4-exit-audit.md](docs/releases/m4-exit-audit.md)):
  - `systemscope-verify`, which compares two executions at stable architectural
    boundaries (the `arch` stream and its profiles) and locates the first divergence by
    lockstep scan, stream compare, or checkpoint search;
  - structured state and trace diffs and relevant-predecessor slices at the divergence;
  - portable reproducer bundles that replay byte for byte on Linux and Windows, and their
    minimization to the latest covering checkpoints;
  - the Spike differential, a regression corpus, and source-mutant, fault, and Spike
    campaigns, all run through the engine.
- **M5** (`v0.6.0-m5`, [docs/releases/m5-exit-audit.md](docs/releases/m5-exit-audit.md)):
  - the `M5` CPU profile, with supervisor external interrupts delegated through
    `mideleg`, and `SimpleTimer`, a memory-mapped timer on the interrupt controller;
  - a preemptive modeled kernel: timer preemption, a blocking `blk_read` completed by
    interrupt, an idle loop, and a page shared by every process;
  - the `m5-reference` platform and its workload, with four planted races;
  - timing perturbations as recorded inputs: A, a latency and time-slice sweep; B, seeded
    per-message jitter; C, a seeded order of simultaneous events;
  - campaigns compared on timing-invariant streams, with schedule evidence, perturbation
    minimization, coverage reports, and reproducers that replay on Linux and Windows.

Every milestone keeps the M0 guarantees, checked against committed golden files: the
same digests on Linux and Windows, snapshots that restore exactly and portably at every
event, and observation that does not change results.

The CPU's behavior is checked against independent sources:
- its own unit and property tests;
- 40 `riscv-tests` `rv32ui` tests;
- Spike, retirement by retirement: rv32ui, generated and misaligned-access programs, and
  the directed M2 CSR, M3 privilege, M3 Sv32, and M5 supervisor external interrupt
  programs;
- 39 ACT4 RV32I tests with expected values from the Sail reference model, on the M1, M2,
  and M3 CPU profiles.

The modeled kernel is checked against pure oracles. All of this is external validation,
not a certification.

What SystemScope does not implement:
- the M, A, F, D, and C extensions, and misaligned loads and stores (they trap);
- CLINT, PLIC, the machine timer interrupt, and `WFI`;
- PMP, `MPRV`, ASIDs, a TLB, and hardware A/D updates;
- a filesystem, `fork`/`exec`, and memory-management syscalls.

The privileged support is the subset documented in [docs/m3-design.md](docs/m3-design.md)
§5. SystemScope does NOT claim conformance to Sm, Ss, or Sv32. Sm appears only in the
pinned ACT4/UDB adapter configuration, because that schema requires Sm-owned MXLEN.
Privileged ACT tests are disabled.

M0, the deterministic simulation kernel, is tagged `v0.1.0-m0`. More documents:
- designs and exit criteria: [docs/m0-design.md](docs/m0-design.md),
  [docs/m1-design.md](docs/m1-design.md), [docs/m2-design.md](docs/m2-design.md),
  [docs/m3-design.md](docs/m3-design.md), [docs/m4-design.md](docs/m4-design.md),
  [docs/m5-design.md](docs/m5-design.md), and the M6 draft [docs/m6-design.md](docs/m6-design.md);
- exit audits: [M2](docs/releases/m2-exit-audit.md), [M3](docs/releases/m3-exit-audit.md),
  [M4](docs/releases/m4-exit-audit.md), and [M5](docs/releases/m5-exit-audit.md);
- M1 release notes: [docs/releases/v0.2.0-m1.md](docs/releases/v0.2.0-m1.md);
- the overall plan: [plan.md](plan.md).

## Architecture

```text
contracts   (SystemScopeLabs/SystemsScope-contracts)   time, events, components, protocols (mem.v0, mem.v1, irq.v0, block.v0), snapshots, trace, observation
systemscope (this repository)
├─ runtime/              scheduler, topology elaboration, lifecycle, snapshots, trace sinks
├─ components/toy/       M0: ToyCpu, ToyDma, ToyBus, ToyMemory
├─ components/rv32i/     M1–M5: decode, execution, CSRs, privilege, Sv32, supervisor external interrupts, Rv32iCpu
├─ components/platform/  M1–M5: AddressBus, Ram, SimpleUart, SimpleIrqController, DmaBlockController, SimpleBlockMedia, SimpleTimer
├─ components/os/        M3–M5: ModeledKernel (gate, boot, processes, syscalls, preemption, blocking reads)
├─ elf/                  M1: host-side ELF32 loader; M3: user-executable parser and executable table
├─ reference/            builds m0-reference
├─ tests/acceptance/     M0 AT-1..AT-3, M1-A6..M1-A8, M2–M5 snapshot/golden suites, M4 verification, M5 campaigns; golden files in tests/golden
├─ tests/rv32/           m1/m2/m3/m5-reference builders, rv32ui fixtures, hello.elf, block_irq.elf, M3 and M5 firmware and user programs, Spike differential
├─ tests/act4/           the committed ACT4 RV32I corpus and its manifest
├─ tests/verification/   M4 and M5 expected streams, the regression corpus, coverage reports, equivalent mutants
├─ xtask/                bless, m1/m2/m3/m5-golden, m3/m5-reference, m4/m5-expected, m4/m5-mutants, m4/m5-repro, m5-coverage, corpus, rv32-fixtures, spike, act4
├─ verification/         systemscope-verify, the M4 verification & debugging engine
└─ visualizer/           (planned, M7+) the Visualizer / Interactive Debugger
```

Directories marked *planned* do not exist yet.

`systemscope` uses `contracts` from a sibling directory, and CI checks out the commit
pinned in `.github/actions/setup/action.yml`.

## Roadmap

| Milestone | Scope |
|---|---|
| **M0** (`v0.1.0-m0`) | Time, event queue, component contract, deterministic DES, Perfetto trace |
| **M1** (`v0.2.0-m1`) | RV32I CPU and RAM, bare-metal ELF execution, UART output |
| **M2** (`v0.3.0-m2`) | Interrupts, DMA, block storage (abstract SSD model) |
| **M3** (`v0.4.0-m3`) | Modeled OS backend: processes, syscalls, Sv32 virtual memory |
| **M4** (`v0.5.0-m4`) | Verification & Debugging Engine: compare executions at stable architectural boundaries, locate the first divergence, produce structured diagnostic evidence, and build portable reproducers |
| **M5** (`v0.6.0-m5`) | Timing Exploration: seeded timing-perturbation campaigns over CPU, interrupts, DMA, storage, and OS, compared through the M4 engine, with `arch` coverage and a wider reference workload |
| M6 (in progress) | Systematic Schedule Exploration: a bounded search over the event orderings the model admits, with schedule coverage and minimized, reproducible failing schedules |
| M7 (planned) | SystemScope Visualizer / Interactive Debugger: topology, timeline, state, step, step back, seek, breakpoint, filter, plus views of M4 divergences, reproducers, and M6 schedules, built on time-travel queries, a CLI, and Perfetto export that come first |
| M8 (planned) | Native guest OS backend: a C/assembly tiny kernel |
| M9 (planned) | SystemVerilog CPU backend via Verilator |

M0–M5 are complete ([M4 exit audit](docs/releases/m4-exit-audit.md),
[M5 exit audit](docs/releases/m5-exit-audit.md)). M6 is in progress and M7–M9 are not implemented.
They are described in [plan.md](plan.md) §11, M4 in the design
[docs/m4-design.md](docs/m4-design.md), and M5 in [docs/m5-design.md](docs/m5-design.md). The SystemVerilog backend was planned as M5, moved
to M8 after M4, and to M9 after M5, when Schedule Exploration became M6 and the native kernel
moved to M8. The Visualizer was first planned as M4 and moved to M7, with its scope unchanged.

## Build and test

Clone both repositories side by side, with `contracts` at the commit CI pins (the `ref`
in `.github/actions/setup/action.yml`). The workspace reads `../contracts` as a path
dependency, so `Cargo.lock` cannot pin it; a change that moves the pin updates that `ref`
in the same pull request.

```sh
git clone https://github.com/SystemScopeLabs/SystemScope.git systemscope
git clone https://github.com/SystemScopeLabs/SystemsScope-contracts.git contracts
git -C contracts checkout "$(sed -n 's/^ *ref: //p' systemscope/.github/actions/setup/action.yml)"
cd systemscope
```

The toolchain is pinned in `rust-toolchain.toml`. The tests run under
[cargo-nextest](https://nexte.st), and the checks in [CONTRIBUTING.md](CONTRIBUTING.md)
also use cargo-machete and cargo-deny:

```sh
cargo install --locked cargo-nextest cargo-machete cargo-deny
```

Then run:

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo nextest run --workspace --locked --no-fail-fast
cargo test --workspace --doc --locked
```

The checks that need no external tool run on the committed files:

```sh
cargo xtask rv32-fixtures verify
cargo xtask m1-golden verify
cargo xtask m2-golden verify
cargo xtask m3-golden verify
cargo xtask m3-reference verify
cargo xtask m5-golden verify
cargo xtask m5-reference verify
cargo xtask m4-expected verify
cargo xtask m5-expected verify
cargo xtask m5-coverage verify
cargo xtask corpus replay
cargo xtask act4 verify
cargo xtask act4 run
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the acceptance tests, the golden-file policy,
the fixtures, the Spike differential, and the ACT4 corpus.

## License

SystemScope is licensed under the [MIT License](LICENSE). The committed third-party test
fixtures keep their upstream licenses, which sit beside them:
[riscv-tests](tests/rv32/fixtures/LICENSE.riscv-tests),
[riscv-test-env](tests/rv32/env/LICENSE.riscv-test-env), and
[riscv-arch-test](tests/act4/fixtures/LICENSE.riscv-arch-test).
