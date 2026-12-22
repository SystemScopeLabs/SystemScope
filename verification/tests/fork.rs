//! The runtime adapter forked from a parent's checkpoint (`docs/m6-design.md` §9.3,
//! §9.4).

mod common;

use common::{
    CounterProjection, config, counter_patch, counters, id, pair_backend, pair_scenario, patch_n,
    profile, scenario,
};
use systemscope_runtime::choice::Recording;
use systemscope_runtime::jitter::LinkSet;
use systemscope_runtime::script::Script;
use systemscope_runtime::search::{Bounds, children};
use systemscope_verify::backend::Backend;
use systemscope_verify::case::InputVariant;
use systemscope_verify::case::Scenario;
use systemscope_verify::checkpoint::Checkpoint;
use systemscope_verify::error::EngineError;
use systemscope_verify::observation::Observation;
use systemscope_verify::runtime::RuntimeBackend;

/// A side's run to the stop rule: its recording, its observations of each compared
/// stream, and its checkpoint before each event.
struct Run {
    rec: Recording,
    streams: Vec<Vec<Observation>>,
    checkpoints: Vec<Checkpoint>,
}

fn run_on(b: &mut RuntimeBackend, mut rec: Recording) -> Run {
    let mut checkpoints = Vec::new();
    while !b.finished().unwrap() {
        checkpoints.push(b.checkpoint().unwrap());
        b.step_recorded(&mut rec).unwrap();
        // A step that records nothing would loop here, keeping checkpoints without end.
        assert_eq!(rec.steps.len(), checkpoints.len());
    }
    rec.stop(b.runtime().unwrap()).unwrap();
    let streams = profile()
        .streams()
        .map(|s| b.emitted(&s.stream).unwrap())
        .collect();
    Run {
        rec,
        streams,
        checkpoints,
    }
}

fn from_init(script: &Script) -> Run {
    let mut b = pair_backend(script.clone());
    b.start(&pair_scenario(), &InputVariant::None, &config(), &profile())
        .unwrap();
    let rec = Recording::after_init(b.runtime().unwrap());
    run_on(&mut b, rec)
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

fn fork(script: &Script, from: &Checkpoint) -> Result<RuntimeBackend, EngineError> {
    let mut b = pair_backend(script.clone());
    b.fork(
        &pair_scenario(),
        &InputVariant::None,
        &config(),
        &profile(),
        from,
    )?;
    Ok(b)
}

#[test]
fn a_fork_from_a_tick_boundary_runs_on_as_the_child_does_from_init() {
    let parent = from_init(&Script::default());
    let tick = |k: usize| parent.rec.steps[k].event.key.tick;
    let kids = children(&Script::default(), None, &parent.rec, &picks(1)).unwrap();
    // One pick at each tick's first dispatch. The stop rule is the first counter's last
    // record, and the second counter's wake, pending there, is ready at it.
    assert_eq!(kids.len(), 12);
    let mut forks = 0;
    for child in &kids {
        let whole = from_init(&child.script);
        assert_ne!(whole.streams, parent.streams, "{:?}", child.script);
        let grandchildren = children(&child.script, Some(child.branch), &whole.rec, &picks(2));
        for (k, from) in parent.checkpoints.iter().enumerate() {
            let boundary = k == 0 || tick(k - 1) < tick(k);
            if !boundary || k as u64 >= child.branch.at {
                continue;
            }
            let mut b = fork(&child.script, from).unwrap();
            let rec = Recording::after_checkpoint(b.runtime().unwrap(), k as u64);
            let part = run_on(&mut b, rec);
            assert_eq!(part.rec.steps, whole.rec.steps[k..], "{k}");
            assert_eq!(part.checkpoints, whole.checkpoints[k..], "{k}");
            for (i, s) in profile().streams().enumerate() {
                let covered = from.mark(&s.stream).unwrap().covered;
                let covered = usize::try_from(covered).unwrap();
                assert_eq!(part.streams[i], whole.streams[i][covered..], "{k}");
            }
            assert_eq!(
                children(&child.script, Some(child.branch), &part.rec, &picks(2)),
                grandchildren,
                "{k}"
            );
            forks += 1;
        }
    }
    // Every tick boundary before each pick's dispatch: 1 + 2 + ... + 12.
    assert_eq!(forks, 78);
}

#[test]
fn a_fork_refuses_other_streams_and_a_script_that_is_no_extension() {
    let parent = from_init(&Script::default());
    let kids = children(&Script::default(), None, &parent.rec, &picks(1)).unwrap();
    let from = &parent.checkpoints[0];
    let mut marks = from.clone();
    marks.streams.pop();
    assert!(matches!(
        fork(&Script::default(), &marks),
        Err(EngineError::Internal(_))
    ));
    // The child's checkpoint, forked under the parent's script, drops its pick.
    let child = from_init(&kids[0].script);
    assert!(matches!(
        fork(&Script::default(), &child.checkpoints[0]),
        Err(EngineError::BackendFailed(_))
    ));
    let mut b = pair_backend(Script::default());
    assert_eq!(b.finished(), None);
    assert!(matches!(
        b.step_recorded(&mut Recording::default()),
        Err(EngineError::Internal(_))
    ));
}

#[test]
fn a_fork_applies_a_state_patch_only_if_it_is_still_ahead() {
    // The patch is due after 5 events.
    let patch = patch_n(5, 3, 9);
    // Two counters, the first patched.
    let backend = || {
        RuntimeBackend::new(
            id(),
            Box::new(|_, _| Ok(counters(2, Script::default()))),
            Box::new(|| Box::new(CounterProjection::default())),
        )
        .with_patch(Box::new(counter_patch))
    };
    let scenario = Scenario {
        platform: "pair".to_owned(),
        topology_hash: counters(2, Script::default()).topology_hash(),
        ..scenario()
    };
    let finish = |b: &mut RuntimeBackend| {
        for _ in 0..100 {
            if b.finished() == Some(true) {
                break;
            }
            b.step_event().unwrap();
        }
        assert_eq!(b.finished(), Some(true));
        profile()
            .streams()
            .map(|s| b.emitted(&s.stream).unwrap())
            .collect::<Vec<_>>()
    };
    let mut whole = backend();
    whole
        .start(&scenario, &patch, &config(), &profile())
        .unwrap();
    let mut checkpoints = Vec::new();
    while checkpoints.len() < 9 && whole.finished() != Some(true) {
        checkpoints.push(whole.checkpoint().unwrap());
        whole.step_event().unwrap();
    }
    // Forks before, at, and past the patch.
    assert!(checkpoints.len() > 7, "{}", checkpoints.len());
    let streams = finish(&mut whole);
    for from in [2, 5, 7] {
        let from = &checkpoints[from];
        let mut b = backend();
        b.fork(&scenario, &patch, &config(), &profile(), from)
            .unwrap();
        for (i, (s, rest)) in profile().streams().zip(finish(&mut b)).enumerate() {
            let covered = usize::try_from(from.mark(&s.stream).unwrap().covered).unwrap();
            assert_eq!(rest, streams[i][covered..], "{}", from.event_index);
        }
    }
}
