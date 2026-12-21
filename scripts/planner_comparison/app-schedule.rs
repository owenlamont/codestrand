impl Simulation {
    pub(crate) fn record_first_ten_minutes(&mut self, out: &std::path::Path) -> anyhow::Result<()> {
        use std::io::Write as _;

        let mut ticks =
            std::io::BufWriter::new(std::fs::File::create_new(out.join("playback.bin"))?);
        let mut presented =
            std::io::BufWriter::new(std::fs::File::create_new(out.join("commits.csv"))?);
        writeln!(
            presented,
            "commit,tick,layout,source,service,start_bits,padding"
        )?;
        let mut seen = 0;
        for tick in 0..36_000_u32 {
            anyhow::ensure!(self.prepare_frame(tick, 60, true)?, "frame unavailable");
            self.advance_to(tick, 60);
            anyhow::ensure!(u64::from(tick) == self.state.tick, "tick drift");
            let (layout, source) = self.clock.rows(self.state.tick);
            let commit = self.commit();
            anyhow::ensure!(seen <= commit, "commits went backwards");
            for n in seen..commit {
                let index = n
                    .checked_sub(self.unread_before + self.offset)
                    .ok_or_else(|| anyhow::anyhow!("window skipped commit {n}"))?;
                let entry = self.schedule.starts[index];
                writeln!(
                    presented,
                    "{},{tick},{layout},{source},{},{:016x},{}",
                    n + 1,
                    self.schedule.commit_tick(index),
                    entry.as_secs_f64().to_bits(),
                    self.schedule.padding(index)
                )?;
            }
            seen = commit;
            for number in [u64::from(tick), layout, source, u64::try_from(commit)?] {
                ticks.write_all(&number.to_le_bytes())?;
            }
            let regions = &self.layout().repositories;
            ticks.write_all(&regions.len().to_le_bytes())?;
            for region in regions {
                ticks.write_all(&[u8::from(region.tile.is_some())])?;
                if let Some(head) = region.tile {
                    for x in [head.low.x, head.low.y, head.high.x, head.high.y] {
                        ticks.write_all(&x.to_le_bytes())?;
                    }
                }
            }
            if (tick + 1).is_multiple_of(6000) {
                eprintln!(
                    "verified app capture through tick {tick}, commits {seen}, layout {layout}, source {source}"
                );
            }
        }
        ticks.flush()?;
        presented.flush()?;
        anyhow::ensure!(seen > 0);
        Ok(())
    }
}
