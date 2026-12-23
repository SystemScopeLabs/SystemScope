//! M6.4's campaigns (`docs/m6-design.md` §23.9): the search on `m5-reference`, unpatched
//! or with one race planted, under the frozen bounds, to its first finding.

use systemscope_contracts::event::Phase;
use systemscope_runtime::jitter::LinkSet;
use systemscope_runtime::script::Script;
use systemscope_runtime::search::Bounds;
use systemscope_rv32::m5ref;
use systemscope_rv32::perturb::Perturbation;
use systemscope_verify::case::InputVariant;
use systemscope_verify::error::EngineError;
use systemscope_verify::runtime::RuntimeBackend;
use systemscope_verify::search::{Class, Conflicts, Params, Search, Store, StoreParams, Target};

use crate::m5::Fixture;
use crate::m5::campaign::{Subject, record, the_plan};
use crate::m5::races::Race;
use crate::m5::verify::{JITTER_LINKS, config, defective_backend, defective_config, scenario};

/// `B`, the scripts per round.
pub const ROUND: usize = 8;
/// The runs one subject's search takes: within §23.9's 6,000, and what a 6-hour CI job
/// holds, a count so that every machine runs the same scripts (§23.11).
pub const RUNS: u64 = 3_000;
/// A checkpoint per slice of 8,000 cycles.
const INTERVAL: u64 = 80_000_000;
/// The most encoded bytes of checkpoints and observations kept between rounds.
const MEMORY: usize = 1 << 30;

/// The bounds frozen at M6.3 (§9.1).
pub fn bounds() -> Bounds {
    Bounds {
        deviations: 2,
        delay: 2,
        shift: 8000,
        scope: LinkSet::of(&JITTER_LINKS),
        asynchronous: vec![m5ref::TIMER.0],
        observer: Some((m5ref::CPU.0, Phase::Commit)),
    }
}

/// The first script that did not agree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// Its place among the runs.
    pub run: usize,
    /// The script.
    pub script: Script,
    /// How it compared.
    pub class: Class,
}

/// Where a search stands after a round.
#[derive(Clone, Copy, Debug)]
pub struct Progress {
    /// The rounds run.
    pub rounds: u64,
    /// The scripts run.
    pub taken: u64,
    /// The listed children whose score is still above 0: they run before any other.
    pub scored: usize,
    /// The place the first cursor reads next, among its parent's children.
    pub place: usize,
    /// The orders covered.
    pub covered: usize,
}

/// What one subject's search did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The scripts run.
    pub taken: u64,
    /// The shifts dropped as an earlier sibling's preemption point.
    pub folded: u64,
    /// Whether no script within the bounds is left.
    pub exhausted: bool,
    /// The frontier left: the scripts found and not run (§9.1).
    pub waiting: usize,
    /// The first finding; the search stops after its round.
    pub finding: Option<Finding>,
}

/// Searches `subject` until its first finding, `runs` runs, or its bounds are exhausted,
/// calling `progress` after each round.
pub fn search(
    fixture: &Fixture,
    subject: Subject,
    runs: u64,
    threads: usize,
    mut progress: impl FnMut(Progress),
) -> Result<Outcome, EngineError> {
    let (input, defect) = match subject.0 {
        None => (InputVariant::None, None),
        Some(race) => (
            race.variant(&fixture.disk)
                .unwrap_or_else(|e| panic!("{}: {e}", race.name())),
            race.defect(),
        ),
    };
    let scripted = |script: Script| Perturbation {
        script: Some(script),
        ..Perturbation::default()
    };
    let header = m5ref::build(
        &fixture.firmware,
        &fixture.disk,
        &defective_config(&scripted(Script::default()), None),
    )
    .expect("m5-reference builds")
    .trace_header();
    let guide = Conflicts::new(bounds(), &header);
    let adapter = |script: &Script| -> RuntimeBackend {
        defective_backend(fixture, &scripted(script.clone()), defect)
    };
    let target = Target {
        scenario: scenario(fixture),
        input,
        config: config(),
        plan: the_plan(fixture),
        reference: record(fixture, subject, &Perturbation::default()),
        adapter: &adapter,
        guide: &guide,
    };
    let params = Params {
        bounds: bounds(),
        round: ROUND,
        runs,
    };
    let mut search = Search::new(params, Script::default());
    let mut store = Store::default();
    let store_params = StoreParams {
        interval: INTERVAL,
        memory: MEMORY,
    };
    let mut finding = None;
    while finding.is_none() && !search.done() {
        let first = search.explored.len();
        search.round(&target, &mut store, store_params, threads)?;
        finding = (first..)
            .zip(&search.explored[first..])
            .find(|(_, e)| matches!(e.class, Class::Diverged(_) | Class::Failed(_)))
            .map(|(run, e)| Finding {
                run,
                script: e.script.clone(),
                class: e.class.clone(),
            });
        progress(Progress {
            rounds: search.rounds,
            taken: search.taken,
            scored: search
                .frontier
                .iter()
                .filter(|e| search.score(&guide, e) > 0)
                .count(),
            place: search.cursors.first().map_or(0, |c| c.next),
            covered: search.coverage.len(),
        });
    }
    Ok(Outcome {
        taken: search.taken,
        folded: search.folded,
        exhausted: search.exhausted(),
        waiting: search.waiting(),
        finding,
    })
}

/// Every subject a campaign runs.
pub const SUBJECTS: [Subject; 8] = [
    Subject(None),
    Subject(Some(Race::R1)),
    Subject(Some(Race::R2)),
    Subject(Some(Race::R3)),
    Subject(Some(Race::R5)),
    Subject(Some(Race::R6)),
    Subject(Some(Race::R7)),
    Subject(Some(Race::R8)),
];

/// Whether the search itself must find `subject` (§23.9).
pub fn required(subject: Subject) -> bool {
    matches!(
        subject.0,
        Some(Race::R1 | Race::R2 | Race::R3 | Race::R5 | Race::R8)
    )
}
