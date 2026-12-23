//! M6.4's campaigns (`docs/m6-design.md` §22, §23.9). CI runs the one that takes seconds;
//! `m6-campaign.yml` runs the rest, a job per subject.

use systemscope_acceptance::m5::Fixture;
use systemscope_acceptance::m5::campaign::Subject;
use systemscope_acceptance::m5::races::Race;
use systemscope_acceptance::m6::campaign::{Outcome, RUNS, SUBJECTS, required, search};
use systemscope_acceptance::m6::findings::pinned;
use systemscope_rv32::workspace_root;
use systemscope_verify::search::Class;

fn run(subject: Subject, runs: u64) -> Outcome {
    let f = Fixture::read(&workspace_root()).unwrap_or_else(|e| panic!("{e}"));
    let outcome = search(&f, subject, runs, 4, |p| println!("{p:?}")).unwrap();
    println!("{}: {outcome:?}", subject.name());
    outcome
}

#[test]
fn the_search_finds_the_tie_defect() {
    // The first finding is run 72, the same on any machine and thread count.
    let outcome = run(Subject(Some(Race::R8)), 96);
    let finding = outcome.finding.expect("a finding");
    assert!(matches!(finding.class, Class::Diverged(_)), "{finding:?}");
}

#[test]
#[ignore = "a campaign of hours; M6_SUBJECT names it"]
fn campaign() {
    let name = std::env::var("M6_SUBJECT").expect("M6_SUBJECT");
    let subject = SUBJECTS
        .into_iter()
        .find(|s| s.name() == name)
        .unwrap_or_else(|| panic!("no subject {name}"));
    let outcome = run(subject, RUNS);
    if subject.0.is_none() {
        assert_eq!(outcome.finding, None, "the unpatched scenario agrees");
    } else if required(subject) {
        let found = outcome.finding.map(|f| f.script);
        let found = found.unwrap_or_else(|| panic!("{name} is not found"));
        let pin = pinned().into_iter().find(|p| Some(p.race) == subject.0);
        assert_eq!(Some(found), pin.map(|p| p.script), "{name}");
    }
}
