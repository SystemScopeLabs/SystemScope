//! M6.4's pinned findings on `m5-reference` (`docs/m6-design.md` §22): the unpatched
//! scenario agrees under each script, and M4 locates its race's divergence at the pinned
//! `outcome` ordinal, in a reproducer that replays byte for byte.

use systemscope_acceptance::m5::Fixture;
use systemscope_acceptance::m5::campaign::{Judged, Subject, judge, record, the_plan};
use systemscope_acceptance::m5::minimize::{replay, reproducer};
use systemscope_acceptance::m5::races::Race;
use systemscope_acceptance::m6::findings::{Pinned, pinned};
use systemscope_rv32::perturb::Perturbation;
use systemscope_rv32::workspace_root;
use systemscope_verify::bundle::{MANIFEST, Manifest, RESULT};

fn check(race: Race) {
    let Pinned {
        script, ordinal, ..
    } = pinned()
        .into_iter()
        .find(|p| p.race == race)
        .expect("a pinned finding");
    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    let name = race.name();
    let scripted = Perturbation {
        script: Some(script),
        ..Perturbation::default()
    };

    let unpatched = Subject(None);
    let base = record(&f, unpatched, &Perturbation::default());
    let run = record(&f, unpatched, &scripted);
    assert_eq!(judge(&the_plan(&f), &base, &run), Judged::Agree, "{name}");

    let subject = Subject(Some(race));
    let b = reproducer(&f, subject, [&Perturbation::default(), &scripted])
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    let manifest = Manifest::parse(&b.entries[MANIFEST]).unwrap();
    let located = manifest.primary_divergence.map(|d| d.ordinal);
    assert_eq!(located, Some(ordinal), "{name}");
    let replayed = replay(&f, subject, &b).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    assert_eq!(replayed.to_bytes(), b.entries[RESULT], "{name}");
}

#[test]
fn counter_unlocked() {
    check(Race::R1);
}

#[test]
fn peterson_turn() {
    check(Race::R2);
}

#[test]
fn mailbox_data_first() {
    check(Race::R3);
}

#[test]
fn kernel_wake_lost() {
    check(Race::R5);
}

#[test]
fn handoff_flag_first() {
    check(Race::R6);
}

#[test]
fn peterson_order() {
    check(Race::R7);
}

#[test]
fn tie_defect() {
    check(Race::R8);
}
