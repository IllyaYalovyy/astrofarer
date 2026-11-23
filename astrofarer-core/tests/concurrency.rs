#![cfg(shuttle)]

use astrofarer_core::{
    channel::channel,
    controller::{Controller, ControllerState},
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
            let first = future::spawn(async move { first.check().await });
            let second = future::spawn(async move { second.until_unpaused().await });
            let cancel = thread::spawn(move || controller.cancel());
            future::block_on(async {
                assert_eq!(first.await.unwrap(), Err(ControllerState::Cancelled));
                second.await.unwrap();
            });
            cancel.join().unwrap();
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
