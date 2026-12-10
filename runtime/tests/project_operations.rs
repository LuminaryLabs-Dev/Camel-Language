//! R05 control-plane acceptance through independent persistent connections.
use camel_audio_runtime::kernel::{
    project::{Claim, PassState, ProjectConfig, ProjectState, ProjectStore, Schedule, Trigger},
    ErrorClass, Store,
};
use std::{
    sync::{Arc, Barrier},
    thread,
};

fn config(max_passes: u32) -> ProjectConfig {
    ProjectConfig {
        name: "build project".into(),
        schedule: None,
        max_passes,
    }
}

#[test]
fn duplicate_event_and_concurrent_claims_reserve_exactly_one_pass() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("projects.sqlite");
    let store = ProjectStore::open(&path).unwrap();
    let project = store.create(&config(2)).unwrap();
    assert!(store.enqueue(&project.id, "revision-1").unwrap());
    assert!(!store.enqueue(&project.id, "revision-1").unwrap());
    let barrier = Arc::new(Barrier::new(8));
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let id = project.id.clone();
            let path = path.clone();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                let worker = ProjectStore::open(path).unwrap();
                worker.claim(&id, 120_000).unwrap()
            })
        })
        .collect();
    let claims: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    let mut passes = claims.iter().filter_map(|claim| match claim {
        Claim::Claimed { pass } => Some(pass),
        _ => None,
    });
    let pass = passes.next().unwrap();
    assert!(passes.next().is_none());
    assert_eq!(
        claims
            .iter()
            .filter(|claim| matches!(claim, Claim::Busy { .. }))
            .count(),
        7
    );
    assert_eq!(
        pass.trigger,
        Trigger::Event {
            key: "revision-1".into()
        }
    );
    let renewed = store.renew(&project.id, &pass.id, 120_000).unwrap();
    assert!(renewed.lease_until_ms >= pass.lease_until_ms);
    assert_eq!(
        store.release(&project.id, &pass.id).unwrap().state,
        PassState::Released
    );
    assert!(store.renew(&project.id, &pass.id, 120_000).is_err());
    assert!(!store.enqueue(&project.id, "revision-1").unwrap());
    assert_eq!(store.claim(&project.id, 120_000).unwrap(), Claim::NotDue);
    assert!(store.enqueue(&project.id, "revision-2").unwrap());
    let Claim::Claimed { pass: second } = store.claim(&project.id, 120_000).unwrap() else {
        panic!("expected second event");
    };
    store.release(&project.id, &second.id).unwrap();
    assert_eq!(
        store.claim(&project.id, 120_000).unwrap(),
        Claim::BudgetExhausted
    );
    assert_eq!(
        store.enqueue(&project.id, "revision-3").unwrap_err().class,
        ErrorClass::Budget
    );
    let reopened = ProjectStore::open(&path).unwrap();
    assert_eq!(reopened.inspect(&project.id).unwrap().passes_started, 2);
    assert_eq!(reopened.passes(&project.id, 0, 100).unwrap().len(), 2);
    assert_eq!(
        reopened.passes(&project.id, 1, 100).unwrap(),
        vec![reopened.pass(&project.id, &second.id).unwrap()]
    );
}

#[test]
fn overdue_schedule_coalesces_and_paused_project_does_not_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let store = ProjectStore::open(dir.path().join("projects.sqlite")).unwrap();
    let project = store
        .create(&ProjectConfig {
            schedule: Some(Schedule {
                interval_ms: 86_400_000,
                first_due_ms: 0,
            }),
            ..config(3)
        })
        .unwrap();
    store.set_state(&project.id, ProjectState::Paused).unwrap();
    assert_eq!(store.claim(&project.id, 120_000).unwrap(), Claim::Inactive);
    store.set_state(&project.id, ProjectState::Active).unwrap();
    let Claim::Claimed { pass } = store.claim(&project.id, 120_000).unwrap() else {
        panic!("expected due schedule");
    };
    assert_eq!(pass.trigger, Trigger::Scheduled { due_ms: 0 });
    let next = store.inspect(&project.id).unwrap().next_due_ms.unwrap();
    assert!(next > pass.started_ms);
    assert_eq!(next % 86_400_000, 0);
    assert!(store
        .set_state(&project.id, ProjectState::Retired)
        .is_err());
    store.release(&project.id, &pass.id).unwrap();
    store.set_state(&project.id, ProjectState::Retired).unwrap();
    assert_eq!(store.claim(&project.id, 120_000).unwrap(), Claim::Inactive);
    assert!(store.set_state(&project.id, ProjectState::Active).is_err());
    assert!(store.enqueue(&project.id, "late").is_err());
}

#[test]
fn backup_preserves_project_evidence_but_disables_all_mutations() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path().join("live.sqlite")).unwrap();
    let live = ProjectStore::from_store(db.clone());
    let project = live.create(&config(3)).unwrap();
    let other = live.create(&config(3)).unwrap();
    live.enqueue(&project.id, "event").unwrap();
    let Claim::Claimed { pass } = live.claim(&project.id, 120_000).unwrap() else {
        panic!("expected event");
    };
    assert!(live.renew(&other.id, &pass.id, 120_000).is_err());
    let backup = dir.path().join("backup.sqlite");
    db.backup(&backup).unwrap();
    let copy = ProjectStore::open(backup).unwrap();
    assert_eq!(
        copy.inspect(&project.id).unwrap(),
        live.inspect(&project.id).unwrap()
    );
    assert_eq!(copy.pass(&project.id, &pass.id).unwrap(), pass);
    assert!(copy.create(&config(1)).is_err());
    assert!(copy.claim(&project.id, 120_000).is_err());
    assert!(copy.enqueue(&project.id, "another").is_err());
    assert!(copy.set_state(&project.id, ProjectState::Paused).is_err());
    assert!(copy.renew(&project.id, &pass.id, 120_000).is_err());
    assert!(copy.release(&project.id, &pass.id).is_err());
    assert!(copy.abandon_expired(&project.id, &pass.id, true).is_err());
    live.release(&project.id, &pass.id).unwrap();
}
