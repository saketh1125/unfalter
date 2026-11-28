use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{self, Command as Process};

use unfalter_core::recovery::TaskIdentity;

use super::*;

const OWNER: &str = "test-owner";
const TARGET: &str = "\\SyntheticLogonTask";
const CHILD_ROOT: &str = "UNFALTER_TEST_CRASH_ROOT";
const CHILD_BOUNDARY: &str = "UNFALTER_TEST_CRASH_BOUNDARY";

#[test]
fn approved_apply_and_undo_restore_the_exact_fixture() {
    let dir = tempfile::tempdir().unwrap();
    let task = dir.path().join("task.json");
    let mut journal = Journal::open_fixture(dir.path()).unwrap();
    let original = initial_state();
    write_task(&task, &original).unwrap();
    let plan = save_plan(&journal, &original);
    let id = plan.id.clone();

    let applied = apply_to(
        &mut journal,
        OWNER,
        plan,
        |_| read_task(&task),
        |displayed| {
            assert_eq!(displayed.id, id);
            assert_eq!(displayed.before, original);
            assert!(!displayed.intended_enabled());
            Ok(())
        },
        |approved| change_task(&task, approved),
    )
    .unwrap();
    let applied = receipt(applied);
    assert_eq!(applied.operation_id, id);
    assert_eq!(applied.readback, Readback::Verified);
    assert_eq!(applied.execution, "native_call_completed");
    assert!(matches!(journal.plan(&id), Err(Error::Missing)));

    let disabled = journal.undo_source(&id, OWNER).unwrap();
    assert!(!disabled.enabled);
    let undo = Intent::new(journal.new_id().unwrap(), disabled, Some(id.clone()), now()).unwrap();
    let restored = apply_to(
        &mut journal,
        OWNER,
        undo,
        |_| read_task(&task),
        |displayed| {
            assert_eq!(displayed.undo_for.as_deref(), Some(id.as_str()));
            assert!(displayed.intended_enabled());
            Ok(())
        },
        |approved| change_task(&task, approved),
    )
    .unwrap();
    assert_eq!(receipt(restored).readback, Readback::Verified);
    assert_eq!(read_task(&task).unwrap(), original);
    assert!(matches!(
        journal.undo_source(&id, OWNER),
        Err(Error::Missing)
    ));
}

#[test]
#[ignore = "requires a disposable native Task Scheduler fixture"]
fn native_fixture_workflow_journals_apply_and_verified_undo() {
    let owner = windows::requester().unwrap();
    let target = std::env::var("UNFALTER_TEST_RECOVERY_TARGET")
        .expect("set the disposable lab fixture path explicitly");
    let original = windows::inspect(&owner, &target).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut journal = Journal::open_fixture(dir.path()).unwrap();
    let plan = save_plan(&journal, &original);
    let id = plan.id.clone();
    let inspect = |target: &str| windows::inspect(&owner, target);

    let applied = apply_to(
        &mut journal,
        &owner,
        plan,
        inspect,
        |approved| {
            assert_eq!(approved.before, original);
            Ok(())
        },
        windows::change,
    )
    .unwrap();
    assert_eq!(receipt(applied).readback, Readback::Verified);
    let disabled = journal.undo_source(&id, &owner).unwrap();
    assert_eq!(windows::inspect(&owner, &target).unwrap(), disabled);

    let undo = Intent::new(journal.new_id().unwrap(), disabled, Some(id), now()).unwrap();
    let restored = apply_to(
        &mut journal,
        &owner,
        undo,
        inspect,
        |approved| {
            assert!(approved.intended_enabled());
            Ok(())
        },
        windows::change,
    )
    .unwrap();
    assert_eq!(receipt(restored).readback, Readback::Verified);
    assert_eq!(windows::inspect(&owner, &target).unwrap(), original);
    assert!(journal.unresolved(&owner, None).unwrap().is_empty());
}

#[test]
fn decline_or_live_drift_after_approval_leaves_no_prepared_operation() {
    let dir = tempfile::tempdir().unwrap();
    let task = dir.path().join("task.json");
    let mut journal = Journal::open_fixture(dir.path()).unwrap();
    let original = initial_state();
    write_task(&task, &original).unwrap();
    let plan = save_plan(&journal, &original);
    let id = plan.id.clone();

    let denied = apply_to(
        &mut journal,
        OWNER,
        plan.clone(),
        |_| read_task(&task),
        |_| Err(Error::Declined),
        |_| panic!("declined plan reached the changer"),
    );
    assert!(matches!(denied, Err(Error::Declined)));
    assert_eq!(journal.plan(&id).unwrap(), plan);

    let mut changed = original;
    changed.identity.definition.push_str(" changed");
    let drifted = apply_to(
        &mut journal,
        OWNER,
        plan.clone(),
        |_| read_task(&task),
        |_| write_task(&task, &changed),
        |_| panic!("changed target reached the changer"),
    );
    assert!(matches!(drifted, Err(Error::Changed)));
    assert_eq!(journal.plan(&id).unwrap(), plan);
    assert!(journal.unresolved(OWNER, None).unwrap().is_empty());
}

#[test]
fn abrupt_exit_at_both_boundaries_is_reconciled_without_replaying() {
    for (boundary, exit, expected) in [
        ("before_change", 81, Readback::Unchanged),
        ("after_change", 82, Readback::Verified),
        ("after_change_with_drift", 82, Readback::ManualRecovery),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let task = dir.path().join("task.json");
        let original = initial_state();
        write_task(&task, &original).unwrap();
        let journal = Journal::open_fixture(dir.path()).unwrap();
        let plan = save_plan(&journal, &original);
        assert!(matches!(
            Journal::open_fixture(dir.path()),
            Err(Error::Busy)
        ));
        drop(journal);

        let child = Process::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "recovery::workflow::tests::interrupt_worker",
                "--ignored",
            ])
            .env(CHILD_ROOT, dir.path())
            .env(CHILD_BOUNDARY, boundary)
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(exit),
            "{}",
            String::from_utf8_lossy(&child.stdout)
        );
        if boundary == "after_change_with_drift" {
            let mut replaced = read_task(&task).unwrap();
            replaced.identity.definition = "replacement".into();
            write_task(&task, &replaced).unwrap();
        }

        let mut journal = Journal::open_fixture(dir.path()).unwrap();
        assert!(matches!(journal.plan(&plan.id), Err(Error::Missing)));
        assert!(matches!(
            journal.check_available(&plan),
            Err(Error::Pending)
        ));
        let pending = journal.unresolved(OWNER, Some(&plan.id)).unwrap();
        assert_eq!(pending, std::slice::from_ref(&plan));
        let before_readback = fs::read(&task).unwrap();

        let output = recover(&mut journal, OWNER, Some(&plan.id), |_| read_task(&task)).unwrap();
        let result = receipt(output);
        assert_eq!(result.readback, expected);
        assert_eq!(result.execution, "reconciled");
        assert_eq!(fs::read(&task).unwrap(), before_readback);
        match expected {
            Readback::Unchanged => {
                assert_eq!(read_task(&task).unwrap(), original);
                assert!(matches!(
                    journal.undo_source(&plan.id, OWNER),
                    Err(Error::Missing)
                ));
                assert!(journal.unresolved(OWNER, None).unwrap().is_empty());
            }
            Readback::Verified => {
                let after = journal.undo_source(&plan.id, OWNER).unwrap();
                assert!(!after.enabled);
                assert_eq!(after.identity, original.identity);
                assert!(journal.unresolved(OWNER, None).unwrap().is_empty());
            }
            Readback::ManualRecovery => {
                assert!(matches!(
                    journal.check_available(&plan),
                    Err(Error::Pending)
                ));
                assert!(matches!(
                    journal.undo_source(&plan.id, OWNER),
                    Err(Error::Missing)
                ));
            }
        }
    }
}

#[test]
#[ignore = "fixture subprocess for the abrupt-exit workflow test"]
fn interrupt_worker() {
    let root = PathBuf::from(std::env::var_os(CHILD_ROOT).expect("fixture path"));
    let boundary = std::env::var(CHILD_BOUNDARY).expect("fixture boundary");
    let task = root.join("task.json");
    let mut journal = Journal::open_fixture(&root).unwrap();
    let plan = journal.plan(&"a".repeat(32)).unwrap();
    let _ = apply_to(
        &mut journal,
        OWNER,
        plan,
        |_| read_task(&task),
        |_| Ok(()),
        |approved| {
            if boundary == "before_change" {
                process::exit(81);
            }
            change_task(&task, approved)?;
            process::exit(82);
        },
    );
    panic!("worker did not reach its interruption boundary");
}

fn initial_state() -> TaskState {
    TaskState {
        identity: TaskIdentity {
            path: TARGET.into(),
            owner: OWNER.into(),
            definition: "one current-user logon trigger".into(),
            access: "owner and system".into(),
        },
        enabled: true,
    }
}

fn save_plan(journal: &Journal, before: &TaskState) -> Intent {
    let plan = Intent::new("a".repeat(32), before.clone(), None, now()).unwrap();
    journal.save_plan(&plan).unwrap();
    plan
}

fn change_task(path: &Path, approved: &Intent) -> Result<(), Error> {
    let mut live = read_task(path)?;
    if live != approved.before {
        return Err(Error::Changed);
    }
    live.enabled = approved.intended_enabled();
    write_task(path, &live)
}

fn read_task(path: &Path) -> Result<TaskState, Error> {
    Ok(serde_json::from_reader(File::open(path)?)?)
}

fn write_task(path: &Path, task: &TaskState) -> Result<(), Error> {
    let file = File::create(path)?;
    serde_json::to_writer(&file, task)?;
    file.sync_all()?;
    Ok(())
}

fn receipt(output: Output) -> Receipt {
    let Output::Receipts { mut receipts } = output else {
        panic!("operation did not return a receipt");
    };
    assert_eq!(receipts.len(), 1);
    receipts.pop().unwrap()
}
