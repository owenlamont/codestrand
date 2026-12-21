mod schedule_bytes {
    use super::{super::construct::Motion, CastPolicy, Layout, Program};
    use crate::tile_planner::{Service, Tile};
    use std::{
        fs::File,
        io::{self, BufWriter, Write},
        path::Path,
    };

    struct Wire(BufWriter<File>);

    impl Wire {
        fn new(path: &Path) -> io::Result<Self> {
            Ok(Self(BufWriter::with_capacity(
                1 << 20,
                File::create_new(path)?,
            )))
        }
        fn values(&mut self, items: &[usize]) -> io::Result<()> {
            for &value in items {
                self.0.write_all(&value.to_le_bytes())?;
            }
            Ok(())
        }
        fn ids(&mut self, items: &[usize]) -> io::Result<()> {
            self.values(&[items.len()])?;
            self.values(items)
        }
        fn tile(&mut self, tile: Tile) -> io::Result<()> {
            for x in [tile.low.x, tile.low.y, tile.high.x, tile.high.y] {
                self.0.write_all(&x.to_le_bytes())?;
            }
            Ok(())
        }
        fn layout(&mut self, layout: &Layout) -> io::Result<()> {
            for cells in [&layout.tiles, &layout.gutters] {
                self.values(&[cells.len()])?;
                for &cell in cells {
                    self.0.write_all(&[u8::from(cell.is_some())])?;
                    if let Some(tile) = cell {
                        self.tile(tile)?;
                    }
                }
            }
            self.values(&[layout.columns.len()])?;
            for column in &layout.columns {
                self.values(&[usize::from(column.upward), column.rows.len()])?;
                for row in &column.rows {
                    self.ids(row)?;
                }
                self.values(&[column.reversed.len()])?;
                for &reversed in &column.reversed {
                    self.0.write_all(&[u8::from(reversed)])?;
                }
            }
            Ok(())
        }
    }

    impl Program {
        pub fn write_schedule(&self, path: &Path, commits: &[Service]) -> io::Result<()> {
            let mut out = Wire::new(path)?;
            out.values(&[self.source_end, self.last_tick(), commits.len()])?;
            for (index, commit) in commits.iter().enumerate() {
                out.values(&[
                    commit.repository,
                    commit.tick,
                    self.pacing.service_tick(index, commit.tick),
                ])?;
            }
            for tick in 0..=self.source_end {
                out.values(&[self.layout_tick(tick)])?;
            }
            let births = self.birth_intervals();
            out.values(&[births.len()])?;
            for (id, start, end) in births {
                out.values(&[id, start, end])?;
            }
            out.values(&[self.archive_fades.len()])?;
            for &interval in &self.archive_fades {
                out.0.write_all(&[u8::from(interval.is_some())])?;
                if let Some((start, end)) = interval {
                    out.values(&[start, end])?;
                }
            }
            out.layout(&self.opening)?;
            out.values(&[self.events.len()])?;
            for event in self.events.iter() {
                let seq = &event.sequence;
                let casting = match event.casts {
                    CastPolicy::Reserve => 0,
                    CastPolicy::ResizeInPlace => 1,
                    CastPolicy::ArchiveInPlace => 2,
                };
                out.values(&[
                    event.start,
                    event.end,
                    seq.ticks,
                    casting,
                    usize::from(event.holds_order),
                ])?;
                out.layout(&seq.before)?;
                out.layout(&seq.after)?;
                out.values(&[seq.motions.len()])?;
                for movement in &seq.motions {
                    let kind = match &movement.motion {
                        Motion::Resize { .. } => 0,
                        Motion::Exchange(_) => 1,
                        Motion::Insert(_) => 2,
                        Motion::Across(_) => 3,
                    };
                    out.values(&[kind, movement.start, movement.end])?;
                    out.ids(&movement.members)?;
                    out.layout(movement.motion.target())?;
                }
            }
            out.0.flush()
        }
        pub fn write_frames(&self, path: &Path, ticks: std::ops::Range<usize>) -> io::Result<()> {
            let mut out = Wire::new(path)?;
            out.values(&[ticks.start, ticks.end])?;
            for tick in ticks {
                out.values(&[
                    tick,
                    self.source_tick(tick),
                    usize::from(self.shifting(tick)),
                    usize::from(self.order_held(tick)),
                ])?;
                out.ids(&self.displayed_order(tick))?;
                out.layout(&self.sample(tick))?;
                let trails = self.trails(tick);
                out.values(&[trails.len()])?;
                for (id, tile) in trails {
                    out.values(&[id])?;
                    out.tile(tile)?;
                }
            }
            out.0.flush()
        }
    }
}
