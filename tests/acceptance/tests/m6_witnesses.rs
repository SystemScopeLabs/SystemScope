//! M6.2's witnesses on `m5-reference` (`docs/m6-design.md` §10): R6 and R7 each patch one
//! range of a program, and each diverges under its hand-authored script of timer shifts at
//! its pinned `outcome` ordinal; R8 plants a bus defect that only its pick fires. The
//! unpatched scenario agrees under every witness, and R7's diverges only with both of its
//! shifts.

use systemscope_acceptance::m5::Fixture;
use systemscope_acceptance::m5::campaign::{Judged, Subject, judge, record, the_plan};
use systemscope_acceptance::m5::races::{Plant, Race};
use systemscope_acceptance::m5::verify::{config, defective_backend, scenario};
use systemscope_platform::BusDefect;
use systemscope_runtime::choice::Recording;
use systemscope_runtime::script::{EventId, Script};
use systemscope_rv32::perturb::Perturbation;
use systemscope_rv32::workspace_root;
use systemscope_verify::backend::Backend;
use systemscope_verify::case::InputVariant;
use systemscope_verify::runtime::RuntimeBackend;

fn fixture() -> Fixture {
    Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"))
}

fn scripted(script: Script) -> Perturbation {
    Perturbation {
        script: Some(script),
        ..Perturbation::default()
    }
}

#[test]
fn every_narrow_race_patches_one_range_of_its_own_bytes() {
    let f = fixture();
    for race in Race::NARROW {
        let Ok(InputVariant::Media(p)) = race.variant(&f.disk) else {
            panic!("{}: no media patch", race.name());
        };
        let at = usize::try_from(p.offset).expect("offset");
        assert_eq!(p.old.len(), 8, "{}: two instructions", race.name());
        assert_eq!(f.disk[at..at + 8], p.old[..], "{}", race.name());
        assert_eq!(p.new[..4], p.old[4..], "{}: they trade places", race.name());
        assert_eq!(p.new[4..], p.old[..4], "{}: they trade places", race.name());
        assert_eq!(race.defect(), None, "{}", race.name());
    }
    for race in Race::ALL {
        assert!(race.witness().is_none(), "{}", race.name());
    }
}

/// `race` diverges under its witness at the pinned ordinal, and the unpatched scenario
/// agrees under it.
fn diverges_under_its_witness(race: Race) {
    let (script, ordinal) = race.witness().expect("a witness");
    let f = fixture();
    let plan = the_plan(&f);
    for (subject, expected) in [
        (Subject(Some(race)), Judged::Diverged(ordinal)),
        (Subject(None), Judged::Agree),
    ] {
        let base = record(&f, subject, &Perturbation::default());
        assert_eq!(base.failure, None, "{}", subject.name());
        let judged = judge(
            &plan,
            &base,
            &record(&f, subject, &scripted(script.clone())),
        );
        assert_eq!(
            judged,
            expected,
            "{} under {}'s witness",
            subject.name(),
            race.name()
        );
    }
}

#[test]
fn handoff_flag_first_diverges_under_its_witness() {
    diverges_under_its_witness(Race::R6);
}

#[test]
fn peterson_order_diverges_under_its_witness() {
    diverges_under_its_witness(Race::R7);
}

#[test]
fn peterson_order_needs_both_shifts_of_its_witness() {
    let (script, _) = Race::R7.witness().expect("a witness");
    assert_eq!(script.shifts.len(), 2);
    let f = fixture();
    let plan = the_plan(&f);
    let subject = Subject(Some(Race::R7));
    let base = record(&f, subject, &Perturbation::default());
    for shift in &script.shifts {
        let alone = Script {
            shifts: vec![*shift],
            ..Script::default()
        };
        let judged = judge(&plan, &base, &record(&f, subject, &scripted(alone)));
        assert_eq!(judged, Judged::Agree, "{shift:?} alone");
    }
}

#[test]
fn tie_defect_plants_a_bus_defect_and_agrees_unperturbed() {
    let f = fixture();
    assert_eq!(Race::R8.variant(&f.disk), Ok(InputVariant::None));
    assert_eq!(
        Race::R8.defect(),
        Some(Plant::Bus(BusDefect::WriteBehindLaterMaster))
    );
    let plan = the_plan(&f);
    let plain = record(&f, Subject(None), &Perturbation::default());
    let planted = record(&f, Subject(Some(Race::R8)), &Perturbation::default());
    assert_eq!(judge(&plan, &plain, &planted), Judged::Agree);
}

#[test]
fn tie_defect_diverges_under_its_witness() {
    let (script, _) = Race::R8.witness().expect("a witness");
    assert_eq!((script.delays.len(), script.shifts.len()), (0, 0));
    diverges_under_its_witness(Race::R8);
}

/// §17's fork check of a witness: the run forked from its parent, the witness without
/// its last deviation, at the last tick boundary before the branch point is the run from
/// init, in its events, its streams, and its final snapshot.
fn forks_as_from_init(race: Race) {
    let (script, _) = race.witness().expect("a witness");
    let f = fixture();
    let profile = the_plan(&f).profile;
    let input = race.variant(&f.disk).unwrap();
    let backend = |script: &Script| defective_backend(&f, &scripted(script.clone()), race.defect());
    let started = |script: &Script| {
        let mut b = backend(script);
        b.start(&scenario(&f), &input, &config(), &profile).unwrap();
        b
    };
    let run_on = |b: &mut RuntimeBackend, mut rec: Recording| {
        while !b.finished().unwrap() {
            b.step_recorded(&mut rec).unwrap();
        }
        rec.stop(b.runtime().unwrap()).unwrap();
        let streams: Vec<_> = profile
            .streams()
            .map(|s| b.emitted(&s.stream).unwrap())
            .collect();
        (rec, streams, b.runtime().unwrap().snapshot().unwrap())
    };

    // The parent and the branch point: the step that scheduled the last shifted wake, or
    // the dispatch the pick decides.
    let mut parent = script.clone();
    let last_shift = parent.shifts.pop();
    let picks = std::mem::take(&mut parent.picks);
    let mut b = started(&parent);
    let rec = Recording::after_init(b.runtime().unwrap());
    let (rec, ..) = run_on(&mut b, rec);
    let at = match last_shift {
        Some(((component, ordinal), _)) => {
            let wake = EventId::Wake { component, ordinal };
            let step = rec.steps.iter().find(|s| s.event.id == Some(wake));
            rec.scheduled_at(step.expect("the parent fires it").event.key.sequence)
        }
        None => {
            let (default, picked) = (picks[0].0, picks[0].1[0]);
            let i = rec
                .steps
                .iter()
                .position(|s| s.event.id == Some(default) || s.event.id == Some(picked));
            i.expect("the parent dispatches both") as u64 + 1
        }
    };
    let tick = |k: u64| rec.steps[usize::try_from(k).unwrap()].event.key.tick;
    let k = (1..at).rev().find(|&k| tick(k - 1) < tick(k)).unwrap();

    let mut b = started(&parent);
    for _ in 0..k {
        b.step_event().unwrap();
    }
    let from = b.checkpoint().unwrap();

    let mut b = started(&script);
    let rec = Recording::after_init(b.runtime().unwrap());
    let (whole, streams, end) = run_on(&mut b, rec);

    let mut b = backend(&script);
    b.fork(&scenario(&f), &input, &config(), &profile, &from)
        .unwrap();
    let rec = Recording::after_checkpoint(b.runtime().unwrap(), k);
    let (part, part_streams, part_end) = run_on(&mut b, rec);

    let k = usize::try_from(k).unwrap();
    assert!(part.steps == whole.steps[k..], "{}: from {k}", race.name());
    assert_eq!(part_end, end, "{}", race.name());
    for (i, s) in profile.streams().enumerate() {
        let covered = usize::try_from(from.mark(&s.stream).unwrap().covered).unwrap();
        assert!(part_streams[i] == streams[i][covered..], "{}", s.stream);
    }
}

#[test]
fn a_forked_witness_runs_as_it_does_from_init() {
    for race in [Race::R6, Race::R7, Race::R8] {
        forks_as_from_init(race);
    }
}
