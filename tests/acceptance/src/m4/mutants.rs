//! Source-mutant validation (`docs/m4-design.md` §25.2): the frozen targets, the
//! cargo-mutants run of each against the source-mutant case
//! ([`super::expected::judge`]), and the summary of its outcomes.
//!
//! Every generated mutant must be detected: `Diverged` (the locator equal to the naive
//! oracle), `AuxiliaryDivergence`, `BackendFailed`, or a crash or hang of the mutated
//! side before the stop rule. A missed mutant must be listed in [`EQUIVALENTS`] with the
//! reason it is equivalent, and every listed mutant must be missed. The list matches by
//! [`key`], so a moved line stays matched; mutants sharing a key are matched by count.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde_json::Value as Json;

use super::expected::{DETECTED, ORACLE_MISMATCH};
use crate::m5::expected::DETECTED as M5_DETECTED;

/// The equivalent mutants: blocks of `#` comment lines, the reason, followed by one
/// [`key`] per mutant, repeated when several mutants share it.
pub const EQUIVALENTS: &str = "tests/verification/equivalent-mutants.txt";

/// The test cargo-mutants runs for every M4 mutant: [`super::expected::judge`].
pub const TEST: [&str; 4] = ["--test", "m4_expected", "-E", "test(=source_mutant_case)"];

/// The test cargo-mutants runs for every M5 mutant: [`crate::m5::expected::judge`].
pub const M5_TEST: [&str; 4] = ["--test", "m5_expected", "-E", "test(=source_mutant_case)"];

/// A frozen source-mutation class and its target functions (§25.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    /// The short name: the CI matrix entry and the output directory.
    pub name: &'static str,
    /// The §25.2 class.
    pub class: &'static str,
    /// The mutated package.
    pub package: &'static str,
    /// The file holding the functions.
    pub file: &'static str,
    /// The functions, as cargo-mutants names them.
    pub functions: &'static [&'static str],
    /// The source-mutant case: [`TEST`] or [`M5_TEST`].
    pub test: [&'static str; 4],
}

impl Target {
    /// The regex selecting exactly this target's mutants by name.
    pub fn re(&self) -> String {
        format!(r"(in |replace )({})\b", self.functions.join("|"))
    }

    /// Whether [`Target::re`] matches the mutant `name`. cargo-mutants 27.1 applies
    /// neither `-F` nor `-E` to a struct field deletion, so a run also holds those of
    /// the file's other functions, and the summary keeps only the target's own.
    pub fn selects(&self, name: &str) -> bool {
        self.functions.iter().any(|f| {
            ["in ", "replace "].iter().any(|prefix| {
                let needle = format!("{prefix}{f}");
                name.match_indices(&needle).any(|(i, _)| {
                    !name[i + needle.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
                })
            })
        })
    }

    /// cargo-mutants' arguments for this target, writing into `out`. The baseline is
    /// skipped: cargo-mutants would test only the mutated package there, so the caller
    /// runs the case unmutated first. The repository's mutants configuration is not read:
    /// every operator applies.
    pub fn args(&self, out: &str) -> Vec<String> {
        let mut args: Vec<String> = [
            "mutants",
            "--no-config",
            "--in-place",
            "--no-shuffle",
            "--baseline=skip",
            "--timeout",
            "300",
            "--test-tool",
            "nextest",
            "--test-package",
            "systemscope-acceptance",
            "-f",
            self.file,
            "-F",
        ]
        .map(str::to_owned)
        .into();
        args.push(self.re());
        args.extend(["-o".to_owned(), out.to_owned(), "--".to_owned()]);
        args.extend(self.test.map(str::to_owned));
        args
    }
}

/// The nine targets of §25.2. Where a frozen function only dispatches, its result is
/// computed by private helpers that nothing else calls, and those are part of the target
/// (§30.7): `op_imm`, `shift`, and `op_reg` for `execute_alu`, `taken` for
/// `execute_control`, and `complete_load` and `complete_store` for `complete_memory`.
pub const TARGETS: [Target; 9] = [
    Target {
        name: "alu",
        class: "ALU result",
        package: "systemscope-rv32i",
        file: "components/rv32i/src/execute.rs",
        functions: &["execute_alu", "op_imm", "shift", "op_reg"],
        test: TEST,
    },
    Target {
        name: "control",
        class: "control flow",
        package: "systemscope-rv32i",
        file: "components/rv32i/src/execute.rs",
        functions: &["execute_control", "taken"],
        test: TEST,
    },
    Target {
        name: "memory",
        class: "load and store completion",
        package: "systemscope-rv32i",
        file: "components/rv32i/src/memory.rs",
        functions: &["complete_memory", "complete_load", "complete_store"],
        test: TEST,
    },
    Target {
        name: "commit",
        class: "retirement record fields",
        package: "systemscope-rv32i",
        file: "components/rv32i/src/cpu.rs",
        functions: &["Rv32iCpu::commit_fields"],
        test: TEST,
    },
    Target {
        name: "exception",
        class: "exception delivery",
        package: "systemscope-rv32i",
        file: "components/rv32i/src/privilege.rs",
        functions: &["M3State::take_exception"],
        test: TEST,
    },
    Target {
        name: "sret",
        class: "privilege return",
        package: "systemscope-rv32i",
        file: "components/rv32i/src/privilege.rs",
        functions: &["M3State::sret"],
        test: TEST,
    },
    Target {
        name: "sv32",
        class: "Sv32 translation",
        package: "systemscope-rv32i",
        file: "components/rv32i/src/sv32.rs",
        functions: &["step", "sv32_translate"],
        test: TEST,
    },
    Target {
        name: "syscall",
        class: "syscall dispatch",
        package: "systemscope-os",
        file: "components/os/src/procop.rs",
        functions: &["Model::syscall"],
        test: TEST,
    },
    Target {
        name: "schedule",
        class: "scheduling",
        package: "systemscope-os",
        file: "components/os/src/process.rs",
        functions: &["Processes::schedule_next", "Processes::yield_current"],
        test: TEST,
    },
];

/// The M5 targets (`docs/m5-design.md` §21): perturbation B's draw and its application
/// to a send, perturbation C's rank and the tied sequence, the kernel's preemption and
/// timer path, its block requests, and blocking and waking. A's latency and slice reach
/// the platform through its builder, which is not a target.
pub const M5_TARGETS: [Target; 8] = [
    Target {
        name: "jitter",
        class: "jitter draw",
        package: "systemscope-runtime",
        file: "runtime/src/jitter.rs",
        functions: &["Jitter::draw"],
        test: M5_TEST,
    },
    Target {
        name: "send",
        class: "jitter application",
        package: "systemscope-runtime",
        file: "runtime/src/runtime.rs",
        functions: &["Ctx<'_>::try_send"],
        test: M5_TEST,
    },
    Target {
        name: "ties",
        class: "tie rank",
        package: "systemscope-runtime",
        file: "runtime/src/ties.rs",
        functions: &["Ties::rank"],
        test: M5_TEST,
    },
    Target {
        name: "sequence",
        class: "tied sequence",
        package: "systemscope-runtime",
        file: "runtime/src/scheduler.rs",
        functions: &["Scheduler<T>::schedule"],
        test: M5_TEST,
    },
    Target {
        name: "preempt",
        class: "preemption decision",
        package: "systemscope-os",
        file: "components/os/src/interrupts.rs",
        functions: &["Model::decide_m5", "Model::next_source", "Model::idle_op"],
        test: M5_TEST,
    },
    Target {
        name: "advance",
        class: "interrupt handling and timer",
        package: "systemscope-os",
        file: "components/os/src/interrupts.rs",
        functions: &["Model::advance_m5"],
        test: M5_TEST,
    },
    Target {
        name: "request",
        class: "block requests",
        package: "systemscope-os",
        file: "components/os/src/interrupts.rs",
        functions: &[
            "Model::blk_read",
            "Model::submit",
            "Model::complete_request",
            "Model::finish",
        ],
        test: M5_TEST,
    },
    Target {
        name: "block",
        class: "blocking and waking",
        package: "systemscope-os",
        file: "components/os/src/process.rs",
        functions: &["Processes::block_current", "Processes::wake"],
        test: M5_TEST,
    },
];

/// The target named `name`, of M4 or M5.
pub fn target(name: &str) -> Option<&'static Target> {
    TARGETS.iter().chain(&M5_TARGETS).find(|t| t.name == name)
}

/// What became of one mutant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fate {
    /// The case found it; the text is what [`super::expected::judge`] reported after
    /// [`DETECTED`]: `Diverged at …`, `AuxiliaryDivergence in …`, or `BackendFailed: …`.
    Detected(String),
    /// The test failed without a verdict: the mutated side panicked.
    Crashed,
    /// The test did not finish within the timeout.
    Hung,
    /// The mutant does not build.
    Unviable,
    /// The case agrees: equivalent, or a gap.
    Missed,
    /// The locator and the naive oracle disagree: an engine bug.
    OracleMismatch(String),
}

impl Fate {
    /// Whether the mutant counts as detected (§25.2).
    pub fn detected(&self) -> bool {
        matches!(self, Fate::Detected(_) | Fate::Crashed | Fate::Hung)
    }
}

/// One mutant's name, as cargo-mutants prints it, and its fate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mutant {
    /// `file:line:column: description`.
    pub name: String,
    /// Its fate.
    pub fate: Fate,
}

/// Reads the mutants of a cargo-mutants output directory `out` (holding `mutants.out`),
/// in its order, each fate from its outcome and, for a caught mutant, its log.
pub fn read_outcomes(out: &Path) -> Result<Vec<Mutant>, String> {
    let dir = out.join("mutants.out");
    let path = dir.join("outcomes.json");
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let json: Json = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let outcomes = json["outcomes"]
        .as_array()
        .ok_or_else(|| format!("{}: no outcomes", path.display()))?;
    let mut mutants = Vec::new();
    for o in outcomes {
        let Some(name) = o["scenario"]["Mutant"]["name"].as_str() else {
            continue;
        };
        let fate = match o["summary"].as_str() {
            Some("CaughtMutant") => {
                let log = o["log_path"]
                    .as_str()
                    .ok_or("a caught mutant without a log")?;
                let log = dir.join(log);
                let text =
                    fs::read_to_string(&log).map_err(|e| format!("{}: {e}", log.display()))?;
                caught(&text)
            }
            Some("MissedMutant") => Fate::Missed,
            Some("Timeout") => Fate::Hung,
            Some("Unviable") => Fate::Unviable,
            other => return Err(format!("{name}: unexpected outcome {other:?}")),
        };
        mutants.push(Mutant {
            name: name.to_owned(),
            fate,
        });
    }
    Ok(mutants)
}

/// A caught mutant's fate from its log.
pub fn caught(log: &str) -> Fate {
    let after = |marker: &str| {
        log.lines()
            .find_map(|l| l.split_once(marker).map(|(_, rest)| rest.trim().to_owned()))
    };
    if let Some(why) = after(ORACLE_MISMATCH) {
        return Fate::OracleMismatch(why);
    }
    match after(DETECTED).or_else(|| after(M5_DETECTED)) {
        Some(what) => Fate::Detected(what),
        None => Fate::Crashed,
    }
}

/// A mutant's name without its line and column: `file: description`.
pub fn key(name: &str) -> String {
    let number = |s: &str| s.parse::<u32>().is_ok();
    match name.splitn(4, ':').collect::<Vec<_>>()[..] {
        [file, line, column, what] if number(line) && number(column) => format!("{file}:{what}"),
        _ => name.to_owned(),
    }
}

/// One listed equivalent mutant and its reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Equivalent {
    /// The mutant's [`key`].
    pub name: String,
    /// Why it is equivalent.
    pub reason: String,
}

/// Parses [`EQUIVALENTS`]: every mutant must follow a reason.
pub fn parse_equivalents(text: &str) -> Result<Vec<Equivalent>, String> {
    let mut out: Vec<Equivalent> = Vec::new();
    let mut reason = String::new();
    let mut in_comment = false;
    for (i, line) in text.lines().enumerate() {
        let line = line.trim_end();
        if let Some(c) = line.strip_prefix('#') {
            if !in_comment {
                reason.clear();
            }
            in_comment = true;
            if !reason.is_empty() {
                reason.push(' ');
            }
            reason.push_str(c.trim());
            continue;
        }
        in_comment = false;
        if line.is_empty() {
            reason.clear();
            continue;
        }
        if reason.is_empty() {
            return Err(format!("line {}: {line} has no reason", i + 1));
        }
        out.push(Equivalent {
            name: line.to_owned(),
            reason: reason.clone(),
        });
    }
    Ok(out)
}

/// Every violation of §25.2 in `runs`, each target's mutants: an oracle mismatch, a
/// missed mutant not listed as equivalent, or a listed one of a run target not missed.
pub fn violations(runs: &[(&Target, Vec<Mutant>)], equivalents: &[Equivalent]) -> Vec<String> {
    let mut errors = Vec::new();
    for (t, mutants) in runs {
        if mutants.is_empty() {
            errors.push(format!("{}: no mutants", t.name));
        }
        for m in mutants {
            if let Fate::OracleMismatch(why) = &m.fate {
                errors.push(format!("{}: {why}", m.name));
            }
        }
        let ran = |name: &str| {
            name.starts_with(t.file)
                && t.functions.iter().any(|f| {
                    name.ends_with(&format!(" in {f}")) || name.contains(&format!(" {f} -> "))
                })
        };
        let listed_here = equivalents.iter().filter(|e| ran(&e.name));
        let mut keys: BTreeSet<String> = listed_here.map(|e| e.name.clone()).collect();
        keys.extend(mutants.iter().map(|m| key(&m.name)));
        for k in keys {
            let listed = equivalents.iter().filter(|e| e.name == k).count();
            let same: Vec<&Mutant> = mutants.iter().filter(|m| key(&m.name) == k).collect();
            let missed: Vec<&str> = same
                .iter()
                .filter(|m| m.fate == Fate::Missed)
                .map(|m| m.name.as_str())
                .collect();
            if missed.len() > listed {
                errors.push(format!(
                    "{k}: missed, and not listed as equivalent ({listed} listed, {} missed: {})",
                    missed.len(),
                    missed.join(", ")
                ));
            } else if same.len() < listed {
                errors.push(format!("{k}: listed as equivalent, but not generated"));
            } else if missed.len() < listed {
                let fates: Vec<String> = same
                    .iter()
                    .filter(|m| m.fate != Fate::Missed)
                    .map(|m| format!("{}: {:?}", m.name, m.fate))
                    .collect();
                errors.push(format!(
                    "{k}: listed as equivalent, but {}",
                    fates.join(", ")
                ));
            }
        }
    }
    errors
}

/// The Markdown summary: per target, the counts, then every mutant and its fate. An M5
/// mutant detected only on a perturbed run or by the tie order counts as perturbed.
pub fn render(runs: &[(&Target, Vec<Mutant>)]) -> String {
    let count = |ms: &[Mutant], f: fn(&Fate) -> bool| ms.iter().filter(|m| f(&m.fate)).count();
    let mut o = String::from(
        "| Target | Class | Generated | Diverged | Auxiliary | Failed | Perturbed | Crashed | Hung | Unviable | Missed |\n\
         |---|---|---|---|---|---|---|---|---|---|---|\n",
    );
    for (t, ms) in runs {
        let starts = |m: &Mutant, p: &str| matches!(&m.fate, Fate::Detected(w) if w.starts_with(p));
        let by = |p: &str| ms.iter().filter(|m| starts(m, p)).count();
        o.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            t.name,
            t.class,
            ms.len(),
            by("Diverged"),
            by("AuxiliaryDivergence"),
            by("BackendFailed"),
            by("PerturbedDivergence") + by("TieOrder"),
            count(ms, |f| *f == Fate::Crashed),
            count(ms, |f| *f == Fate::Hung),
            count(ms, |f| *f == Fate::Unviable),
            count(ms, |f| *f == Fate::Missed),
        ));
    }
    for (t, ms) in runs {
        o.push_str(&format!("\n### {}\n\n", t.name));
        for m in ms {
            let fate = match &m.fate {
                Fate::Detected(w) => w.clone(),
                f => format!("{f:?}"),
            };
            o.push_str(&format!("- `{}`: {fate}\n", m.name));
        }
    }
    o
}
