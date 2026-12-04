#[derive(Clone, Debug, Default)]
pub struct Pacing {
    pauses: Vec<(usize, usize, usize)>,
    services: Vec<usize>,
}

impl Pacing {
    #[cfg(test)]
    pub(crate) fn pause_at(&self, layout: usize) -> Option<(usize, usize, usize)> {
        let end = self
            .pauses
            .partition_point(|&(_, start, _)| start <= layout);
        end.checked_sub(1).map(|index| self.pauses[index])
    }

    pub fn has_pauses(&self) -> bool {
        !self.pauses.is_empty()
    }
    pub(crate) fn new(pauses: impl Iterator<Item = (usize, usize, usize)>) -> Self {
        Self {
            pauses: pauses.collect(),
            services: Vec::new(),
        }
    }

    pub(crate) fn with_services(mut self, services: Vec<usize>) -> Self {
        self.services = services;
        self
    }

    pub fn service_tick(&self, index: usize, source: usize) -> usize {
        self.services
            .get(index)
            .copied()
            .unwrap_or_else(|| self.layout_tick(source))
    }

    pub fn source_tick(&self, layout: usize) -> usize {
        let index = self
            .pauses
            .partition_point(|&(_, start, _)| start <= layout);
        index.checked_sub(1).map_or(layout, |index| {
            let (source, _, end) = self.pauses[index];
            source + layout.saturating_sub(end)
        })
    }

    pub fn layout_tick(&self, source: usize) -> usize {
        let index = self.pauses.partition_point(|&(tick, _, _)| tick <= source);
        index.checked_sub(1).map_or(source, |index| {
            let (tick, _, end) = self.pauses[index];
            end + source - tick
        })
    }

    pub fn retained_bytes(&self) -> u128 {
        (std::mem::size_of::<Self>()
            + self.pauses.capacity() * std::mem::size_of::<(usize, usize, usize)>()
            + self.services.capacity() * std::mem::size_of::<usize>()) as u128
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiple_holds_preserve_every_source_tick_and_service_boundary() {
        let pacing = Pacing::new([(10, 10, 30), (20, 40, 50)].into_iter());
        for tick in 10..30 {
            assert_eq!(pacing.source_tick(tick), 10);
        }
        for tick in 40..50 {
            assert_eq!(pacing.source_tick(tick), 20);
        }
        for source in 0..40 {
            assert_eq!(pacing.source_tick(pacing.layout_tick(source)), source);
        }
        for layout in 0..70 {
            assert!(pacing.source_tick(layout + 1) - pacing.source_tick(layout) <= 1);
        }
        assert_eq!(pacing.layout_tick(10), 30);
        assert_eq!(pacing.layout_tick(20), 50);
    }
}
