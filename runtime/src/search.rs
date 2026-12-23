//! The search tree of `docs/m6-design.md` §9.2 and §9.8: the children of a scripted run,
//! each its script with one deviation more at a choice point after its parent's last.
//! Every script within the bounds is a node exactly once, since its parent is the script
//! without its deviation of latest branch point.
//!
//! A child is a duplicate when its delay or shift takes the tick the next smaller one
//! gives (§9.2). The runtime classifies it when it applies the deviation
//! ([`ScriptState::duplicates`](crate::script::ScriptState::duplicates)), so a duplicate
//! costs a fork up to its branch point, not a run. Driving the tree, with the stop rule,
//! the order, and the comparison, is the verification library's.

use std::collections::BTreeSet;

use systemscope_contracts::event::Phase;

use crate::choice::{
    BranchPoint, Choice, ChoiceError, ChoicePoint, Recording, Step, choice_points,
};
use crate::jitter::LinkSet;
use crate::script::Script;

/// The bounds of a search over one session (§9.1), apart from the budget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// `k`: the most deviations in one script.
    pub deviations: usize,
    /// `D`: the most cycles per delay.
    pub delay: u64,
    /// `E`: the most cycles per shift, either way.
    pub shift: u64,
    /// The links whose messages may be delayed.
    pub scope: LinkSet,
    /// The components whose wakes may be shifted.
    pub asynchronous: Vec<u32>,
    /// The component a shift's preemption point is counted at, and the phase in which it
    /// samples an asynchronous effect (§7.6): one sibling per point runs. `None` runs
    /// every shift value.
    pub observer: Option<(u32, Phase)>,
}

/// A node of the search tree other than its root, the empty script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Child {
    /// The parent's script with one deviation more.
    pub script: Script,
    /// The new deviation's branch point, after every branch point of the parent's.
    pub branch: BranchPoint,
}

/// The children of a scripted run, each built when asked for: a run of millions of events
/// has millions of them.
#[derive(Clone, Debug)]
pub struct Children {
    script: Script,
    points: Vec<ChoicePoint>,
    /// The number of children up to and including each point's.
    ends: Vec<usize>,
    /// Each kind's points, picks, delays, and shifts: each point with the number of
    /// children of its kind up to and including its own.
    kinds: [Vec<(usize, usize)>; 3],
    /// `E`, as a shift.
    shift: i64,
}

impl Children {
    /// The children of `script`, whose latest branch point is `last` (`None` for the empty
    /// script), from `rec`, its run recorded to its stop rule: none once it has `k`
    /// deviations. In branch-point order, and within a choice point, picks by event, delays
    /// by `d`, and shifts earlier first, each way by `|s|`.
    pub fn new(
        script: &Script,
        last: Option<BranchPoint>,
        rec: &Recording,
        bounds: &Bounds,
    ) -> Result<Children, ChoiceError> {
        let points = if script.deviations() >= bounds.deviations {
            Vec::new()
        } else {
            choice_points(rec, bounds.scope, &bounds.asynchronous, last)?
        };
        let delay = usize::try_from(bounds.delay).unwrap_or(usize::MAX);
        let shift = i64::try_from(bounds.shift).unwrap_or(i64::MAX);
        let shifts = usize::try_from(bounds.shift).unwrap_or(usize::MAX);
        let mut total = 0usize;
        let ends = points
            .iter()
            .map(|p| {
                // Saturated: a search stops at its budget long before such a count.
                total = total.saturating_add(match &p.choice {
                    Choice::Pick { ready, .. } => ready.len(),
                    Choice::Delay(_) => delay,
                    Choice::Shift(_) => shifts.saturating_mul(2),
                });
                total
            })
            .collect();
        let mut kinds: [Vec<(usize, usize)>; 3] = Default::default();
        let mut before = 0;
        for (at, (p, &end)) in points.iter().zip::<&Vec<usize>>(&ends).enumerate() {
            let kind = match p.choice {
                Choice::Pick { .. } => 0,
                Choice::Delay(_) => 1,
                Choice::Shift(_) => 2,
            };
            if end > before {
                let total = kinds[kind].last().map_or(0, |k| k.1);
                kinds[kind].push((at, total.saturating_add(end - before)));
            }
            before = end;
        }
        Ok(Children {
            script: script.clone(),
            points,
            ends,
            kinds,
            shift,
        })
    }

    /// How many there are.
    pub fn len(&self) -> usize {
        self.ends.last().copied().unwrap_or(0)
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The child at place `i` among its siblings.
    pub fn get(&self, i: usize) -> Option<Child> {
        let p = self.ends.partition_point(|&end| end <= i);
        let point = self.points.get(p)?;
        let at = i - p.checked_sub(1).map_or(0, |q| self.ends[q]);
        let mut script = self.script.clone();
        match &point.choice {
            Choice::Pick { default, ready } => {
                let (default, event) = (*default, ready[at]);
                match script.picks.iter_mut().find(|(d, _)| *d == default) {
                    Some((_, events)) => events.push(event),
                    None => {
                        script.picks.push((default, vec![event]));
                        script.picks.sort();
                    }
                }
            }
            Choice::Delay(id) => {
                script.delays.push((*id, at as u64 + 1));
                script.delays.sort();
            }
            Choice::Shift(id) => {
                // `-1` to `-E`, then `1` to `E`, without forming `2E`.
                let (at, shift) = (at as u64, self.shift.unsigned_abs());
                let s = match at.checked_sub(shift) {
                    None => -(at as i64) - 1,
                    Some(later) => later as i64 + 1,
                };
                script.shifts.push((*id, s));
                script.shifts.sort();
            }
        }
        Some(Child {
            script,
            branch: point.branch,
        })
    }

    /// The child a search takes `n`th: a pick, a delay, and a shift in turn while each
    /// kind has one left, each kind's spread over the run (`docs/m6-design.md` §23.10).
    pub fn nth(&self, n: usize) -> Option<Child> {
        self.get(self.place(n)?)
    }

    /// The place among its siblings of the child [`Children::nth`] returns.
    fn place(&self, n: usize) -> Option<usize> {
        let of = |k: usize| self.kinds[k].last().map_or(0, |p| p.1);
        if n >= self.len() {
            return None;
        }
        // The kinds take turns; one with none left drops out.
        let (mut left, mut taken) = (n, 0);
        let (mut kind, mut turn) = (0, 0);
        // At most one pass for each kind that drops out.
        for _ in 0..3 {
            let live: Vec<usize> = (0..3).filter(|&k| of(k) > taken).collect();
            let fewest = live.iter().map(|&k| of(k)).min()?;
            let turns = (fewest - taken).saturating_mul(live.len());
            if left < turns {
                (kind, turn) = (live[left % live.len()], taken + left / live.len());
                break;
            }
            left -= turns;
            taken = fewest;
        }
        let j = spread(turn, of(kind));
        let points = &self.kinds[kind];
        let at = points.partition_point(|&(_, end)| end <= j);
        let (point, _) = points[at];
        let first = at.checked_sub(1).map_or(0, |q| points[q].1);
        let start = point.checked_sub(1).map_or(0, |q| self.ends[q]);
        Some(start + (j - first))
    }

    /// Every child, in order.
    pub fn iter(&self) -> impl Iterator<Item = Child> + '_ {
        (0..self.len()).map(|i| self.get(i).expect("below the length"))
    }
}

/// The `turn`th of `0..n` in an order whose every prefix spreads over the range: steps of
/// the golden ratio of `n`, made coprime to `n` so that each comes once.
fn spread(turn: usize, n: usize) -> usize {
    let gcd = |mut a: usize, mut b: usize| {
        // Euclid ends within 92 steps on 64 bits; bounded so that it cannot spin.
        for _ in 0..92 {
            if b == 0 {
                break;
            }
            (a, b) = (b, a % b);
        }
        a
    };
    let golden = (((n as u128 * 0x9E37_79B9_7F4A_7C15) >> 64) as usize).max(1);
    // `n - 1` is coprime to `n`, so only `n = 1` finds none here.
    let stride = (golden..n).find(|&s| gcd(s, n) == 1).unwrap_or(1);
    (turn as u128 * stride as u128 % n as u128) as usize
}

/// Every child of [`Children::new`], at once.
pub fn children(
    script: &Script,
    last: Option<BranchPoint>,
    rec: &Recording,
    bounds: &Bounds,
) -> Result<Vec<Child>, ChoiceError> {
    Ok(Children::new(script, last, rec, bounds)?.iter().collect())
}

/// A shift's preemption point (`docs/m6-design.md` §7.6), read from its run step by step:
/// the observer's dispatches in its sampling phase after the shift's branch point before
/// the first dispatch at the observer of an event the shifted wake caused, through the
/// events each dispatch scheduled.
#[derive(Clone, Debug)]
pub struct PreemptionPoint {
    observer: u32,
    phase: Phase,
    branch: BranchPoint,
    caused: BTreeSet<u64>,
    count: u64,
}

impl PreemptionPoint {
    /// The point of the shift at `branch`, counted at `observer`'s component in its phase.
    pub fn new(branch: BranchPoint, observer: (u32, Phase)) -> PreemptionPoint {
        PreemptionPoint {
            observer: observer.0,
            phase: observer.1,
            branch,
            caused: BTreeSet::new(),
            count: 0,
        }
    }

    /// Reads `step`, dispatched at branch position `at`: the point once it is reached.
    pub fn read(&mut self, at: u64, step: &Step) -> Option<u64> {
        let event = &step.event;
        let by_wake = self.caused.contains(&event.key.sequence);
        if by_wake || event.id == Some(self.branch.id) {
            self.caused.extend(step.scheduled.clone());
        }
        if event.target.0 != self.observer || at <= self.branch.at {
            return None;
        }
        if by_wake {
            return Some(self.count);
        }
        self.count += u64::from(event.key.phase == self.phase);
        None
    }
}
