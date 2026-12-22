//! M6.2's feasibility gate on `m5-reference` (`docs/m6-design.md` §9.7): the choice
//! points of the reference run and of every race under the empty script, and every
//! single pick of each judged against its unperturbed run (§19, risk 3). Measurements,
//! run on demand with `--ignored`; their numbers are recorded in the design.

use systemscope_acceptance::m5::Fixture;
use systemscope_acceptance::m5::campaign::{Judged, Subject, judge, record, the_plan};
use systemscope_acceptance::m5::races::Race;
use systemscope_acceptance::m5::verify::{JITTER_LINKS, defective_config, platform_config};
use systemscope_contracts::trace::DISPATCH_KIND;
use systemscope_runtime::choice::{Choice, ChoicePoint, Recording, choice_points};
use systemscope_runtime::jitter::LinkSet;
use systemscope_runtime::script::{EventId, Script};
use systemscope_rv32::m5::EVENT_BUDGET;
use systemscope_rv32::m5ref;
use systemscope_rv32::perturb::Perturbation;
use systemscope_rv32::workspace_root;
use systemscope_rv32i::cpu::{HALT_KIND, TRAP_KIND};
use systemscope_verify::case::InputVariant;

/// The unpatched scenario and every race.
const SUBJECTS: [Subject; 8] = [
    Subject(None),
    Subject(Some(Race::R1)),
    Subject(Some(Race::R2)),
    Subject(Some(Race::R3)),
    Subject(Some(Race::R5)),
    Subject(Some(Race::R6)),
    Subject(Some(Race::R7)),
    Subject(Some(Race::R8)),
];

fn scripted(script: Script) -> Perturbation {
    Perturbation {
        script: Some(script),
        ..Perturbation::default()
    }
}

/// `subject`'s run under the empty script, recorded from `init` to the stop rule, the
/// events of the whole run, and the choice points of the recording with the delay scope
/// and the timer's wakes. The stop rule is the CPU's trap taken in M or its instruction
/// limit (`m5.outcome`): the event whose handler emits either is the last one compared,
/// and the recording keeps the events pending after it.
fn recorded(f: &Fixture, subject: Subject) -> (Recording, usize, Vec<ChoicePoint>) {
    let mut disk = f.disk.clone();
    let defect = subject.0.and_then(Race::defect);
    if let Some(race) = subject.0
        && let InputVariant::Media(p) = race.variant(&f.disk).unwrap()
    {
        p.apply(&mut disk).unwrap();
    }
    let config = defective_config(&scripted(Script::default()), defect);
    let mut rt = m5ref::build(&f.firmware, &disk, &config).unwrap();
    rt.start_trace().unwrap();
    rt.init().unwrap();
    let mut rec = Recording::after_init(&rt);
    while (rec.steps.len() as u64) < EVENT_BUDGET && rec.step(&mut rt).unwrap().is_some() {}
    assert_eq!(rt.fault(), None, "{}", subject.name());
    let run = rec.steps.len();
    let mut dispatched = 0;
    let stop = rt
        .take_trace()
        .unwrap()
        .records
        .iter()
        .find_map(|r| {
            dispatched += usize::from(r.kind == DISPATCH_KIND);
            (r.kind == TRAP_KIND || r.kind == HALT_KIND).then_some(dispatched)
        })
        .unwrap_or_else(|| panic!("{}: no stop", subject.name()));
    // Again up to the stop, for the events pending there.
    let mut rt = m5ref::build(&f.firmware, &disk, &config).unwrap();
    rt.init().unwrap();
    let mut rec = Recording::after_init(&rt);
    while rec.steps.len() < stop {
        rec.step(&mut rt).unwrap().unwrap();
    }
    rec.stop(&rt).unwrap();
    let points = choice_points(&rec, LinkSet::of(&JITTER_LINKS), &[m5ref::TIMER.0], None).unwrap();
    (rec, run, points)
}

#[test]
#[ignore = "a measurement, minutes long"]
#[expect(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "a measurement reads wall-clock time around the whole run, outside it"
)]
fn measure_the_reference_choice_points() {
    use std::time::Instant;

    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    let mut config = platform_config(&Perturbation::default());
    config.m3.script = Some(Script::default());
    let mut rt = m5ref::build(&f.firmware, &f.disk, &config).unwrap();
    let started = Instant::now();
    rt.init().unwrap();
    let mut rec = Recording::after_init(&rt);
    while rec.step(&mut rt).unwrap().is_some() {}
    let ran = started.elapsed();
    // Snapshot sizes through the run, from a second run so the timing above is clean.
    let mut rt2 = m5ref::build(&f.firmware, &f.disk, &config).unwrap();
    rt2.init().unwrap();
    let mut sizes = Vec::new();
    let mut n = 0u64;
    loop {
        if n.is_multiple_of(100_000) {
            sizes.push(rt2.snapshot().unwrap().len());
        }
        if rt2.step().unwrap().is_none() {
            break;
        }
        n += 1;
    }
    drop(rt2);
    let snapshot = rt.snapshot().unwrap().len();
    let points = choice_points(&rec, LinkSet::of(&JITTER_LINKS), &[], None).unwrap();
    let mut delays = [0u64; 14];
    let mut offered = std::collections::BTreeMap::<usize, u64>::new();
    let paths: Vec<String> = rt.component_paths().map(str::to_owned).collect();
    let mut at = std::collections::BTreeMap::new();
    for s in &rec.steps {
        at.insert(s.event.id.unwrap(), s.event.target.0 as usize);
    }
    let what = |id: EventId| {
        let kind = match id {
            EventId::Msg { link, .. } => format!("msg l{link}"),
            EventId::Wake { .. } => "wake".to_owned(),
        };
        format!("{kind} -> {}", paths[at[&id]])
    };
    let mut pairs = std::collections::BTreeMap::<(String, String), u64>::new();
    let (mut dispatches, mut picks) = (0u64, 0u64);
    for p in &points {
        match &p.choice {
            Choice::Delay((link, _, _)) => delays[*link as usize] += 1,
            Choice::Shift(_) => {}
            Choice::Pick { default, ready } => {
                for &r in ready {
                    *pairs.entry((what(*default), what(r))).or_default() += 1;
                }
                dispatches += 1;
                picks += ready.len() as u64;
                *offered.entry(ready.len()).or_default() += 1;
            }
        }
    }
    println!("events {} in {ran:?}", rec.steps.len());
    println!("final snapshot {snapshot} bytes");
    println!("scoped messages by link {delays:?}");
    println!("dispatches with a pick {dispatches}, picks {picks}, by count {offered:?}");
    for ((default, ready), n) in &pairs {
        println!("  {n:>6}  default {default}, ready {ready}");
    }
    // Groups holding a component's self-wake and a message to it.
    let mut both = std::collections::BTreeMap::<String, u64>::new();
    let steps = &rec.steps;
    let mut i = 0;
    while i < steps.len() {
        let key = steps[i].event.key;
        let mut j = i;
        while j < steps.len()
            && (steps[j].event.key.tick, steps[j].event.key.phase) == (key.tick, key.phase)
        {
            j += 1;
        }
        let mut seen = std::collections::BTreeMap::<usize, (bool, bool)>::new();
        for s in &steps[i..j] {
            let e = seen.entry(s.event.target.0 as usize).or_default();
            match s.event.id.unwrap() {
                EventId::Wake { .. } => e.0 = true,
                EventId::Msg { .. } => e.1 = true,
            }
        }
        for (c, (w, m)) in seen {
            if w && m {
                *both
                    .entry(format!("{} {:?}", paths[c], key.phase))
                    .or_default() += 1;
            }
        }
        i = j;
    }
    println!("groups with a self-wake and a message to one component {both:?}");

    // A scoped message is clamped by its lane if it runs at the tick of the lane's
    // previous message; otherwise its base tick is its tick, and every delay moves it to
    // a distinct later tick.
    let mut tick = std::collections::BTreeMap::new();
    for s in steps {
        tick.insert(s.event.id.unwrap(), s.event.key.tick);
    }
    let mut clamped = [0u64; 14];
    let mut unclamped = [0u64; 14];
    for p in &points {
        if let Choice::Delay((link, dir, ordinal)) = p.choice {
            let me = tick[&EventId::Msg { link, dir, ordinal }];
            let previous = ordinal.checked_sub(1).map(|o| {
                tick[&EventId::Msg {
                    link,
                    dir,
                    ordinal: o,
                }]
            });
            if previous == Some(me) {
                clamped[link as usize] += 1;
            } else {
                unclamped[link as usize] += 1;
            }
        }
    }
    println!("scoped messages clamped by link {clamped:?}");
    println!("scoped messages unclamped by link {unclamped:?}");

    // The timer's wakes: how many cycles ahead each was scheduled, from the cycle edge
    // at or after its scheduling tick. A shift of -s with s above that is raised.
    let shifts = choice_points(&rec, LinkSet::of(&[]), &[m5ref::TIMER.0], None).unwrap();
    let mut ahead = std::collections::BTreeMap::<u64, u64>::new();
    let (mut wakes, mut wake_after) = (0u64, 0u64);
    for p in &shifts {
        if let Choice::Shift((component, ordinal)) = p.choice {
            let at = p.branch.at;
            wakes += 1;
            wake_after += steps.len() as u64 - at;
            let from = if at == 0 {
                0
            } else {
                steps[at as usize - 1].event.key.tick.0
            };
            let edge = from.div_ceil(1000) * 1000;
            *ahead
                .entry((tick[&EventId::Wake { component, ordinal }].0 - edge) / 1000)
                .or_default() += 1;
        }
    }
    println!("timer wakes {wakes}, events after: sum {wake_after}, by cycles ahead {ahead:?}");

    // Events after each branch point, by kind.
    let total = steps.len() as u64;
    for kind in 0..2u8 {
        let after: Vec<u64> = points
            .iter()
            .filter(|p| p.branch.kind == kind)
            .map(|p| total - p.branch.at)
            .collect();
        let sum: u64 = after.iter().sum();
        println!(
            "kind {kind}: {} points, events after: sum {sum}, mean {}, min {:?}, max {:?}",
            after.len(),
            sum.checked_div(after.len() as u64).unwrap_or(0),
            after.iter().min(),
            after.iter().max(),
        );
    }
    println!(
        "snapshot bytes every 100000 events: min {:?}, max {:?}, all {sizes:?}",
        sizes.iter().min(),
        sizes.iter().max()
    );

    // The full trace of the run.
    let mut rt = m5ref::build(&f.firmware, &f.disk, &config).unwrap();
    rt.start_trace().unwrap();
    rt.init().unwrap();
    while rt.step().unwrap().is_some() {}
    let trace = rt.take_trace().unwrap();
    println!(
        "trace: {} records, {} canonical bytes",
        trace.records.len(),
        trace.canonical_bytes().len()
    );
}

#[test]
#[ignore = "a measurement, minutes long"]
fn measure_every_races_choice_points() {
    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    for subject in SUBJECTS {
        let (rec, run, points) = recorded(&f, subject);
        let steps = &rec.steps;
        let total = steps.len() as u64;
        let mut tick = std::collections::BTreeMap::new();
        for s in steps {
            tick.insert(s.event.id.unwrap(), s.event.key.tick.0);
        }
        for &(key, id) in &rec.pending {
            tick.insert(id, key.tick.0);
        }
        // Per kind: points, events after them.
        let mut kinds = [(0u64, 0u64); 3];
        let (mut clamped, mut offered, mut ahead) = (
            0u64,
            std::collections::BTreeMap::<usize, u64>::new(),
            std::collections::BTreeMap::<u64, u64>::new(),
        );
        for p in &points {
            let kind = match &p.choice {
                Choice::Pick { ready, .. } => {
                    *offered.entry(ready.len()).or_default() += 1;
                    0
                }
                &Choice::Delay((link, dir, ordinal)) => {
                    let me = tick[&EventId::Msg { link, dir, ordinal }];
                    let previous = ordinal.checked_sub(1).map(|o| {
                        tick[&EventId::Msg {
                            link,
                            dir,
                            ordinal: o,
                        }]
                    });
                    if previous == Some(me) {
                        clamped += 1;
                    }
                    1
                }
                &Choice::Shift((component, ordinal)) => {
                    let at = p.branch.at;
                    let from = if at == 0 {
                        0
                    } else {
                        steps[at as usize - 1].event.key.tick.0
                    };
                    let edge = from.div_ceil(1000) * 1000;
                    *ahead
                        .entry((tick[&EventId::Wake { component, ordinal }] - edge) / 1000)
                        .or_default() += 1;
                    2
                }
            };
            kinds[kind].0 += 1;
            kinds[kind].1 += total - p.branch.at;
        }
        println!(
            "{}: events {total} of {run}; picks {:?} by count {offered:?}; delays {:?}, {clamped} clamped; \
             shifts {:?}, by cycles ahead {ahead:?} (points, events after)",
            subject.name(),
            kinds[0],
            kinds[1],
            kinds[2],
        );
    }
}

#[test]
#[ignore = "a measurement, hours of one core"]
#[expect(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "a measurement reads wall-clock time around each subject, outside its runs"
)]
fn judge_every_single_pick() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    let plan = the_plan(&f);
    let threads =
        std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(2).max(1));
    for subject in SUBJECTS {
        let started = Instant::now();
        let (_, _, points) = recorded(&f, subject);
        let picks: Vec<(EventId, EventId)> = points
            .iter()
            .filter_map(|p| match &p.choice {
                Choice::Pick { default, ready } => Some(ready.iter().map(move |&r| (*default, r))),
                _ => None,
            })
            .flatten()
            .collect();
        let base = record(&f, subject, &Perturbation::default());
        assert_eq!(base.failure, None, "{}", subject.name());
        let next = AtomicUsize::new(0);
        let found = Mutex::new(Vec::new());
        std::thread::scope(|sc| {
            for _ in 0..threads {
                sc.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(&(default, r)) = picks.get(i) else {
                            break;
                        };
                        let script = Script {
                            picks: vec![(default, vec![r])],
                            ..Script::default()
                        };
                        let judged = judge(&plan, &base, &record(&f, subject, &scripted(script)));
                        if judged != Judged::Agree {
                            found.lock().unwrap().push((i, default, r, judged));
                        }
                    }
                });
            }
        });
        let mut found = found.into_inner().unwrap();
        found.sort_by_key(|x| x.0);
        println!(
            "{}: {} picks, {} not agreeing, in {:?}",
            subject.name(),
            picks.len(),
            found.len(),
            started.elapsed()
        );
        for (i, default, r, judged) in found.iter().take(5) {
            println!("  pick {i}: {r:?} ahead of {default:?}: {judged:?}");
        }
    }
}

/// The indices of `scripts` under which `race` does not agree, with each judgment.
fn not_agreeing(race: Race, scripts: &[Script]) -> Vec<(usize, Judged)> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    let plan = the_plan(&f);
    let subject = Subject(Some(race));
    let base = record(&f, subject, &Perturbation::default());
    assert_eq!(base.failure, None, "{}", subject.name());
    let threads =
        std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(2).max(1));
    let next = AtomicUsize::new(0);
    let found = Mutex::new(Vec::new());
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(script) = scripts.get(i) else {
                        break;
                    };
                    let judged = judge(
                        &plan,
                        &base,
                        &record(&f, subject, &scripted(script.clone())),
                    );
                    if judged != Judged::Agree {
                        found.lock().unwrap().push((i, judged));
                    }
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap();
    found.sort_by_key(|x| x.0);
    found
}

/// `race`'s witness with its shift `index` by `s` cycles.
fn witness_with(race: Race, index: usize, s: i64) -> Script {
    let (mut script, _) = race.witness().expect("a witness");
    script.shifts[index].1 = s;
    script
}

/// Measured 2026-11-19: R6's shift of wake (8,3) breaks the race only for -5044..=-5015.
/// R7's first shift only in 11 windows of 30 values, 495 apart, the nearest -387..=-358;
/// its second in 9 windows of 45, the nearest -384..=-340. The windows bound `E` (O1).
#[test]
#[ignore = "a measurement, hours of one core"]
#[expect(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "a measurement reads wall-clock time around each window, outside its runs"
)]
fn measure_the_narrow_races_windows() {
    use std::time::Instant;

    // Each window: one shift of the witness swept, its other shifts kept.
    for (race, index, values) in [
        (
            Race::R6,
            0,
            (-6000..=6000).filter(|&s| s != 0).collect::<Vec<i64>>(),
        ),
        (Race::R7, 0, (-6000..=-1).collect()),
        (Race::R7, 1, (-6000..=-1).collect()),
    ] {
        let started = Instant::now();
        let scripts: Vec<Script> = values
            .iter()
            .map(|&s| witness_with(race, index, s))
            .collect();
        let found = not_agreeing(race, &scripts);
        println!(
            "{} shift {index}: {} of {} values not agreeing, in {:?}",
            race.name(),
            found.len(),
            values.len(),
            started.elapsed()
        );
        for (i, judged) in &found {
            println!("  {}: {judged:?}", values[*i]);
        }
    }
}

/// Whether a shift within ±500 cycles of any other timer wake reaches R6: every wake of
/// its run but the witness's (8,3), each shifted alone, wake by wake. Bounds `E` (O1).
/// Measured 2026-11-20: none of the 98 wakes reaches R6 by any of its 1000 shifts, in 7h11m.
#[test]
#[ignore = "a measurement, hours of every core"]
#[expect(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "a measurement reads wall-clock time around each wake, outside its runs"
)]
fn measure_r6_under_every_other_timer_wake() {
    use std::time::Instant;

    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    let (_, _, points) = recorded(&f, Subject(Some(Race::R6)));
    let wakes: Vec<(u32, u64)> = points
        .iter()
        .filter_map(|p| match p.choice {
            Choice::Shift(id) => Some(id),
            _ => None,
        })
        .filter(|&id| id != (m5ref::TIMER.0, 3))
        .collect();
    println!("{} timer wakes", wakes.len());
    let values: Vec<i64> = (-500..=500).filter(|&s| s != 0).collect();
    for wake in wakes {
        let started = Instant::now();
        let scripts: Vec<Script> = values
            .iter()
            .map(|&s| Script {
                shifts: vec![(wake, s)],
                ..Script::default()
            })
            .collect();
        let found = not_agreeing(Race::R6, &scripts);
        println!(
            "wake {wake:?}: {} of {} values not agreeing, in {:?}",
            found.len(),
            values.len(),
            started.elapsed()
        );
        for (i, judged) in &found {
            println!("  {}: {judged:?}", values[*i]);
        }
    }
}

/// Measured 2026-11-19: 1160 of 5041 pairs break the race, the first shift only within
/// -387..=-358 and the second within -384..=-330; (-358, -358) does, so `E` = 358 reaches R7.
#[test]
#[ignore = "a measurement, minutes long"]
#[expect(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "a measurement reads wall-clock time around the grid, outside its runs"
)]
fn measure_peterson_orders_nearest_windows_together() {
    use std::time::Instant;

    // Both of R7's shifts over the nearest windows each showed with the other kept.
    let started = Instant::now();
    let range = -400..=-330_i64;
    let pairs: Vec<(i64, i64)> = range
        .clone()
        .flat_map(|a| range.clone().map(move |b| (a, b)))
        .collect();
    let scripts: Vec<Script> = pairs
        .iter()
        .map(|&(a, b)| {
            let mut script = witness_with(Race::R7, 0, a);
            script.shifts[1].1 = b;
            script
        })
        .collect();
    let found = not_agreeing(Race::R7, &scripts);
    println!(
        "{}: {} of {} pairs not agreeing, in {:?}",
        Race::R7.name(),
        found.len(),
        pairs.len(),
        started.elapsed()
    );
    for (i, judged) in &found {
        println!("  {:?}: {judged:?}", pairs[*i]);
    }
}

/// Where R6's window opens in its run under the empty script: every retirement of
/// `handoff`'s flag store, its data store, the timer's expiries, and the CPU's interrupts
/// around them, in cycles. The shift an expiry needs to reach a window follows from them.
/// Measured 2026-11-20: the timer is periodic, one expiry every 8,000 cycles at a fixed
/// phase. Each of the 8 windows is 30 cycles, 1,800 to 1,810 cycles after the expiry whose
/// handler dispatched `handoff` (2,987 for the first), so it moves with that expiry: only
/// the next expiry, pulled back 5,015 to 6,226 cycles, reaches one. Checked for expiries 20
/// and 35 (-6221..=-6192 each, as predicted) and against +1750..=+1880 of 5 and 34 (none).
#[test]
#[ignore = "a measurement, a minute long"]
fn measure_r6s_windows_against_the_expiries() {
    use systemscope_contracts::trace::{TraceAt, Value};
    use systemscope_platform::timer::EXPIRE_KIND;
    use systemscope_rv32i::cpu::{COMMIT_KIND, INTERRUPT_KIND};

    // `sw s3, 8(s0)` (the flag) and `sw s1, 4(s0)` (the data).
    const FLAG: u64 = 0x0134_2423;
    const DATA: u64 = 0x0094_2223;
    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    let mut disk = f.disk.clone();
    if let InputVariant::Media(p) = Race::R6.variant(&f.disk).unwrap() {
        p.apply(&mut disk).unwrap();
    }
    let config = defective_config(&scripted(Script::default()), None);
    let mut rt = m5ref::build(&f.firmware, &disk, &config).unwrap();
    rt.start_trace().unwrap();
    rt.init().unwrap();
    let mut n = 0;
    while n < EVENT_BUDGET && rt.step().unwrap().is_some() {
        n += 1;
    }
    let trace = rt.take_trace().unwrap();
    let tick = |at: TraceAt| match at {
        TraceAt::Event(k) => k.tick.0,
        TraceAt::Init => 0,
    };
    let field = |fields: &[(&str, Value)], name: &str| {
        fields
            .iter()
            .find(|(f, _)| *f == name)
            .map(|(_, v)| v.clone())
    };
    let mut marks: Vec<(u64, String)> = Vec::new();
    let mut commits = Vec::new();
    let mut expiries = 0;
    for r in &trace.records {
        match r.kind {
            k if k == COMMIT_KIND => {
                let t = tick(r.at);
                commits.push(t);
                if let Some(Value::U64(insn)) = field(&r.fields, "insn")
                    && (insn == FLAG || insn == DATA)
                {
                    let pc = field(&r.fields, "pc");
                    let what = if insn == FLAG {
                        "flag store"
                    } else {
                        "data store"
                    };
                    marks.push((t, format!("{what} at {pc:?}")));
                }
            }
            k if k == EXPIRE_KIND => {
                marks.push((tick(r.at), format!("expiry {expiries} {:?}", r.fields)));
                expiries += 1;
            }
            k if k == INTERRUPT_KIND => {
                marks.push((tick(r.at), format!("interrupt {:?}", r.fields)))
            }
            _ => {}
        }
    }
    let period = commits
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|&d| d > 0)
        .fold(0, |g, d| {
            let (mut a, mut b) = (g, d);
            while b != 0 {
                (a, b) = (b, a % b);
            }
            a
        });
    println!(
        "{n} events, {} commits, {expiries} expiries, {period} ticks per cycle",
        commits.len()
    );
    let stores: Vec<usize> = (0..marks.len())
        .filter(|&i| marks[i].1.contains("store"))
        .collect();
    let mut shown = std::collections::BTreeSet::new();
    for i in stores {
        // Each store with the expiries and interrupts around it.
        let lo = (0..i)
            .rev()
            .filter(|&j| marks[j].1.starts_with("expiry"))
            .nth(1)
            .unwrap_or(0);
        let hi = (i..marks.len())
            .filter(|&j| marks[j].1.starts_with("expiry"))
            .nth(1)
            .unwrap_or(marks.len() - 1);
        shown.extend(lo..=hi);
    }
    let mut last = None;
    for i in shown {
        if last.is_some_and(|l| l + 1 != i) {
            println!("  ...");
        }
        last = Some(i);
        println!("{:>12} {}", marks[i].0 / period, marks[i].1);
    }
}

/// R6's witness wake (8,3) shifted alone by every value within ±`E`, each probed from
/// init for its preemption point at the CPU in `COMMIT` (`docs/m6-design.md` §7.6): the
/// points, the
/// probes' cost, and the points of the window -5044..=-5015 that breaks the race, with
/// every value sharing one. Answers O6 with the cost of a probe.
/// Measured 2026-11-20: 16,000 values have 694 points (10 to 323 values each), none a
/// runtime duplicate and none without a point; a probe steps 380,025 of the run's
/// 1,332,749 events, 0.33 s of one core, all of them in 8m54s on 10 threads, past
/// nextest's limit: run it with `cargo test`. The window is exactly one point, its 30
/// values and no other, so its first, -5015, breaks the race as every value of it does.
/// Counted at every CPU dispatch, as revision 6 first did, the same values had 5,099
/// points and the window 12.
#[test]
#[ignore = "a measurement, hours of every core"]
#[expect(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "a measurement reads wall-clock time around the probes, outside its runs"
)]
fn measure_r6s_preemption_points() {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use systemscope_contracts::event::Phase;
    use systemscope_runtime::search::PreemptionPoint;

    const E: i64 = 8000;
    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    let (_, run, points) = recorded(&f, Subject(Some(Race::R6)));
    let wake = (m5ref::TIMER.0, 3);
    let branch = points
        .iter()
        .find(|p| matches!(p.choice, Choice::Shift(id) if id == wake))
        .expect("the witness wake is a choice point")
        .branch;
    let mut disk = f.disk.clone();
    if let InputVariant::Media(p) = Race::R6.variant(&f.disk).unwrap() {
        p.apply(&mut disk).unwrap();
    }
    let values: Vec<i64> = (1..=E).map(|m| -m).chain(1..=E).collect();
    let threads =
        std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(2).max(1));
    let next = AtomicUsize::new(0);
    // (point, duplicate, events stepped, time) per value.
    let out = Mutex::new(vec![None; values.len()]);
    let started = Instant::now();
    std::thread::scope(|sc| {
        for _ in 0..threads {
            sc.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&s) = values.get(i) else {
                        break;
                    };
                    let t = Instant::now();
                    let script = Script {
                        shifts: vec![(wake, s)],
                        ..Script::default()
                    };
                    let config = defective_config(&scripted(script), Race::R6.defect());
                    let mut rt = m5ref::build(&f.firmware, &disk, &config).unwrap();
                    rt.init().unwrap();
                    let mut rec = Recording::after_init(&rt);
                    let mut reader = PreemptionPoint::new(branch, (m5ref::CPU.0, Phase::Commit));
                    let mut point = None;
                    while (rec.steps.len() as u64) < EVENT_BUDGET {
                        let j = rec.steps.len();
                        if rec.step(&mut rt).unwrap().is_none() {
                            break;
                        }
                        point = reader.read(rec.start + j as u64 + 1, &rec.steps[j]);
                        if point.is_some() {
                            break;
                        }
                    }
                    let id = EventId::Wake {
                        component: wake.0,
                        ordinal: wake.1,
                    };
                    let duplicate = rt.script().is_some_and(|x| x.duplicates().contains(&id));
                    out.lock().unwrap()[i] = Some((point, duplicate, rec.steps.len(), t.elapsed()));
                }
            });
        }
    });
    let wall = started.elapsed();
    let out: Vec<_> = out
        .into_inner()
        .unwrap()
        .into_iter()
        .map(Option::unwrap)
        .collect();
    let mut classes: BTreeMap<Option<u64>, Vec<i64>> = BTreeMap::new();
    for (&s, o) in values.iter().zip(&out) {
        if !o.1 {
            classes.entry(o.0).or_default().push(s);
        }
    }
    let duplicates = out.iter().filter(|o| o.1).count();
    let events: usize = out.iter().map(|o| o.2).sum();
    let time: Duration = out.iter().map(|o| o.3).sum();
    println!(
        "{} values, {duplicates} runtime duplicates, {} points ({} values without one)",
        values.len(),
        classes.len(),
        classes.get(&None).map_or(0, Vec::len)
    );
    println!(
        "probes: {:.0} events each on average, of a run of {run}; {:?} of one core each; {wall:?} on {threads} threads",
        events as f64 / out.len() as f64,
        time / out.len() as u32
    );
    let window: BTreeSet<i64> = (-5044..=-5015).collect();
    let hit: BTreeSet<Option<u64>> = values
        .iter()
        .zip(&out)
        .filter(|(s, o)| window.contains(s) && !o.1)
        .map(|(_, o)| o.0)
        .collect();
    for point in hit {
        let shared = &classes[&point];
        let outside: Vec<i64> = shared
            .iter()
            .copied()
            .filter(|s| !window.contains(s))
            .collect();
        println!(
            "window point {point:?}: {} values, representative {}, outside the window {outside:?}",
            shared.len(),
            shared[0]
        );
    }
    let sizes: Vec<usize> = classes.values().map(Vec::len).collect();
    println!(
        "values per point: min {}, max {}",
        sizes.iter().min().unwrap(),
        sizes.iter().max().unwrap()
    );
}

/// How many classes R6's witness wake's preemption points fall into when only some
/// instructions separate them: the CPU's retirements within ±`E` of the timer's expiry 3
/// in R6's run under the empty script, cut at every retirement (revision 6), at every
/// load or store, and at every load or store of an address some store writes in the run.
/// Measured 2026-11-20: 839 retirements, 437 loads and stores, 402 of written addresses;
/// the window holds 2 retirements, one of them its store. A point counted at every CPU
/// dispatch splits each retirement about 6 ways; cutting only at accesses halves the rest.
#[test]
#[ignore = "a measurement, a minute long"]
fn measure_r6s_preemption_classes() {
    use std::collections::BTreeSet;
    use systemscope_contracts::trace::{TraceAt, Value};
    use systemscope_platform::timer::EXPIRE_KIND;
    use systemscope_rv32i::cpu::COMMIT_KIND;

    const E: u64 = 8000;
    const TICKS: u64 = 10_000;
    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    let mut disk = f.disk.clone();
    if let InputVariant::Media(p) = Race::R6.variant(&f.disk).unwrap() {
        p.apply(&mut disk).unwrap();
    }
    let config = defective_config(&scripted(Script::default()), None);
    let mut rt = m5ref::build(&f.firmware, &disk, &config).unwrap();
    rt.start_trace().unwrap();
    rt.init().unwrap();
    let mut n = 0;
    while n < EVENT_BUDGET && rt.step().unwrap().is_some() {
        n += 1;
    }
    let trace = rt.take_trace().unwrap();
    let tick = |at: TraceAt| match at {
        TraceAt::Event(k) => k.tick.0,
        TraceAt::Init => 0,
    };
    let field = |fields: &[(&str, Value)], name: &str| {
        fields
            .iter()
            .find(|(f, _)| *f == name)
            .and_then(|(_, v)| match v {
                Value::U64(x) => Some(*x),
                _ => None,
            })
    };
    // (tick, insn, paddr) of every retirement.
    let commits: Vec<(u64, u64, Option<u64>)> = trace
        .records
        .iter()
        .filter(|r| r.kind == COMMIT_KIND)
        .map(|r| {
            let insn = field(&r.fields, "insn").unwrap();
            (tick(r.at), insn, field(&r.fields, "paddr"))
        })
        .collect();
    let written: BTreeSet<u64> = commits
        .iter()
        .filter(|c| c.1 & 0x7f == 0x23)
        .filter_map(|c| c.2)
        .collect();
    let expiry = trace
        .records
        .iter()
        .filter(|r| r.kind == EXPIRE_KIND)
        .nth(3)
        .map(|r| tick(r.at))
        .unwrap();
    let range = |lo: u64, hi: u64| {
        commits
            .iter()
            .filter(move |c| c.0 >= lo && c.0 <= hi)
            .collect::<Vec<_>>()
    };
    let classes = |cs: &[&(u64, u64, Option<u64>)]| {
        let data = cs.iter().filter(|c| c.2.is_some()).count();
        let shared = cs
            .iter()
            .filter(|c| c.2.is_some_and(|a| written.contains(&a)))
            .count();
        (cs.len(), data, shared)
    };
    let all = range(expiry - E * TICKS, expiry + E * TICKS);
    println!(
        "±E: (retirements, loads and stores, of written addresses) = {:?}",
        classes(&all)
    );
    let window = range(expiry - 5044 * TICKS, expiry - 5015 * TICKS + 10 * TICKS);
    println!("window: {:?}", classes(&window));
    for c in &window {
        println!(
            "  {} {:#010x} {:?}",
            c.0 / TICKS,
            c.1,
            c.2.map(|a| format!("{a:#x}"))
        );
    }
}

/// Where the search driver's frontier order (`docs/m6-design.md` §9.9) puts what R6 and
/// R7 need, under `E` of the slice, `k` = 2, no delays, and the CPU as observer: each
/// race's root run, its children ranked as the second round ranks them, and the rank of
/// the first child within each race's window with what is ranked ahead of it. The time
/// of the root's run through the driver is printed beside it.
/// Measured 2026-12-22: the root has 1,589,371 children, 768 of score 1 and the rest 0,
/// and runs through the driver in 5.2 s. R6's window is first reached at rank 58,086
/// (behind 5,072 picks and the shifts of wakes (8,0..=3)), R7's first shift at rank
/// 5,421. R7's second shift is a child of depth two, so at score 0 it ranks behind every
/// depth-one child.
#[test]
#[ignore = "a measurement, a minute long"]
#[expect(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "a measurement reads wall-clock time around the root's run"
)]
fn measure_where_the_frontier_ranks_r6_and_r7() {
    use std::cmp::Reverse;
    use std::collections::BTreeMap;
    use std::time::Instant;
    use systemscope_acceptance::m5::verify::{config, defective_backend, scenario};
    use systemscope_runtime::search::Bounds;
    use systemscope_verify::runtime::RuntimeBackend;
    use systemscope_verify::search::{Conflicts, Params, Search, Store, StoreParams, Target};

    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    let timer = m5ref::TIMER.0;
    // Each race's first shift and its window, from the measured windows.
    for (race, wake, window) in [
        (Race::R6, (timer, 3), -5044..=-5015),
        (Race::R7, (timer, 0), -387..=-358),
    ] {
        let bounds = Bounds {
            deviations: 2,
            delay: 0,
            shift: 8000,
            scope: LinkSet::default(),
            asynchronous: vec![timer],
            observer: None,
        };
        let header = m5ref::build(
            &f.firmware,
            &f.disk,
            &defective_config(&scripted(Script::default()), None),
        )
        .unwrap()
        .trace_header();
        let guide = Conflicts::new(bounds.clone(), &header);
        let defect = race.defect();
        let adapter = |script: &Script| -> RuntimeBackend {
            defective_backend(&f, &scripted(script.clone()), defect)
        };
        let target = Target {
            scenario: scenario(&f),
            input: race.variant(&f.disk).unwrap(),
            config: config(),
            plan: the_plan(&f),
            reference: record(&f, Subject(Some(race)), &Perturbation::default()),
            adapter: &adapter,
            guide: &guide,
        };
        let params = Params {
            bounds,
            round: 1,
            runs: 1,
        };
        let mut search = Search::new(params, Script::default());
        let store = StoreParams {
            interval: 0,
            memory: 0,
        };
        let started = Instant::now();
        search
            .round(&target, &mut Store::default(), store, 1)
            .unwrap();
        let took = started.elapsed();
        let mut ranked: Vec<_> = search
            .frontier
            .iter()
            .map(|e| {
                let score = search.score(&guide, e);
                (
                    (Reverse(score), e.script.deviations(), e.branch, e.sibling),
                    e,
                )
            })
            .collect();
        ranked.sort_by_key(|a| a.0);
        let at = ranked
            .iter()
            .position(|(_, e)| {
                e.script.shifts.len() == 1
                    && e.script.shifts[0].0 == wake
                    && window.contains(&e.script.shifts[0].1)
            })
            .expect("a child in the window");
        let (key, e) = &ranked[at];
        let mut picks = 0;
        let mut shifts: BTreeMap<(u32, u64), usize> = BTreeMap::new();
        for (_, ahead) in &ranked[..at] {
            match ahead.script.shifts.first() {
                Some((w, _)) => *shifts.entry(*w).or_default() += 1,
                None => picks += 1,
            }
        }
        let scores: BTreeMap<u64, usize> = ranked.iter().fold(BTreeMap::new(), |mut m, (k, _)| {
            *m.entry(k.0.0).or_default() += 1;
            m
        });
        println!(
            "{}: root {:?} through the driver, {:?}; {} children, scores (score: children) {scores:?}",
            race.name(),
            took,
            search.explored[0].class,
            ranked.len()
        );
        println!(
            "  first in the window: {:?} at rank {at}, score {}; ahead: {picks} picks, shifts of {} wakes {shifts:?}",
            e.script,
            key.0.0,
            shifts.len()
        );
    }
}

/// What the search's rounds cost on R6 with the frozen bounds (`docs/m6-design.md` §9.1):
/// the root's round, a round of the whole frontier's best, and rounds of the witness
/// wake's shifts alone, which probe from the root's checkpoints and fold.
/// Measured 2026-12-22 on 8 threads: the root's round leaves 1,762,623 children and takes
/// 6.8 s; the next round's 8 runs leave 15,756,430, about 1.75M each, and take 15 s; the
/// process then holds over 8 GiB, and the retained 12.3M entries encode to 1.09 GB. The
/// frontier holds every child of depth two, so a budget of more than a few rounds does not
/// fit in memory at `k` = 2.
#[test]
#[ignore = "a measurement of minutes"]
#[expect(
    clippy::disallowed_types,
    clippy::disallowed_methods,
    reason = "a measurement reads wall-clock time around each round"
)]
fn measure_what_the_searchs_rounds_cost() {
    use std::time::Instant;

    use systemscope_acceptance::m5::verify::{config, defective_backend, scenario};
    use systemscope_contracts::event::Phase;
    use systemscope_runtime::search::Bounds;
    use systemscope_verify::runtime::RuntimeBackend;
    use systemscope_verify::search::{Conflicts, Params, Search, Store, StoreParams, Target};

    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    let race = Race::R6;
    let bounds = Bounds {
        deviations: 2,
        delay: 2,
        shift: 8000,
        scope: LinkSet::of(&JITTER_LINKS),
        asynchronous: vec![m5ref::TIMER.0],
        observer: Some((m5ref::CPU.0, Phase::Commit)),
    };
    let header = m5ref::build(
        &f.firmware,
        &f.disk,
        &defective_config(&scripted(Script::default()), None),
    )
    .unwrap()
    .trace_header();
    let guide = Conflicts::new(bounds.clone(), &header);
    let defect = race.defect();
    let adapter = |script: &Script| -> RuntimeBackend {
        defective_backend(&f, &scripted(script.clone()), defect)
    };
    let target = Target {
        scenario: scenario(&f),
        input: race.variant(&f.disk).unwrap(),
        config: config(),
        plan: the_plan(&f),
        reference: record(&f, Subject(Some(race)), &Perturbation::default()),
        adapter: &adapter,
        guide: &guide,
    };
    let params = Params {
        bounds,
        round: 8,
        runs: u64::MAX,
    };
    let mut search = Search::new(params, Script::default());
    // A checkpoint per slice of 8,000 cycles.
    let params = StoreParams {
        interval: 80_000_000,
        memory: 1 << 30,
    };
    let mut store = Store::default();
    let mut round = |search: &mut Search<_>, what: &str| {
        let (taken, folded) = (search.taken, search.folded);
        let started = Instant::now();
        search.round(&target, &mut store, params, 8).unwrap();
        println!(
            "{what}: {:?}, {} run, {} folded, {} left",
            started.elapsed(),
            search.taken - taken,
            search.folded - folded,
            search.frontier.len()
        );
    };
    round(&mut search, "root");
    round(&mut search, "best of all");
    let wake = (m5ref::TIMER.0, 3);
    search
        .frontier
        .retain(|e| e.script.shifts.len() == 1 && e.script.shifts[0].0 == wake);
    for i in 0..4 {
        round(&mut search, &format!("witness wake {i}"));
    }
    let started = Instant::now();
    let bytes = search.to_bytes(&guide);
    println!("state: {} bytes in {:?}", bytes.len(), started.elapsed());
}
