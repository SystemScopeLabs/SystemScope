//! The search driver (`docs/m6-design.md` §9.9): runs the scripts of the search tree
//! (`runtime::search`) in rounds against a reference, forks each child from its parent's
//! checkpoints, and orders the frontier by a guide's coverage score.
//!
//! Every result is the same for any thread count, store budget, and checkpoint
//! interval, and with or without forks: the store only saves work.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use systemscope_contracts::canonical::{DecodeError, Decoder, Encoder};
use systemscope_contracts::event::Phase;
use systemscope_contracts::trace::{TraceHeader, TraceRecord};
use systemscope_runtime::choice::{BranchPoint, Recording as Choices, Step};
use systemscope_runtime::jitter::LinkSet;
use systemscope_runtime::orders::{Order, OrderReader, Reach};
use systemscope_runtime::script::{EventId, Origin, Script};
use systemscope_runtime::search::{Bounds, Child, PreemptionPoint, children};

use crate::backend::Backend;
use crate::case::{BackendRunConfig, InputVariant, Scenario};
use crate::checkpoint::Checkpoint;
use crate::compare::{Recorded, Recording, StreamResult, Verdict, compare_recordings};
use crate::error::EngineError;
use crate::profile::Plan;
use crate::runtime::RuntimeBackend;

/// Reads runs for coverage (`docs/m6-design.md` §11.2).
pub trait Guide: Sync {
    /// A coverage item.
    type Item: Clone + Ord + Send + Sync + Debug;
    /// Whether its readers read trace records; if not, they get none.
    fn traced(&self) -> bool {
        false
    }
    /// A reader of one run, from its initial state.
    fn reader(&self) -> Box<dyn Reader<Self::Item>>;
    /// The items each of `children`'s new deviation could cover, in order, from their
    /// parent's recording (`docs/m6-design.md` §11.2): the same whether the parent ran
    /// from init or from a checkpoint before a child's branch point.
    fn candidates(
        &self,
        children: &[Child],
        _parent: &Choices,
    ) -> Result<Vec<Vec<Self::Item>>, String> {
        Ok(children.iter().map(|_| Vec::new()).collect())
    }
    /// An item's weight in a score.
    fn weight(&self, _item: &Self::Item) -> u64 {
        1
    }
    /// Appends an item's canonical encoding, for a saved search state.
    fn encode(&self, item: &Self::Item, e: &mut Encoder);
    /// Reads one item [`Guide::encode`] wrote.
    fn decode(&self, d: &mut Decoder<'_>) -> Result<Self::Item, DecodeError>;
}

/// Reads one run's events in order.
pub trait Reader<I> {
    /// Takes the origins of the events `init` scheduled, in a run from init.
    fn start(&mut self, _origins: &[(u64, Origin)]) {}
    /// Reads a dispatched event, the origins of the events its dispatch scheduled, and
    /// the trace records it emitted, and adds the items it covers to `covered`.
    fn read(
        &mut self,
        step: &Step,
        origins: &[(u64, Origin)],
        records: &[TraceRecord],
        covered: &mut BTreeSet<I>,
    ) -> Result<(), String>;
    /// The state it holds across the current event boundary, as bytes; empty when none.
    fn save(&self) -> Vec<u8> {
        Vec::new()
    }
    /// Takes up the state [`Reader::save`] gave, in place of the initial state.
    fn load(&mut self, state: &[u8]) -> Result<(), String> {
        if state.is_empty() {
            Ok(())
        } else {
            Err("the reader keeps no state".to_owned())
        }
    }
}

/// The guide that covers nothing: the frontier is ordered by branch point alone.
pub struct Unguided;

impl Guide for Unguided {
    type Item = ();
    fn reader(&self) -> Box<dyn Reader<()>> {
        Box::new(Unguided)
    }
    fn encode(&self, _: &(), _: &mut Encoder) {}
    fn decode(&self, _: &mut Decoder<'_>) -> Result<(), DecodeError> {
        Ok(())
    }
}

impl Reader<()> for Unguided {
    fn read(
        &mut self,
        _: &Step,
        _: &[(u64, Origin)],
        _: &[TraceRecord],
        _: &mut BTreeSet<()>,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// The guide of conflicting-pair orders (`docs/m6-design.md` §11.1, §11.2): the orders of
/// two sources' events at a component that one deviation within the bounds reaches,
/// each of weight 1.
pub struct Conflicts {
    reach: Reach,
}

impl Conflicts {
    /// The orders one deviation within `bounds`, the search's own, reaches on a session
    /// of `header`'s clock domains and links.
    pub fn new(bounds: Bounds, header: &TraceHeader) -> Conflicts {
        Conflicts {
            reach: Reach::new(bounds, header.clock_domains.clone(), header.links.clone()),
        }
    }
}

impl Guide for Conflicts {
    type Item = Order;
    fn reader(&self) -> Box<dyn Reader<Order>> {
        Box::new(OrderReader::new(self.reach.clone()))
    }
    fn candidates(&self, children: &[Child], parent: &Choices) -> Result<Vec<Vec<Order>>, String> {
        let index = self.reach.index(parent);
        children
            .iter()
            .map(|c| index.candidates(c).map_err(|e| e.to_string()))
            .collect()
    }
    fn encode(&self, item: &Order, e: &mut Encoder) {
        item.encode(e);
    }
    fn decode(&self, d: &mut Decoder<'_>) -> Result<Order, DecodeError> {
        Order::decode(d)
    }
}

impl Reader<Order> for OrderReader {
    fn start(&mut self, origins: &[(u64, Origin)]) {
        self.scheduled(origins);
    }
    fn read(
        &mut self,
        step: &Step,
        origins: &[(u64, Origin)],
        _: &[TraceRecord],
        covered: &mut BTreeSet<Order>,
    ) -> Result<(), String> {
        OrderReader::read(self, step, origins, covered).map_err(|e| e.to_string())
    }
    fn save(&self) -> Vec<u8> {
        OrderReader::save(self)
    }
    fn load(&mut self, state: &[u8]) -> Result<(), String> {
        OrderReader::load(self, state).map_err(|e| e.to_string())
    }
}

/// An adapter for any script.
pub type Adapter<'a> = &'a (dyn Fn(&Script) -> RuntimeBackend + Sync);

/// What the search runs against.
pub struct Target<'a, G> {
    /// The scenario.
    pub scenario: Scenario,
    /// The input variant every run takes.
    pub input: InputVariant,
    /// Each run's configuration: its event limit.
    pub config: BackendRunConfig,
    /// The plan of every comparison.
    pub plan: Plan,
    /// The recording every run is compared with.
    pub reference: Recording,
    /// The adapter of each script.
    pub adapter: Adapter<'a>,
    /// The guide.
    pub guide: &'a G,
}

/// The search's parameters: each changes the results, and the report records them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Params {
    /// The tree's bounds.
    pub bounds: Bounds,
    /// `B`, the scripts per round.
    pub round: usize,
    /// The runs the search may take, checked between rounds.
    pub runs: u64,
}

/// What the store may keep: neither changes a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreParams {
    /// The tick interval of checkpoints; 0 takes none.
    pub interval: u64,
    /// The most encoded checkpoint bytes kept between rounds.
    pub memory: usize,
}

/// How a run compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Class {
    /// Its new deviation's effective schedule is its parent's or an earlier sibling's.
    Duplicate,
    /// It agrees with the reference.
    Agreed,
    /// It diverged from the reference at this ordinal of the primary stream.
    Diverged(u64),
    /// A side failed before any divergence, with the failure.
    Failed(String),
}

/// A script the search ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Explored {
    /// The script.
    pub script: Script,
    /// Its new deviation's branch point; `None` for the root.
    pub branch: Option<BranchPoint>,
    /// How it compared.
    pub class: Class,
    /// Whether it reached the event limit.
    pub truncated: bool,
}

/// A script the search has yet to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry<I> {
    /// The script.
    pub script: Script,
    /// Its new deviation's branch point; `None` for the root.
    pub branch: Option<BranchPoint>,
    /// Its parent's place among the explored scripts.
    pub parent: Option<usize>,
    /// Its place among its siblings.
    pub sibling: usize,
    /// The items its new deviation could cover.
    pub candidates: Vec<I>,
}

/// The search state, complete at each round boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Search<I> {
    /// The parameters.
    pub params: Params,
    /// The scripts to run.
    pub frontier: Vec<Entry<I>>,
    /// The scripts run, in the order their results were merged.
    pub explored: Vec<Explored>,
    /// The items the explored runs covered.
    pub coverage: BTreeSet<I>,
    /// The rounds run.
    pub rounds: u64,
    /// The scripts taken from the frontier.
    pub taken: u64,
    /// The shifts dropped from the frontier as an earlier taken sibling's preemption
    /// point (`docs/m6-design.md` §7.6): probed, never run to the stop.
    pub folded: u64,
    /// The preemption points of the shifts taken, by parent run and branch point.
    pub points: BTreeSet<Point>,
}

/// A parent run, a shift's branch point, and its preemption point.
pub type Point = (usize, BranchPoint, Option<u64>);

/// Checkpoints and observations kept for forks, by run.
#[derive(Default)]
pub struct Store {
    checkpoints: BTreeMap<(usize, u64), Stored>,
    observations: BTreeMap<usize, Arc<Recorded>>,
}

struct Stored {
    checkpoint: Arc<Checkpoint>,
    reader: Arc<Vec<u8>>,
    bytes: usize,
}

/// Where a fork starts.
struct From {
    checkpoint: Arc<Checkpoint>,
    reader: Arc<Vec<u8>>,
    observations: Arc<Recorded>,
}

impl Store {
    /// The encoded checkpoint bytes kept.
    pub fn bytes(&self) -> usize {
        self.checkpoints.values().map(|s| s.bytes).sum()
    }

    /// The checkpoints kept, as run and event index.
    pub fn kept(&self) -> impl Iterator<Item = (usize, u64)> + '_ {
        self.checkpoints.keys().copied()
    }

    /// Run `run`'s latest checkpoint before branch position `at`.
    fn latest(&self, run: usize, at: u64) -> Option<(usize, u64)> {
        self.checkpoints
            .range((run, 0)..(run, at))
            .next_back()
            .map(|(&k, _)| k)
    }

    fn from(&self, run: usize, at: u64) -> Option<From> {
        let key = self.latest(run, at)?;
        let stored = &self.checkpoints[&key];
        Some(From {
            checkpoint: Arc::clone(&stored.checkpoint),
            reader: Arc::clone(&stored.reader),
            observations: Arc::clone(self.observations.get(&run)?),
        })
    }

    /// Keeps each entry's parent's latest checkpoint before its branch point, within
    /// `memory`: the farthest from the nearest branch point it serves goes first, ties
    /// by run and event index.
    fn prune<I>(&mut self, frontier: &[Entry<I>], memory: usize) {
        let mut nearest: BTreeMap<(usize, u64), u64> = BTreeMap::new();
        for e in frontier {
            let (Some(run), Some(branch)) = (e.parent, e.branch) else {
                continue;
            };
            if let Some(key) = self.latest(run, branch.at) {
                let d = nearest.entry(key).or_insert(u64::MAX);
                *d = (*d).min(branch.at - key.1);
            }
        }
        self.checkpoints.retain(|k, _| nearest.contains_key(k));
        let mut order: Vec<_> = nearest.into_iter().collect();
        order.sort_by_key(|&(key, d)| (Reverse(d), key));
        let mut bytes = self.bytes();
        for (key, _) in order {
            if bytes <= memory {
                break;
            }
            bytes -= self.checkpoints.remove(&key).map_or(0, |s| s.bytes);
        }
        let runs: BTreeSet<usize> = self.checkpoints.keys().map(|k| k.0).collect();
        self.observations.retain(|r, _| runs.contains(r));
    }
}

/// What one run produced.
struct Output<I> {
    explored: Explored,
    children: Vec<(Child, Vec<I>)>,
    covered: BTreeSet<I>,
    checkpoints: Vec<(Checkpoint, Vec<u8>)>,
    observations: Recorded,
}

impl<I: Clone + Ord + Send + Sync + Debug> Search<I> {
    /// A search of `params` from `root`, the script every explored one extends.
    pub fn new(params: Params, root: Script) -> Search<I> {
        Search {
            params,
            frontier: vec![Entry {
                script: root,
                branch: None,
                parent: None,
                sibling: 0,
                candidates: Vec::new(),
            }],
            explored: Vec::new(),
            coverage: BTreeSet::new(),
            rounds: 0,
            taken: 0,
            folded: 0,
            points: BTreeSet::new(),
        }
    }

    /// Whether every script within the bounds was run or classified a duplicate.
    pub fn exhausted(&self) -> bool {
        self.frontier.is_empty()
    }

    /// Whether the search ends: exhausted, or no runs are left.
    pub fn done(&self) -> bool {
        self.exhausted() || self.taken >= self.params.runs
    }

    /// The scripts taken beyond the run budget.
    pub fn overshoot(&self) -> u64 {
        self.taken.saturating_sub(self.params.runs)
    }

    /// The score of `entry`: the weight of its candidates not yet covered.
    pub fn score<G: Guide<Item = I>>(&self, guide: &G, entry: &Entry<I>) -> u64 {
        entry
            .candidates
            .iter()
            .filter(|c| !self.coverage.contains(c))
            .map(|c| guide.weight(c))
            .sum()
    }

    /// Runs one round on `threads` threads, keeping checkpoints in `store`. An error is
    /// the driver's own, such as a fork the runtime refused, and leaves the state as it
    /// was.
    pub fn round<G: Guide<Item = I>>(
        &mut self,
        target: &Target<'_, G>,
        store: &mut Store,
        store_params: StoreParams,
        threads: usize,
    ) -> Result<(), EngineError> {
        let mut ranked: Vec<(u64, Entry<I>)> = self
            .frontier
            .iter()
            .map(|e| (self.score(target.guide, e), e.clone()))
            .collect();
        ranked.sort_by(|(sa, a), (sb, b)| {
            (
                Reverse(sa),
                a.script.deviations(),
                a.branch,
                a.parent,
                a.sibling,
            )
                .cmp(&(
                    Reverse(sb),
                    b.script.deviations(),
                    b.branch,
                    b.parent,
                    b.sibling,
                ))
        });
        let n = self.params.round.max(1);
        let mut ranked = ranked.into_iter().map(|(_, e)| e);
        let mut jobs: Vec<(Entry<I>, Option<From>)> = Vec::new();
        let mut points = BTreeSet::new();
        let mut folded = 0;
        // A shift is probed only when its turn comes: a root has millions of them.
        while jobs.len() < n {
            let chunk: Vec<(Entry<I>, Option<From>)> = ranked
                .by_ref()
                .take(n - jobs.len())
                .map(|e| {
                    let from = match (e.parent, e.branch) {
                        (Some(run), Some(b)) => store.from(run, b.at),
                        _ => None,
                    };
                    (e, from)
                })
                .collect();
            if chunk.is_empty() {
                break;
            }
            let probed = in_parallel(chunk.len(), threads, |i| {
                let (e, from) = &chunk[i];
                let observer = self.params.bounds.observer?;
                let branch = e.branch?;
                let shift = branch.kind == 1 && matches!(branch.id, EventId::Wake { .. });
                shift.then(|| probe(target, observer, &e.script, branch, from.as_ref()))
            });
            for ((e, from), probed) in chunk.into_iter().zip(probed) {
                if let Some(Probed::Point(point)) = probed.transpose()? {
                    let parent = e.parent.expect("a child");
                    let key = (parent, e.branch.expect("a child"), point);
                    if self.points.contains(&key) || !points.insert(key) {
                        folded += 1;
                        continue;
                    }
                }
                jobs.push((e, from));
            }
        }
        let outputs = run_all(target, &self.params.bounds, store_params, &jobs, threads)?;
        self.frontier = ranked.collect();
        self.points.append(&mut points);
        self.folded += folded;
        for output in outputs {
            let run = self.explored.len();
            self.explored.push(output.explored);
            self.coverage.extend(output.covered);
            let parent = Some(run);
            let extended = !output.children.is_empty();
            for (sibling, (child, candidates)) in output.children.into_iter().enumerate() {
                self.frontier.push(Entry {
                    script: child.script,
                    branch: Some(child.branch),
                    parent,
                    sibling,
                    candidates,
                });
            }
            if extended && !output.checkpoints.is_empty() {
                for (checkpoint, reader) in output.checkpoints {
                    let bytes = checkpoint.to_bytes().len();
                    let key = (run, checkpoint.event_index);
                    let stored = Stored {
                        checkpoint: Arc::new(checkpoint),
                        reader: Arc::new(reader),
                        bytes,
                    };
                    store.checkpoints.insert(key, stored);
                }
                store
                    .observations
                    .insert(run, Arc::new(output.observations));
            }
        }
        self.rounds += 1;
        self.taken += jobs.len() as u64;
        store.prune(&self.frontier, store_params.memory);
        Ok(())
    }

    /// Runs rounds until the search is done.
    pub fn run<G: Guide<Item = I>>(
        &mut self,
        target: &Target<'_, G>,
        store: &mut Store,
        store_params: StoreParams,
        threads: usize,
    ) -> Result<(), EngineError> {
        while !self.done() {
            self.round(target, store, store_params, threads)?;
        }
        Ok(())
    }

    /// Appends the canonical encoding of the state: the format, the parameters, the
    /// frontier in its order, the explored scripts, the coverage ascending, the rounds,
    /// the scripts taken, the shifts folded, and the preemption points ascending. The
    /// store is not part of it.
    pub fn encode<G: Guide<Item = I>>(&self, guide: &G, e: &mut Encoder) {
        e.str(STATE_FORMAT);
        let b = &self.params.bounds;
        e.len(b.deviations);
        e.u64(b.delay);
        e.u64(b.shift);
        e.u128(b.scope.0);
        e.len(b.asynchronous.len());
        for &c in &b.asynchronous {
            e.u32(c);
        }
        e.bool(b.observer.is_some());
        if let Some(o) = b.observer {
            e.u32(o.0);
            e.u8(o.1 as u8);
        }
        e.len(self.params.round);
        e.u64(self.params.runs);
        e.len(self.frontier.len());
        for entry in &self.frontier {
            entry.script.encode(e);
            encode_branch(entry.branch, e);
            e.bool(entry.parent.is_some());
            if let Some(parent) = entry.parent {
                e.len(parent);
            }
            e.len(entry.sibling);
            e.len(entry.candidates.len());
            for c in &entry.candidates {
                guide.encode(c, e);
            }
        }
        e.len(self.explored.len());
        for x in &self.explored {
            x.script.encode(e);
            encode_branch(x.branch, e);
            match &x.class {
                Class::Duplicate => e.u8(0),
                Class::Agreed => e.u8(1),
                Class::Diverged(ordinal) => {
                    e.u8(2);
                    e.u64(*ordinal);
                }
                Class::Failed(msg) => {
                    e.u8(3);
                    e.str(msg);
                }
            }
            e.bool(x.truncated);
        }
        e.len(self.coverage.len());
        for c in &self.coverage {
            guide.encode(c, e);
        }
        e.u64(self.rounds);
        e.u64(self.taken);
        e.u64(self.folded);
        e.len(self.points.len());
        for &(parent, branch, point) in &self.points {
            e.len(parent);
            encode_branch(Some(branch), e);
            e.bool(point.is_some());
            if let Some(point) = point {
                e.u64(point);
            }
        }
    }

    /// The canonical bytes of the state.
    pub fn to_bytes<G: Guide<Item = I>>(&self, guide: &G) -> Vec<u8> {
        let mut e = Encoder::new();
        self.encode(guide, &mut e);
        e.into_bytes()
    }

    /// Reads a state [`Search::encode`] wrote, refusing one no search reaches at a round
    /// boundary: a parent or a branch point where there is none, candidates or coverage
    /// out of order, or a count of scripts taken that is not the scripts explored.
    pub fn decode<G: Guide<Item = I>>(
        guide: &G,
        d: &mut Decoder<'_>,
    ) -> Result<Search<I>, DecodeError> {
        if d.str()? != STATE_FORMAT {
            return Err(invalid("search state format"));
        }
        let deviations = d.len()?;
        let delay = d.u64()?;
        let shift = d.u64()?;
        let scope = LinkSet(d.u128()?);
        let count = d.len()?;
        let asynchronous = (0..count).map(|_| d.u32()).collect::<Result<_, _>>()?;
        let observer = if d.bool()? {
            Some((d.u32()?, Phase::from_u8(d.u8()?)?))
        } else {
            None
        };
        let params = Params {
            bounds: Bounds {
                deviations,
                delay,
                shift,
                scope,
                asynchronous,
                observer,
            },
            round: d.len()?,
            runs: d.u64()?,
        };
        let count = d.len()?;
        let mut frontier = Vec::new();
        for _ in 0..count {
            let script = Script::decode(d)?;
            let branch = decode_branch(d)?;
            let parent = if d.bool()? { Some(d.len()?) } else { None };
            let sibling = d.len()?;
            let candidates = decode_items(guide, d)?;
            if parent.is_some() != branch.is_some() {
                return Err(invalid("a frontier entry's parent"));
            }
            frontier.push(Entry {
                script,
                branch,
                parent,
                sibling,
                candidates,
            });
        }
        let count = d.len()?;
        let mut explored = Vec::new();
        for i in 0..count {
            let script = Script::decode(d)?;
            let branch = decode_branch(d)?;
            let class = match d.u8()? {
                0 => Class::Duplicate,
                1 => Class::Agreed,
                2 => Class::Diverged(d.u64()?),
                3 => Class::Failed(d.str()?.to_owned()),
                tag => {
                    return Err(DecodeError::InvalidTag {
                        what: "a run's class",
                        tag,
                    });
                }
            };
            if branch.is_some() == (i == 0) {
                return Err(invalid("an explored script's branch point"));
            }
            explored.push(Explored {
                script,
                branch,
                class,
                truncated: d.bool()?,
            });
        }
        if frontier
            .iter()
            .any(|e| e.parent.is_some_and(|p| p >= explored.len()))
        {
            return Err(invalid("a frontier entry's parent"));
        }
        let coverage = decode_items(guide, d)?.into_iter().collect();
        let rounds = d.u64()?;
        let taken = d.u64()?;
        let folded = d.u64()?;
        if usize::try_from(taken).ok() != Some(explored.len()) {
            return Err(invalid("the scripts taken"));
        }
        let count = d.len()?;
        let mut points = BTreeSet::new();
        for _ in 0..count {
            let parent = d.len()?;
            let branch = decode_branch(d)?.filter(|_| parent < explored.len());
            let Some(branch) = branch else {
                return Err(invalid("a preemption point's parent"));
            };
            let point = if d.bool()? { Some(d.u64()?) } else { None };
            let key = (parent, branch, point);
            if points.last().is_some_and(|last| *last >= key) {
                return Err(invalid("the preemption points"));
            }
            points.insert(key);
        }
        Ok(Search {
            params,
            frontier,
            explored,
            coverage,
            rounds,
            taken,
            folded,
            points,
        })
    }

    /// Reads exactly one state from `bytes`.
    pub fn from_bytes<G: Guide<Item = I>>(
        guide: &G,
        bytes: &[u8],
    ) -> Result<Search<I>, DecodeError> {
        let mut d = Decoder::new(bytes);
        let search = Search::decode(guide, &mut d)?;
        d.finish()?;
        Ok(search)
    }
}

/// The format of a saved search state.
const STATE_FORMAT: &str = "systemscope-search-4";

/// Why a decoded search state is not one a search reaches.
fn invalid(what: &'static str) -> DecodeError {
    DecodeError::InvalidTag { what, tag: 0 }
}

/// Appends an optional branch point: whether it is present, then its position, kind,
/// and identity.
fn encode_branch(branch: Option<BranchPoint>, e: &mut Encoder) {
    e.bool(branch.is_some());
    if let Some(b) = branch {
        e.u64(b.at);
        e.u8(b.kind);
        b.id.encode(e);
    }
}

/// Reads what [`encode_branch`] wrote.
fn decode_branch(d: &mut Decoder<'_>) -> Result<Option<BranchPoint>, DecodeError> {
    if !d.bool()? {
        return Ok(None);
    }
    let at = d.u64()?;
    let kind = d.u8()?;
    if kind > 1 {
        return Err(DecodeError::InvalidTag {
            what: "a branch point's kind",
            tag: kind,
        });
    }
    let id = EventId::decode(d)?;
    Ok(Some(BranchPoint { at, kind, id }))
}

/// Reads a count and that many items, strictly ascending.
fn decode_items<G: Guide>(guide: &G, d: &mut Decoder<'_>) -> Result<Vec<G::Item>, DecodeError> {
    let count = d.len()?;
    let mut items: Vec<G::Item> = Vec::new();
    for _ in 0..count {
        let item = guide.decode(d)?;
        if items.last().is_some_and(|last| *last >= item) {
            return Err(invalid("items out of order"));
        }
        items.push(item);
    }
    Ok(items)
}

/// Runs every job on up to `threads` threads, the outputs in job order.
fn run_all<G: Guide>(
    target: &Target<'_, G>,
    bounds: &Bounds,
    store: StoreParams,
    jobs: &[(Entry<G::Item>, Option<From>)],
    threads: usize,
) -> Result<Vec<Output<G::Item>>, EngineError> {
    in_parallel(jobs.len(), threads, |i| {
        let (entry, from) = &jobs[i];
        run_one(target, bounds, store, entry, from.as_ref())
    })
    .into_iter()
    .collect()
}

/// `f` of `0..count` on up to `threads` threads, in index order.
fn in_parallel<T: Send>(count: usize, threads: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<T>>> = Mutex::new((0..count).map(|_| None).collect());
    std::thread::scope(|sc| {
        for _ in 0..threads.clamp(1, count.max(1)) {
            sc.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= count {
                        break;
                    }
                    let t = f(i);
                    out.lock().expect("no worker panics")[i] = Some(t);
                }
            });
        }
    });
    out.into_inner()
        .expect("no worker panics")
        .into_iter()
        .map(|t| t.expect("every job ran"))
        .collect()
}

/// What a probe found.
enum Probed {
    /// The runtime classified the shift a duplicate, or the run did not start: left to
    /// its run.
    Left,
    /// Its preemption point: `None` when its effect reaches no observer dispatch before
    /// the stop or the event limit.
    Point(Option<u64>),
}

/// The preemption point of `script`'s shift at `branch` (`docs/m6-design.md` §7.6):
/// the observer's dispatches after `branch` before the first one of an event the
/// shifted wake caused, forked from `from` if given.
fn probe<G: Guide>(
    target: &Target<'_, G>,
    observer: (u32, Phase),
    script: &Script,
    branch: BranchPoint,
    from: Option<&From>,
) -> Result<Probed, EngineError> {
    let profile = &target.plan.profile;
    let mut b = (target.adapter)(script);
    let started = match from {
        Some(f) => b.fork(
            &target.scenario,
            &target.input,
            &target.config,
            profile,
            &f.checkpoint,
        ),
        None => b.start(&target.scenario, &target.input, &target.config, profile),
    };
    if started.is_err() {
        return Ok(Probed::Left);
    }
    let mut rec = match from {
        Some(f) => Choices::after_checkpoint(runtime(&b), f.checkpoint.event_index),
        None => Choices::after_init(runtime(&b)),
    };
    let mut point = PreemptionPoint::new(branch, observer);
    loop {
        if runtime(&b)
            .script()
            .is_some_and(|s| s.duplicates().contains(&branch.id))
        {
            return Ok(Probed::Left);
        }
        if b.finished() != Some(false) || b.step_recorded(&mut rec).is_err() {
            return Ok(Probed::Point(None));
        }
        let i = rec.steps.len() - 1;
        if let Some(n) = point.read(rec.start + i as u64 + 1, &rec.steps[i]) {
            return Ok(Probed::Point(Some(n)));
        }
    }
}

/// Runs one script: forked from `from` if given, else from its initial state.
fn run_one<G: Guide>(
    target: &Target<'_, G>,
    bounds: &Bounds,
    store: StoreParams,
    entry: &Entry<G::Item>,
    from: Option<&From>,
) -> Result<Output<G::Item>, EngineError> {
    let profile = &target.plan.profile;
    let mut b = (target.adapter)(&entry.script);
    let mut reader = target.guide.reader();
    let started = match from {
        Some(f) => {
            b.fork(
                &target.scenario,
                &target.input,
                &target.config,
                profile,
                &f.checkpoint,
            )?;
            reader
                .load(&f.reader)
                .map_err(|why| EngineError::Internal(format!("reader state: {why}")))?;
            Ok(())
        }
        None => b.start(&target.scenario, &target.input, &target.config, profile),
    };
    let explored = |class, truncated| Explored {
        script: entry.script.clone(),
        branch: entry.branch,
        class,
        truncated,
    };
    if let Err(e) = started {
        let recording = Recording {
            streams: vec![Vec::new(); profile.streams().count()],
            failure: Some(e),
        };
        return Ok(Output {
            explored: explored(judge(target, &recording), false),
            children: Vec::new(),
            covered: BTreeSet::new(),
            checkpoints: Vec::new(),
            observations: recording.streams,
        });
    }
    if target.guide.traced() {
        b.capture()?;
    }
    let mut rec = match from {
        Some(f) => Choices::after_checkpoint(runtime(&b), f.checkpoint.event_index),
        None => Choices::after_init(runtime(&b)),
    };
    if from.is_none() {
        reader.start(&rec.origins);
    }
    let mut covered = BTreeSet::new();
    let mut checkpoints = Vec::new();
    let mut truncated = false;
    let failure = loop {
        if let Some(branch) = entry.branch
            && let Some(script) = runtime(&b).script()
            && script.duplicates().contains(&branch.id)
        {
            return Ok(Output {
                explored: explored(Class::Duplicate, false),
                children: Vec::new(),
                covered: BTreeSet::new(),
                checkpoints: Vec::new(),
                observations: Vec::new(),
            });
        }
        if b.finished() == Some(true) {
            rec.stop(runtime(&b))
                .map_err(|_| EngineError::Internal("an unscripted run".to_owned()))?;
            break None;
        }
        let rt = runtime(&b);
        if store.interval > 0
            && let Some(next) = rt.peek_key()
            && rt
                .last_dispatched()
                .is_none_or(|l| l.tick.0 / store.interval < next.tick.0 / store.interval)
        {
            checkpoints.push((b.checkpoint()?, reader.save()));
        }
        match b.step_recorded(&mut rec) {
            Ok(()) => {
                let step = rec.steps.last().expect("a step was recorded");
                let records = b.captured();
                let origins = rec.origins_in(step.scheduled.clone());
                reader
                    .read(step, origins, &records, &mut covered)
                    .map_err(|why| EngineError::Internal(format!("reader: {why}")))?;
            }
            Err(e) => {
                truncated = b.events().is_some_and(|n| n >= target.config.budget);
                break Some(e);
            }
        }
    };
    let mut observations = Vec::new();
    for s in profile.streams() {
        let mut stream = match from {
            Some(f) => {
                let covered = f.checkpoint.mark(&s.stream).map_or(0, |m| m.covered);
                let i = observations.len();
                f.observations[i][..usize::try_from(covered).expect("fits")].to_vec()
            }
            None => Vec::new(),
        };
        stream.extend(b.emitted(&s.stream)?);
        observations.push(stream);
    }
    let recording = Recording {
        streams: observations,
        failure,
    };
    let class = judge(target, &recording);
    let kids = children(&entry.script, entry.branch, &rec, bounds)
        .map_err(|_| EngineError::Internal("an unscripted run".to_owned()))?;
    let offered = target
        .guide
        .candidates(&kids, &rec)
        .map_err(|why| EngineError::Internal(format!("candidates: {why}")))?;
    let children = kids
        .into_iter()
        .zip(offered)
        .map(|(child, items)| {
            let items: BTreeSet<_> = items.into_iter().collect();
            (child, items.into_iter().collect())
        })
        .collect();
    Ok(Output {
        explored: explored(class, truncated),
        children,
        covered,
        checkpoints,
        observations: recording.streams,
    })
}

/// A started adapter's runtime.
fn runtime(b: &RuntimeBackend) -> &systemscope_runtime::runtime::Runtime {
    b.runtime().expect("started")
}

/// How `recording` compares with the reference, as M5 judges.
fn judge<G>(target: &Target<'_, G>, recording: &Recording) -> Class {
    match compare_recordings(&target.plan, &target.reference, recording) {
        Ok(Verdict::Compared(c)) => match &c.primary {
            StreamResult::Agree { .. } if c.failures.is_empty() => Class::Agreed,
            StreamResult::Agree { .. } => Class::Failed(format!("{:?}", c.failures)),
            StreamResult::Diverged { ordinal, .. } => Class::Diverged(*ordinal),
        },
        Ok(Verdict::Incomparable(why)) => Class::Failed(format!("incomparable: {why:?}")),
        Err(e) => Class::Failed(format!("{e}")),
    }
}
