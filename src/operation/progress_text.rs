//! What the operations panel and the footer say about a running operation.
//!
//! Everything here works on plain values (a progress snapshot, rates and a controller state), so
//! it can be tested without a window. [`ProgressTracker`] turns the byte counts of an operation
//! into speed and time remaining that change about once per second, however often it is fed.

use astrofarer_core::controller::ControllerStatus;
use astrofarer_core::estimator::{Clock, Estimator, SystemClock};
use astrofarer_core::progress::ProgressSnapshot;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::{fl, format_size};

/// How long speed and time remaining stay on screen before they are refreshed.
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// Longest item name shown, in characters. Longer names lose their middle.
pub const MAX_ITEM_CHARS: usize = 48;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// Time left, for people: nothing below a minute is spelled out, minutes are rounded, and
/// long runs are given in hours and minutes. Past a day the estimate is only a rough bound.
pub fn format_remaining(left: Duration) -> String {
    let secs = left.as_secs();
    if secs < MINUTE {
        return fl!("time-left-under-minute");
    }
    if secs >= DAY {
        let days: u64 = secs / DAY;
        return fl!("time-left-days", days = days);
    }
    let minutes: u64 = (secs + MINUTE / 2) / MINUTE;
    let (hours, minutes_of_hour): (u64, u64) = (minutes / 60, minutes % 60);
    if hours == 0 {
        fl!("time-left-minutes", minutes = minutes)
    } else if minutes_of_hour == 0 {
        fl!("time-left-hours", hours = hours)
    } else {
        fl!(
            "time-left-hours-minutes",
            hours = hours,
            minutes = minutes_of_hour
        )
    }
}

/// Speed such as `12.3 MB/s`.
pub fn format_speed(bytes_per_second: f64) -> String {
    fl!(
        "progress-speed",
        speed = format_size(bytes_per_second.max(0.0).round() as u64)
    )
}

/// `name` cut to at most `max_chars` characters by replacing its middle with an ellipsis, which
/// keeps both the start and the extension of a file name visible.
pub fn ellipsize_middle(name: &str, max_chars: usize) -> String {
    let len = name.chars().count();
    if len <= max_chars {
        return name.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    // The end gets the smaller half, which is the extension
    let head = keep.div_ceil(2);
    let tail = keep - head;
    let mut out: String = name.chars().take(head).collect();
    out.push('…');
    out.extend(name.chars().skip(len - tail));
    out
}

/// Speed and time remaining of an operation, as last refreshed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rates {
    /// Bytes per second.
    pub speed: Option<f64>,
    pub remaining: Option<Duration>,
    /// Bytes left. Empty when the operation does not know its size or has none left.
    pub remaining_bytes: Option<u64>,
}

impl Rates {
    /// Speed and time remaining of several operations running together.
    ///
    /// The bytes left of all of them are moved at the sum of their speeds. Unknown until every
    /// operation that has bytes left has a speed; operations without a known size are left out.
    pub fn combine<'a>(parts: impl IntoIterator<Item = &'a Rates>) -> Rates {
        let mut speed = 0.0;
        let mut left = 0u64;
        let mut active = false;
        for part in parts {
            let Some(bytes) = part.remaining_bytes.filter(|bytes| *bytes > 0) else {
                continue;
            };
            let Some(part_speed) = part.speed else {
                return Rates::default();
            };
            active = true;
            speed += part_speed;
            left = left.saturating_add(bytes);
        }
        if !active {
            return Rates::default();
        }
        Rates {
            speed: Some(speed),
            remaining: (speed > 0.0)
                .then(|| Duration::try_from_secs_f64(left as f64 / speed).ok())
                .flatten(),
            remaining_bytes: Some(left),
        }
    }
}

/// Speed and time remaining as text, or the state of a pause in their place.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RateText {
    pub speed: Option<String>,
    pub remaining: Option<String>,
    pub paused: Option<String>,
}

impl RateText {
    pub fn is_empty(&self) -> bool {
        self.speed.is_none() && self.remaining.is_none() && self.paused.is_none()
    }
}

/// The word for a pause that is asked for, reached or being left.
fn pause_word(status: ControllerStatus) -> Option<String> {
    match status {
        ControllerStatus::Pausing => Some(fl!("progress-state-pausing")),
        ControllerStatus::Paused => Some(fl!("progress-state-paused")),
        ControllerStatus::Resuming => Some(fl!("progress-state-resuming")),
        _ => None,
    }
}

/// Text for `rates` in `status`. An operation that is pausing, paused or resuming says that
/// instead of numbers, and one that is finished, cancelled or failed has no speed to speak of.
pub fn rate_text(rates: &Rates, status: impl Into<ControllerStatus>, finished: bool) -> RateText {
    match status.into() {
        status @ (ControllerStatus::Pausing
        | ControllerStatus::Paused
        | ControllerStatus::Resuming) => RateText {
            paused: pause_word(status),
            ..RateText::default()
        },
        ControllerStatus::Running if !finished => RateText {
            speed: rates.speed.map(format_speed),
            // A time of zero is no information: the work is not done until it reports so
            remaining: rates
                .remaining
                .filter(|left| !left.is_zero())
                .map(format_remaining),
            paused: None,
        },
        _ => RateText::default(),
    }
}

/// The one status of several operations, for the footer.
///
/// It is a pause only if all are asked to pause, and reached only once all are paused. It is
/// resuming while some are and none is running yet.
pub fn combined_status(statuses: impl IntoIterator<Item = ControllerStatus>) -> ControllerStatus {
    let (mut all_pausing, mut pausing, mut resuming, mut running) = (true, false, false, false);
    for status in statuses {
        pausing |= status == ControllerStatus::Pausing;
        resuming |= status == ControllerStatus::Resuming;
        running |= status == ControllerStatus::Running;
        all_pausing &= matches!(status, ControllerStatus::Pausing | ControllerStatus::Paused);
    }
    if all_pausing && pausing {
        ControllerStatus::Pausing
    } else if all_pausing {
        ControllerStatus::Paused
    } else if resuming && !running {
        ControllerStatus::Resuming
    } else {
        ControllerStatus::Running
    }
}

/// Text for the footer: speed and time left of all running operations together, or the state
/// of a pause as given by [`combined_status`].
pub fn combined_rate_text<'a>(
    rates: impl IntoIterator<Item = &'a Rates>,
    status: ControllerStatus,
) -> RateText {
    rate_text(&Rates::combine(rates), status, false)
}

/// The lines of detail under an operation's title. Unknown values are `None`, never zero.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgressText {
    /// `1.2 GB of 4.0 GB`
    pub bytes: Option<String>,
    /// `12 of 340 files`
    pub files: Option<String>,
    pub rates: RateText,
    /// `Verifying: 1.2 GB of 4.0 GB`, for the current item only.
    pub verifying: Option<String>,
    /// Name of the item being processed.
    pub item: Option<String>,
}

impl ProgressText {
    pub fn is_empty(&self) -> bool {
        self.bytes.is_none()
            && self.files.is_none()
            && self.rates.is_empty()
            && self.verifying.is_none()
            && self.item.is_none()
    }
}

/// Whether every total the snapshot knows has been reached. A snapshot that knows none is
/// never finished.
pub fn is_finished(snapshot: &ProgressSnapshot) -> bool {
    let bytes = snapshot
        .total_bytes
        .filter(|total| *total > 0)
        .map(|total| snapshot.bytes_done >= total);
    let files = snapshot
        .total_files
        .filter(|total| *total > 0)
        .map(|total| snapshot.files_done >= total);
    match (bytes, files) {
        (None, None) => false,
        (bytes, files) => bytes.unwrap_or(true) && files.unwrap_or(true),
    }
}

/// Details of an operation for the operations panel.
pub fn progress_text(
    snapshot: &ProgressSnapshot,
    rates: &Rates,
    status: impl Into<ControllerStatus>,
) -> ProgressText {
    let bytes = snapshot
        .total_bytes
        .filter(|total| *total > 0)
        .map(|total| {
            fl!(
                "progress-bytes",
                done = format_size(snapshot.bytes_done.min(total)),
                total = format_size(total)
            )
        });
    let files = snapshot
        .total_files
        .filter(|total| *total > 0)
        .map(|total| {
            fl!(
                "progress-files",
                done = snapshot.files_done.min(total),
                total = total
            )
        });
    let verifying = snapshot.verifying.map(|verifying| {
        fl!(
            "progress-verifying",
            done = format_size(verifying.bytes_done),
            total = format_size(verifying.total_bytes)
        )
    });
    // With all bytes copied, the speed would only sink to zero while the last file is compared
    let only_verifying = snapshot.verifying.is_some()
        && snapshot
            .total_bytes
            .is_some_and(|total| snapshot.bytes_done >= total);
    let item = snapshot
        .current_path
        .as_deref()
        .map(item_name)
        .filter(|name| !name.is_empty())
        .map(|name| ellipsize_middle(&name, MAX_ITEM_CHARS));
    ProgressText {
        bytes,
        files,
        rates: rate_text(rates, status, is_finished(snapshot) || only_verifying),
        verifying,
        item,
    }
}

/// What a job is doing now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Finding out what there is to do: nothing is counted yet.
    Preparing,
    Working,
    /// Everything counted is done, and the result is being saved.
    Finishing,
    /// Told to pause, and still at work.
    Pausing,
    Paused,
    /// Told to go on, and not yet at work.
    Resuming,
    /// Told to stop, and not yet stopped.
    Cancelling,
    Failed,
}

impl Phase {
    pub fn of(snapshot: &ProgressSnapshot, status: impl Into<ControllerStatus>) -> Self {
        match status.into() {
            ControllerStatus::Pausing => Self::Pausing,
            ControllerStatus::Paused => Self::Paused,
            ControllerStatus::Resuming => Self::Resuming,
            ControllerStatus::Cancelled => Self::Cancelling,
            ControllerStatus::Failed => Self::Failed,
            ControllerStatus::Running
                if snapshot.total_bytes.is_none() && snapshot.total_files.is_none() =>
            {
                Self::Preparing
            }
            ControllerStatus::Running if is_finished(snapshot) => Self::Finishing,
            ControllerStatus::Running => Self::Working,
        }
    }

    /// The phase line of a job, where `activity` is the word for its work and `ratio` how much
    /// of it is done.
    pub fn text(self, activity: &str, ratio: f32) -> String {
        let percent = (ratio * 100.0) as i32;
        let with_percent = |phase: String| fl!("job-percent", phase = phase, percent = percent);
        match self {
            Self::Preparing => fl!("job-preparing"),
            Self::Working => fl!("job-percent", phase = activity, percent = percent),
            Self::Finishing => fl!("job-finishing"),
            Self::Pausing => with_percent(fl!("progress-state-pausing")),
            Self::Paused => with_percent(fl!("progress-state-paused")),
            Self::Resuming => with_percent(fl!("progress-state-resuming")),
            Self::Cancelling => fl!("job-cancelling"),
            Self::Failed => fl!("failed"),
        }
    }
}

fn item_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Feeds an operation's byte count to an estimator and keeps the speed and time remaining it
/// gives steady: they are refreshed once per [`REFRESH_INTERVAL`], however often `update` runs.
pub struct ProgressTracker<C: Clock + Clone = SystemClock> {
    clock: C,
    estimator: Estimator<C>,
    shown: Rates,
    refreshed_at: Option<Instant>,
    paused: bool,
}

impl Default for ProgressTracker<SystemClock> {
    fn default() -> Self {
        Self::new(SystemClock)
    }
}

impl<C: Clock + Clone> ProgressTracker<C> {
    pub fn new(clock: C) -> Self {
        Self {
            estimator: Estimator::new(clock.clone()),
            clock,
            shown: Rates::default(),
            refreshed_at: None,
            paused: false,
        }
    }

    /// The speed and time remaining to show.
    pub fn rates(&self) -> &Rates {
        &self.shown
    }

    /// Whether the last update found the work stopped by a pause.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Take the operation's current counts and status.
    ///
    /// A pause blanks the rates at once. The estimator's clock stops only while the worker
    /// waits, so what it still does while pausing is timed, and after a resume the speed
    /// continues from before the pause instead of dropping to zero or spiking.
    pub fn update(&mut self, snapshot: &ProgressSnapshot, status: impl Into<ControllerStatus>) {
        let status = status.into();
        match status {
            ControllerStatus::Paused | ControllerStatus::Resuming => {
                self.estimator.pause();
                self.paused = true;
                self.shown = Rates::default();
                self.refreshed_at = None;
                return;
            }
            ControllerStatus::Cancelled | ControllerStatus::Failed => {
                self.shown = Rates::default();
                return;
            }
            ControllerStatus::Running | ControllerStatus::Pausing => {}
        }
        if self.paused {
            self.estimator.resume();
            self.paused = false;
            self.refreshed_at = None;
        }

        let total = snapshot.total_bytes.filter(|total| *total > 0);
        self.estimator.set_total(total);
        let Some(total) = total else {
            self.shown = Rates::default();
            return;
        };
        self.estimator.record(snapshot.bytes_done.min(total));
        if status == ControllerStatus::Pausing {
            self.shown = Rates::default();
            self.refreshed_at = None;
            return;
        }

        let now = self.clock.now();
        let due = self
            .refreshed_at
            .is_none_or(|at| now.saturating_duration_since(at) >= REFRESH_INTERVAL);
        let remaining_bytes = total.saturating_sub(snapshot.bytes_done);
        if due {
            let speed = self.estimator.speed();
            self.shown = Rates {
                speed,
                remaining: self.estimator.remaining(),
                remaining_bytes: Some(remaining_bytes).filter(|bytes| *bytes > 0),
            };
            // Without a speed yet, try again at the next update rather than in a second
            self.refreshed_at = speed.map(|_| now);
        } else {
            self.shown.remaining_bytes = Some(remaining_bytes).filter(|bytes| *bytes > 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astrofarer_core::controller::ControllerState;
    use astrofarer_core::estimator::ManualClock;
    use astrofarer_core::progress::Verifying;
    use std::path::PathBuf;

    /// Messages wrap placeables in Unicode isolation marks, which are not part of what is said.
    fn plain(text: impl AsRef<str>) -> String {
        text.as_ref()
            .chars()
            .filter(|c| !matches!(c, '\u{2066}'..='\u{2069}'))
            .collect()
    }

    fn secs(secs: u64) -> String {
        plain(format_remaining(Duration::from_secs(secs)))
    }

    #[test]
    fn remaining_below_a_minute_is_not_spelled_out() {
        assert_eq!(secs(0), "less than a minute left");
        assert_eq!(secs(1), "less than a minute left");
        assert_eq!(secs(59), "less than a minute left");
        assert_eq!(
            plain(format_remaining(Duration::from_millis(59_999))),
            "less than a minute left"
        );
    }

    #[test]
    fn remaining_minutes_are_rounded_to_the_nearest() {
        assert_eq!(secs(60), "about 1 min left");
        assert_eq!(secs(89), "about 1 min left");
        assert_eq!(secs(90), "about 2 min left");
        assert_eq!(secs(120), "about 2 min left");
        assert_eq!(secs(149), "about 2 min left");
        assert_eq!(secs(150), "about 3 min left");
        assert_eq!(secs(59 * 60), "about 59 min left");
        assert_eq!(secs(59 * 60 + 29), "about 59 min left");
    }

    #[test]
    fn remaining_turns_to_hours_where_minutes_round_to_sixty() {
        assert_eq!(secs(59 * 60 + 30), "about 1 h left");
        assert_eq!(secs(3600), "about 1 h left");
        assert_eq!(secs(3600 + 29), "about 1 h left");
        assert_eq!(secs(3600 + 30), "about 1 h 1 min left");
        assert_eq!(secs(3600 + 5 * 60), "about 1 h 5 min left");
        assert_eq!(secs(2 * 3600), "about 2 h left");
        assert_eq!(secs(2 * 3600 + 45 * 60), "about 2 h 45 min left");
        assert_eq!(secs(23 * 3600 + 59 * 60), "about 23 h 59 min left");
        assert_eq!(secs(DAY - 1), "about 24 h left");
    }

    #[test]
    fn remaining_past_a_day_is_a_lower_bound_with_plural_days() {
        assert_eq!(secs(DAY), "more than 1 day left");
        assert_eq!(secs(2 * DAY - 1), "more than 1 day left");
        assert_eq!(secs(2 * DAY), "more than 2 days left");
        assert_eq!(secs(40 * DAY), "more than 40 days left");
        assert_eq!(
            plain(format_remaining(Duration::MAX)),
            format!("more than {} days left", u64::MAX / DAY)
        );
    }

    #[test]
    fn a_job_says_which_phase_it_is_in() {
        let counted = |bytes_done, files_done| ProgressSnapshot {
            bytes_done,
            total_bytes: Some(100),
            files_done,
            total_files: Some(2),
            current_path: Some(PathBuf::from("a")),
            verifying: None,
        };
        // Only the item is known while the work is being looked over
        let opened = ProgressSnapshot {
            current_path: Some(PathBuf::from("a")),
            ..ProgressSnapshot::default()
        };
        let line = |snapshot: &ProgressSnapshot, state, ratio| {
            plain(Phase::of(snapshot, state).text("Copying", ratio))
        };
        let running = ControllerState::Running;
        assert_eq!(line(&opened, running, 0.0), "Preparing…");
        assert_eq!(line(&counted(30, 1), running, 0.3), "Copying (30%)");
        // All bytes of the last file are not all the files
        assert_eq!(line(&counted(100, 1), running, 1.0), "Copying (100%)");
        assert_eq!(line(&counted(100, 2), running, 1.0), "Finishing…");
        assert_eq!(
            line(&counted(30, 1), ControllerState::Paused, 0.3),
            "Paused (30%)"
        );
        for snapshot in [opened, counted(30, 1), counted(100, 2)] {
            assert_eq!(
                line(&snapshot, ControllerState::Cancelled, 0.3),
                "Cancelling…"
            );
            assert_eq!(line(&snapshot, ControllerState::Failed, 0.3), "Failed");
        }
    }

    #[test]
    fn speed_is_a_size_per_second() {
        assert_eq!(plain(format_speed(0.0)), "0 B/s");
        assert_eq!(plain(format_speed(999.4)), "999 B/s");
        assert_eq!(plain(format_speed(12_345_678.0)), "12.3 MB/s");
        assert_eq!(plain(format_speed(-5.0)), "0 B/s");
    }

    #[test]
    fn long_names_lose_their_middle_and_keep_the_extension() {
        assert_eq!(ellipsize_middle("short.txt", 20), "short.txt");
        assert_eq!(ellipsize_middle("exactly-ten", 11), "exactly-ten");
        let cut = ellipsize_middle("a-very-long-name-for-a-video-file.mkv", 16);
        assert_eq!(cut.chars().count(), 16);
        assert_eq!(cut, "a-very-l…ile.mkv");
        assert!(cut.starts_with("a-very-l"));
        assert!(cut.ends_with(".mkv"));
        assert!(cut.contains('…'));
        // Characters, not bytes
        let wide = ellipsize_middle(&"é".repeat(30), 10);
        assert_eq!(wide.chars().count(), 10);
        assert_eq!(ellipsize_middle("abc", 0), "…");
    }

    fn snapshot(
        done: u64,
        total: Option<u64>,
        files: u64,
        total_files: Option<u64>,
    ) -> ProgressSnapshot {
        ProgressSnapshot {
            bytes_done: done,
            total_bytes: total,
            files_done: files,
            total_files,
            current_path: Some(PathBuf::from("/data/video.mkv")),
            verifying: None,
        }
    }

    fn rates(speed: f64, remaining_secs: u64, remaining_bytes: u64) -> Rates {
        Rates {
            speed: Some(speed),
            remaining: Some(Duration::from_secs(remaining_secs)),
            remaining_bytes: Some(remaining_bytes),
        }
    }

    #[test]
    fn running_operation_shows_every_known_value() {
        let text = progress_text(
            &snapshot(1_000_000, Some(4_000_000), 3, Some(10)),
            &rates(2_000_000.0, 90, 3_000_000),
            ControllerState::Running,
        );
        assert_eq!(
            text.bytes.as_deref().map(plain).as_deref(),
            Some("1.0 MB of 4.0 MB")
        );
        assert_eq!(
            text.files.as_deref().map(plain).as_deref(),
            Some("3 of 10 files")
        );
        assert_eq!(
            text.rates.speed.as_deref().map(plain).as_deref(),
            Some("2.0 MB/s")
        );
        assert_eq!(
            text.rates.remaining.as_deref().map(plain).as_deref(),
            Some("about 2 min left")
        );
        assert_eq!(text.rates.paused, None);
        assert_eq!(text.item.as_deref(), Some("video.mkv"));
    }

    #[test]
    fn verifying_the_last_file_has_its_own_amount_beside_the_totals() {
        let copied = snapshot(4_000_000, Some(4_000_000), 0, Some(1));
        let verifying = ProgressSnapshot {
            verifying: Some(Verifying {
                bytes_done: 1_000_000,
                total_bytes: 4_000_000,
            }),
            ..copied.clone()
        };
        let text = |snapshot| progress_text(snapshot, &Rates::default(), ControllerState::Running);

        assert_eq!(
            text(&verifying).verifying.map(plain).as_deref(),
            Some("Verifying: 1.0 MB of 4.0 MB")
        );
        assert_eq!(
            ProgressText {
                verifying: None,
                ..text(&verifying)
            },
            text(&copied)
        );
    }

    #[test]
    fn a_single_file_is_counted_in_the_singular() {
        let text = progress_text(
            &snapshot(1, Some(2), 0, Some(1)),
            &Rates::default(),
            ControllerState::Running,
        );
        assert_eq!(
            text.files.as_deref().map(plain).as_deref(),
            Some("0 of 1 file")
        );
    }

    #[test]
    fn paused_operation_shows_the_paused_state_instead_of_rates() {
        let text = progress_text(
            &snapshot(1_000_000, Some(4_000_000), 3, Some(10)),
            &rates(2_000_000.0, 90, 3_000_000),
            ControllerState::Paused,
        );
        assert_eq!(text.rates.speed, None);
        assert_eq!(text.rates.remaining, None);
        assert_eq!(
            text.rates.paused.as_deref().map(plain).as_deref(),
            Some("Paused")
        );
        // What was done stays visible
        assert!(text.bytes.is_some());
        assert!(text.files.is_some());
        assert!(text.item.is_some());
    }

    #[test]
    fn unknown_values_are_left_out_not_zeroed() {
        // Nothing known but the item being worked on
        let text = progress_text(
            &ProgressSnapshot {
                current_path: Some(PathBuf::from("/a/b.txt")),
                ..ProgressSnapshot::default()
            },
            &Rates::default(),
            ControllerState::Running,
        );
        assert_eq!(
            text,
            ProgressText {
                item: Some("b.txt".into()),
                ..ProgressText::default()
            }
        );

        // Files are counted but sizes are not
        let text = progress_text(
            &snapshot(0, None, 4, Some(9)),
            &Rates::default(),
            ControllerState::Running,
        );
        assert_eq!(text.bytes, None);
        assert_eq!(
            text.files.as_deref().map(plain).as_deref(),
            Some("4 of 9 files")
        );
        assert!(text.rates.is_empty());

        // Sizes are known but there is no speed yet
        let text = progress_text(
            &snapshot(10, Some(100), 0, None),
            &Rates::default(),
            ControllerState::Running,
        );
        assert!(text.bytes.is_some());
        assert_eq!(text.files, None);
        assert!(text.rates.is_empty());

        // A total of zero says nothing
        let text = progress_text(
            &snapshot(0, Some(0), 0, Some(0)),
            &Rates::default(),
            ControllerState::Running,
        );
        assert_eq!(text.bytes, None);
        assert_eq!(text.files, None);

        // Nothing at all
        assert!(
            progress_text(
                &ProgressSnapshot::default(),
                &Rates::default(),
                ControllerState::Running
            )
            .is_empty()
        );
    }

    #[test]
    fn finished_operation_has_no_speed_or_time_left() {
        let done = snapshot(4_000_000, Some(4_000_000), 10, Some(10));
        assert!(is_finished(&done));
        let text = progress_text(&done, &rates(2_000_000.0, 0, 0), ControllerState::Running);
        assert!(text.rates.is_empty());
        assert_eq!(
            text.bytes.as_deref().map(plain).as_deref(),
            Some("4.0 MB of 4.0 MB")
        );
        assert_eq!(
            text.files.as_deref().map(plain).as_deref(),
            Some("10 of 10 files")
        );

        assert!(!is_finished(&snapshot(1, Some(4), 10, Some(10))));
        assert!(!is_finished(&snapshot(4, Some(4), 9, Some(10))));
        assert!(!is_finished(&ProgressSnapshot::default()));
        // Files alone can finish an operation that does not know sizes
        assert!(is_finished(&snapshot(0, None, 5, Some(5))));
    }

    #[test]
    fn stopped_operations_show_no_rates() {
        for state in [ControllerState::Cancelled, ControllerState::Failed] {
            let text = progress_text(
                &snapshot(1, Some(4), 0, Some(2)),
                &rates(2_000_000.0, 90, 3),
                state,
            );
            assert!(text.rates.is_empty(), "{state:?}");
        }
    }

    #[test]
    fn a_remaining_time_of_zero_is_not_shown() {
        let text = rate_text(&rates(5.0, 0, 3), ControllerState::Running, false);
        assert!(text.speed.is_some());
        assert_eq!(text.remaining, None);
    }

    #[test]
    fn combined_rates_move_all_bytes_at_the_summed_speed() {
        let a = rates(1_000.0, 10, 10_000);
        let b = rates(3_000.0, 10, 30_000);
        let both = Rates::combine([&a, &b]);
        assert_eq!(both.speed, Some(4_000.0));
        assert_eq!(both.remaining, Some(Duration::from_secs(10)));
        assert_eq!(both.remaining_bytes, Some(40_000));
    }

    #[test]
    fn combined_rates_skip_operations_without_bytes_and_wait_for_unmeasured_ones() {
        let a = rates(1_000.0, 10, 10_000);
        // A delete, a paused copy, a finished copy
        let none = Rates::default();
        assert_eq!(Rates::combine([&a, &none]).speed, Some(1_000.0));
        assert_eq!(Rates::combine([&none]), Rates::default());
        assert_eq!(Rates::combine([]), Rates::default());
        // One copy has no speed yet: nothing is claimed about the whole
        let fresh = Rates {
            speed: None,
            remaining: None,
            remaining_bytes: Some(500),
        };
        assert_eq!(Rates::combine([&a, &fresh]), Rates::default());
        // Stalled: speed is known to be zero, so no time can be given
        let stalled = Rates {
            speed: Some(0.0),
            remaining: None,
            remaining_bytes: Some(500),
        };
        let combined = Rates::combine([&stalled]);
        assert_eq!(combined.speed, Some(0.0));
        assert_eq!(combined.remaining, None);
    }

    fn running(done: u64, total: u64) -> ProgressSnapshot {
        snapshot(done, Some(total), 0, Some(1))
    }

    #[test]
    fn rates_refresh_once_per_second_however_often_they_are_fed() {
        let clock = ManualClock::default();
        let mut tracker = ProgressTracker::new(&clock);
        let total = 1_000_000;
        let mut shown = Vec::new();
        // Ten updates a second for ten seconds, at a speed that keeps changing
        let mut done = 0;
        for tick in 0..=100u64 {
            tracker.update(&running(done, total), ControllerState::Running);
            shown.push(tracker.rates().clone());
            clock.advance(Duration::from_millis(100));
            done += 1_000 + tick * 20;
        }
        let changes = shown
            .windows(2)
            .filter(|pair| pair[0].speed != pair[1].speed)
            .count();
        // About ten seconds of data: it changed about once per second, not every update
        assert!((8..=11).contains(&changes), "changed {changes} times");
        assert!(shown[0].speed.is_none(), "no speed from a single sample");
    }

    #[test]
    fn speed_appears_as_soon_as_it_can_be_measured() {
        let clock = ManualClock::default();
        let mut tracker = ProgressTracker::new(&clock);
        for step in 0..=15u64 {
            tracker.update(&running(step * 100, 1_000_000), ControllerState::Running);
            if step < 10 {
                assert_eq!(tracker.rates().speed, None, "step {step}");
            }
            clock.advance(Duration::from_millis(100));
        }
        let speed = tracker.rates().speed.expect("a second of samples");
        assert!((speed - 1_000.0).abs() < 1.0, "{speed}");
        let left = tracker.rates().remaining.expect("total is known");
        assert!(left > Duration::from_secs(900), "{left:?}");
    }

    #[test]
    fn pausing_blanks_the_rates_and_resuming_brings_them_back_without_a_spike() {
        let clock = ManualClock::default();
        let mut tracker = ProgressTracker::new(&clock);
        let total = 100_000_000;
        let mut done = 0;
        // Ten seconds at 1000 bytes a second
        for _ in 0..=100 {
            tracker.update(&running(done, total), ControllerState::Running);
            clock.advance(Duration::from_millis(100));
            done += 100;
        }
        let before = tracker.rates().speed.expect("speed while running");
        assert!((before - 1_000.0).abs() < 50.0, "{before}");

        tracker.update(&running(done, total), ControllerState::Paused);
        assert_eq!(tracker.rates(), &Rates::default());
        // A long pause, with updates during it
        for _ in 0..50 {
            clock.advance(Duration::from_secs(10));
            tracker.update(&running(done, total), ControllerState::Paused);
            assert_eq!(tracker.rates(), &Rates::default());
        }

        // Resuming: the first updates already show about the old speed
        for _ in 0..=30 {
            tracker.update(&running(done, total), ControllerState::Running);
            clock.advance(Duration::from_millis(100));
            done += 100;
            if let Some(speed) = tracker.rates().speed {
                assert!((speed - 1_000.0).abs() < 100.0, "spiked to {speed}");
            }
        }
        let after = tracker.rates().speed.expect("speed after resume");
        assert!((after - 1_000.0).abs() < 100.0, "{after}");
    }

    #[test]
    fn a_pause_on_its_way_is_named_and_does_not_distort_the_speed() {
        let clock = ManualClock::default();
        let mut tracker = ProgressTracker::new(&clock);
        let total = 100_000_000;
        let mut done = 0;
        let mut step = |status, moving: bool, tracker: &mut ProgressTracker<&ManualClock>| {
            tracker.update(&running(done, total), status);
            clock.advance(Duration::from_millis(100));
            done += if moving { 100 } else { 0 };
        };
        for _ in 0..=100 {
            step(ControllerStatus::Running, true, &mut tracker);
        }
        // Still at work for two seconds after being told to pause, then waiting for a minute,
        // then told to go on and not yet at work for another
        for _ in 0..20 {
            step(ControllerStatus::Pausing, true, &mut tracker);
            assert_eq!(tracker.rates(), &Rates::default());
        }
        for status in [ControllerStatus::Paused, ControllerStatus::Resuming] {
            for _ in 0..600 {
                step(status, false, &mut tracker);
                assert_eq!(tracker.rates(), &Rates::default());
            }
        }
        for _ in 0..30 {
            step(ControllerStatus::Running, true, &mut tracker);
            let speed = tracker.rates().speed.expect("the speed from before");
            assert!((speed - 1_000.0).abs() < 50.0, "{speed}");
        }

        for (status, word) in [
            (ControllerStatus::Pausing, "Pausing"),
            (ControllerStatus::Paused, "Paused"),
            (ControllerStatus::Resuming, "Resuming"),
        ] {
            let text = rate_text(tracker.rates(), status, false);
            assert_eq!(text.paused.map(plain).as_deref(), Some(word));
            assert_eq!((text.speed, text.remaining), (None, None));
            let phase = Phase::of(&running(30, 100), status).text("Copying", 0.3);
            assert_eq!(plain(phase), format!("{word} (30%)"));
        }
    }

    #[test]
    fn the_footer_is_paused_only_once_every_operation_is() {
        use ControllerStatus::{Cancelled, Paused, Pausing, Resuming, Running};
        for (statuses, combined) in [
            (&[Running, Paused][..], Running),
            (&[Pausing, Paused], Pausing),
            (&[Paused, Paused], Paused),
            (&[Resuming, Paused], Resuming),
            (&[Resuming, Running], Running),
            (&[Cancelled, Paused], Running),
        ] {
            let found = combined_status(statuses.iter().copied());
            assert_eq!(found, combined, "{statuses:?}");
        }
    }

    #[test]
    fn unknown_sizes_and_stopped_operations_have_no_rates() {
        let clock = ManualClock::default();
        let mut tracker = ProgressTracker::new(&clock);
        for _ in 0..30 {
            tracker.update(&snapshot(0, None, 3, Some(9)), ControllerState::Running);
            clock.advance(Duration::from_millis(100));
        }
        assert_eq!(tracker.rates(), &Rates::default());

        let mut done = 0;
        for _ in 0..30 {
            tracker.update(&running(done, 100_000), ControllerState::Running);
            clock.advance(Duration::from_millis(100));
            done += 100;
        }
        assert!(tracker.rates().speed.is_some());
        tracker.update(&running(done, 100_000), ControllerState::Cancelled);
        assert_eq!(tracker.rates(), &Rates::default());
    }

    #[test]
    fn a_finished_operation_keeps_no_bytes_left() {
        let clock = ManualClock::default();
        let mut tracker = ProgressTracker::new(&clock);
        for step in 0..=20u64 {
            tracker.update(&running(step * 100, 2_000), ControllerState::Running);
            clock.advance(Duration::from_millis(100));
        }
        assert_eq!(tracker.rates().remaining_bytes, None);
    }
}
