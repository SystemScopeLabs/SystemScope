//! Conflicting-pair orders (`docs/m6-design.md` §11.1, §11.2): the orders of incoming
//! sources at a component that one deviation within the bounds reaches.
//!
//! An [`OrderReader`] reads a run's steps in order and reports the orders it explores.
//! [`Reach::candidates`] finds, from a parent's recording, the orders a child's new
//! deviation creates: a child runs as its parent up to the first dispatch its deviation
//! changes, and every event scheduled before that dispatch keeps its key, except a later
//! message of a delayed message's lane.

use std::collections::{BTreeMap, BTreeSet};

use systemscope_contracts::canonical::{DecodeError, Decoder, Encoder};
use systemscope_contracts::error::SimError;
use systemscope_contracts::event::{EventKey, Phase};
use systemscope_contracts::time::{ClockDomain, ClockDomainId, Tick};
use systemscope_contracts::trace::LinkDecl;

use crate::choice::{Recording, Step};
use crate::script::{EventId, Origin};
use crate::search::{Bounds, Child};

/// Where an event comes from: a directed link, or its component's own wakes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    /// Messages sent on `link` from its `a` end (`dir` 0) or its `b` end (1).
    Link {
        /// The link's declaration index.
        link: u32,
        /// The sending end.
        dir: u8,
    },
    /// The component's wakes.
    Wake,
}

impl Source {
    /// The source of the event `id`.
    pub fn of(id: EventId) -> Source {
        match id {
            EventId::Msg { link, dir, .. } => Source::Link { link, dir },
            EventId::Wake { .. } => Source::Wake,
        }
    }
}

/// An order of two sources' events at a component.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Order {
    /// The component.
    pub component: u32,
    /// The source of the event dispatched first.
    pub first: Source,
    /// The source of the event dispatched second.
    pub second: Source,
}

impl Source {
    /// Appends its canonical encoding: tag 0, the link, and the end for a link; tag 1
    /// for wakes.
    pub fn encode(&self, e: &mut Encoder) {
        match *self {
            Source::Link { link, dir } => {
                e.u8(0);
                e.u32(link);
                e.u8(dir);
            }
            Source::Wake => e.u8(1),
        }
    }

    /// Reads one source [`Source::encode`] wrote.
    pub fn decode(d: &mut Decoder<'_>) -> Result<Source, DecodeError> {
        match d.u8()? {
            0 => Ok(Source::Link {
                link: d.u32()?,
                dir: d.u8()?,
            }),
            1 => Ok(Source::Wake),
            tag => Err(DecodeError::InvalidTag {
                what: "source",
                tag,
            }),
        }
    }
}

impl Order {
    /// Appends its canonical encoding: the component, then the two sources in order.
    pub fn encode(&self, e: &mut Encoder) {
        e.u32(self.component);
        self.first.encode(e);
        self.second.encode(e);
    }

    /// Reads one order [`Order::encode`] wrote.
    pub fn decode(d: &mut Decoder<'_>) -> Result<Order, DecodeError> {
        Ok(Order {
            component: d.u32()?,
            first: Source::decode(d)?,
            second: Source::decode(d)?,
        })
    }
}

/// One event passing another in a child: the instance behind a candidate order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pass {
    /// The component both are dispatched at.
    pub component: u32,
    /// The event the deviation moves.
    pub moved: EventId,
    /// The event it passes.
    pub other: EventId,
    /// Whether `moved` comes first in the child.
    pub moved_first: bool,
}

impl Pass {
    /// The order the child explores.
    pub fn order(&self) -> Order {
        let (first, second) = if self.moved_first {
            (self.moved, self.other)
        } else {
            (self.other, self.moved)
        };
        Order {
            component: self.component,
            first: Source::of(first),
            second: Source::of(second),
        }
    }
}

/// The bounds and the topology that the reach of each deviation is measured in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reach {
    bounds: Bounds,
    domains: Vec<ClockDomain>,
    links: Vec<LinkDecl>,
}

impl Reach {
    /// The reach of `bounds` on a session of `domains` and `links`, as its trace header
    /// lists them.
    pub fn new(bounds: Bounds, domains: Vec<ClockDomain>, links: Vec<LinkDecl>) -> Reach {
        Reach {
            bounds,
            domains,
            links,
        }
    }

    /// The component the event `id` is dispatched at.
    pub fn target(&self, id: EventId) -> u32 {
        match id {
            EventId::Msg { link, dir, .. } => {
                let l = &self.links[link as usize];
                if dir == 0 { l.b.0.0 } else { l.a.0.0 }
            }
            EventId::Wake { component, .. } => component,
        }
    }

    /// The `E` of the bounds as a shift. A shift by 0 gives a wake's own key.
    fn shift(&self) -> Option<i64> {
        i64::try_from(self.bounds.shift).ok()
    }

    /// The key of the event at `key` delayed by `D` cycles, if it is a message on a
    /// scoped link with an origin.
    fn delayed(
        &self,
        key: EventKey,
        id: EventId,
        origin: Option<&Origin>,
    ) -> Result<Option<EventKey>, SimError> {
        let EventId::Msg { link, .. } = id else {
            return Ok(None);
        };
        match origin {
            Some(o) if self.bounds.delay > 0 && self.bounds.scope.contains(link) => {
                let tick = o.delayed(self.bounds.delay, &self.domains)?;
                Ok(Some(EventKey { tick, ..key }))
            }
            _ => Ok(None),
        }
    }

    /// The key of the event at `key` shifted by `s` cycles, if it is a wake of an
    /// asynchronous component with an origin.
    fn shifted(
        &self,
        key: EventKey,
        id: EventId,
        origin: Option<&Origin>,
        s: i64,
    ) -> Result<Option<EventKey>, SimError> {
        let EventId::Wake { component, .. } = id else {
            return Ok(None);
        };
        match origin {
            Some(o) if self.bounds.asynchronous.contains(&component) => {
                let tick = o.shifted(s, key.phase, &self.domains)?;
                Ok(Some(EventKey { tick, ..key }))
            }
            _ => Ok(None),
        }
    }

    /// `parent`'s recording indexed, to read its children's passes without rereading it:
    /// a root has millions of children and steps.
    pub fn index<'a>(&'a self, parent: &'a Recording) -> Index<'a> {
        let mut dispatched = BTreeMap::new();
        let mut targets: BTreeMap<u32, Vec<(EventKey, EventId)>> = BTreeMap::new();
        let mut identified = true;
        for (i, step) in parent.steps.iter().enumerate() {
            let Some(id) = step.event.id else {
                identified = false;
                break;
            };
            dispatched.entry(id).or_insert(i);
            let events = targets.entry(step.event.target.0).or_default();
            events.push((step.event.key, id));
        }
        for &(key, id) in &parent.pending {
            targets.entry(self.target(id)).or_default().push((key, id));
        }
        for events in targets.values_mut() {
            events.sort_by_key(|e| e.0);
        }
        Index {
            reach: self,
            parent,
            identified,
            dispatched,
            targets,
        }
    }

    /// [`Index::passes`] of one child.
    pub fn passes(&self, child: &Child, parent: &Recording) -> Result<Vec<Pass>, SimError> {
        self.index(parent).passes(child)
    }

    /// [`Index::candidates`] of one child.
    pub fn candidates(&self, child: &Child, parent: &Recording) -> Result<Vec<Order>, SimError> {
        self.index(parent).candidates(child)
    }
}

/// One run's recording, indexed by [`Reach::index`].
pub struct Index<'a> {
    reach: &'a Reach,
    parent: &'a Recording,
    /// Whether every step has an identity.
    identified: bool,
    /// The step each event was dispatched at.
    dispatched: BTreeMap<EventId, usize>,
    /// Each component's events, dispatched and pending, ascending by key.
    targets: BTreeMap<u32, Vec<(EventKey, EventId)>>,
}

impl Index<'_> {
    /// The events `child`'s new deviation moves past, from the parent's recording: none if
    /// the parent did not dispatch the moved event.
    pub fn passes(&self, child: &Child) -> Result<Vec<Pass>, SimError> {
        let (parent, reach) = (self.parent, self.reach);
        let steps = &parent.steps;
        if !self.identified {
            return Ok(Vec::new());
        }
        let branch = child.branch;
        let mut out = Vec::new();
        if branch.kind == 0 {
            let Some(picked) = child
                .script
                .picks
                .iter()
                .find(|p| p.0 == branch.id)
                .and_then(|p| p.1.last().copied())
            else {
                return Ok(out);
            };
            let i = usize::try_from(branch.at - parent.start - 1).expect("fits");
            let Some(&j) = self.dispatched.get(&picked) else {
                return Ok(out);
            };
            // The parent dispatches from step `i` on by key, so the events it dispatches
            // before the picked one share its tie group and were scheduled before it.
            let target = steps[j].event.target.0;
            for step in &steps[i..j] {
                if let Some(other) = step.event.id.filter(|_| step.event.target.0 == target) {
                    out.push(Pass {
                        component: target,
                        moved: picked,
                        other,
                        moved_first: true,
                    });
                }
            }
            return Ok(out);
        }
        let id = branch.id;
        let Some(&m) = self.dispatched.get(&id) else {
            return Ok(out);
        };
        let (key, target) = (steps[m].event.key, steps[m].event.target.0);
        let origin = parent.origin(key.sequence);
        let (moved, lane) = match id {
            EventId::Msg { link, dir, ordinal } => {
                let d = child
                    .script
                    .delays
                    .iter()
                    .find(|d| d.0 == (link, dir, ordinal));
                let Some(o) = origin.filter(|_| d.is_some()) else {
                    return Ok(out);
                };
                let tick = o.delayed(d.expect("found").1, &reach.domains)?;
                (EventKey { tick, ..key }, Some(Source::of(id)))
            }
            EventId::Wake { component, ordinal } => {
                let s = child
                    .script
                    .shifts
                    .iter()
                    .find(|s| s.0 == (component, ordinal));
                let Some(o) = origin.filter(|_| s.is_some()) else {
                    return Ok(out);
                };
                let tick = o.shifted(s.expect("found").1, key.phase, &reach.domains)?;
                (EventKey { tick, ..key }, None)
            }
        };
        let later = moved > key;
        // The first changed dispatch: the moved event's, or the first after its new key.
        let first = if later {
            m
        } else {
            steps.partition_point(|s| s.event.key < moved)
        };
        let before = steps[first].scheduled.start;
        let (low, high) = if later { (key, moved) } else { (moved, key) };
        let events = &self.targets[&target];
        let from = events.partition_point(|e| e.0 <= low);
        for &(k, other) in events[from..].iter().take_while(|e| e.0 < high) {
            if k.sequence < before && (lane.is_none() || Some(Source::of(other)) != lane) {
                out.push(Pass {
                    component: target,
                    moved: id,
                    other,
                    moved_first: !later,
                });
            }
        }
        Ok(out)
    }

    /// The orders `child`'s new deviation creates, ascending.
    pub fn candidates(&self, child: &Child) -> Result<Vec<Order>, SimError> {
        let orders: BTreeSet<Order> = self.passes(child)?.iter().map(Pass::order).collect();
        Ok(orders.into_iter().collect())
    }
}

/// An event an [`OrderReader`] keeps: a later event may conflict with it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    key: EventKey,
    id: EventId,
    /// Its key delayed by `D`, for a message on a scoped link.
    delayed: Option<EventKey>,
    /// Its key shifted by `E`, for an asynchronous wake.
    shifted: Option<EventKey>,
}

/// Reads a run's steps in order and reports the conflicting-pair orders it explores
/// (§11.1). Its state across an event boundary is the origins of the pending events and
/// the events a later one may conflict with, so a run forked with it reads as the run
/// from init.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderReader {
    reach: Reach,
    pending: BTreeMap<u64, Origin>,
    seen: BTreeMap<u32, Vec<Seen>>,
}

impl OrderReader {
    /// A reader of a run from its initial state.
    pub fn new(reach: Reach) -> OrderReader {
        OrderReader {
            reach,
            pending: BTreeMap::new(),
            seen: BTreeMap::new(),
        }
    }

    /// Takes the origins of events just scheduled.
    pub fn scheduled(&mut self, origins: &[(u64, Origin)]) {
        self.pending.extend(origins.iter().copied());
    }

    /// Reads a dispatched step and the origins of the events it scheduled, adding the
    /// orders it explores to `covered`.
    pub fn read(
        &mut self,
        step: &Step,
        origins: &[(u64, Origin)],
        covered: &mut BTreeSet<Order>,
    ) -> Result<(), SimError> {
        let key = step.event.key;
        let Some(id) = step.event.id else {
            return Err(SimError::ComponentFault("orders: an unscripted step"));
        };
        let origin = self.pending.remove(&key.sequence);
        let back = match self.reach.shift() {
            Some(e) => self.reach.shifted(key, id, origin.as_ref(), -e)?,
            None => None,
        };
        let c = step.event.target.0;
        let seen = self.seen.entry(c).or_default();
        for x in seen.iter() {
            let grouped = (x.key.tick, x.key.phase) == (key.tick, key.phase);
            let lane = matches!((x.id, id), (EventId::Msg { .. }, EventId::Msg { .. }))
                && Source::of(x.id) == Source::of(id);
            let delayed = x.delayed.is_some_and(|r| r > key) && !lane;
            let shifted = x.shifted.is_some_and(|r| r > key);
            let earlier = back.is_some_and(|r| r < x.key);
            if grouped || delayed || shifted || earlier {
                covered.insert(Order {
                    component: c,
                    first: Source::of(x.id),
                    second: Source::of(id),
                });
            }
        }
        let delayed = self.reach.delayed(key, id, origin.as_ref())?;
        let shifted = match self.reach.shift() {
            Some(e) => self.reach.shifted(key, id, origin.as_ref(), e)?,
            None => None,
        };
        seen.push(Seen {
            key,
            id,
            delayed,
            shifted,
        });
        self.scheduled(origins);
        // A later event comes after `key`, and a pending wake's earliest shift is no
        // earlier than the tick it was scheduled at, as is one scheduled later.
        let floor = self
            .pending
            .values()
            .filter_map(|o| match o {
                Origin::Wake { now, .. } => Some(*now),
                Origin::Message { .. } => None,
            })
            .fold(key.tick, Tick::min);
        for list in self.seen.values_mut() {
            list.retain(|x| {
                x.key.tick >= floor
                    || x.delayed.is_some_and(|r| r > key)
                    || x.shifted.is_some_and(|r| r > key)
            });
        }
        self.seen.retain(|_, list| !list.is_empty());
        Ok(())
    }

    /// The state across the current event boundary.
    pub fn save(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        e.len(self.pending.len());
        for (&counter, origin) in &self.pending {
            e.u64(counter);
            encode_origin(origin, &mut e);
        }
        e.len(self.seen.len());
        for (&c, list) in &self.seen {
            e.u32(c);
            e.len(list.len());
            for x in list {
                x.key.encode(&mut e);
                x.id.encode(&mut e);
                for r in [x.delayed, x.shifted] {
                    e.bool(r.is_some());
                    if let Some(r) = r {
                        r.encode(&mut e);
                    }
                }
            }
        }
        e.into_bytes()
    }

    /// Takes up the state [`OrderReader::save`] gave.
    pub fn load(&mut self, state: &[u8]) -> Result<(), DecodeError> {
        let mut d = Decoder::new(state);
        let mut pending = BTreeMap::new();
        for _ in 0..d.len()? {
            let counter = d.u64()?;
            pending.insert(counter, decode_origin(&mut d)?);
        }
        let mut seen = BTreeMap::new();
        for _ in 0..d.len()? {
            let c = d.u32()?;
            let mut list = Vec::new();
            for _ in 0..d.len()? {
                let key = EventKey::decode(&mut d)?;
                let id = EventId::decode(&mut d)?;
                let mut reach = [None, None];
                for r in &mut reach {
                    if d.bool()? {
                        *r = Some(EventKey::decode(&mut d)?);
                    }
                }
                list.push(Seen {
                    key,
                    id,
                    delayed: reach[0],
                    shifted: reach[1],
                });
            }
            seen.insert(c, list);
        }
        d.finish()?;
        self.pending = pending;
        self.seen = seen;
        Ok(())
    }
}

fn encode_origin(origin: &Origin, e: &mut Encoder) {
    match *origin {
        Origin::Message {
            domain,
            sent,
            k,
            last,
        } => {
            e.u8(0);
            e.u32(domain.0);
            e.u64(sent.0);
            e.u64(k);
            e.u64(last.0);
        }
        Origin::Wake {
            domain,
            now,
            phase,
            k,
        } => {
            e.u8(1);
            e.u32(domain.0);
            e.u64(now.0);
            e.u8(phase as u8);
            e.u64(k);
        }
    }
}

fn decode_origin(d: &mut Decoder<'_>) -> Result<Origin, DecodeError> {
    match d.u8()? {
        0 => Ok(Origin::Message {
            domain: ClockDomainId(d.u32()?),
            sent: Tick(d.u64()?),
            k: d.u64()?,
            last: Tick(d.u64()?),
        }),
        1 => Ok(Origin::Wake {
            domain: ClockDomainId(d.u32()?),
            now: Tick(d.u64()?),
            phase: Phase::from_u8(d.u8()?)?,
            k: d.u64()?,
        }),
        tag => Err(DecodeError::InvalidTag {
            what: "origin",
            tag,
        }),
    }
}
