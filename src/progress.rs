use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    History,
    Directories,
    DirectoryOccupancy,
    DirectoryPacking,
    Layout,
    Tiles,
    Travel,
    Reservations,
    Checkpoint,
}

impl Stage {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::History => "reading history",
            Self::Directories => "planning directories",
            Self::DirectoryOccupancy => "measuring directory occupancy",
            Self::DirectoryPacking => "arranging directories",
            Self::Layout => "replaying layout",
            Self::Tiles => "planning repository tiles",
            Self::Travel => "planning travel",
            Self::Reservations => "reserving parking",
            Self::Checkpoint => "preparing playback",
        }
    }
}

/// How far one planning stage has come within its current pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Update {
    pub(crate) stage: Stage,
    pub(crate) pass: u32,
    pub(crate) fraction: f32,
}

impl std::fmt::Display for Update {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let precision = formatter.precision().unwrap_or(0);
        write!(
            formatter,
            "Planning: {} {:.precision$}%",
            self.stage.label(),
            self.fraction * 100.0
        )?;
        if self.pass > 1 {
            write!(formatter, " (pass {})", self.pass)?;
        }
        Ok(())
    }
}

struct Channel {
    sender: mpsc::Sender<Update>,
    interval: Duration,
    created: Instant,
    sent_nanos: AtomicU64,
    pass: AtomicU32,
}

/// The sending end of planning progress; a disabled one costs a branch per report.
#[derive(Clone, Default)]
pub(crate) struct Progress(Option<Arc<Channel>>);

impl Progress {
    /// A channel that carries at most one update per `interval`, the first after one.
    pub(crate) fn channel(interval: Duration) -> (Self, mpsc::Receiver<Update>) {
        let (sender, receiver) = mpsc::channel();
        let channel = Channel {
            sender,
            interval,
            created: Instant::now(),
            sent_nanos: AtomicU64::new(0),
            pass: AtomicU32::new(1),
        };
        (Self(Some(Arc::new(channel))), receiver)
    }

    pub(crate) fn pass(&self, pass: u32) {
        if let Some(channel) = &self.0 {
            channel.pass.store(pass, Ordering::Relaxed);
        }
    }

    pub(crate) fn report(&self, stage: Stage, done: u64, total: u64) {
        if let Some(channel) = &self.0 {
            self.report_at(
                channel.created.elapsed(),
                stage,
                channel.pass.load(Ordering::Relaxed),
                done,
                total,
            );
        }
    }

    pub(crate) fn report_part(
        &self,
        stage: Stage,
        pass: u32,
        part: usize,
        parts: usize,
        done: usize,
        total: usize,
    ) {
        if let Some(channel) = &self.0 {
            const SCALE: u64 = 10_000;
            let local = done as u64 * SCALE / (total as u64).max(1);
            self.report_at(
                channel.created.elapsed(),
                stage,
                pass,
                part as u64 * SCALE + local,
                parts as u64 * SCALE,
            );
        }
    }

    /// Reports work within this pass, excluding the already planned prefix.
    pub(crate) fn report_range(&self, stage: Stage, done: u64, begin: u64, end: u64) {
        if begin == end {
            self.report(stage, 0, 1);
            self.report(stage, 1, 1);
        } else {
            self.report(stage, done.saturating_sub(begin), end.saturating_sub(begin));
        }
    }

    fn report_at(
        &self,
        elapsed: Duration,
        stage: Stage,
        pass: u32,
        done: u64,
        total: u64,
    ) {
        let Some(channel) = &self.0 else { return };
        let now = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        let interval = u64::try_from(channel.interval.as_nanos()).unwrap_or(u64::MAX);
        let due = |sent: u64| (now.saturating_sub(sent) >= interval).then_some(now);
        if channel
            .sent_nanos
            .try_update(Ordering::Relaxed, Ordering::Relaxed, due)
            .is_err()
        {
            return;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "a displayed fraction needs no more than f32 precision"
        )]
        let fraction = (done as f32 / total.max(1) as f32).min(1.0);
        let update = Update {
            stage,
            pass,
            fraction,
        };
        // A closed receiver means nobody is watching; planning carries on.
        let _ = channel.sender.send(update);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_arrive_at_most_once_per_interval() {
        let (progress, updates) = Progress::channel(Duration::from_secs(1));
        for (millis, done) in [(0, 0), (500, 1), (1000, 2), (1200, 3), (2100, 4)] {
            progress.report_at(
                Duration::from_millis(millis),
                Stage::Layout,
                1,
                done,
                4,
            );
        }
        progress.report_at(Duration::from_millis(3100), Stage::Travel, 2, 9, 4);
        drop(progress);
        let lines: Vec<_> = updates.iter().map(|update| update.to_string()).collect();
        assert_eq!(
            lines,
            [
                "Planning: replaying layout 50%",
                "Planning: replaying layout 100%",
                "Planning: planning travel 100% (pass 2)",
            ]
        );
    }

    #[test]
    fn a_disabled_or_unwatched_channel_accepts_reports() {
        Progress::default().report(Stage::History, 1, 2);
        let (progress, updates) = Progress::channel(Duration::ZERO);
        drop(updates);
        progress.report(Stage::History, 1, 2);
    }

    #[test]
    fn later_window_progress_starts_at_zero() {
        let (progress, updates) = Progress::channel(Duration::ZERO);
        for tick in [9_000, 9_050, 9_100] {
            progress.report_range(Stage::Checkpoint, tick, 9_000, 9_100);
        }
        assert_eq!(
            updates
                .try_iter()
                .map(|update| update.fraction)
                .collect::<Vec<_>>(),
            [0.0, 0.5, 1.0]
        );
    }
}
