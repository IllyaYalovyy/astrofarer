#![cfg(shuttle)]

use astrofarer_core::{
    channel::channel,
    controller::{Controller, ControllerState, ControllerStatus},
    progress::ProgressSnapshot,
};
use shuttle::{check_random, check_random_with_seed, future, sync::Arc, thread};

#[test]
fn receiver_drains_messages_before_close() {
    check_random_with_seed(
        || {
            let (tx, rx) = channel();
            let producer = thread::spawn(move || {
                tx.send(1);
                tx.send(2);
            });
            future::block_on(async {
                assert_eq!(rx.recv().await, Some(1));
                assert_eq!(rx.recv().await, Some(2));
                assert_eq!(rx.recv().await, None);
            });
            producer.join().unwrap();
        },
        1672801005566092290,
        1000,
    );
}

#[test]
fn cancellation_wakes_paused_check() {
    check_random_with_seed(
        || {
            let controller = Arc::new(Controller::default());
            controller.pause();
            let waiter = controller.clone();
            let task = future::spawn(async move { waiter.check().await });
            let cancel = thread::spawn(move || controller.cancel());
            future::block_on(async {
                assert_eq!(task.await.unwrap(), Err(ControllerState::Cancelled));
            });
            cancel.join().unwrap();
        },
        840608739655979587,
        1000,
    );
}

#[test]
fn pause_and_resume_cannot_race_past_cancellation() {
    check_random(
        || {
            let controller = Arc::new(Controller::default());
            let toggler = controller.clone();
            let toggle = thread::spawn(move || {
                toggler.pause();
                toggler.unpause();
            });
            controller.cancel();
            toggle.join().unwrap();
            assert_eq!(controller.state(), ControllerState::Cancelled);
        },
        1000,
    );
}

#[test]
fn cancellation_releases_all_waiters() {
    check_random(
        || {
            let controller = Arc::new(Controller::default());
            controller.pause();
            let first = controller.clone();
            let second = controller.clone();
            let service = controller.clone();
            let first = future::spawn(async move { first.check().await });
            let second = future::spawn(async move { second.until_unpaused().await });
            let service = future::spawn(async move { service.until_stopped().await });
            let cancel = thread::spawn(move || controller.cancel());
            future::block_on(async {
                assert_eq!(first.await.unwrap(), Err(ControllerState::Cancelled));
                second.await.unwrap();
                service.await.unwrap();
            });
            cancel.join().unwrap();
        },
        1000,
    );
}

#[test]
fn file_service_waiter_observes_cancellation_with_or_without_pause() {
    check_random(
        || {
            for pause in [false, true] {
                let controller = Arc::new(Controller::default());
                let waiter = controller.clone();
                let task = future::spawn(async move {
                    waiter.until_stopped().await;
                    assert_eq!(waiter.state(), ControllerState::Cancelled);
                });
                if pause {
                    controller.pause();
                    thread::yield_now();
                    assert_eq!(controller.status(), ControllerStatus::Pausing);
                }
                controller.cancel();
                future::block_on(task).unwrap();
                assert_eq!(controller.state(), ControllerState::Cancelled);
            }
        },
        1000,
    );
}

#[test]
fn pause_notification_is_not_lost() {
    check_random(
        || {
            let controller = Arc::new(Controller::default());
            let waiter = controller.clone();
            let task = future::spawn(async move { waiter.until_paused().await });
            controller.pause();
            future::block_on(task).unwrap();
        },
        1000,
    );
}

#[test]
fn a_resumed_worker_stops_counting_as_waiting() {
    check_random(
        || {
            let controller = Arc::new(Controller::default());
            controller.pause();
            let worker = controller.clone();
            let task = future::spawn(async move { worker.check().await });
            let resumer = controller.clone();
            let resume = thread::spawn(move || resumer.unpause());
            future::block_on(async {
                assert_eq!(task.await.unwrap(), Ok(()));
            });
            resume.join().unwrap();
            assert_eq!(controller.status(), ControllerStatus::Running);
        },
        1000,
    );
}

#[test]
fn snapshot_reads_never_see_a_half_written_update() {
    check_random(
        || {
            let controller = Arc::new(Controller::default());
            let writer = controller.clone();
            let write = thread::spawn(move || {
                for step in 1..=3u64 {
                    writer.set_snapshot(ProgressSnapshot {
                        bytes_done: step * 10,
                        total_bytes: Some(30),
                        files_done: step,
                        total_files: Some(3),
                        current_path: None,
                        verifying: None,
                    });
                    writer.set_progress(step as f32 / 3.0);
                }
            });
            let mut last = 0;
            for _ in 0..3 {
                let seen = controller.snapshot();
                // Every field comes from one update, and updates are seen in order
                assert_eq!(seen.bytes_done, seen.files_done * 10);
                assert!(seen.bytes_done >= last);
                assert!(seen.total_bytes.is_none() || seen.total_files == Some(3));
                last = seen.bytes_done;
            }
            write.join().unwrap();
            assert_eq!(controller.snapshot().bytes_done, 30);
            assert_eq!(controller.progress(), 1.0);
        },
        1000,
    );
}

#[test]
fn snapshot_updates_from_several_threads_are_not_lost() {
    check_random(
        || {
            let controller = Arc::new(Controller::default());
            let threads: Vec<_> = (0..2)
                .map(|_| {
                    let controller = controller.clone();
                    thread::spawn(move || controller.update_snapshot(|s| s.files_done += 1))
                })
                .collect();
            for thread in threads {
                thread.join().unwrap();
            }
            assert_eq!(controller.snapshot().files_done, 2);
        },
        1000,
    );
}
