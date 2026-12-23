//! The oracle of `docs/m6-design.md` §17: on small synthetic topologies, an enumerator
//! that shares no code with the choice-point finder, the search tree, or the scripted
//! session lists every dispatch order within the bounds, and the scripts the search tree
//! reaches from the empty one, other than duplicates, must reach exactly those orders,
//! each once.
//!
//! The enumerator is a naive model of the scheduler, after `scheduler_props.rs`: a list
//! of pending events, scanned at every dispatch. It tries every ready event at each pop,
//! every delay of `0..=D` at each scoped send, and every shift of `-E..=E` at each
//! asynchronous wake. The components' behaviors are the workload, and both sides run
//! them.

use std::collections::{BTreeMap, BTreeSet};
use systemscope_contracts::canonical::Decoder;
use systemscope_contracts::component::{
    Component, Delivered, InitContext, PortId, PortSpec, Role, SimContext,
};
use systemscope_contracts::error::SimError;
use systemscope_contracts::event::{EventKey, Phase, ScheduleWhen};
use systemscope_contracts::protocol::Message;
use systemscope_contracts::protocol::mem::{self, MemMsg, TxnId};
use systemscope_contracts::snapshot::{RestoreError, SnapshotReader, SnapshotWriter};
use systemscope_contracts::time::{ClockDomainId, Frequency, Rounding, SimulationClock, Tick};
use systemscope_contracts::topology::LinkLatency;
use systemscope_runtime::choice::{BranchPoint, ChoicePoint, Recording, choice_points};
use systemscope_runtime::jitter::LinkSet;
use systemscope_runtime::orders::{Order as Pair, OrderReader, Reach, Source};
use systemscope_runtime::runtime::{Dispatched, Runtime, SessionConfig};
use systemscope_runtime::script::{EventId, Script};
use systemscope_runtime::search::{Bounds, Child, Children, PreemptionPoint, children};
use systemscope_runtime::topology::TopologyBuilder;

/// Ticks per cycle of the only clock (1 GHz on the default 1 ps tick, at phase 0).
const CYCLE: u64 = 1000;

const PORTS: [&str; 3] = ["p0", "p1", "p2"];

// ---------------------------------------------------------------------------------------
// The workload.

#[derive(Clone, Copy, Debug)]
enum Input {
    Init,
    Wake(u64),
    Msg { port: u16 },
}

#[derive(Clone, Copy, Debug)]
enum When {
    Now,
    Cycles(u64),
}

#[derive(Clone, Copy, Debug)]
enum Action {
    Send {
        port: u16,
        payload: u64,
        when: When,
        phase: Phase,
    },
    Wake {
        when: When,
        token: u64,
        phase: Phase,
    },
}

/// A component of a synthetic topology: its ports' roles and its reactions.
#[derive(Clone, Debug)]
enum Behavior {
    /// The diamond's sides: a wake at cycle 1, which sends on port 0 now.
    Side,
    /// The diamond's join: each message, on port 0 or 1, is forwarded on port 2 as the
    /// count of messages so far times 2, plus the port.
    Join { count: u64 },
    /// The conditional wake of §7.2: wakes A (1) and B (2) at cycle 1; A sets the flag,
    /// B wakes W (3) now unless it is set, and W sends on port 0.
    Flag { flag: bool },
    /// A periodic timer: wakes at cycles 2, 4, and 6, each from the last, each sending on
    /// port 0 now in its phase: the first in `COMPLETE`, the others in `REQUEST`.
    Timer { count: u64 },
    /// Steps at cycles 1 to 4, each a cycle after the last; a message on port 0 is
    /// answered on port 1, in `COMPLETE`, with the steps taken so far.
    Worker { steps: u64 },
    /// Wakes at cycle `k`, and 2 cycles after that if `again`; each wake sends on port 0
    /// now in `phase`.
    Sender { k: u64, phase: Phase, again: bool },
    /// Wakes at cycles 1, 3, and 4, each from the last; accepts messages on ports 0 and 1.
    Meet,
    /// Accepts everything.
    Sink,
}

impl Behavior {
    fn roles(&self) -> Vec<Role> {
        use Role::{Initiator, Target};
        match self {
            Behavior::Side
            | Behavior::Flag { .. }
            | Behavior::Timer { .. }
            | Behavior::Sender { .. } => vec![Initiator],
            Behavior::Meet => vec![Target, Target],
            Behavior::Join { .. } => vec![Target, Target, Initiator],
            Behavior::Worker { .. } => vec![Target, Initiator],
            Behavior::Sink => vec![Target],
        }
    }

    fn react(&mut self, input: Input) -> Vec<Action> {
        use Phase::{Complete, Request};
        let send = |port, payload, phase| Action::Send {
            port,
            payload,
            when: When::Now,
            phase,
        };
        let wake = |k, token, phase| Action::Wake {
            when: When::Cycles(k),
            token,
            phase,
        };
        match (self, input) {
            (Behavior::Side, Input::Init) => vec![wake(1, 0, Request)],
            (Behavior::Side, Input::Wake(_)) => vec![send(0, 0, Request)],
            (Behavior::Join { count }, Input::Msg { port }) => {
                *count += 1;
                vec![send(2, *count * 2 + u64::from(port), Request)]
            }
            (Behavior::Flag { .. }, Input::Init) => vec![wake(1, 1, Request), wake(1, 2, Request)],
            (Behavior::Flag { flag }, Input::Wake(1)) => {
                *flag = true;
                Vec::new()
            }
            (Behavior::Flag { flag: false }, Input::Wake(2)) => vec![Action::Wake {
                when: When::Now,
                token: 3,
                phase: Request,
            }],
            (Behavior::Flag { .. }, Input::Wake(3)) => vec![send(0, 3, Request)],
            (Behavior::Timer { .. }, Input::Init) => vec![wake(2, 0, Complete)],
            (Behavior::Timer { count }, Input::Wake(_)) => {
                *count += 1;
                let phase = if *count == 1 { Complete } else { Request };
                let mut out = vec![send(0, *count, phase)];
                if *count < 3 {
                    out.push(wake(2, *count, Request));
                }
                out
            }
            (Behavior::Worker { .. }, Input::Init) => vec![wake(1, 0, Request)],
            (Behavior::Worker { steps }, Input::Wake(_)) => {
                *steps += 1;
                if *steps < 4 {
                    vec![wake(1, *steps, Request)]
                } else {
                    Vec::new()
                }
            }
            (Behavior::Worker { steps }, Input::Msg { .. }) => vec![send(1, *steps, Complete)],
            (Behavior::Sender { k, .. }, Input::Init) => vec![wake(*k, 0, Request)],
            (Behavior::Sender { phase, again, .. }, Input::Wake(token)) => {
                let mut out = vec![send(0, token, *phase)];
                if *again && token == 0 {
                    out.push(wake(2, 1, Request));
                }
                out
            }
            (Behavior::Meet, Input::Init) => vec![wake(1, 0, Request)],
            (Behavior::Meet, Input::Wake(0)) => vec![wake(2, 1, Request)],
            (Behavior::Meet, Input::Wake(1)) => vec![wake(1, 2, Request)],
            _ => Vec::new(),
        }
    }

    fn state(&self) -> u64 {
        match *self {
            Behavior::Join { count } | Behavior::Timer { count } => count,
            Behavior::Flag { flag } => u64::from(flag),
            Behavior::Worker { steps } => steps,
            Behavior::Side | Behavior::Sender { .. } | Behavior::Meet | Behavior::Sink => 0,
        }
    }

    fn set_state(&mut self, value: u64) {
        match self {
            Behavior::Join { count } | Behavior::Timer { count } => *count = value,
            Behavior::Flag { flag } => *flag = value != 0,
            Behavior::Worker { steps } => *steps = value,
            Behavior::Side | Behavior::Sender { .. } | Behavior::Meet | Behavior::Sink => {}
        }
    }
}

/// A synthetic topology: its components, its links `(a, port, b, port, cycles)` with no
/// latency for `None`, the delay scope, and the asynchronous set.
struct Topology {
    components: Vec<Behavior>,
    links: Vec<(u32, u16, u32, u16, Option<u64>)>,
    scope: Vec<u32>,
    asynchronous: Vec<u32>,
}

/// §8.3's generated-event diamond: two sides whose zero-latency sends reach the join in
/// the current phase, and the join's forwards on a scoped link.
fn diamond() -> Topology {
    Topology {
        components: vec![
            Behavior::Side,
            Behavior::Side,
            Behavior::Join { count: 0 },
            Behavior::Sink,
        ],
        links: vec![
            (0, 0, 2, 0, None),
            (1, 0, 2, 1, None),
            (2, 2, 3, 0, Some(1)),
        ],
        scope: vec![2],
        asynchronous: Vec::new(),
    }
}

/// §7.2's conditional wake: a reordering adds an event to its group, or removes it.
fn conditional() -> Topology {
    Topology {
        components: vec![Behavior::Flag { flag: false }, Behavior::Sink],
        links: vec![(0, 0, 1, 0, Some(1))],
        scope: vec![0],
        asynchronous: Vec::new(),
    }
}

/// §7.6's periodic asynchronous wake, preempting a worker between two of its steps.
fn preemption() -> Topology {
    Topology {
        components: vec![
            Behavior::Timer { count: 0 },
            Behavior::Worker { steps: 0 },
            Behavior::Sink,
        ],
        links: vec![(0, 0, 1, 0, None), (1, 1, 2, 0, Some(1))],
        scope: vec![1],
        asynchronous: vec![0],
    }
}

/// Sources crossing at one asynchronous component, for §11.1's orders: a scoped message
/// arriving at cycle 3 in `REQUEST`, in a tie group with the component's second wake;
/// unscoped ones at cycles 2 and 4 in `COMPLETE`; and the component's wakes at cycles 1,
/// 3, and 4.
fn crossing() -> Topology {
    Topology {
        components: vec![
            Behavior::Sender {
                k: 1,
                phase: Phase::Request,
                again: false,
            },
            Behavior::Sender {
                k: 1,
                phase: Phase::Complete,
                again: true,
            },
            Behavior::Meet,
        ],
        links: vec![(0, 0, 2, 0, Some(2)), (1, 0, 2, 1, Some(1))],
        scope: vec![0],
        asynchronous: vec![2],
    }
}

// ---------------------------------------------------------------------------------------
// The scripted session's side.

struct Actor(Behavior);

fn message(payload: u64) -> Message {
    MemMsg::ReadReq {
        txn: TxnId(payload),
        addr: 0,
        len: 4,
    }
    .into()
}

fn when(w: When) -> ScheduleWhen {
    match w {
        When::Now => ScheduleWhen::Now,
        When::Cycles(k) => ScheduleWhen::Cycles {
            domain: ClockDomainId(0),
            k,
        },
    }
}

fn act(actions: Vec<Action>, ctx: &mut dyn InitContext) -> Result<(), SimError> {
    for a in actions {
        match a {
            Action::Send {
                port,
                payload,
                when: w,
                phase,
            } => ctx.send(PortId(port), message(payload), when(w), phase)?,
            Action::Wake {
                when: w,
                token,
                phase,
            } => ctx.wake_self(when(w), phase, token)?,
        }
    }
    Ok(())
}

impl Component for Actor {
    fn type_name(&self) -> &'static str {
        "test.actor"
    }
    fn ports(&self) -> Vec<PortSpec> {
        let roles = self.0.roles();
        roles
            .into_iter()
            .zip(PORTS)
            .map(|(role, name)| PortSpec {
                name,
                protocol: mem::PROTOCOL,
                role,
            })
            .collect()
    }
    fn init(&mut self, ctx: &mut dyn InitContext) -> Result<(), SimError> {
        act(self.0.react(Input::Init), ctx)
    }
    fn handle_event(&mut self, ev: &Delivered, ctx: &mut dyn SimContext) -> Result<(), SimError> {
        let input = match ev {
            Delivered::Wake { token } => Input::Wake(*token),
            Delivered::Message { port, msg } => {
                assert!(matches!(msg, Message::Mem(MemMsg::ReadReq { .. })));
                Input::Msg { port: port.0 }
            }
        };
        act(self.0.react(input), ctx)
    }
    fn snapshot_schema_version(&self) -> u32 {
        0
    }
    fn snapshot(&self, w: &mut SnapshotWriter) {
        w.u64(self.0.state());
    }
    fn restore(&mut self, r: &mut SnapshotReader<'_>, _: u32) -> Result<(), RestoreError> {
        self.0.set_state(r.u64()?);
        Ok(())
    }
}

fn platform(topology: &Topology, script: &Script) -> Runtime {
    let mut t = TopologyBuilder::new(SimulationClock::default());
    t.add_clock(
        Frequency::from_hz(1_000_000_000).unwrap(),
        Tick::ZERO,
        Rounding::Floor,
    )
    .unwrap();
    let ids: Vec<_> = topology
        .components
        .iter()
        .enumerate()
        .map(|(i, b)| t.add_component(format!("soc.c{i}"), Box::new(Actor(b.clone()))))
        .collect();
    for &(a, pa, b, pb, cycles) in &topology.links {
        let latency = cycles.map(|k| LinkLatency::Cycles {
            domain: ClockDomainId(0),
            k,
        });
        t.connect(
            (ids[a as usize], PORTS[usize::from(pa)]),
            (ids[b as usize], PORTS[usize::from(pb)]),
            latency,
        );
    }
    t.elaborate(SessionConfig {
        script: Some(script.clone()),
        ..SessionConfig::default()
    })
    .unwrap()
}

/// A dispatch order: every dispatched event's tick, phase, and identity.
type Order = Vec<(u64, Phase, EventId)>;

fn order_of(steps: &[Dispatched]) -> Order {
    steps
        .iter()
        .map(|d| (d.key.tick.0, d.key.phase, d.id.unwrap()))
        .collect()
}

/// `script`'s run from init, and the events whose deviations the runtime classified
/// duplicates.
fn record(topology: &Topology, script: &Script) -> (Recording, Vec<EventId>) {
    let mut rt = platform(topology, script);
    rt.init().unwrap();
    let mut rec = Recording::after_init(&rt);
    while rec.step(&mut rt).unwrap().is_some() {}
    assert!(rec.origins.windows(2).all(|w| w[0].0 < w[1].0));
    // The origins of `init` and of each step partition the recording's.
    let mut parts = rec.origins_in(rec.init.clone()).to_vec();
    for step in &rec.steps {
        let part = rec.origins_in(step.scheduled.clone());
        assert!(part.iter().all(|o| step.scheduled.contains(&o.0)));
        parts.extend_from_slice(part);
    }
    assert_eq!(parts, rec.origins);
    let duplicates = rt.script().unwrap().duplicates().to_vec();
    (rec, duplicates)
}

/// The tick `id` is dispatched at in `rec`.
fn tick_of(rec: &Recording, id: EventId) -> u64 {
    let step = rec.steps.iter().find(|s| s.event.id == Some(id));
    step.unwrap().event.key.tick.0
}

/// A script the search reached, with its branch point of latest order.
struct Reached {
    script: Script,
    last: Option<BranchPoint>,
    order: Order,
}

/// The sign of `child`'s deviation of `id`: +1 for a delay.
fn sign(child: &Script, id: EventId) -> i64 {
    child
        .shifts
        .iter()
        .find(|&&((component, ordinal), _)| EventId::Wake { component, ordinal } == id)
        .map_or(1, |s| s.1.signum())
}

/// Every script the search tree (`runtime::search`) reaches from `script`: duplicates
/// are counted in `duplicates` and not extended. The runtime's classification of each
/// duplicate is checked against one by effective tick, from the children's full runs.
fn search(
    topology: &Topology,
    bounds: &Bounds,
    script: Script,
    last: Option<BranchPoint>,
    out: &mut Vec<Reached>,
    duplicates: &mut usize,
    passes: &mut usize,
) {
    let (rec, flagged) = record(topology, &script);
    assert_eq!(flagged, [], "{script:?}");
    let header = platform(topology, &script).trace_header();
    let domains = header.clock_domains.clone();
    let reach = Reach::new(bounds.clone(), header.clock_domains, header.links);
    let children = children(&script, last, &rec, bounds).unwrap();
    out.push(Reached {
        order: order_of(
            &rec.steps
                .iter()
                .map(|s| s.event.clone())
                .collect::<Vec<_>>(),
        ),
        script,
        last,
    });
    // The effective ticks seen for each deviated event and sign, from its parent's on.
    let mut seen: BTreeMap<(EventId, i64), Vec<u64>> = BTreeMap::new();
    for child in children {
        let id = child.branch.id;
        let (child_rec, flagged) = record(topology, &child.script);
        if child.branch.kind == 1 {
            // The parent's origin of the event gives the child's tick (§11.2).
            let step = rec.steps.iter().find(|s| s.event.id == Some(id)).unwrap();
            let origin = rec.origin(step.event.key.sequence).unwrap();
            let predicted = match id {
                EventId::Msg { link, dir, ordinal } => {
                    let d = child
                        .script
                        .delays
                        .iter()
                        .find(|d| d.0 == (link, dir, ordinal));
                    origin.delayed(d.unwrap().1, &domains)
                }
                EventId::Wake { component, ordinal } => {
                    let s = child
                        .script
                        .shifts
                        .iter()
                        .find(|s| s.0 == (component, ordinal));
                    origin.shifted(s.unwrap().1, step.event.key.phase, &domains)
                }
            };
            assert_eq!(
                predicted.unwrap().0,
                tick_of(&child_rec, id),
                "{:?}",
                child.script
            );
        }
        *passes += check_passes(&reach, &child, &rec, &child_rec);
        let duplicate = child.branch.kind == 1 && {
            let ticks = seen
                .entry((id, sign(&child.script, id)))
                .or_insert_with(|| vec![tick_of(&rec, id)]);
            let tick = tick_of(&child_rec, id);
            let again = ticks.contains(&tick);
            ticks.push(tick);
            again
        };
        let expected: &[EventId] = if duplicate { &[id] } else { &[] };
        assert_eq!(flagged, expected, "{:?}", child.script);
        if duplicate {
            *duplicates += 1;
        } else {
            search(
                topology,
                bounds,
                child.script,
                Some(child.branch),
                out,
                duplicates,
                passes,
            );
        }
    }
}

// ---------------------------------------------------------------------------------------
// The naive model.

#[derive(Clone, Copy, Debug)]
struct Pending {
    tick: u64,
    phase: Phase,
    counter: u64,
    id: EventId,
    target: u32,
    input: Input,
}

/// The next clock edge at or after `tick`, plus `k` cycles.
fn cycles_after(tick: u64, k: u64) -> u64 {
    tick.div_ceil(CYCLE) * CYCLE + k * CYCLE
}

/// One run of the model under `choices`, which picks the option of each decision in
/// turn, taking option 0, the scheduler's own, past its end.
struct Model<'a> {
    topology: &'a Topology,
    bounds: (u64, i64),
    behaviors: Vec<Behavior>,
    pending: Vec<Pending>,
    now: (u64, Phase),
    counter: u64,
    /// Per directed link: messages sent and the latest delivery tick.
    lanes: BTreeMap<(u32, u8), (u64, u64)>,
    wakes: Vec<u64>,
    choices: &'a [usize],
    /// Each decision's option count and the option taken.
    decisions: Vec<(usize, usize)>,
}

impl Model<'_> {
    fn decide(&mut self, options: usize) -> usize {
        let taken = self.choices.get(self.decisions.len()).copied().unwrap_or(0);
        assert!(taken < options);
        self.decisions.push((options, taken));
        taken
    }

    fn schedule(&mut self, (tick, phase): (u64, Phase), id: EventId, target: u32, input: Input) {
        // S1 and S2.
        assert!(
            (tick, phase) >= self.now,
            "{id:?} at {tick} before {:?}",
            self.now
        );
        self.pending.push(Pending {
            tick,
            phase,
            counter: self.counter,
            id,
            target,
            input,
        });
        self.counter += 1;
    }

    fn resolve(&self, when: When) -> u64 {
        match when {
            When::Now => self.now.0,
            When::Cycles(k) => cycles_after(self.now.0, k),
        }
    }

    fn react(&mut self, me: u32, input: Input) {
        let actions = self.behaviors[me as usize].react(input);
        for a in actions {
            match a {
                Action::Send {
                    when, port, phase, ..
                } => self.send(me, port, when, phase),
                Action::Wake { when, token, phase } => self.wake(me, when, token, phase),
            }
        }
    }

    fn send(&mut self, me: u32, port: u16, when: When, phase: Phase) {
        let (index, &(a, pa, b, pb, cycles)) = self
            .topology
            .links
            .iter()
            .enumerate()
            .find(|(_, l)| (l.0 == me && l.1 == port) || (l.2 == me && l.3 == port))
            .unwrap();
        let (dir, target, at) = if a == me && pa == port {
            (0u8, b, pb)
        } else {
            (1, a, pa)
        };
        let link = u32::try_from(index).unwrap();
        let sent = self.resolve(when);
        let mut tick = cycles.map_or(sent, |k| cycles_after(sent, k));
        if let Some(k) = cycles
            && self.topology.scope.contains(&link)
        {
            let d = self.decide(usize::try_from(self.bounds.0).unwrap() + 1) as u64;
            tick = cycles_after(sent, k + d);
        }
        let lane = self.lanes.entry((link, dir)).or_insert((0, 0));
        let tick = tick.max(lane.1);
        let ordinal = lane.0;
        *lane = (ordinal + 1, tick);
        let id = EventId::Msg { link, dir, ordinal };
        self.schedule((tick, phase), id, target, Input::Msg { port: at });
    }

    fn wake(&mut self, me: u32, when: When, token: u64, phase: Phase) {
        let mut tick = self.resolve(when);
        if self.topology.asynchronous.contains(&me) {
            let e = self.bounds.1;
            let options = usize::try_from(2 * e).unwrap() + 1;
            // Option 0 is no shift; then -E..=-1 and 1..=E.
            let taken = i64::try_from(self.decide(options)).unwrap();
            let s = match taken {
                0 => 0,
                t if t <= e => -t,
                t => t - e,
            };
            if s != 0 {
                let When::Cycles(k) = when else {
                    panic!("a shifted wake is not in cycles");
                };
                let k = k.saturating_add_signed(s);
                tick = cycles_after(self.now.0, k);
                if tick == self.now.0 && phase < self.now.1 {
                    tick += 1;
                }
            }
        }
        let ordinal = self.wakes[me as usize];
        self.wakes[me as usize] += 1;
        let id = EventId::Wake {
            component: me,
            ordinal,
        };
        self.schedule((tick, phase), id, me, Input::Wake(token));
    }

    /// The events that may be dispatched next: those of the least `(tick, phase)` with
    /// no earlier message of their lane pending, the scheduler's own first.
    fn ready(&self) -> Vec<usize> {
        let Some(least) = self.pending.iter().map(|p| (p.tick, p.phase)).min() else {
            return Vec::new();
        };
        let lane = |id: EventId| match id {
            EventId::Msg { link, dir, ordinal } => Some((link, dir, ordinal)),
            EventId::Wake { .. } => None,
        };
        let mut ready: Vec<usize> = (0..self.pending.len())
            .filter(|&i| {
                let p = self.pending[i];
                (p.tick, p.phase) == least
                    && lane(p.id).is_none_or(|(link, dir, ordinal)| {
                        !self.pending.iter().any(|q| {
                            lane(q.id).is_some_and(|(l, d, o)| (l, d) == (link, dir) && o < ordinal)
                        })
                    })
            })
            .collect();
        ready.sort_by_key(|&i| self.pending[i].counter);
        ready
    }

    fn run(
        topology: &Topology,
        bounds: (u64, i64),
        choices: &[usize],
    ) -> (Order, Vec<(usize, usize)>) {
        let mut m = Model {
            topology,
            bounds,
            behaviors: topology.components.clone(),
            pending: Vec::new(),
            now: (0, Phase::Request),
            counter: 0,
            lanes: BTreeMap::new(),
            wakes: vec![0; topology.components.len()],
            choices,
            decisions: Vec::new(),
        };
        for me in 0..topology.components.len() {
            m.react(u32::try_from(me).unwrap(), Input::Init);
        }
        let mut order = Vec::new();
        loop {
            let ready = m.ready();
            if ready.is_empty() {
                break;
            }
            let taken = if ready.len() > 1 {
                m.decide(ready.len())
            } else {
                0
            };
            let p = m.pending.remove(ready[taken]);
            m.now = (p.tick, p.phase);
            order.push((p.tick, p.phase, p.id));
            m.react(p.target, p.input);
        }
        (order, m.decisions)
    }
}

/// Every distinct dispatch order of the model with at most `k` deviations: each
/// decision's option other than 0 is one.
fn enumerate(topology: &Topology, bounds: (u64, i64), k: usize) -> BTreeSet<Order> {
    let mut orders = BTreeSet::new();
    let mut stack: Vec<Vec<usize>> = vec![Vec::new()];
    while let Some(choices) = stack.pop() {
        let (order, decisions) = Model::run(topology, bounds, &choices);
        orders.insert(order);
        let used = choices.iter().filter(|&&c| c != 0).count();
        if used == k {
            continue;
        }
        for i in choices.len()..decisions.len() {
            for alt in 1..decisions[i].0 {
                let mut child: Vec<usize> = decisions[..i].iter().map(|d| d.1).collect();
                child.push(alt);
                stack.push(child);
            }
        }
    }
    orders
}

// ---------------------------------------------------------------------------------------
// The checks.

fn check(topology: &Topology, bounds: (u64, i64), k: usize) -> (usize, usize, usize, usize) {
    let mut reached = Vec::new();
    let mut duplicates = 0;
    let mut passes = 0;
    let tree = Bounds {
        deviations: k,
        delay: bounds.0,
        shift: bounds.1.unsigned_abs(),
        scope: LinkSet::of(&topology.scope),
        asynchronous: topology.asynchronous.clone(),
        observer: None,
    };
    search(
        topology,
        &tree,
        Script::default(),
        None,
        &mut reached,
        &mut duplicates,
        &mut passes,
    );
    let expected = enumerate(topology, bounds, k);
    let mut by_order: BTreeMap<&Order, Vec<&Script>> = BTreeMap::new();
    for r in &reached {
        by_order.entry(&r.order).or_default().push(&r.script);
    }
    for (order, scripts) in &by_order {
        assert_eq!(scripts.len(), 1, "{order:?} by {scripts:?}");
    }
    let orders: BTreeSet<Order> = by_order.keys().map(|&o| o.clone()).collect();
    let missing: Vec<_> = expected.difference(&orders).collect();
    let extra: Vec<_> = orders.difference(&expected).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "missing {missing:?}, extra {extra:?}"
    );
    // A fork of each script's parent just before its last branch point runs on as the
    // script does from init. So does one from each of the parent's tick boundaries
    // before it (§9.4), and recorded from there it yields the script's children.
    let mut boundaries = 0;
    for r in &reached {
        let Some(last) = r.last else { continue };
        let Some(before) = last.at.checked_sub(1) else {
            continue;
        };
        let parent = reached
            .iter()
            .find(|p| p.script != r.script && is_parent(&p.script, &r.script))
            .unwrap();
        let (whole, _) = record(topology, &r.script);
        let expected = children(&r.script, r.last, &whole, &tree).unwrap();
        let mut rt = platform(topology, &parent.script);
        rt.init().unwrap();
        for k in 0..=before {
            let index = usize::try_from(k).unwrap();
            let boundary = k == 0 || parent.order[index - 1].0 < parent.order[index].0;
            if k == before || boundary {
                let snapshot = rt.snapshot().unwrap();
                let mut forked = platform(topology, &r.script);
                forked.fork(&snapshot).unwrap();
                let mut part = Recording::after_checkpoint(&forked, k);
                while part.step(&mut forked).unwrap().is_some() {}
                assert_eq!(part.scheduled_at(part.init.end - 1), k);
                let rest: Vec<Dispatched> = part.steps.iter().map(|s| s.event.clone()).collect();
                assert_eq!(order_of(&rest), r.order[index..], "{:?} {k}", r.script);
                if boundary {
                    assert_eq!(
                        children(&r.script, r.last, &part, &tree).unwrap(),
                        expected,
                        "{:?} {k}",
                        r.script
                    );
                    boundaries += usize::from(k > 0);
                }
            }
            if k < before {
                rt.step().unwrap().unwrap();
            }
        }
    }
    // A run stopped after `m` events, with the events pending there, has the whole run's
    // choice points that branch at or before the stop.
    for r in &reached {
        let (whole, _) = record(topology, &r.script);
        let points = choice_points(&whole, tree.scope, &tree.asynchronous, None).unwrap();
        let mut rt = platform(topology, &r.script);
        rt.init().unwrap();
        let mut rec = Recording::after_init(&rt);
        loop {
            let mut stopped = rec.clone();
            stopped.stop(&rt).unwrap();
            let m = rec.steps.len() as u64;
            let before: Vec<ChoicePoint> = points
                .iter()
                .filter(|p| p.branch.at <= m)
                .cloned()
                .collect();
            assert_eq!(
                choice_points(&stopped, tree.scope, &tree.asynchronous, None).unwrap(),
                before,
                "{:?} {m}",
                r.script
            );
            if rec.step(&mut rt).unwrap().is_none() {
                break;
            }
        }
    }
    // Each run's orders, read step by step and resumed from the reader's state at each
    // boundary, are those of every pair of its events in reach (§11.1).
    let header = platform(topology, &Script::default()).trace_header();
    let reach = Reach::new(tree.clone(), header.clock_domains.clone(), header.links);
    let mut explored = 0;
    for r in &reached {
        let (whole, _) = record(topology, &r.script);
        let mut reader = OrderReader::new(reach.clone());
        reader.scheduled(whole.origins_in(whole.init.clone()));
        let mut covered = BTreeSet::new();
        let mut states = vec![(reader.save(), covered.clone())];
        for step in &whole.steps {
            let origins = whole.origins_in(step.scheduled.clone());
            reader.read(step, origins, &mut covered).unwrap();
            states.push((reader.save(), covered.clone()));
        }
        assert_eq!(
            covered,
            in_reach(&tree, &header.clock_domains, &whole),
            "{:?}",
            r.script
        );
        for (k, (state, prefix)) in states.into_iter().enumerate() {
            let mut resumed = OrderReader::new(reach.clone());
            resumed.load(&state).unwrap();
            let mut rest = prefix;
            for step in &whole.steps[k..] {
                let origins = whole.origins_in(step.scheduled.clone());
                resumed.read(step, origins, &mut rest).unwrap();
            }
            assert_eq!(rest, covered, "{:?} {k}", r.script);
        }
        // Nothing is pending at the end, and the reader keeps no origin.
        let state = reader.save();
        assert_eq!(Decoder::new(&state).len().unwrap(), 0, "{:?}", r.script);
        explored += covered.len();
    }
    assert!(explored > 0);
    (reached.len(), duplicates, boundaries, passes)
}

/// The events `child`'s deviation moves past, checked against its run: each comes on the
/// other side of the moved event, and they are every event of the moved event's target,
/// scheduled before the first dispatch the child changes, that does. The count found.
fn check_passes(reach: &Reach, child: &Child, parent: &Recording, run: &Recording) -> usize {
    let passes = reach.passes(child, parent).unwrap();
    let ids =
        |r: &Recording| -> Vec<EventId> { r.steps.iter().map(|s| s.event.id.unwrap()).collect() };
    let (p, c) = (ids(parent), ids(run));
    let pos = |v: &[EventId], id: EventId| v.iter().position(|&x| x == id);
    let moved = match child.branch.kind {
        0 => *child
            .script
            .picks
            .iter()
            .find(|e| e.0 == child.branch.id)
            .unwrap()
            .1
            .last()
            .unwrap(),
        _ => child.branch.id,
    };
    let first = p.iter().zip(&c).position(|(a, b)| a != b);
    let (Some(first), Some(at)) = (first, pos(&p, moved)) else {
        assert_eq!(passes, [], "{:?}", child.script);
        return 0;
    };
    let target = reach.target(moved);
    let before = parent.steps[first].scheduled.start;
    let flipped: BTreeSet<EventId> = parent
        .steps
        .iter()
        .filter(|s| s.event.target.0 == target && s.event.key.sequence < before)
        .map(|s| s.event.id.unwrap())
        .filter(|&y| y != moved)
        .filter(|&y| match (pos(&p, y), pos(&c, y), pos(&c, moved)) {
            (Some(a), Some(x), Some(z)) => (a < at) != (x < z),
            _ => false,
        })
        .collect();
    let passed: BTreeSet<EventId> = passes.iter().map(|q| q.other).collect();
    assert_eq!(passed, flipped, "{:?}", child.script);
    for q in &passes {
        assert_eq!((q.component, q.moved), (target, moved));
        let (x, z) = (pos(&c, q.other).unwrap(), pos(&c, moved).unwrap());
        assert_eq!(z < x, q.moved_first, "{:?}", child.script);
    }
    // The candidates are the orders of the sources of each pair as the child runs them.
    let orders: BTreeSet<Pair> = passes
        .iter()
        .map(|q| {
            let (x, z) = (pos(&c, q.other).unwrap(), pos(&c, moved).unwrap());
            let (first, second) = if z < x {
                (moved, q.other)
            } else {
                (q.other, moved)
            };
            Pair {
                component: target,
                first: Source::of(first),
                second: Source::of(second),
            }
        })
        .collect();
    let candidates = reach.candidates(child, parent).unwrap();
    assert_eq!(candidates, orders.into_iter().collect::<Vec<_>>());
    passes.len()
}

/// The orders of every pair of `rec`'s events at one component in reach of a deviation
/// within `bounds`, by the definition of §11.1.
fn in_reach(
    bounds: &Bounds,
    domains: &[systemscope_contracts::time::ClockDomain],
    rec: &Recording,
) -> BTreeSet<Pair> {
    let e = i64::try_from(bounds.shift).unwrap();
    let delayed = |key: EventKey, id: EventId| match id {
        EventId::Msg { link, .. } if bounds.delay > 0 && bounds.scope.contains(link) => {
            rec.origin(key.sequence).map(|o| EventKey {
                tick: o.delayed(bounds.delay, domains).unwrap(),
                ..key
            })
        }
        _ => None,
    };
    let shifted = |key: EventKey, id: EventId, s: i64| match id {
        EventId::Wake { component, .. } if e > 0 && bounds.asynchronous.contains(&component) => {
            rec.origin(key.sequence).map(|o| EventKey {
                tick: o.shifted(s, key.phase, domains).unwrap(),
                ..key
            })
        }
        _ => None,
    };
    let mut out = BTreeSet::new();
    for (j, y) in rec.steps.iter().enumerate() {
        for x in &rec.steps[..j] {
            if x.event.target != y.event.target {
                continue;
            }
            let (xk, yk) = (x.event.key, y.event.key);
            let (xi, yi) = (x.event.id.unwrap(), y.event.id.unwrap());
            let lane = matches!((xi, yi), (EventId::Msg { .. }, EventId::Msg { .. }))
                && Source::of(xi) == Source::of(yi);
            let grouped = (xk.tick, xk.phase) == (yk.tick, yk.phase);
            let by_delay = !lane && delayed(xk, xi).is_some_and(|r| r > yk);
            let by_shift = shifted(xk, xi, e).is_some_and(|r| r > yk);
            let by_earlier = shifted(yk, yi, -e).is_some_and(|r| r < xk);
            if grouped || by_delay || by_shift || by_earlier {
                out.insert(Pair {
                    component: y.event.target.0,
                    first: Source::of(xi),
                    second: Source::of(yi),
                });
            }
        }
    }
    out
}

/// Whether `child` is `parent` with one deviation more.
fn is_parent(parent: &Script, child: &Script) -> bool {
    let entries = |s: &Script| {
        s.delays.len() + s.shifts.len() + s.picks.iter().map(|p| p.1.len()).sum::<usize>()
    };
    if entries(parent) + 1 != entries(child) {
        return false;
    }
    parent.delays.iter().all(|d| child.delays.contains(d))
        && parent.shifts.iter().all(|s| child.shifts.contains(s))
        && parent.picks.iter().all(|(d, events)| {
            child
                .picks
                .iter()
                .any(|(c, more)| c == d && more.starts_with(events))
        })
}

#[test]
fn the_diamond_reaches_every_order_once() {
    // Scripts reached, duplicates, and forks from a tick boundary after init that a
    // branch point follows: a committed expectation for mutants (§17).
    assert_eq!(check(&diamond(), (2, 0), 3), (34, 12, 0, 2));
}

#[test]
fn the_conditional_wake_reaches_every_order_once() {
    // B, A, W and B, W, A, each with W's message delayed 0, 1, or 2 cycles; and A, B.
    assert_eq!(check(&conditional(), (2, 0), 3), (7, 0, 0, 2));
}

#[test]
fn sources_crossing_at_an_asynchronous_component_reach_every_order_once() {
    assert_eq!(check(&crossing(), (2, 1), 2), (89, 0, 113, 48));
    assert_eq!(check(&crossing(), (1, 2), 2), (125, 16, 175, 82));
}

#[test]
fn a_periodic_wake_preempting_a_worker_reaches_every_order_once() {
    // Shifts of 3 cycles earlier go no earlier than 2 do: duplicates.
    assert_eq!(check(&preemption(), (1, 3), 2), (169, 20, 500, 10));
}

/// §7.6's preemption points on the preemption topology, observed at the worker, and on
/// it with the timer's messages relayed through a join: each shift of the root's timer
/// wakes, run whole, is read by `PreemptionPoint`, and checked against the worker's
/// dispatches counted by hand up to the shifted wake's message. Shifts reach more than
/// one point, and some share one.
#[test]
fn a_shifts_preemption_point_counts_the_observers_dispatches_before_its_effect() {
    let relayed = Topology {
        components: vec![
            Behavior::Timer { count: 0 },
            Behavior::Join { count: 0 },
            Behavior::Worker { steps: 0 },
            Behavior::Sink,
            // Never sends in these runs: its flag is set before its send.
            Behavior::Flag { flag: false },
        ],
        links: vec![
            (0, 0, 1, 0, Some(1)),
            (4, 0, 1, 1, None),
            (1, 2, 2, 0, Some(1)),
            (2, 1, 3, 0, Some(1)),
        ],
        scope: Vec::new(),
        asynchronous: vec![0],
    };
    // The worker steps in `REQUEST`; the timer's first message reaches it in `COMPLETE`.
    for (topology, observer, link) in [(preemption(), 1, 0), (relayed, 2, 2)] {
        preemption_points(&topology, (observer, Phase::Request), link);
    }
}

/// `link` delivers the timer's messages to `observer`, the `n`-th of them the timer's
/// `n`-th wake's: the timer sends one per wake, and a join forwards each in order.
fn preemption_points(topology: &Topology, observer: (u32, Phase), link: u32) {
    let bounds = Bounds {
        deviations: 1,
        delay: 0,
        shift: 4,
        scope: LinkSet::default(),
        asynchronous: topology.asynchronous.clone(),
        observer: Some(observer),
    };
    let (root, _) = record(topology, &Script::default());
    let mut points = BTreeMap::new();
    for child in children(&Script::default(), None, &root, &bounds).unwrap() {
        // Picks branch at wakes too, as kind 0.
        let (1, EventId::Wake { ordinal, .. }) = (child.branch.kind, child.branch.id) else {
            continue;
        };
        let (rec, flagged) = record(topology, &child.script);
        if flagged.contains(&child.branch.id) {
            continue;
        }
        let at = |i: usize| rec.start + i as u64 + 1;
        let mut reader = PreemptionPoint::new(child.branch, observer);
        let read = (0..rec.steps.len()).find_map(|i| reader.read(at(i), &rec.steps[i]));
        let effect = EventId::Msg {
            link,
            dir: 0,
            ordinal,
        };
        let by_hand = rec
            .steps
            .iter()
            .position(|s| s.event.id == Some(effect))
            .map(|first| {
                let event = |i: usize| &rec.steps[i].event;
                (0..first)
                    .filter(|&i| event(i).target.0 == observer.0 && at(i) > child.branch.at)
                    .filter(|&i| event(i).key.phase == observer.1)
                    .count() as u64
            });
        assert_eq!(read, by_hand, "{:?}", child.script);
        points
            .entry((child.branch, read))
            .or_insert_with(Vec::new)
            .push(child.script);
    }
    assert!(points.len() > 1, "{points:?}");
    assert!(points.values().any(|s| s.len() > 1), "{points:?}");
}

#[test]
fn an_orders_bytes_decode_to_it() {
    for first in [Source::Wake, Source::Link { link: 3, dir: 1 }] {
        let order = Pair {
            component: 7,
            first,
            second: Source::Wake,
        };
        let mut e = systemscope_contracts::canonical::Encoder::new();
        order.encode(&mut e);
        let bytes = e.into_bytes();
        let mut d = Decoder::new(&bytes);
        assert_eq!(Pair::decode(&mut d), Ok(order));
        d.finish().unwrap();
    }
}

#[test]
fn a_forked_parents_recording_offers_the_passes_of_the_whole_one() {
    let topology = crossing();
    let bounds = Bounds {
        deviations: 1,
        delay: 2,
        shift: 1,
        scope: LinkSet(u128::MAX),
        asynchronous: (0..8).collect(),
        observer: None,
    };
    let header = platform(&topology, &Script::default()).trace_header();
    let reach = Reach::new(bounds.clone(), header.clock_domains, header.links);
    let (rec, _) = record(&topology, &Script::default());
    let kids = children(&Script::default(), None, &rec, &bounds).unwrap();
    assert!(!kids.is_empty());
    let none = Bounds {
        deviations: 0,
        ..bounds.clone()
    };
    let empty = Children::new(&Script::default(), None, &rec, &none).unwrap();
    assert!(empty.is_empty());
    assert!(
        !Children::new(&Script::default(), None, &rec, &bounds)
            .unwrap()
            .is_empty()
    );
    let mut checked = 0;
    for child in &kids {
        let whole = reach.passes(child, &rec).unwrap();
        // As recorded from a checkpoint before the child's branch point.
        let from = usize::try_from(child.branch.at.saturating_sub(1)).unwrap();
        let mut part = rec.clone();
        part.steps.drain(..from);
        part.start = from as u64;
        assert_eq!(
            reach.passes(child, &part).unwrap(),
            whole,
            "{:?}",
            child.script
        );
        checked += usize::from(from > 0 && !whole.is_empty());
    }
    assert!(checked > 0);
}

#[test]
fn bounds_past_what_a_count_holds_saturate_instead_of_overflowing() {
    let topology = crossing();
    let (rec, _) = record(&topology, &Script::default());
    let bounds = |delay, shift| Bounds {
        deviations: 1,
        delay,
        shift,
        scope: LinkSet(u128::MAX),
        asynchronous: (0..8).collect(),
        observer: None,
    };
    let kids = |delay, shift| {
        Children::new(&Script::default(), None, &rec, &bounds(delay, shift)).unwrap()
    };
    let delayed = kids(1 << 63, 0);
    assert_eq!(delayed.len(), usize::MAX);
    assert!(delayed.get(usize::MAX - 1).is_some());

    let shifted = kids(0, u64::MAX);
    assert_eq!(shifted.len(), usize::MAX);
    // The first shift sibling, at the same place whatever the bound.
    let one = kids(0, 1);
    let shift_of = |c: &Children, i| c.get(i).unwrap().script.shifts.first().map(|s| s.1);
    let first = (0..one.len())
        .find(|&i| shift_of(&one, i).is_some())
        .unwrap();
    let max = usize::try_from(i64::MAX).unwrap();
    assert_eq!(shift_of(&shifted, first), Some(-1));
    assert_eq!(shift_of(&shifted, first + max - 1), Some(-i64::MAX));
    assert_eq!(shift_of(&shifted, first + max), Some(1));
}

/// §23.10's order, computed from `get`'s: a pick, a delay, and a shift in turn while each
/// kind has one left, each kind's in coprime steps of the golden ratio.
fn expected_order(kids: &Children) -> Vec<Script> {
    let mut kinds: [Vec<Script>; 3] = Default::default();
    for child in kids.iter() {
        let s = child.script;
        let kind = if !s.picks.is_empty() {
            0
        } else if !s.delays.is_empty() {
            1
        } else {
            2
        };
        kinds[kind].push(s);
    }
    let kinds = kinds.map(|list| {
        let n = list.len();
        if n == 0 {
            return list;
        }
        let gcd = |mut a: usize, mut b: usize| {
            while b != 0 {
                (a, b) = (b, a % b);
            }
            a
        };
        let mut stride = (n * 618_033_988_749_895 / 1_000_000_000_000_000).max(1);
        while gcd(stride, n) != 1 {
            stride += 1;
        }
        (0..n).map(|t| list[t * stride % n].clone()).collect()
    });
    let longest = kinds.iter().map(Vec::len).max().unwrap_or(0);
    (0..longest)
        .flat_map(|turn| kinds.iter().filter_map(move |k| k.get(turn).cloned()))
        .collect()
}

#[test]
fn a_search_takes_each_kind_in_turn_spread_over_the_run() {
    let topology = crossing();
    let (rec, _) = record(&topology, &Script::default());
    for (delay, shift) in [(0, 1), (1, 0), (1, 1), (2, 3), (5, 1), (1, 8)] {
        let bounds = Bounds {
            deviations: 1,
            delay,
            shift,
            scope: LinkSet(u128::MAX),
            asynchronous: (0..8).collect(),
            observer: None,
        };
        let kids = Children::new(&Script::default(), None, &rec, &bounds).unwrap();
        let taken: Vec<Script> = (0..kids.len())
            .map(|n| kids.nth(n).unwrap().script)
            .collect();
        assert_eq!(taken, expected_order(&kids), "D {delay}, E {shift}");
        assert_eq!(kids.nth(kids.len()), None);
    }
}
