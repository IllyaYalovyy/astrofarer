#![cfg(not(shuttle))]

use astrofarer_core::channel::channel;
use std::{
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
    thread,
};

#[tokio::test]
async fn concurrent_producer_is_drained_before_close() {
    let (tx, rx) = channel();
    let producer = thread::spawn(move || {
        for value in 0..64 {
            tx.send(value);
        }
    });
    let mut received = Vec::new();
    while let Some(value) = rx.recv().await {
        received.push(value);
    }
    producer.join().unwrap();
    assert_eq!(received, (0..64).collect::<Vec<_>>());
}

#[test]
fn closing_empty_channel_releases_receiver() {
    let (tx, rx) = channel::<u8>();
    let mut receiver = pin!(rx.recv());
    let mut context = Context::from_waker(Waker::noop());
    assert!(receiver.as_mut().poll(&mut context).is_pending());
    drop(tx);
    assert_eq!(receiver.as_mut().poll(&mut context), Poll::Ready(None));
}
