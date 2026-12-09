#![cfg(not(shuttle))]

use astrofarer_core::controller::{Controller, ControllerState, ControllerStatus};
use proptest::prelude::*;
use std::{
    future::Future,
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Waker},
    thread,
};

proptest! {
    #![proptest_config(ProptestConfig {
        cases: if cfg!(miri) { 16 } else { ProptestConfig::default().cases },
        failure_persistence: if cfg!(miri) { None } else {
            Some(Box::new(proptest::test_runner::FileFailurePersistence::Direct("tests/controller.proptest-regressions")))
        },
        ..ProptestConfig::default()
    })]

    #[test]
    fn terminal_states_survive_pause_and_resume(
        failed in any::<bool>(),
        actions in prop::collection::vec(any::<bool>(), 1..32),
    ) {
        let controller = Controller::default();
        let terminal = if failed { ControllerState::Failed } else { ControllerState::Cancelled };
        controller.set_state(terminal);
        for pause in actions {
            if pause { controller.pause(); } else { controller.unpause(); }
            prop_assert_eq!(controller.state(), terminal);
        }
    }
}

#[tokio::test]
async fn cancellation_from_another_thread_releases_paused_check() {
    let controller = Arc::new(Controller::default());
    controller.pause();
    let canceller = controller.clone();
    let cancel = thread::spawn(move || canceller.cancel());
    assert_eq!(controller.check().await, Err(ControllerState::Cancelled));
    controller.until_unpaused().await;
    cancel.join().unwrap();
}

#[test]
fn cancelled_pause_finishes_waiting() {
    let controller = Controller::default();
    controller.pause();
    let mut waiter = pin!(controller.until_unpaused());
    let mut context = Context::from_waker(Waker::noop());
    assert!(waiter.as_mut().poll(&mut context).is_pending());
    controller.cancel();
    assert!(waiter.as_mut().poll(&mut context).is_ready());
    assert_eq!(
        pin!(controller.check()).poll(&mut context),
        Poll::Ready(Err(ControllerState::Cancelled))
    );
}

#[test]
fn pause_and_resume_running_operation() {
    let controller = Controller::default();
    let mut paused = pin!(controller.until_paused());
    let mut context = Context::from_waker(Waker::noop());
    assert!(paused.as_mut().poll(&mut context).is_pending());
    controller.pause();
    assert!(paused.as_mut().poll(&mut context).is_ready());
    assert!(pin!(controller.check()).poll(&mut context).is_pending());
    controller.unpause();
    assert_eq!(
        pin!(controller.check()).poll(&mut context),
        Poll::Ready(Ok(()))
    );
}

#[test]
fn a_pause_or_resume_is_pending_until_the_worker_acts_on_it() {
    let controller = Controller::default();
    let mut context = Context::from_waker(Waker::noop());
    assert_eq!(controller.status(), ControllerStatus::Running);

    controller.pause();
    assert_eq!(controller.status(), ControllerStatus::Pausing);
    {
        let mut worker = pin!(controller.check());
        assert!(worker.as_mut().poll(&mut context).is_pending());
        assert_eq!(controller.status(), ControllerStatus::Paused);

        controller.unpause();
        assert_eq!(controller.status(), ControllerStatus::Resuming);
        // Paused again before the worker woke: it never left
        controller.pause();
        assert!(worker.as_mut().poll(&mut context).is_pending());
        assert_eq!(controller.status(), ControllerStatus::Paused);

        controller.unpause();
        assert_eq!(worker.as_mut().poll(&mut context), Poll::Ready(Ok(())));
        assert_eq!(controller.status(), ControllerStatus::Running);
    }

    // A wait that is given up is not counted
    controller.pause();
    {
        let mut worker = pin!(controller.check());
        assert!(worker.as_mut().poll(&mut context).is_pending());
    }
    assert_eq!(controller.status(), ControllerStatus::Pausing);

    let mut worker = pin!(controller.check());
    assert!(worker.as_mut().poll(&mut context).is_pending());
    controller.cancel();
    assert_eq!(controller.status(), ControllerStatus::Cancelled);
    assert!(worker.as_mut().poll(&mut context).is_ready());
}

#[test]
fn primary_drop_cancels_but_clone_drop_does_not() {
    let controller = Controller::default();
    drop(controller.clone());
    assert_eq!(controller.state(), ControllerState::Running);
    let observer = controller.clone();
    drop(controller);
    assert_eq!(observer.state(), ControllerState::Cancelled);
}

#[test]
fn primary_drop_preserves_failure() {
    let controller = Controller::default();
    controller.set_state(ControllerState::Failed);
    let observer = controller.clone();
    drop(controller);
    assert_eq!(observer.state(), ControllerState::Failed);
}
