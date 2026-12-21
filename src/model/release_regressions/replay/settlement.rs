use super::{Replay, Time};

pub(super) fn grace() -> u64 {
    Time::seconds(2.5).ticks(true)
}

pub(super) fn max_exemption() -> u64 {
    Time::seconds(10.0).ticks(true)
}

#[derive(Clone, Copy, Default)]
pub(super) struct Settlement {
    visible: bool,
    placement: Option<Placement>,
    exempt_ticks: u64,
}

#[derive(Clone, Copy)]
struct Placement {
    start: u64,
    last: u64,
}

impl Settlement {
    pub(super) fn sample(
        &mut self,
        tick: u64,
        visible: bool,
        placing: bool,
        report: &mut Replay,
    ) {
        if !visible {
            self.placement = None;
        } else if placing || !self.visible {
            let placement = self.placement.get_or_insert(Placement {
                start: tick,
                last: tick,
            });
            placement.last = tick;
        } else if self.placement.is_some_and(|p| tick - p.last >= grace()) {
            self.placement = None;
        }
        self.visible = visible;
        report.live_tile_frames += usize::from(visible);
        if self
            .placement
            .is_some_and(|p| tick - p.start < max_exemption())
        {
            self.exempt_ticks += 1;
            report.exempt_tile_frames += 1;
            report.longest_glyph_exemption =
                report.longest_glyph_exemption.max(self.exempt_ticks);
        } else if self.exempt_ticks > 0 {
            report
                .glyph_settle_ticks
                .push(std::mem::take(&mut self.exempt_ticks));
        }
    }

    pub(super) fn settled(self) -> bool {
        self.visible && self.exempt_ticks == 0
    }
}

#[test]
fn continuous_placement_loses_its_exemption_after_ten_seconds() {
    let limit = max_exemption();
    let mut state = Settlement::default();
    let mut report = Replay::default();
    for tick in 0..=limit {
        state.sample(tick, true, true, &mut report);
        assert_eq!(state.settled(), tick == limit);
    }
    assert_eq!(report.glyph_settle_ticks, [limit]);
    state.sample(limit + grace(), true, false, &mut report);
    state.sample(limit + grace() + 1, true, true, &mut report);
    assert!(!state.settled());
}
