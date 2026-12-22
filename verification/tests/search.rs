//! The search driver (`docs/m6-design.md` §9.9) on the two-counter fixture: it runs the
//! tree once each, and its results do not depend on threads, the store, or forks.

mod common;

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{config, counters, id, pair_backend, pair_scenario, profile, scenario};
use std::collections::BTreeMap;
use systemscope_contracts::canonical::{DecodeError, Decoder, Encoder};
use systemscope_contracts::component::{
    Component, Delivered, InitContext, PortId, PortSpec, Role, SimContext,
};
use systemscope_contracts::error::SimError;
use systemscope_contracts::event::{Phase, ScheduleWhen};
use systemscope_contracts::protocol::mem::{self, MemMsg, TxnId};
use systemscope_contracts::snapshot::{RestoreError, SnapshotReader, SnapshotWriter};
use systemscope_contracts::time::{ClockDomainId, Frequency, Rounding, SimulationClock, Tick};
use systemscope_contracts::topology::LinkLatency;
use systemscope_contracts::trace::TraceRecord;
use systemscope_runtime::choice::{BranchPoint, ChoiceError, Recording as Choices, Step};
use systemscope_runtime::jitter::LinkSet;
use systemscope_runtime::orders::{Order, OrderReader, Reach, Source};
use systemscope_runtime::runtime::{Runtime, SessionConfig};
use systemscope_runtime::script::{EventId, Origin, Script};
use systemscope_runtime::search::{Bounds, Child, Children, PreemptionPoint};
use systemscope_runtime::topology::TopologyBuilder;
use systemscope_verify::backend::{Backend, Side, run};
use systemscope_verify::case::Scenario;
use systemscope_verify::case::{BackendRunConfig, InputVariant};
use systemscope_verify::compare::{StreamResult, Verdict, compare_recordings};
use systemscope_verify::error::EngineError;
use systemscope_verify::profile::{Plan, plan};
use systemscope_verify::runtime::RuntimeBackend;
use systemscope_verify::search::{
    Class, Conflicts, Guide, Params, Reader, Search, Store, StoreParams, Target, Unguided,
};

/// The children of a run, in the order a search takes them.
fn ordered(
    script: &Script,
    last: Option<BranchPoint>,
    rec: &Choices,
    bounds: &Bounds,
) -> Result<Vec<Child>, ChoiceError> {
    let kids = Children::new(script, last, rec, bounds)?;
    Ok((0..kids.len()).filter_map(|i| kids.nth(i)).collect())
}

fn the_plan() -> Plan {
    let support = pair_backend(Script::default()).support();
    plan(&profile(), &support, &support).unwrap()
}

fn adapter(script: &Script) -> RuntimeBackend {
    pair_backend(script.clone())
}

/// `script`'s whole recording, from init, under `config`.
fn recorded(script: &Script, config: BackendRunConfig) -> systemscope_verify::compare::Recording {
    let mut b = adapter(script);
    let side = Side {
        backend: &mut b,
        input: InputVariant::None,
        config,
    };
    run(&the_plan(), &pair_scenario(), side)
}

fn target<G>(guide: &G, config: BackendRunConfig) -> Target<'_, G> {
    Target {
        scenario: pair_scenario(),
        input: InputVariant::None,
        config,
        plan: the_plan(),
        reference: recorded(&Script::default(), config),
        adapter: &adapter,
        guide,
    }
}

fn picks(deviations: usize) -> Bounds {
    Bounds {
        deviations,
        delay: 0,
        shift: 0,
        scope: LinkSet::default(),
        asynchronous: Vec::new(),
        observer: None,
    }
}

/// Picks, and shifts of `±1..=shift` cycles of the first counter's wakes.
fn mixed(deviations: usize, shift: u64) -> Bounds {
    Bounds {
        shift,
        asynchronous: vec![0],
        ..picks(deviations)
    }
}

fn params(bounds: Bounds, round: usize, runs: u64) -> Params {
    Params {
        bounds,
        round,
        runs,
    }
}

const NO_FORKS: StoreParams = StoreParams {
    interval: 0,
    memory: 0,
};

/// Every script of the tree below `script`, from runs from init stepped by hand, with
/// whether the runtime classified its new deviation a duplicate; duplicates are not
/// extended.
fn tree(script: Script, last: Option<BranchPoint>, bounds: &Bounds, out: &mut Vec<(Script, bool)>) {
    let (b, rec) = stepped(&script);
    let flagged = b.runtime().unwrap().script().unwrap().duplicates();
    let duplicate = last.is_some_and(|l| flagged.contains(&l.id));
    out.push((script.clone(), duplicate));
    if duplicate {
        return;
    }
    for child in ordered(&script, last, &rec, bounds).unwrap() {
        tree(child.script, Some(child.branch), bounds, out);
    }
}

/// `script`'s run from init, stepped by hand to its stop.
fn stepped(script: &Script) -> (RuntimeBackend, Choices) {
    let mut b = adapter(script);
    b.start(&pair_scenario(), &InputVariant::None, &config(), &profile())
        .unwrap();
    let mut rec = Choices::after_init(b.runtime().unwrap());
    while !b.finished().unwrap() {
        let before = rec.steps.len();
        b.step_recorded(&mut rec).unwrap();
        // A step that records nothing would loop here.
        assert!(rec.steps.len() > before);
    }
    rec.stop(b.runtime().unwrap()).unwrap();
    (b, rec)
}

/// Scripts as a set, by their debug form.
fn set(scripts: &[Script]) -> BTreeSet<String> {
    scripts.iter().map(|s| format!("{s:?}")).collect()
}

fn order<I>(search: &Search<I>) -> Vec<Script> {
    search.explored.iter().map(|e| e.script.clone()).collect()
}

/// The scripts and duplicates of `mixed(2, 2)`, a committed expectation.
const EXPECTED_SCRIPTS: usize = 1337;
const EXPECTED_DUPLICATES: usize = 265;

#[test]
fn the_driver_runs_every_script_of_the_tree_once_and_judges_it() {
    let bounds = mixed(2, 2);
    let mut search = Search::new(params(bounds.clone(), 5, u64::MAX), Script::default());
    search
        .run(
            &target(&Unguided, config()),
            &mut Store::default(),
            NO_FORKS,
            2,
        )
        .unwrap();
    assert!(search.exhausted());
    let mut expected = Vec::new();
    tree(Script::default(), None, &bounds, &mut expected);
    let scripts: Vec<Script> = expected.iter().map(|e| e.0.clone()).collect();
    let duplicates = expected.iter().filter(|e| e.1).count();
    assert_eq!(
        (expected.len(), duplicates),
        (EXPECTED_SCRIPTS, EXPECTED_DUPLICATES)
    );
    let ran = order(&search);
    assert_eq!(ran.len(), expected.len());
    assert_eq!(set(&ran), set(&scripts));
    // Depth first, and the root's children in the search's order, unguided.
    let depths: Vec<_> = ran.iter().map(Script::deviations).collect();
    assert!(depths.is_sorted(), "{depths:?}");
    let (_, rec) = stepped(&Script::default());
    let first: Vec<_> = ordered(&Script::default(), None, &rec, &bounds)
        .unwrap()
        .into_iter()
        .map(|c| c.script)
        .collect();
    assert_eq!(ran[1..=first.len()], first[..]);
    let reference = recorded(&Script::default(), config());
    for e in &search.explored {
        let (_, duplicate) = expected.iter().find(|x| x.0 == e.script).unwrap();
        if *duplicate {
            assert_eq!(e.class, Class::Duplicate, "{:?}", e.script);
            continue;
        }
        let class =
            match compare_recordings(&the_plan(), &reference, &recorded(&e.script, config()))
                .unwrap()
            {
                Verdict::Compared(c) => match c.primary {
                    StreamResult::Agree { .. } => Class::Agreed,
                    StreamResult::Diverged { ordinal, .. } => Class::Diverged(ordinal),
                },
                Verdict::Incomparable(_) => unreachable!(),
            };
        assert_eq!(e.class, class, "{:?}", e.script);
        assert!(!e.truncated);
    }
    assert_eq!(search.explored[0].class, Class::Agreed);
    assert_eq!(search.overshoot(), 0);
}

/// Counts each component's events: an event covers its component's count `n`, and
/// `100 + n` if it is the first of its tick, else `200 + n`, each with weight `n`. A
/// child's candidates are both for each wake its deviation moves that the parent
/// dispatched, so a pick offers the picked event's and the default's. Its counts and the
/// last tick are state across event boundaries.
struct Counts;

#[derive(Default)]
struct CountReader {
    counts: [u64; 2],
    last: Option<u64>,
}

impl Guide for Counts {
    type Item = (u32, u64);
    fn traced(&self) -> bool {
        true
    }
    fn reader(&self) -> Box<dyn Reader<(u32, u64)>> {
        Box::new(CountReader::default())
    }
    fn weight(&self, item: &(u32, u64)) -> u64 {
        item.1 % 100
    }
    fn encode(&self, item: &(u32, u64), e: &mut Encoder) {
        e.u32(item.0);
        e.u64(item.1);
    }
    fn decode(&self, d: &mut Decoder<'_>) -> Result<(u32, u64), DecodeError> {
        Ok((d.u32()?, d.u64()?))
    }
    fn candidates(
        &self,
        children: &mut dyn Iterator<Item = Child>,
        parent: &Choices,
    ) -> Result<Vec<Vec<(u32, u64)>>, String> {
        let offered = |child: Child| {
            moved(&child)
                .into_iter()
                .filter(|&id| parent.steps.iter().any(|s| s.event.id == Some(id)))
                .flat_map(|id| match id {
                    // A counter's `n`-th event is its wake `n - 1`: one is pending at a time.
                    EventId::Wake { component, ordinal } => {
                        vec![(component, 101 + ordinal), (component, 201 + ordinal)]
                    }
                    EventId::Msg { .. } => Vec::new(),
                })
                .collect()
        };
        Ok(children.map(offered).collect())
    }
}

/// The events a child's new deviation moves: the delayed message, the shifted wake, or
/// the picked event and the default.
fn moved(child: &Child) -> Vec<EventId> {
    let id = child.branch.id;
    if child.branch.kind != 0 {
        return vec![id];
    }
    let picked = child
        .script
        .picks
        .iter()
        .find(|(default, _)| *default == id)
        .and_then(|(_, events)| events.last())
        .copied();
    picked.into_iter().chain([id]).collect()
}

impl Reader<(u32, u64)> for CountReader {
    fn read(
        &mut self,
        step: &Step,
        _: &[(u64, Origin)],
        records: &[TraceRecord],
        covered: &mut BTreeSet<(u32, u64)>,
    ) -> Result<(), String> {
        assert!(records.iter().any(|r| r.kind == "t.step"));
        let c = step.event.target.0;
        self.counts[c as usize] += 1;
        let n = self.counts[c as usize];
        covered.insert((c, n));
        let tick = step.event.key.tick.0;
        let first = self.last != Some(tick);
        covered.insert((c, if first { 100 } else { 200 } + n));
        self.last = Some(tick);
        Ok(())
    }
    fn save(&self) -> Vec<u8> {
        let last = self.last.unwrap_or(u64::MAX);
        [self.counts[0], self.counts[1], last]
            .iter()
            .flat_map(|c| c.to_le_bytes())
            .collect()
    }
    fn load(&mut self, state: &[u8]) -> Result<(), String> {
        let words: Vec<u64> = state
            .chunks(8)
            .map(|c| c.try_into().map(u64::from_le_bytes))
            .collect::<Result<_, _>>()
            .map_err(|_| "8-byte words")?;
        let [a, b, last] = words[..] else {
            return Err(format!("{} words", words.len()));
        };
        self.counts = [a, b];
        self.last = (last != u64::MAX).then_some(last);
        Ok(())
    }
}

/// Runs a search round by round, checking the store's budget after each.
fn searched<G: Guide>(guide: &G, p: Params, store: StoreParams, threads: usize) -> Search<G::Item> {
    let target = target(guide, config());
    let mut search = Search::new(p, Script::default());
    let mut s = Store::default();
    let mut kept = 0;
    while !search.done() {
        let taken = search.taken;
        search.round(&target, &mut s, store, threads).unwrap();
        assert!(search.taken - taken <= search.params.round as u64);
        assert!(s.bytes() <= store.memory, "{}", s.bytes());
        kept += s.kept().count();
    }
    if store.interval > 0 && store.memory > 0 {
        assert!(kept > 0);
    }
    search
}

#[test]
fn results_do_not_depend_on_threads_the_store_or_forks() {
    let stores = [
        NO_FORKS,
        StoreParams {
            interval: 1000,
            memory: usize::MAX,
        },
        StoreParams {
            interval: 3000,
            memory: usize::MAX,
        },
        // Room for a run's observations and a few checkpoints: eviction decides which forks
        // happen.
        StoreParams {
            interval: 1000,
            memory: 3000,
        },
    ];
    let p = params(mixed(2, 2), 4, u64::MAX);
    let base = searched(&Counts, p.clone(), NO_FORKS, 1);
    assert!(base.exhausted());
    assert!(base.explored.iter().any(|e| e.class == Class::Duplicate));
    assert!(!base.coverage.is_empty());
    for store in stores {
        for threads in [1, 2, 4] {
            assert_eq!(
                searched(&Counts, p.clone(), store, threads),
                base,
                "{store:?} {threads}"
            );
        }
    }
    // The second round takes the four depth-one scripts of highest score against the
    // root's coverage, ties by branch point.
    let root = searched(&Counts, params(mixed(2, 2), 4, 1), NO_FORKS, 1);
    let mut ranked: Vec<_> = root
        .frontier
        .iter()
        .map(|e| (Reverse(root.score(&Counts, e)), e.sibling, e.script.clone()))
        .collect();
    ranked.sort_by_key(|a| (a.0, a.1));
    assert!(ranked[0].0 != ranked[ranked.len() - 1].0);
    let second: Vec<Script> = ranked[..4].iter().map(|r| r.2.clone()).collect();
    assert_eq!(order(&base)[1..5], second);
    // A pick offers the picked event's and the default's items, a shift the wake's, of
    // the events the root dispatched.
    let (_, rec) = stepped(&Script::default());
    let dispatched: BTreeSet<_> = rec.steps.iter().filter_map(|s| s.event.id).collect();
    let offers = |id| if dispatched.contains(&id) { 2 } else { 0 };
    for e in &root.frontier {
        let branch = e.branch.unwrap();
        let picked = e
            .script
            .picks
            .iter()
            .map(|p| p.1[0])
            .map(offers)
            .sum::<usize>();
        let moved = offers(branch.id) + if branch.kind == 0 { picked } else { 0 };
        assert_eq!(e.candidates.len(), moved, "{e:?}");
    }
    assert!(root.frontier.iter().any(|e| e.candidates.len() == 4));
    // The guide reorders a depth: its first entries cover the most weight.
    let unguided = order(&searched(&Unguided, p, NO_FORKS, 1));
    let guided = order(&base);
    assert_ne!(guided, unguided);
    assert_eq!(set(&guided), set(&unguided));
}

/// The scripts of a search whose bounds have an observer, keyed by their shift's class:
/// the parent's script, the branch point, and the preemption point read from the
/// script's run from init. `None` for scripts not new shifts, and for duplicates.
fn classes(
    search: &Search<(u32, u64)>,
    observer: (u32, Phase),
) -> Vec<Option<(String, BranchPoint, Option<u64>)>> {
    let class = |e: &systemscope_verify::search::Explored| {
        let b = e
            .branch
            .filter(|b| b.kind == 1 && matches!(b.id, EventId::Wake { .. }))?;
        if e.class == Class::Duplicate {
            return None;
        }
        let mut parent = e.script.clone();
        let EventId::Wake { component, ordinal } = b.id else {
            unreachable!("a wake")
        };
        parent.shifts.retain(|s| s.0 != (component, ordinal));
        let (_, rec) = stepped(&e.script);
        let mut point = PreemptionPoint::new(b, observer);
        let read =
            (0..rec.steps.len()).find_map(|i| point.read(rec.start + i as u64 + 1, &rec.steps[i]));
        Some((format!("{parent:?}"), b, read))
    };
    search.explored.iter().map(class).collect()
}

#[test]
fn an_observer_runs_one_shift_per_preemption_point_and_folds_the_rest() {
    let unfolded = searched(&Counts, params(mixed(2, 2), 4, u64::MAX), NO_FORKS, 1);
    let bounds = Bounds {
        observer: Some((0, Phase::Commit)),
        ..mixed(2, 2)
    };
    let p = params(bounds, 4, u64::MAX);
    let base = searched(&Counts, p.clone(), NO_FORKS, 1);
    assert!(base.exhausted());
    assert!(base.folded > 0);
    let bytes = base.to_bytes(&Counts);
    assert_eq!(Search::from_bytes(&Counts, &bytes).unwrap(), base);
    // It runs a subset of the unfolded tree, with every script that has no shift.
    let all = set(&order(&unfolded));
    let ran = set(&order(&base));
    assert!(ran.is_subset(&all));
    let unshifted: Vec<Script> = order(&unfolded)
        .into_iter()
        .filter(|s| s.shifts.is_empty())
        .collect();
    assert!(set(&unshifted).is_subset(&ran));
    assert!(unshifted.iter().any(|s| !s.picks.is_empty()));
    // One run per class, and every class of the parents it ran.
    let ran_classes: Vec<_> = classes(&base, (0, Phase::Commit))
        .into_iter()
        .flatten()
        .collect();
    let distinct: BTreeSet<_> = ran_classes.iter().cloned().collect();
    assert_eq!(distinct.len(), ran_classes.len());
    let parents: BTreeSet<String> = ran.clone();
    let reachable: BTreeSet<_> = classes(&unfolded, (0, Phase::Commit))
        .into_iter()
        .flatten()
        .filter(|c| parents.contains(&c.0))
        .collect();
    assert_eq!(distinct, reachable);
    assert!(ran.len() + (base.folded as usize) <= all.len());
    // Probes fork from the store as runs do: the same search on any store and threads.
    let stores = [
        StoreParams {
            interval: 1000,
            memory: usize::MAX,
        },
        StoreParams {
            interval: 1000,
            memory: 3000,
        },
    ];
    for store in stores {
        for threads in [1, 2, 4] {
            assert_eq!(
                searched(&Counts, p.clone(), store, threads),
                base,
                "{store:?} {threads}"
            );
        }
    }
    // Three counters tie at each tick, so a wake's choice point offers two picks with one
    // preemption point: picks are never folded.
    let trio = |script: &Script| {
        let script = script.clone();
        RuntimeBackend::new(
            id(),
            Box::new(move |_, _| Ok(counters(3, script.clone()))),
            Box::new(|| Box::new(common::CounterProjection::default())),
        )
    };
    let trio_scenario = Scenario {
        platform: "trio".to_owned(),
        topology_hash: counters(3, Script::default()).topology_hash(),
        ..scenario()
    };
    let mut b = trio(&Script::default());
    let side = Side {
        backend: &mut b,
        input: InputVariant::None,
        config: config(),
    };
    let target = Target {
        reference: run(&the_plan(), &trio_scenario, side),
        scenario: trio_scenario,
        input: InputVariant::None,
        config: config(),
        plan: the_plan(),
        adapter: &trio,
        guide: &Unguided,
    };
    let all = searched_on(&target, params(mixed(1, 2), 4, u64::MAX));
    let bounds = Bounds {
        observer: Some((0, Phase::Commit)),
        ..mixed(1, 2)
    };
    let folded = searched_on(&target, params(bounds, 4, u64::MAX));
    assert!(folded.folded > 0);
    let mut picks_at = BTreeMap::new();
    for e in all.explored.iter().filter(|e| e.script.shifts.is_empty()) {
        *picks_at.entry(e.branch).or_insert(0) += 1;
    }
    assert!(
        picks_at
            .iter()
            .any(|(b, &n)| b.is_some_and(|b| b.kind == 0) && n > 1)
    );
    let picked: Vec<Script> = order(&all)
        .into_iter()
        .filter(|s| s.shifts.is_empty())
        .collect();
    assert!(set(&picked).is_subset(&set(&order(&folded))));
}

fn searched_on<G: Guide>(target: &Target<'_, G>, p: Params) -> Search<G::Item> {
    let mut search = Search::new(p, Script::default());
    search
        .run(target, &mut Store::default(), NO_FORKS, 1)
        .unwrap();
    search
}

/// The event indices at the first boundary at or after each multiple of `interval`
/// ticks, of `script`'s run from init.
fn boundaries(script: &Script, interval: u64) -> BTreeSet<u64> {
    let (_, rec) = stepped(script);
    let ticks: Vec<u64> = rec
        .steps
        .iter()
        .map(|s| s.event.key.tick.0 / interval)
        .collect();
    (0..ticks.len())
        .filter(|&i| i == 0 || ticks[i - 1] < ticks[i])
        .map(|i| u64::try_from(i).unwrap())
        .collect()
}

#[test]
fn checkpoints_sit_at_the_first_boundary_of_each_interval() {
    let store = StoreParams {
        interval: 1000,
        memory: usize::MAX,
    };
    let target = target(&Unguided, config());
    let mut search = Search::new(params(mixed(2, 2), 4, u64::MAX), Script::default());
    let mut s = Store::default();
    // After the root's run: every boundary from the latest before its first child's
    // branch point on, which its cursor may yet fork from.
    search.round(&target, &mut s, store, 2).unwrap();
    assert!(s.bytes() > 0);
    let (_, rec) = stepped(&Script::default());
    let kids = ordered(&Script::default(), None, &rec, &search.params.bounds).unwrap();
    let all = boundaries(&Script::default(), 1000);
    let from = all.range(..kids[0].branch.at).next_back().copied();
    let expected: BTreeSet<u64> = all.range(from.unwrap_or(0)..).copied().collect();
    assert!(expected.len() > 1);
    assert_eq!(s.kept().map(|k| k.1).collect::<BTreeSet<_>>(), expected);
    let mut kept = 0;
    while !search.done() {
        search.round(&target, &mut s, store, 2).unwrap();
        for (run, at) in s.kept() {
            let script = &search.explored[run].script;
            assert!(boundaries(script, 1000).contains(&at), "{run} {at}");
            kept += 1;
        }
    }
    assert!(kept > 0);
}

#[test]
fn the_run_budget_is_checked_between_rounds() {
    let search = searched(&Unguided, params(picks(2), 3, 5), NO_FORKS, 2);
    // The first round runs the root alone, then 3 picks a round.
    assert_eq!((search.rounds, search.taken, search.overshoot()), (3, 7, 2));
    assert!(search.done() && !search.exhausted());
    assert_eq!(search.explored.len(), 7);
    // The root's 12 children, less the 6 run, and the children of those 6.
    let added: usize = search.explored[1..]
        .iter()
        .map(|e| {
            let (_, rec) = stepped(&e.script);
            ordered(&e.script, e.branch, &rec, &search.params.bounds)
                .unwrap()
                .len()
        })
        .sum();
    assert_eq!(search.waiting(), 12 - 6 + added);
}

#[test]
fn a_run_past_the_event_limit_is_truncated_and_extended_where_it_ran() {
    let limit = BackendRunConfig { budget: 9 };
    let mut search = Search::new(params(picks(1), 4, u64::MAX), Script::default());
    search
        .run(
            &target(&Unguided, limit),
            &mut Store::default(),
            NO_FORKS,
            1,
        )
        .unwrap();
    assert!(search.explored.iter().all(|e| e.truncated));
    // The nine events dispatched end at the first of tick 5, whose tied wake is not
    // known: a run that stops short of its stop rule keeps no pending events.
    assert_eq!(search.explored.len(), 1 + 4);
    assert!(
        search
            .explored
            .iter()
            .all(|e| matches!(e.class, Class::Failed(_)) || e.branch.is_some())
    );
    // Truncated runs and failures survive a saved state.
    let bytes = search.to_bytes(&Unguided);
    assert_eq!(Search::from_bytes(&Unguided, &bytes).unwrap(), search);
}

/// The state's canonical bytes after the whole `mixed(2, 2)` search under `Counts`, a
/// committed expectation: the same on every host.
const EXPECTED_STATE: &str = "7176eb56aaaa09b39695c5b21920d53d60982845ea214d739ace0463ecaea39c";

#[test]
fn a_search_resumed_at_every_round_boundary_reports_as_an_uninterrupted_one() {
    let store = StoreParams {
        interval: 1000,
        memory: usize::MAX,
    };
    let target = target(&Counts, config());
    let observed = Bounds {
        observer: Some((0, Phase::Commit)),
        ..mixed(2, 2)
    };
    // Exhausted, and with a run budget that expires mid-round, with and without the
    // preemption points an observer keeps across rounds.
    for (bounds, runs) in [mixed(2, 2), observed]
        .into_iter()
        .flat_map(|b| [(b.clone(), u64::MAX), (b, 7)])
    {
        let observer = bounds.observer;
        let p = params(bounds, 4, runs);
        let base = searched(&Counts, p.clone(), NO_FORKS, 1);
        let mut search = Search::new(p, Script::default());
        while !search.done() {
            let bytes = search.to_bytes(&Counts);
            let resumed = Search::from_bytes(&Counts, &bytes).unwrap();
            assert_eq!(resumed, search);
            assert_eq!(resumed.to_bytes(&Counts), bytes);
            search = resumed;
            search
                .round(&target, &mut Store::default(), store, 2)
                .unwrap();
        }
        assert_eq!(search, base, "{runs}");
        if runs == u64::MAX && observer.is_none() {
            let digest = blake3::hash(&search.to_bytes(&Counts));
            assert_eq!(digest.to_hex().as_str(), EXPECTED_STATE);
        }
    }
}

/// The guide of §11.1's orders within `bounds` on the pair scenario's session.
fn conflicts(bounds: &Bounds) -> Conflicts {
    let (b, _) = stepped(&Script::default());
    Conflicts::new(bounds.clone(), &b.runtime().unwrap().trace_header())
}

#[test]
fn the_conflicts_guide_reads_forked_and_resumed_searches_as_uninterrupted_ones() {
    let p = params(mixed(2, 2), 4, u64::MAX);
    let guide = conflicts(&p.bounds);
    let base = searched(&guide, p.clone(), NO_FORKS, 1);
    assert!(base.exhausted());
    // Counter 0 wakes each cycle and its wakes shift by up to 2 cycles, so consecutive
    // ones conflict; counter 1's are not shifted and share no tie group.
    let wakes = Order {
        component: 0,
        first: Source::Wake,
        second: Source::Wake,
    };
    assert_eq!(base.coverage, BTreeSet::from([wakes]));
    // The guide's reader, resumed from its state at every event boundary, reads the run
    // from init as the runtime's reader does: the same state at each boundary.
    let (b, rec) = stepped(&Script::default());
    let header = b.runtime().unwrap().trace_header();
    let reach = Reach::new(p.bounds.clone(), header.clock_domains, header.links);
    let mut direct = OrderReader::new(reach);
    let mut reader = guide.reader();
    direct.scheduled(rec.origins_in(rec.init.clone()));
    reader.start(rec.origins_in(rec.init.clone()));
    let (mut expected, mut covered) = (BTreeSet::new(), BTreeSet::new());
    for step in &rec.steps {
        assert_eq!(reader.save(), direct.save());
        let mut resumed = guide.reader();
        resumed.load(&reader.save()).unwrap();
        reader = resumed;
        let origins = rec.origins_in(step.scheduled.clone());
        direct.read(step, origins, &mut expected).unwrap();
        reader.read(step, origins, &[], &mut covered).unwrap();
    }
    assert_eq!(reader.save(), direct.save());
    assert_eq!((&covered, &expected), (&base.coverage, &base.coverage));
    let store = StoreParams {
        interval: 1000,
        memory: usize::MAX,
    };
    for threads in [1, 2, 4] {
        assert_eq!(
            searched(&guide, p.clone(), store, threads),
            base,
            "{threads}"
        );
    }
    let target = target(&guide, config());
    let mut search = Search::new(p, Script::default());
    while !search.done() {
        let bytes = search.to_bytes(&guide);
        search = Search::from_bytes(&guide, &bytes).unwrap();
        assert_eq!(search.to_bytes(&guide), bytes);
        search
            .round(&target, &mut Store::default(), store, 2)
            .unwrap();
    }
    assert_eq!(search, base);
}

/// A script of [`listed_in_full`]'s frontier.
struct Listed {
    script: Script,
    last: Option<BranchPoint>,
    parent: Option<usize>,
    sibling: usize,
    candidates: Vec<(u32, u64)>,
}

/// `Counts` without candidates for picks: a parent's picks are derived and its shifts
/// listed, so the two interleave by sibling once the shifts' items are covered. With
/// `lasting`, each shift also offers an item no run covers, weighing 1 to 3 by its branch
/// point, so shifts of every depth run before any pick, some deeper ones first.
struct Shifts {
    lasting: bool,
}

impl Guide for Shifts {
    type Item = (u32, u64);
    fn traced(&self) -> bool {
        true
    }
    fn reader(&self) -> Box<dyn Reader<(u32, u64)>> {
        Counts.reader()
    }
    fn weight(&self, item: &(u32, u64)) -> u64 {
        Counts.weight(item)
    }
    fn encode(&self, item: &(u32, u64), e: &mut Encoder) {
        Counts.encode(item, e);
    }
    fn decode(&self, d: &mut Decoder<'_>) -> Result<(u32, u64), DecodeError> {
        Counts.decode(d)
    }
    fn candidates(
        &self,
        children: &mut dyn Iterator<Item = Child>,
        parent: &Choices,
    ) -> Result<Vec<Vec<(u32, u64)>>, String> {
        let mut points = Vec::new();
        let mut children = children.inspect(|c| points.push(c.branch));
        let mut offered = Counts.candidates(&mut children, parent)?;
        for (items, point) in offered.iter_mut().zip(points) {
            if point.kind == 0 {
                items.clear();
            } else if self.lasting {
                items.push((2, 1 + point.at % 3));
            }
        }
        Ok(offered)
    }
}

/// The scripts a search within `bounds` under `guide`, which reads runs as `Counts`,
/// takes, in order, by a driver that lists every child and sorts the whole list each
/// round (§9.9's order, without its cursors).
fn listed_in_full<G: Guide<Item = (u32, u64)>>(
    guide: &G,
    bounds: &Bounds,
    round: usize,
    runs: usize,
) -> Vec<Script> {
    let mut list = vec![Listed {
        script: Script::default(),
        last: None,
        parent: None,
        sibling: 0,
        candidates: Vec::new(),
    }];
    let mut coverage = BTreeSet::new();
    let mut ran = Vec::new();
    while !list.is_empty() && ran.len() < runs {
        let score = |e: &Listed| -> u64 {
            let fresh = e.candidates.iter().filter(|c| !coverage.contains(*c));
            fresh.map(|c| guide.weight(c)).sum()
        };
        list.sort_by_cached_key(|e| {
            (
                Reverse(score(e)),
                e.script.deviations(),
                e.parent,
                e.sibling,
            )
        });
        // Half a round each for scripts with a score and without one, and the rest of
        // the round for whichever has any left.
        let scored = list.iter().take_while(|e| score(e) > 0).count();
        let mut plain = list.split_off(scored);
        let half = round.div_ceil(2).min(list.len());
        let mut taken: Vec<Listed> = list.drain(..half).collect();
        taken.extend(plain.drain(..(round - taken.len()).min(plain.len())));
        taken.extend(list.drain(..(round - taken.len()).min(list.len())));
        list.append(&mut plain);
        for entry in taken {
            let parent = Some(ran.len());
            ran.push(entry.script.clone());
            let mut b = adapter(&entry.script);
            b.start(&pair_scenario(), &InputVariant::None, &config(), &profile())
                .unwrap();
            b.capture().unwrap();
            let duplicate = |b: &RuntimeBackend| {
                let flagged = b.runtime().unwrap().script().unwrap().duplicates();
                entry.last.is_some_and(|l| flagged.contains(&l.id))
            };
            let mut rec = Choices::after_init(b.runtime().unwrap());
            let mut reader = CountReader::default();
            let mut covered = BTreeSet::new();
            while !duplicate(&b) && !b.finished().unwrap() {
                b.step_recorded(&mut rec).unwrap();
                let step = rec.steps.last().unwrap();
                reader.read(step, &[], &b.captured(), &mut covered).unwrap();
            }
            if duplicate(&b) {
                continue;
            }
            rec.stop(b.runtime().unwrap()).unwrap();
            coverage.extend(covered);
            let kids = ordered(&entry.script, entry.last, &rec, bounds).unwrap();
            let offered = guide.candidates(&mut kids.clone().into_iter(), &rec);
            for (sibling, (child, candidates)) in kids.into_iter().zip(offered.unwrap()).enumerate()
            {
                list.push(Listed {
                    script: child.script,
                    last: Some(child.branch),
                    parent,
                    sibling,
                    candidates,
                });
            }
        }
    }
    ran
}

/// Steps a search of `p` under `guide` against [`listed_in_full`], checking that each
/// round lists only children with a score.
fn takes_what_a_full_list_would<G: Guide<Item = (u32, u64)>>(guide: &G, p: Params) {
    let target = target(guide, config());
    let expected = listed_in_full(guide, &p.bounds, p.round, p.runs as usize);
    let mut search = Search::new(p, Script::default());
    // Whether some round leaves both listed children and ones to derive.
    let mut both = false;
    let mut all = 0;
    while !search.done() {
        let merged = search.explored.len();
        search
            .round(&target, &mut Store::default(), NO_FORKS, 2)
            .unwrap();
        for e in &search.frontier {
            if e.parent.is_some_and(|p| p >= merged) {
                assert!(search.score(guide, e) > 0, "{e:?}");
            }
        }
        both |= !search.frontier.is_empty() && search.waiting() > search.frontier.len();
        // Every child of every run is taken or waiting.
        for e in &search.explored[merged..] {
            if e.class != Class::Duplicate {
                let (_, rec) = stepped(&e.script);
                all += ordered(&e.script, e.branch, &rec, &search.params.bounds)
                    .unwrap()
                    .len();
            }
        }
        assert_eq!(search.waiting(), all + 1 - search.explored.len());
        let bytes = search.to_bytes(guide);
        assert_eq!(Search::from_bytes(guide, &bytes).as_ref(), Ok(&search));
    }
    assert!(both);
    assert_eq!(order(&search), expected);
}

#[test]
fn the_cursors_take_the_scripts_a_full_list_would_in_its_order() {
    for round in [4, 7] {
        takes_what_a_full_list_would(&Counts, params(mixed(2, 2), round, u64::MAX));
        let shifts = Shifts { lasting: false };
        takes_what_a_full_list_would(&shifts, params(mixed(2, 2), round, u64::MAX));
    }
    takes_what_a_full_list_would(&Counts, params(mixed(2, 2), 1, 60));
    // Three deep, cursors of two depths wait at once, a deeper one's parent run first.
    let lasting = Shifts { lasting: true };
    takes_what_a_full_list_would(&lasting, params(mixed(3, 1), 3, u64::MAX));
}

type CountSearch = Search<(u32, u64)>;

#[test]
fn a_state_no_search_reaches_is_refused() {
    let search = searched(&Counts, params(mixed(2, 2), 4, 5), NO_FORKS, 1);
    assert!(search.explored.len() > 1 && !search.frontier.is_empty());
    let bytes = search.to_bytes(&Counts);
    for n in 0..bytes.len() {
        assert!(Search::from_bytes(&Counts, &bytes[..n]).is_err(), "{n}");
    }
    let mut longer = bytes.clone();
    longer.push(0);
    assert_eq!(
        Search::from_bytes(&Counts, &longer),
        Err(DecodeError::TrailingBytes)
    );
    let refused = |what: &str, change: &dyn Fn(&mut CountSearch)| {
        let mut s = search.clone();
        change(&mut s);
        assert!(
            Search::from_bytes(&Counts, &s.to_bytes(&Counts)).is_err(),
            "{what}"
        );
    };
    refused("a parent not explored", &|s| {
        s.frontier[0].parent = Some(s.explored.len());
    });
    refused("a child without a parent", &|s| s.frontier[0].parent = None);
    refused("candidates out of order", &|s| {
        let e = s
            .frontier
            .iter_mut()
            .find(|e| e.candidates.len() > 1)
            .unwrap();
        e.candidates.reverse();
    });
    refused("a candidate twice", &|s| {
        let e = &mut s.frontier[0];
        let c = e.candidates[0];
        e.candidates.insert(0, c);
    });
    refused("a root with a branch point", &|s| {
        s.explored[0].branch = s.explored[1].branch;
    });
    refused("a child without a branch point", &|s| {
        s.explored[1].branch = None
    });
    refused("scripts taken but not explored", &|s| s.taken += 1);
    refused("a preemption point's parent not explored", &|s| {
        let branch = s.explored[1].branch.unwrap();
        s.points.insert((s.explored.len(), branch, None));
    });
    refused("a branch point of no kind", &|s| {
        s.frontier[0].branch.as_mut().unwrap().kind = 2;
    });
    assert!(!search.cursors.is_empty() && !search.cursors[0].listed.is_empty());
    refused("a cursor's parent not explored", &|s| {
        s.cursors[0].parent = s.explored.len();
    });
    refused("cursors out of order", &|s| {
        let c = s.cursors[0].clone();
        s.cursors.push(c);
    });
    refused("a cursor with no child left", &|s| {
        s.cursors[0].next = s.cursors[0].len;
    });
    refused("a cursor at a listed sibling", &|s| {
        s.cursors[0].next = s.cursors[0].listed[0];
    });
    refused("a listed sibling twice", &|s| {
        let i = s.cursors[0].listed[0];
        s.cursors[0].listed.insert(0, i);
    });
    refused("a listed sibling past the children", &|s| {
        let len = s.cursors[0].len;
        s.cursors[0].listed.push(len);
    });
    // A cursor whose parent has another number of children fails its round.
    let mut wrong = search.clone();
    wrong.cursors[0].len += 1;
    wrong.frontier.clear();
    let target = target(&Counts, config());
    assert!(matches!(
        wrong.round(&target, &mut Store::default(), NO_FORKS, 1),
        Err(EngineError::Internal(_))
    ));
    let mut other = bytes.clone();
    other[4] ^= 1;
    assert!(Search::from_bytes(&Counts, &other).is_err());
}

#[test]
fn over_the_budget_the_checkpoint_farthest_from_its_branch_point_goes_first() {
    let target = target(&Shifts { lasting: true }, config());
    let p = params(mixed(2, 2), 4, u64::MAX);
    let round = |memory| {
        let store = StoreParams {
            interval: 1000,
            memory,
        };
        let (mut search, mut s) = (Search::new(p.clone(), Script::default()), Store::default());
        search.round(&target, &mut s, store, 1).unwrap();
        (search, s.kept().collect::<BTreeSet<_>>(), s.bytes())
    };
    let (search, all, bytes) = round(usize::MAX);
    assert!(!search.frontier.is_empty() && !search.cursors.is_empty());
    // §9.9's distances, from the state: the listed children's branch points, and the
    // root's cursor's next child's.
    let (_, rec) = stepped(&Script::default());
    let kids = ordered(&Script::default(), None, &rec, &p.bounds).unwrap();
    let next = kids[search.cursors[0].next].branch.at;
    let latest = |at: u64| all.iter().filter(|k| k.1 < at).map(|k| k.1).max();
    let distance = |key: u64| {
        let listed = search.frontier.iter().filter_map(|e| {
            let at = e.branch?.at;
            (latest(at) == Some(key)).then(|| at - key)
        });
        let cursor = (key >= latest(next).unwrap_or(0)).then(|| key.abs_diff(next));
        listed.chain(cursor).min().unwrap()
    };
    let mut order: Vec<_> = all.iter().copied().collect();
    order.sort_by_key(|k| (Reverse(distance(k.1)), *k));
    assert!(order.len() > 2);
    // A byte less than what is kept drops the next checkpoint, down to nothing kept.
    let (mut expected, mut bytes) = (all, bytes);
    for gone in order {
        let (_, kept, under) = round(bytes - 1);
        expected.remove(&gone);
        assert_eq!(kept, expected);
        assert!(under < bytes);
        bytes = under;
    }
    // The run's observations went with its last checkpoint.
    assert_eq!(bytes, 0);

    // With several runs' checkpoints, a run's observations going with its last one still
    // counts: a byte less drops one checkpoint, never more.
    let second = |memory| {
        let store = |memory| StoreParams {
            interval: 1000,
            memory,
        };
        let (mut search, mut s) = (Search::new(p.clone(), Script::default()), Store::default());
        search.round(&target, &mut s, store(usize::MAX), 1).unwrap();
        search.round(&target, &mut s, store(memory), 1).unwrap();
        (s.kept().collect::<BTreeSet<_>>(), s.bytes())
    };
    let (mut kept, mut bytes) = second(usize::MAX);
    assert!(kept.iter().map(|k| k.0).collect::<BTreeSet<_>>().len() > 1);
    while !kept.is_empty() {
        let (fewer, under) = second(bytes - 1);
        assert_eq!(fewer.len() + 1, kept.len());
        (kept, bytes) = (fewer, under);
    }
}

/// `Counts`, counting the states its readers take up: one a fork.
#[derive(Default)]
struct Loads(Arc<AtomicUsize>);

struct LoadsReader(CountReader, Arc<AtomicUsize>);

impl Guide for Loads {
    type Item = (u32, u64);
    fn traced(&self) -> bool {
        true
    }
    fn reader(&self) -> Box<dyn Reader<(u32, u64)>> {
        Box::new(LoadsReader(CountReader::default(), Arc::clone(&self.0)))
    }
    fn weight(&self, item: &(u32, u64)) -> u64 {
        Counts.weight(item)
    }
    fn encode(&self, item: &(u32, u64), e: &mut Encoder) {
        Counts.encode(item, e);
    }
    fn decode(&self, d: &mut Decoder<'_>) -> Result<(u32, u64), DecodeError> {
        Counts.decode(d)
    }
    fn candidates(
        &self,
        children: &mut dyn Iterator<Item = Child>,
        parent: &Choices,
    ) -> Result<Vec<Vec<(u32, u64)>>, String> {
        Counts.candidates(children, parent)
    }
}

impl Reader<(u32, u64)> for LoadsReader {
    fn read(
        &mut self,
        step: &Step,
        origins: &[(u64, Origin)],
        records: &[TraceRecord],
        covered: &mut BTreeSet<(u32, u64)>,
    ) -> Result<(), String> {
        self.0.read(step, origins, records, covered)
    }
    fn save(&self) -> Vec<u8> {
        self.0.save()
    }
    fn load(&mut self, state: &[u8]) -> Result<(), String> {
        self.1.fetch_add(1, Ordering::Relaxed);
        self.0.load(state)
    }
}

#[test]
fn children_fork_from_the_store_and_a_parent_runs_again_only_when_it_lacks_them() {
    let guide = Loads::default();
    let store = StoreParams {
        interval: 1000,
        memory: usize::MAX,
    };
    searched(&guide, params(mixed(2, 2), 4, u64::MAX), store, 1);
    assert!(guide.0.load(Ordering::Relaxed) > 0);

    let started = AtomicUsize::new(0);
    let counting = |script: &Script| {
        started.fetch_add(1, Ordering::Relaxed);
        adapter(script)
    };
    let target = Target {
        adapter: &counting,
        ..target(&Unguided, config())
    };
    // One script a round, from the root's cursor: its children are at hand, or the root
    // runs again.
    for (keeps, runs) in [(true, 1), (false, 2)] {
        let mut search = Search::new(params(picks(2), 1, 4), Script::default());
        let mut s = Store::default();
        search.round(&target, &mut s, NO_FORKS, 1).unwrap();
        while !search.done() {
            if !keeps {
                s = Store::default();
            }
            let before = started.load(Ordering::Relaxed);
            search.round(&target, &mut s, NO_FORKS, 1).unwrap();
            assert_eq!(started.load(Ordering::Relaxed) - before, runs);
        }
    }
}

#[test]
fn the_guides_defaults_and_the_conflicts_candidates() {
    assert!(Unguided.reader().load(&[]).is_ok());
    assert!(Unguided.reader().load(&[0]).is_err());
    let order = Order {
        component: 0,
        first: Source::Wake,
        second: Source::Wake,
    };
    assert_eq!(conflicts(&mixed(2, 2)).weight(&order), 1);
    // Delaying one sender's message moves it past the other's.
    let bounds = Bounds {
        delay: 2,
        scope: LinkSet(u128::MAX),
        ..picks(1)
    };
    let mut rt = senders();
    rt.init().unwrap();
    let mut rec = Choices::after_init(&rt);
    while rec.step(&mut rt).unwrap().is_some() {}
    rec.stop(&rt).unwrap();
    let header = rt.trace_header();
    let guide = Conflicts::new(bounds.clone(), &header);
    let reach = Reach::new(bounds.clone(), header.clock_domains, header.links);
    let kids = ordered(&Script::default(), None, &rec, &bounds).unwrap();
    let expected: Vec<Vec<Order>> = kids
        .iter()
        .map(|c| reach.candidates(c, &rec).unwrap())
        .collect();
    assert!(expected.iter().any(|c| !c.is_empty()), "{expected:?}");
    let offered = guide.candidates(&mut kids.into_iter(), &rec);
    assert_eq!(offered, Ok(expected));
}

/// Two senders, each sending one message to one sink over its own link a cycle long, the
/// second a cycle after the first.
struct Node {
    /// The cycle it sends at; none for the sink.
    sends: Option<u64>,
}

impl Component for Node {
    fn type_name(&self) -> &'static str {
        "test.node"
    }
    fn ports(&self) -> Vec<PortSpec> {
        let port = |name, role| PortSpec {
            name,
            protocol: mem::PROTOCOL,
            role,
        };
        match self.sends {
            Some(_) => vec![port("out", Role::Initiator)],
            None => vec![port("a", Role::Target), port("b", Role::Target)],
        }
    }
    fn init(&mut self, ctx: &mut dyn InitContext) -> Result<(), SimError> {
        let Some(k) = self.sends else { return Ok(()) };
        let when = ScheduleWhen::Cycles {
            domain: ClockDomainId(0),
            k,
        };
        ctx.wake_self(when, Phase::Request, 0)
    }
    fn handle_event(&mut self, ev: &Delivered, ctx: &mut dyn SimContext) -> Result<(), SimError> {
        if let Delivered::Wake { .. } = ev {
            let msg = MemMsg::ReadReq {
                txn: TxnId(0),
                addr: 0,
                len: 4,
            };
            ctx.send(PortId(0), msg.into(), ScheduleWhen::Now, Phase::Request)?;
        }
        Ok(())
    }
    fn snapshot_schema_version(&self) -> u32 {
        0
    }
    fn snapshot(&self, _: &mut SnapshotWriter) {}
    fn restore(&mut self, _: &mut SnapshotReader<'_>, _: u32) -> Result<(), RestoreError> {
        Ok(())
    }
}

fn senders() -> Runtime {
    let mut t = TopologyBuilder::new(SimulationClock::default());
    let gigahertz = Frequency::from_hz(1_000_000_000).unwrap();
    t.add_clock(gigahertz, Tick::ZERO, Rounding::Floor).unwrap();
    let mut add = |name: &str, sends| t.add_component(name.to_owned(), Box::new(Node { sends }));
    let (a, b, sink) = (add("a", Some(1)), add("b", Some(2)), add("sink", None));
    let cycle = Some(LinkLatency::Cycles {
        domain: ClockDomainId(0),
        k: 1,
    });
    t.connect((a, "out"), (sink, "a"), cycle);
    t.connect((b, "out"), (sink, "b"), cycle);
    t.elaborate(SessionConfig {
        script: Some(Script::default()),
        ..SessionConfig::default()
    })
    .unwrap()
}
