//! The optional queue that lets long operations run one after another, in the order they were
//! asked for.
//!
//! Every long operation takes a [`Turn`], also while the queue is off, so that turning it on
//! waits for what already runs.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cosmic::iced::futures::future::{self, Either};
use tokio::sync::oneshot;

use super::{Controller, ControllerState};

struct Waiter {
    id: u64,
    controller: Controller,
    start: oneshot::Sender<()>,
}

#[derive(Default)]
struct State {
    enabled: bool,
    running: usize,
    waiting: VecDeque<Waiter>,
}

impl State {
    fn start_due(&mut self) {
        while (!self.enabled || self.running == 0)
            && let Some(waiter) = self.waiting.pop_front()
        {
            self.running += 1;
            let _ = waiter.start.send(());
        }
    }
}

/// The operations of this window that run or wait for their turn.
#[derive(Clone, Default)]
pub struct OperationQueue(Arc<Mutex<State>>);

impl OperationQueue {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Turns the queue on or off. Turning it off starts everything that waits; turning it on
    /// leaves alone what already runs.
    pub fn set_enabled(&self, enabled: bool) {
        let mut state = self.state();
        state.enabled = enabled;
        state.start_due();
    }

    /// Puts the operation `id` at the end of the queue.
    pub fn join(&self, id: u64, controller: &Controller) -> Turn {
        let (start, started) = oneshot::channel();
        let mut state = self.state();
        state.waiting.push_back(Waiter {
            id,
            controller: controller.clone(),
            start,
        });
        state.start_due();
        Turn {
            id,
            queue: self.clone(),
            controller: controller.clone(),
            started,
        }
    }

    /// Whether the operation `id` has not had its turn yet.
    pub fn is_waiting(&self, id: u64) -> bool {
        self.state().waiting.iter().any(|waiter| waiter.id == id)
    }
}

/// The place of one operation in the queue. Dropping it lets the next operation start, so it
/// has to live until the work has ended.
pub struct Turn {
    id: u64,
    queue: OperationQueue,
    controller: Controller,
    started: oneshot::Receiver<()>,
}

impl Turn {
    /// Returns once the operation may start, or with an error once it was cancelled.
    pub async fn wait(&mut self) -> Result<(), ControllerState> {
        let stopped = std::pin::pin!(self.controller.until_stopped());
        match future::select(stopped, &mut self.started).await {
            Either::Left(_) => Err(self.controller.state()),
            Either::Right(_) => Ok(()),
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut state = self.queue.state();
        if let Some(index) = state.waiting.iter().position(|waiter| waiter.id == self.id) {
            state.waiting.remove(index);
            return;
        }
        state.running -= 1;
        // A pause asked for in the last moments of an operation never took hold. The user
        // still expects the disk to go quiet, so the pause passes to the next one.
        if state.running == 0
            && self.controller.is_paused()
            && let Some(next) = state.waiting.front()
        {
            next.controller.pause();
        }
        state.start_due();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled() -> OperationQueue {
        let queue = OperationQueue::default();
        queue.set_enabled(true);
        queue
    }

    fn waiting(queue: &OperationQueue, ids: std::ops::Range<u64>) -> Vec<u64> {
        ids.filter(|id| queue.is_waiting(*id)).collect()
    }

    #[test]
    fn operations_start_together_unless_the_queue_is_on() {
        let queue = OperationQueue::default();
        let controller = Controller::default();
        let _turns: Vec<_> = (0..3).map(|id| queue.join(id, &controller)).collect();
        assert!(waiting(&queue, 0..3).is_empty());
    }

    #[test]
    fn the_queue_runs_one_operation_at_a_time_in_order() {
        let queue = enabled();
        let controllers: Vec<_> = (0..4).map(|_| Controller::default()).collect();
        let mut turns: Vec<_> = (0..4)
            .map(|id| Some(queue.join(id, &controllers[id as usize])))
            .collect();
        assert_eq!(waiting(&queue, 0..4), [1, 2, 3]);

        // Leaving the queue without a turn starts nothing
        turns[2] = None;
        assert_eq!(waiting(&queue, 0..4), [1, 3]);
        turns[0] = None;
        assert_eq!(waiting(&queue, 0..4), [3]);
        turns[1] = None;
        assert!(waiting(&queue, 0..4).is_empty());
    }

    #[test]
    fn switching_the_queue_keeps_what_runs_and_frees_what_waits() {
        let queue = OperationQueue::default();
        let controller = Controller::default();
        let first = queue.join(0, &controller);
        let second = queue.join(1, &controller);
        queue.set_enabled(true);
        let _third = queue.join(2, &controller);
        let _fourth = queue.join(3, &controller);
        drop(first);
        assert_eq!(waiting(&queue, 0..4), [2, 3], "the second still runs");
        drop(second);
        assert_eq!(waiting(&queue, 0..4), [3]);
        queue.set_enabled(false);
        assert!(waiting(&queue, 0..4).is_empty());
    }

    #[test]
    fn a_pause_that_came_too_late_holds_the_next_operation() {
        let queue = enabled();
        let [first, second, third] = [(); 3].map(|()| Controller::default());
        let first_turn = queue.join(0, &first);
        let second_turn = queue.join(1, &second);
        let _third_turn = queue.join(2, &third);
        first.pause();
        assert_eq!(waiting(&queue, 0..3), [1, 2], "a pause keeps the turn");
        drop(first_turn);
        assert!(second.is_paused());

        second.cancel();
        drop(second_turn);
        assert!(!queue.is_waiting(2));
        assert!(!third.is_paused(), "cancelling lets the next one go on");
    }

    #[tokio::test]
    async fn waiting_ends_with_a_turn_or_a_cancellation() {
        let queue = enabled();
        let [first, second, third] = [(); 3].map(|()| Controller::default());
        let mut first_turn = queue.join(0, &first);
        let mut second_turn = queue.join(1, &second);
        let mut third_turn = queue.join(2, &third);
        assert_eq!(first_turn.wait().await, Ok(()));
        second.cancel();
        assert_eq!(second_turn.wait().await, Err(ControllerState::Cancelled));
        drop(second_turn);
        assert!(queue.is_waiting(2));
        drop(first_turn);
        assert_eq!(third_turn.wait().await, Ok(()));
    }
}
