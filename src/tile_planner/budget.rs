use std::{
    cell::Cell,
    time::{Duration, Instant},
};

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub(super) fn available() -> bool {
    DEADLINE
        .get()
        .is_none_or(|deadline| Instant::now() < deadline)
}

pub(super) fn run<T>(work: impl FnOnce() -> T) -> T {
    with_deadline(Instant::now() + Duration::from_millis(250), work)
}

#[cfg(test)]
pub(super) fn expired<T>(work: impl FnOnce() -> T) -> T {
    with_deadline(Instant::now(), work)
}

fn with_deadline<T>(deadline: Instant, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<Instant>);
    impl Drop for Restore {
        fn drop(&mut self) {
            DEADLINE.set(self.0);
        }
    }
    let previous = DEADLINE.get();
    DEADLINE.set(Some(previous.map_or(deadline, |outer| outer.min(deadline))));
    let _restore = Restore(previous);
    work()
}
