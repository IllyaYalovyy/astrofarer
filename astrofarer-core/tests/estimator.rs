#![cfg(not(shuttle))]

use astrofarer_core::estimator::{Estimator, ManualClock};
use proptest::prelude::*;
use std::time::Duration;

const WINDOW: Duration = Duration::from_secs(10);
const MIN_SPAN: Duration = Duration::from_secs(1);

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn estimator(clock: &ManualClock) -> Estimator<&ManualClock> {
    Estimator::with_window(clock, WINDOW, MIN_SPAN)
}

/// Advance one second at a time, adding `rate` bytes each second, recording every second.
fn run(
    clock: &ManualClock,
    est: &mut Estimator<&ManualClock>,
    done: &mut u64,
    rate: u64,
    seconds: u64,
) {
    for _ in 0..seconds {
        clock.advance(secs(1));
        *done += rate;
        est.record(*done);
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * b.abs().max(1.0)
}

#[test]
fn nothing_is_estimated_without_samples() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    est.set_total(Some(100));
    assert_eq!(est.speed(), None);
    assert_eq!(est.remaining(), None);
    est.record(0);
    assert_eq!(est.speed(), None);
    assert_eq!(est.remaining(), None);
}

#[test]
fn nothing_is_estimated_before_the_minimum_span() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    est.set_total(Some(1000));
    est.record(0);
    clock.advance(Duration::from_millis(900));
    est.record(900);
    assert_eq!(est.speed(), None);
    assert_eq!(est.remaining(), None);
    clock.advance(Duration::from_millis(100));
    est.record(1000 - 1);
    assert!(est.speed().is_some());
    assert!(est.remaining().is_some());
}

#[test]
fn constant_rate_gives_exact_speed_and_remaining_time() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    est.set_total(Some(10_000));
    let mut done = 0;
    est.record(done);
    run(&clock, &mut est, &mut done, 100, 5);
    assert!(close(est.speed().unwrap(), 100.0));
    assert_eq!(est.remaining(), Some(secs(95)));
    run(&clock, &mut est, &mut done, 100, 30);
    assert!(close(est.speed().unwrap(), 100.0));
    assert_eq!(est.remaining(), Some(secs(65)));
}

#[test]
fn speed_follows_the_recent_window_not_the_whole_run() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    let mut done = 0;
    est.record(done);
    run(&clock, &mut est, &mut done, 1000, 60);
    assert!(close(est.speed().unwrap(), 1000.0));
    // A full window after the rate dropped, only the new rate counts.
    run(&clock, &mut est, &mut done, 10, 10);
    assert!(close(est.speed().unwrap(), 10.0));
    // The whole-run average would be over 800 here.
    assert!(est.speed().unwrap() < 100.0);
    // And back up again.
    run(&clock, &mut est, &mut done, 500, 10);
    assert!(close(est.speed().unwrap(), 500.0));
}

#[test]
fn speed_blends_old_and_new_rate_while_the_window_slides() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    let mut done = 0;
    est.record(done);
    run(&clock, &mut est, &mut done, 1000, 20);
    run(&clock, &mut est, &mut done, 0, 5);
    // Five of the last ten seconds moved 1000 bytes each.
    assert!(close(est.speed().unwrap(), 500.0));
}

#[test]
fn stall_brings_speed_to_zero_and_hides_the_remaining_time() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    est.set_total(Some(100_000));
    let mut done = 0;
    est.record(done);
    run(&clock, &mut est, &mut done, 100, 20);
    assert!(est.remaining().is_some());
    // The same count keeps being reported
    run(&clock, &mut est, &mut done, 0, 15);
    assert_eq!(est.speed(), Some(0.0));
    assert_eq!(est.remaining(), None);
}

#[test]
fn stall_is_seen_even_when_no_samples_arrive() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    est.set_total(Some(100_000));
    let mut done = 0;
    est.record(done);
    run(&clock, &mut est, &mut done, 100, 20);
    clock.advance(secs(30));
    assert_eq!(est.speed(), Some(0.0));
    assert_eq!(est.remaining(), None);
}

#[test]
fn pause_hides_remaining_time_and_resume_restores_it() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    est.set_total(Some(10_000));
    let mut done = 0;
    est.record(done);
    run(&clock, &mut est, &mut done, 100, 10);
    est.pause();
    assert!(est.is_paused());
    assert_eq!(est.remaining(), None);
    clock.advance(secs(3600));
    assert_eq!(est.remaining(), None);
    assert!(close(est.speed().unwrap(), 100.0));
    est.resume();
    assert!(!est.is_paused());
    assert!(close(est.speed().unwrap(), 100.0));
    assert_eq!(est.remaining(), Some(secs(90)));
}

#[test]
fn a_pause_does_not_corrupt_the_speed_after_resume() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    let mut done = 0;
    est.record(done);
    run(&clock, &mut est, &mut done, 100, 5);
    est.pause();
    clock.advance(secs(600));
    est.resume();
    run(&clock, &mut est, &mut done, 100, 1);
    assert!(close(est.speed().unwrap(), 100.0));
    run(&clock, &mut est, &mut done, 100, 20);
    assert!(close(est.speed().unwrap(), 100.0));
}

#[test]
fn repeated_pause_and_resume_calls_are_harmless() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    let mut done = 0;
    est.record(done);
    est.resume();
    run(&clock, &mut est, &mut done, 100, 5);
    est.pause();
    clock.advance(secs(10));
    est.pause();
    clock.advance(secs(10));
    est.resume();
    est.resume();
    run(&clock, &mut est, &mut done, 100, 5);
    assert!(close(est.speed().unwrap(), 100.0));
}

#[test]
fn zero_byte_total_is_done_at_once() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    est.set_total(Some(0));
    est.record(0);
    assert_eq!(est.remaining(), Some(Duration::ZERO));
    est.pause();
    assert_eq!(est.remaining(), None);
    est.resume();
    clock.advance(secs(5));
    est.record(0);
    assert_eq!(est.speed(), Some(0.0));
    assert_eq!(est.remaining(), Some(Duration::ZERO));
}

#[test]
fn unknown_total_gives_speed_but_no_remaining_time() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    let mut done = 0;
    est.record(done);
    run(&clock, &mut est, &mut done, 100, 5);
    assert!(close(est.speed().unwrap(), 100.0));
    assert_eq!(est.remaining(), None);
    est.set_total(Some(1000));
    assert_eq!(est.remaining(), Some(secs(5)));
    est.set_total(None);
    assert_eq!(est.remaining(), None);
}

#[test]
fn finished_work_has_no_time_left() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    est.set_total(Some(500));
    let mut done = 0;
    est.record(done);
    run(&clock, &mut est, &mut done, 100, 5);
    assert_eq!(est.remaining(), Some(Duration::ZERO));
}

#[test]
fn a_count_that_goes_back_starts_the_estimate_over() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    let mut done = 0;
    est.record(done);
    run(&clock, &mut est, &mut done, 1000, 5);
    done = 0;
    est.record(done);
    assert_eq!(est.speed(), None);
    run(&clock, &mut est, &mut done, 10, 5);
    assert!(close(est.speed().unwrap(), 10.0));
}

#[test]
fn samples_at_one_instant_do_not_divide_by_zero() {
    let clock = ManualClock::default();
    let mut est = estimator(&clock);
    est.set_total(Some(100));
    est.record(0);
    est.record(10);
    est.record(20);
    assert_eq!(est.speed(), None);
    assert_eq!(est.bytes_done(), Some(20));
    assert_eq!(est.remaining(), None);
}

proptest! {
    #![proptest_config(ProptestConfig {
        // Miri's isolated filesystem cannot load replay files.
        cases: if cfg!(miri) { 16 } else { ProptestConfig::default().cases },
        failure_persistence: if cfg!(miri) { None } else { ProptestConfig::default().failure_persistence },
        ..ProptestConfig::default()
    })]

    #[test]
    fn constant_rate_is_estimated_exactly(
        rate in 1u64..1_000_000,
        seconds in 2u64..120,
        extra in 1u64..10_000_000,
    ) {
        let clock = ManualClock::default();
        let mut est = estimator(&clock);
        let total = rate * seconds + extra;
        est.set_total(Some(total));
        let mut done = 0;
        est.record(done);
        run(&clock, &mut est, &mut done, rate, seconds);
        prop_assert!(close(est.speed().unwrap(), rate as f64));
        let expected = (total - done) as f64 / rate as f64;
        let remaining = est.remaining().unwrap().as_secs_f64();
        prop_assert!((remaining - expected).abs() <= 1e-6 * expected.max(1.0));
    }

    #[test]
    fn after_a_rate_change_and_a_full_window_only_the_new_rate_counts(
        before in 0u64..1_000_000,
        after in 0u64..1_000_000,
        lead in 1u64..60,
    ) {
        let clock = ManualClock::default();
        let mut est = estimator(&clock);
        let mut done = 0;
        est.record(done);
        run(&clock, &mut est, &mut done, before, lead);
        run(&clock, &mut est, &mut done, after, WINDOW.as_secs());
        prop_assert!(close(est.speed().unwrap(), after as f64));
    }

    #[test]
    fn a_pause_of_any_length_leaves_the_speed_unchanged(
        rate in 1u64..1_000_000,
        before in 2u64..30,
        after in 1u64..30,
        pause in 0u64..1_000_000,
    ) {
        let clock = ManualClock::default();
        let mut est = estimator(&clock);
        est.set_total(Some(u64::MAX / 2));
        let mut done = 0;
        est.record(done);
        run(&clock, &mut est, &mut done, rate, before);
        est.pause();
        prop_assert_eq!(est.remaining(), None);
        clock.advance(secs(pause));
        prop_assert_eq!(est.remaining(), None);
        est.resume();
        run(&clock, &mut est, &mut done, rate, after);
        prop_assert!(close(est.speed().unwrap(), rate as f64));
        prop_assert!(est.remaining().is_some());
    }

    #[test]
    fn a_stall_longer_than_the_window_ends_in_zero_speed(
        rate in 1u64..1_000_000,
        lead in 2u64..30,
        stall in 11u64..100,
    ) {
        let clock = ManualClock::default();
        let mut est = estimator(&clock);
        est.set_total(Some(u64::MAX / 2));
        let mut done = 0;
        est.record(done);
        run(&clock, &mut est, &mut done, rate, lead);
        run(&clock, &mut est, &mut done, 0, stall);
        prop_assert_eq!(est.speed(), Some(0.0));
        prop_assert_eq!(est.remaining(), None);
    }

    /// Whatever the pattern of samples, pauses and totals, estimates are finite and sane.
    #[test]
    fn estimates_are_always_finite_and_never_negative(
        steps in prop::collection::vec((0u64..5_000, 0u64..1_000_000, 0u8..4), 1..60),
        total in prop::option::of(0u64..100_000_000),
    ) {
        let clock = ManualClock::default();
        let mut est = estimator(&clock);
        est.set_total(total);
        let mut done = 0u64;
        for (millis, bytes, action) in steps {
            clock.advance(Duration::from_millis(millis));
            done += bytes;
            match action {
                0 => est.record(done),
                1 => est.pause(),
                2 => est.resume(),
                _ => {}
            }
            if let Some(speed) = est.speed() {
                prop_assert!(speed.is_finite() && speed >= 0.0);
            }
            if est.is_paused() || total.is_none() {
                prop_assert_eq!(est.remaining(), None);
            }
            if let (Some(total), Some(done)) = (total, est.bytes_done())
                && done >= total && !est.is_paused() {
                prop_assert_eq!(est.remaining(), Some(Duration::ZERO));
            }
        }
    }
}
