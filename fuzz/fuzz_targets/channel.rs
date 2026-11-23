#![no_main]

use astrofarer_core::channel::channel;
use libfuzzer_sys::fuzz_target;
use std::{
    collections::VecDeque,
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};

fuzz_target!(|actions: &[u8]| {
    let (sender, receiver) = channel();
    let mut expected = VecDeque::new();
    for &value in actions {
        if value % 2 == 0 {
            sender.send(value);
            expected.push_back(value);
        } else {
            assert_eq!(receiver.try_recv(), expected.pop_front());
        }
    }
    drop(sender);
    let mut context = Context::from_waker(Waker::noop());
    while let Some(value) = expected.pop_front() {
        assert_eq!(
            pin!(receiver.recv()).poll(&mut context),
            Poll::Ready(Some(value))
        );
    }
    assert_eq!(pin!(receiver.recv()).poll(&mut context), Poll::Ready(None));
});
