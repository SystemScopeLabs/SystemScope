//! M6.4's false positive check on `m2-reference` and `m3-reference` (`docs/m6-design.md`
//! §6, §22): each scripted run passes its scenario's own judge. The scripts are the
//! first ones the search would take, the root's children in its order.

use systemscope_acceptance::m2;
use systemscope_acceptance::m3;
use systemscope_acceptance::m5::parallel;
use systemscope_runtime::choice::Recording;
use systemscope_runtime::jitter::LinkSet;
use systemscope_runtime::runtime::Runtime;
use systemscope_runtime::script::Script;
use systemscope_runtime::search::{Bounds, Children};
use systemscope_rv32::runner::Start;
use systemscope_rv32::{block_irq, m2ref, m3 as m3run, m3ref, workspace_root};

/// The scripts run on each scenario.
const SCRIPTS: usize = 300;

/// The frozen `D` and `E` (§9.1), with every link in scope.
fn bounds(links: u32) -> Bounds {
    Bounds {
        deviations: 1,
        delay: 2,
        shift: 8000,
        scope: LinkSet::of(&(0..links).collect::<Vec<_>>()),
        asynchronous: Vec::new(),
        observer: None,
    }
}

/// The first [`SCRIPTS`] scripts of the run of `rt`, built scripted with no deviation.
fn scripts(mut rt: Runtime, links: u32) -> Vec<Script> {
    rt.init().unwrap();
    let mut rec = Recording::after_init(&rt);
    while rec.step(&mut rt).unwrap().is_some() {}
    rec.stop(&rt).unwrap();
    let children = Children::new(&Script::default(), None, &rec, &bounds(links)).unwrap();
    let scripts: Vec<Script> = (0..SCRIPTS)
        .map(|i| children.nth(i).unwrap().script)
        .collect();
    assert!(scripts.iter().any(|s| !s.picks.is_empty()));
    assert!(scripts.iter().any(|s| !s.delays.is_empty()));
    scripts
}

fn passes(name: &str, scripts: &[Script], run: impl Fn(Script) -> Result<(), String> + Sync) {
    let failed: Vec<String> = parallel(scripts, |s| {
        run(s.clone()).err().map(|why| format!("{s:?}: {why}"))
    })
    .into_iter()
    .flatten()
    .collect();
    println!("{name}: {} scripts, {} failed", scripts.len(), failed.len());
    assert!(failed.is_empty(), "{name}: {failed:#?}");
}

#[test]
fn m2_reference_passes_every_script() {
    let f = m2::Fixture::read(&workspace_root()).unwrap();
    let config = |s| m2ref::Config {
        script: Some(s),
        ..m2ref::Config::frozen()
    };
    let rt = f.platform_with(&config(Script::default())).unwrap();
    passes("m2-reference", &scripts(rt, 9), |s| {
        let start = Start::Init { traced: false };
        let run = block_irq::run_with(&f.image, &f.disk, &config(s), start, Vec::new());
        block_irq::judge(&run)
    });
}

fn m3_passes(scenario: m3run::Scenario) {
    let f = m3::Fixture::read(&workspace_root(), scenario).unwrap();
    let config = |s| m3ref::Config {
        script: Some(s),
        ..m3ref::Config::frozen()
    };
    let rt = m3ref::build(&f.firmware, &f.disk, &config(Script::default())).unwrap();
    passes(scenario.name(), &scripts(rt, 11), |s| {
        let start = Start::Init { traced: true };
        let run = m3run::run_with(&f.firmware, &f.disk, &config(s), start, Vec::new());
        m3run::judge(&run, scenario, &f.expected)
    });
}

#[test]
fn m3_reference_disk_passes_every_script() {
    m3_passes(m3run::Scenario::Reference);
}

#[test]
fn m3_nofault_disk_passes_every_script() {
    m3_passes(m3run::Scenario::NoFault);
}
