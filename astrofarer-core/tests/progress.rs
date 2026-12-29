#![cfg(not(shuttle))]

use astrofarer_core::controller::Controller;
use astrofarer_core::progress::ProgressSnapshot;
use proptest::prelude::*;
use std::path::PathBuf;

#[test]
fn a_new_controller_reports_nothing() {
    let controller = Controller::default();
    assert_eq!(controller.snapshot(), ProgressSnapshot::default());
    assert_eq!(controller.snapshot().total_bytes, None);
    assert_eq!(controller.snapshot().total_files, None);
    assert_eq!(controller.snapshot().current_path, None);
    assert_eq!(controller.progress(), 0.0);
}

#[test]
fn snapshot_is_shared_with_clones_and_leaves_the_fraction_alone() {
    let controller = Controller::default();
    let observer = controller.clone();
    controller.set_progress(0.25);
    controller.set_snapshot(ProgressSnapshot {
        bytes_done: 10,
        total_bytes: Some(40),
        files_done: 1,
        total_files: Some(3),
        current_path: Some(PathBuf::from("/a/b")),
        verifying: None,
    });
    let seen = observer.snapshot();
    assert_eq!(seen.bytes_done, 10);
    assert_eq!(seen.total_bytes, Some(40));
    assert_eq!(seen.files_done, 1);
    assert_eq!(seen.total_files, Some(3));
    assert_eq!(seen.current_path, Some(PathBuf::from("/a/b")));
    assert_eq!(observer.progress(), 0.25);
}

#[test]
fn update_changes_one_field_at_a_time() {
    let controller = Controller::default();
    controller.update_snapshot(|s| s.total_bytes = Some(5));
    controller.update_snapshot(|s| s.bytes_done = 2);
    let seen = controller.snapshot();
    assert_eq!((seen.bytes_done, seen.total_bytes), (2, Some(5)));
}

#[test]
fn files_only_report_leaves_bytes_absent() {
    let controller = Controller::default();
    controller.set_snapshot(ProgressSnapshot {
        bytes_done: 99,
        total_bytes: Some(99),
        ..Default::default()
    });
    controller.set_files(2, 5, Some(PathBuf::from("x")));
    let seen = controller.snapshot();
    assert_eq!(seen.total_bytes, None);
    assert_eq!(seen.bytes_done, 0);
    assert_eq!((seen.files_done, seen.total_files), (2, Some(5)));
    assert_eq!(seen.bytes_fraction(), None);
}

#[test]
fn bytes_fraction_needs_a_known_non_zero_total() {
    let at = |bytes_done, total_bytes| ProgressSnapshot {
        bytes_done,
        total_bytes,
        ..Default::default()
    };
    assert_eq!(at(0, None).bytes_fraction(), None);
    assert_eq!(at(7, None).bytes_fraction(), None);
    assert_eq!(at(0, Some(0)).bytes_fraction(), None);
    assert_eq!(at(0, Some(8)).bytes_fraction(), Some(0.0));
    assert_eq!(at(2, Some(8)).bytes_fraction(), Some(0.25));
    assert_eq!(at(8, Some(8)).bytes_fraction(), Some(1.0));
    assert_eq!(at(9, Some(8)).bytes_fraction(), Some(1.0));
}

proptest! {
    #![proptest_config(ProptestConfig {
        // Miri's isolated filesystem cannot load replay files.
        failure_persistence: if cfg!(miri) { None } else { ProptestConfig::default().failure_persistence },
        ..ProptestConfig::default()
    })]

    #[test]
    fn bytes_fraction_stays_within_zero_and_one_and_grows_with_bytes(
        a in any::<u64>(),
        b in any::<u64>(),
        total in 1u64..,
    ) {
        let (low, high) = (a.min(b), a.max(b));
        let at = |bytes_done| ProgressSnapshot {
            bytes_done,
            total_bytes: Some(total),
            ..Default::default()
        };
        let (low, high) = (at(low).bytes_fraction().unwrap(), at(high).bytes_fraction().unwrap());
        prop_assert!((0.0..=1.0).contains(&low));
        prop_assert!((0.0..=1.0).contains(&high));
        prop_assert!(low <= high);
    }
}
