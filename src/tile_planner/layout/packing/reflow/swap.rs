use super::Space;
use glam::{DVec2, Vec2};

use super::{Layout, Tile, geometry};
use crate::tile_planner::model::framing;
use crate::tile_planner::timing::Move;

#[cfg(test)]
pub(super) fn jump_px() -> f32 {
    crate::tile_planner::MotionSpeed::default().jump_px()
}

pub(super) fn moving_glass(
    cell: Tile,
    field: Tile,
    glass: Tile,
    padding: Vec2,
) -> Tile {
    let low = glass.low - field.low - padding;
    let high = glass.high - field.high + padding;
    let blend = |distance: Vec2, correction: Vec2| {
        (Vec2::ONE
            - distance
                / (padding * 2.0 + correction.abs()).max(Vec2::splat(f32::EPSILON)))
        .clamp(Vec2::ZERO, Vec2::ONE)
    };
    let narrow_inset = (cell.high - cell.low).max(Vec2::ZERO) * 0.25;
    Tile {
        low: (cell.low + padding + low * blend(cell.low - field.low, low))
            .min(cell.low + narrow_inset),
        high: (cell.high - padding + high * blend(field.high - cell.high, high))
            .max(cell.high - narrow_inset),
    }
}

/// `a` with each edge moved up to `reach` towards its place in `b`, as a resize
/// moves edges: at one speed, each stopping where it lands.
pub(super) fn eased(a: Tile, b: Tile, reach: Vec2) -> Tile {
    Tile {
        low: a.low + (b.low - a.low).clamp(-reach, reach),
        high: a.high + (b.high - a.high).clamp(-reach, reach),
    }
}

/// `fraction` eased in and out, so a carried resize starts and ends at rest and never
/// jolts against the motion before or after it.
pub(super) fn smoothstep(fraction: Vec2) -> Vec2 {
    fraction * fraction * (Vec2::splat(3.0) - 2.0 * fraction)
}

/// The farthest any edge moves from `from` to `to`, in pixels, as a distance on each
/// axis: edges move at one pixel speed whichever way they run, as in a resize.
fn farthest(from: &Layout, to: &Layout) -> Vec2 {
    let pixels = framing::VIEWPORT * 0.5;
    Vec2::splat(edge_travel(from, to)) / pixels
}

pub(super) fn edge_travel(from: &Layout, to: &Layout) -> f32 {
    let pixels = framing::VIEWPORT * 0.5;
    from.tiles
        .iter()
        .zip(&to.tiles)
        .chain(from.gutters.iter().zip(&to.gutters))
        .filter_map(|(&a, &b)| a.zip(b))
        .map(|(a, b)| {
            ((a.low - b.low).abs() * pixels).max((a.high - b.high).abs() * pixels)
        })
        .fold(Vec2::ZERO, Vec2::max)
        .max_element()
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Rect {
    pub(super) low: DVec2,
    pub(super) high: DVec2,
}

impl Rect {
    pub(super) fn from_tile(tile: Tile) -> Self {
        let scale = framing::VIEWPORT.as_dvec2() * 0.5;
        Self {
            low: tile.low.as_dvec2() * scale,
            high: tile.high.as_dvec2() * scale,
        }
    }

    pub(super) fn tile(self) -> Tile {
        let scale = framing::VIEWPORT.as_dvec2() * 0.5;
        Tile {
            low: (self.low / scale).as_vec2(),
            high: (self.high / scale).as_vec2(),
        }
    }
}

#[derive(Debug)]
pub(super) struct Swap {
    from: Layout,
    target: Layout,
    paths: Vec<Path>,
    liquids: Vec<super::liquid::Liquid>,
    lone: Option<Lone>,
    /// The farthest a carried share resize moves an edge on each axis.
    reach: Vec2,
}

/// A move of one guest tile and its neighbours rather than of swapped pairs.
#[derive(Debug)]
enum Lone {
    Transfer(super::transfer::Transfer),
    Pivot(super::pivot::Pivot),
    Slide(super::slide::Slide),
}

impl Lone {
    #[cfg(test)]
    fn guest(&self) -> usize {
        match self {
            Self::Transfer(lone) => lone.guest,
            Self::Pivot(lone) => lone.guest,
            Self::Slide(lone) => lone.guest,
        }
    }

    fn participants(&self) -> &[usize] {
        match self {
            Self::Transfer(lone) => lone.participants(),
            Self::Pivot(lone) => lone.participants(),
            Self::Slide(lone) => lone.participants(),
        }
    }

    fn retain_members(&mut self, members: &[usize]) {
        match self {
            Self::Transfer(lone) => lone.retain_members(members),
            Self::Pivot(lone) => lone.retain_members(members),
            Self::Slide(lone) => lone.retain_members(members),
        }
    }

    fn duration(&self) -> usize {
        match self {
            Self::Transfer(lone) => lone.duration(),
            Self::Pivot(lone) => lone.duration(),
            Self::Slide(lone) => lone.duration(),
        }
    }

    fn heap_bytes(&self) -> u128 {
        match self {
            Self::Transfer(lone) => lone.heap_bytes(),
            Self::Pivot(lone) => lone.heap_bytes(),
            Self::Slide(_) => 0,
        }
    }

    fn apply(&self, layout: &mut Layout, tick: usize) {
        match self {
            Self::Transfer(lone) => lone.apply(layout, tick),
            Self::Pivot(lone) => lone.apply(layout, tick),
            Self::Slide(lone) => lone.apply(layout, tick),
        }
    }

    fn trails(&self, tick: usize) -> Vec<(usize, Tile)> {
        match self {
            Self::Transfer(lone) => lone.trails(tick),
            Self::Pivot(lone) => lone.trails(tick),
            Self::Slide(lone) => lone.trails(tick),
        }
    }

    #[cfg(test)]
    fn gutter_cells(&self, tick: usize) -> Vec<(Tile, Vec2)> {
        match self {
            Self::Transfer(lone) => lone.gutter_cells(tick),
            Self::Pivot(lone) => lone.gutter_cells(tick),
            Self::Slide(lone) => lone.gutter_cells(tick),
        }
    }

    #[cfg(test)]
    fn phase_ticks(&self) -> Vec<usize> {
        match self {
            Self::Transfer(lone) => lone.phase_ticks().to_vec(),
            Self::Pivot(lone) => lone.phase_ticks().to_vec(),
            Self::Slide(lone) => lone.phase_ticks().to_vec(),
        }
    }

    #[cfg(test)]
    fn kind(&self) -> &'static str {
        match self {
            Self::Transfer(_) => "transfer",
            Self::Pivot(pivot) if pivot.closing() => "column close",
            Self::Pivot(_) => "column open",
            Self::Slide(_) => "slide",
        }
    }
}

#[derive(Debug)]
struct Path {
    pair: [usize; 2],
    union: Tile,
    field: Tile,
    glass: Tile,
    padding: Vec2,
    axis: usize,
    cut: f32,
    end_cut: f32,
    cross_cut: f32,
    rotation: bool,
    flip_cross: bool,
    spans: [usize; 4],
    minimum_heads: [Vec2; 2],
    /// Where the pair lands when the swap also carries the share resize after it.
    retarget: Option<Retarget>,
}

/// The pair's final rectangle and the swap's cuts as fractions of the rectangle, for a
/// swap that grows into resized cells while it runs.
#[derive(Clone, Copy, Debug)]
struct Retarget {
    end: Tile,
    /// The farthest the resize moves an edge on each axis.
    reach: Vec2,
    cut: f32,
    middle: f32,
    finish: f32,
}

impl Swap {
    #[cfg(test)]
    pub(super) fn relocates(&self, id: usize) -> bool {
        self.pairs().any(|pair| pair.contains(&id))
            || self.lone.as_ref().is_some_and(|lone| lone.guest() == id)
    }

    #[cfg(test)]
    pub(super) fn lane_ticks(&self) -> usize {
        self.paths
            .iter()
            .map(|path| path.spans[1])
            .max()
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(super) fn primitive_counts(&self) -> (usize, usize) {
        (
            self.paths.len() + self.liquids.len(),
            usize::from(self.lone.is_some()),
        )
    }

    #[cfg(test)]
    pub(super) fn liquids(&self) -> &[super::liquid::Liquid] {
        &self.liquids
    }

    /// Every swapped pair, rolling swaps first.
    fn pairs(&self) -> impl Iterator<Item = [usize; 2]> + '_ {
        self.paths
            .iter()
            .map(|path| path.pair)
            .chain(self.liquids.iter().map(|liquid| liquid.pair))
    }

    #[cfg(test)]
    pub(super) fn inspect(&self, members: &[usize]) -> serde_json::Value {
        serde_json::json!({
            "swaps": self.pairs().map(|pair| pair.map(|id| members[id])).collect::<Vec<_>>(),
            "liquid": self.paths.iter().map(|_| false).chain(self.liquids.iter().map(|_| true)).collect::<Vec<_>>(),
            "phase_ticks": self.paths.iter().map(|path| path.spans.to_vec())
                .chain(self.liquids.iter().map(|liquid| liquid.spans.to_vec()))
                .chain(self.lone.iter().map(Lone::phase_ticks)).collect::<Vec<_>>(),
            "transfer": self.lone.as_ref().map(|lone| members[lone.guest()]),
            "lone": self.lone.as_ref().map(Lone::kind),
        })
    }

    /// The guest of a column pivot, and whether the pivot closes its column.
    pub(super) fn pivot_guest(&self) -> Option<(usize, bool)> {
        match &self.lone {
            Some(Lone::Pivot(pivot)) => Some((pivot.guest, pivot.closing())),
            _ => None,
        }
    }

    pub(super) fn participants(&self) -> Vec<usize> {
        self.pairs()
            .flatten()
            .chain(
                self.lone
                    .iter()
                    .flat_map(|lone| lone.participants().iter().copied()),
            )
            .collect()
    }

    pub(super) fn retain_members(&mut self, members: &[usize]) {
        self.from.retain_members(members);
        self.target.retain_members(members);
        let pairs = self
            .paths
            .iter_mut()
            .map(|path| &mut path.pair)
            .chain(self.liquids.iter_mut().map(|liquid| &mut liquid.pair));
        for id in pairs.flatten() {
            *id = members
                .binary_search(id)
                .expect("swap participant retained");
        }
        if let Some(lone) = &mut self.lone {
            lone.retain_members(members);
        }
    }
    pub(super) fn target(&self) -> &Layout {
        &self.target
    }
    pub(super) fn source(&self) -> &Layout {
        &self.from
    }
    pub(super) fn transfer(
        from: &Layout,
        target: &Layout,
        guest: usize,
        space: Space,
    ) -> Option<Self> {
        Some(Self {
            from: from.clone(),
            target: target.clone(),
            paths: Vec::new(),
            liquids: Vec::new(),
            lone: Some(Lone::Transfer(super::transfer::Transfer::plan(
                from, target, guest, space,
            )?)),
            reach: Vec2::ZERO,
        })
    }

    /// The column open from `from` to `target`, or the close when `closing`, of `guest`
    /// as half a within-column swap.
    pub(super) fn pivot(
        from: &Layout,
        target: &Layout,
        guest: usize,
        space: Space,
        closing: bool,
    ) -> Option<Self> {
        let (stacked, opened) = if closing {
            (target, from)
        } else {
            (from, target)
        };
        Some(Self {
            from: from.clone(),
            target: target.clone(),
            paths: Vec::new(),
            liquids: Vec::new(),
            lone: Some(Lone::Pivot(super::pivot::Pivot::plan(
                stacked, opened, guest, space, closing,
            )?)),
            reach: Vec2::ZERO,
        })
    }

    /// The slide of `guest` across a column seam from `from` to `target`.
    pub(super) fn slide(
        from: &Layout,
        target: &Layout,
        guest: usize,
        space: Space,
    ) -> Option<Self> {
        Some(Self {
            from: from.clone(),
            target: target.clone(),
            paths: Vec::new(),
            liquids: Vec::new(),
            lone: Some(Lone::Slide(super::slide::Slide::plan(
                from, target, guest, space,
            )?)),
            reach: Vec2::ZERO,
        })
    }
    pub(super) fn exchange(
        from: &Layout,
        pairs: &[[usize; 2]],
        space: Space,
        kind: Move,
    ) -> Option<Self> {
        let gap = space.gap;
        let field = geometry::gutter_bounds(from)?;
        let glass = geometry::rectangle_bounds(&from.tiles)?;
        let padding = Vec2::splat(gap) / framing::VIEWPORT;
        let mut target = from.clone();
        for &[a, b] in pairs {
            let first = from.gutters[a]?;
            let second = from.gutters[b]?;
            let axis = (0..2).find(|&axis| {
                let cross = 1 - axis;
                (first.low[cross] - second.low[cross]).abs() < 1e-6
                    && (first.high[cross] - second.high[cross]).abs() < 1e-6
                    && ((first.high[axis] - second.low[axis]).abs() < 1e-6
                        || (second.high[axis] - first.low[axis]).abs() < 1e-6)
            })?;
            let (left, right) = if first.low[axis] < second.low[axis] {
                (a, b)
            } else {
                (b, a)
            };
            let mut end_left = from.gutters[right]?;
            let mut end_right = from.gutters[left]?;
            let boundary =
                end_left.high[axis] - (end_right.high[axis] - end_right.low[axis]);
            end_right.high[axis] = end_left.high[axis];
            end_left.low[axis] = end_right.low[axis];
            end_left.high[axis] = boundary;
            end_right.low[axis] = boundary;
            target = target.swapped(a, b);
            for (id, cell) in [(left, end_right), (right, end_left)] {
                target.gutters[id] = Some(cell);
                target.tiles[id] =
                    Some(super::geometry::glass_in_cell(cell, field, glass, padding));
            }
        }
        Self::parallel(from, &target, pairs, space, kind)
    }

    /// Swaps each pair's tiles straight into each other's cells, so no settle resize
    /// follows. Tiles stacked in one column roll past each other; tiles beside each other
    /// across a column seam flow through it as liquids, or roll when their rows align
    /// but the shared edge is too short for both heads.
    pub(super) fn landing(
        from: &Layout,
        pairs: &[[usize; 2]],
        space: Space,
    ) -> Option<Self> {
        let mut target = from.clone();
        for &[a, b] in pairs {
            target = target.swapped(a, b);
        }
        let liquid_ticks = space.motion.speed.ticks(Move::LiquidSwap);
        let liquids: Vec<Option<super::liquid::Liquid>> = pairs
            .iter()
            .map(|&pair| {
                let [first, second] = pair.map(|id| from.gutters[id]);
                let stacked = first.zip(second).is_some_and(|(a, b)| {
                    (a.low.x - b.low.x).abs() < 1e-6
                        && (a.high.x - b.high.x).abs() < 1e-6
                });
                (!stacked)
                    .then(|| {
                        super::liquid::Liquid::plan(from, pair, space, liquid_ticks)
                    })
                    .flatten()
            })
            .collect();
        // One move: every pair takes the liquid swap's time when any pair flows.
        let ticks = if liquids.iter().any(Option::is_some) {
            liquid_ticks
        } else {
            space.motion.speed.ticks(Move::Swap)
        };
        let mut paths: Vec<Path> = Vec::new();
        for (&pair, liquid) in pairs.iter().zip(&liquids) {
            if liquid.is_some() {
                continue;
            }
            let path = Path::plan(from, &target, pair, space, ticks)?;
            if paths.iter().any(|other| {
                (path.union.high.min(other.union.high)
                    - path.union.low.max(other.union.low))
                .min_element()
                    > 1e-6
            }) {
                return None;
            }
            paths.push(path);
        }
        // Concurrent liquids keep to the cells they start in, so those must not overlap.
        let territories: Vec<Tile> = liquids
            .iter()
            .flatten()
            .map(|liquid| {
                let [a, b] = liquid.pair.map(|id| from.gutters[id]);
                let (a, b) = a.zip(b)?;
                Some(Tile {
                    low: a.low.min(b.low),
                    high: a.high.max(b.high),
                })
            })
            .chain(paths.iter().map(|path| Some(path.union)))
            .collect::<Option<_>>()?;
        if territories.iter().enumerate().any(|(index, a)| {
            territories[index + 1..]
                .iter()
                .any(|b| (a.high.min(b.high) - a.low.max(b.low)).min_element() > 1e-6)
        }) {
            return None;
        }
        let liquids: Vec<_> = liquids.into_iter().flatten().collect();
        let mut members: Vec<_> = pairs.iter().flatten().collect();
        members.sort_unstable();
        members.dedup();
        if members.len() != pairs.len() * 2 {
            return None;
        }
        Some(Self {
            from: from.clone(),
            target,
            paths,
            liquids,
            lone: None,
            reach: Vec2::ZERO,
        })
    }

    pub(super) fn heap_bytes(&self) -> u128 {
        self.from.heap_bytes()
            + self.target.heap_bytes()
            + super::buffer_bytes(&self.paths)
            + super::buffer_bytes(&self.liquids)
            + self
                .liquids
                .iter()
                .map(super::liquid::Liquid::heap_bytes)
                .sum::<u128>()
            + self.lone.as_ref().map_or(0, Lone::heap_bytes)
    }

    #[cfg(test)]
    pub(super) fn plan(from: &Layout, target: &Layout, space: Space) -> Option<Self> {
        let changed: Vec<_> = from
            .gutters
            .iter()
            .zip(&target.gutters)
            .enumerate()
            .filter_map(|(i, (a, b))| (a != b).then_some(i))
            .collect();
        let [a, b] = *changed.as_slice() else {
            return None;
        };
        Self::parallel(from, target, &[[a, b]], space, Move::Swap)
    }

    pub(super) fn parallel(
        from: &Layout,
        target: &Layout,
        pairs: &[[usize; 2]],
        space: Space,
        kind: Move,
    ) -> Option<Self> {
        let ticks = space.motion.speed.ticks(kind);
        let mut paths: Vec<Path> = Vec::new();
        for &pair in pairs {
            let path = Path::plan(from, target, pair, space, ticks)?;
            if paths.iter().any(|other| {
                pair.iter().any(|i| other.pair.contains(i))
                    || (path.union.high.min(other.union.high)
                        - path.union.low.max(other.union.low))
                    .min_element()
                        > 1e-6
            }) {
                return None;
            }
            paths.push(path);
        }
        if paths.is_empty()
            || from.tiles.iter().enumerate().any(|(i, tile)| {
                !pairs.iter().flatten().any(|&member| member == i)
                    && (*tile != target.tiles[i]
                        || from.gutters[i] != target.gutters[i])
            })
        {
            return None;
        }
        Some(Self {
            from: from.clone(),
            target: target.clone(),
            paths,
            liquids: Vec::new(),
            lone: None,
            reach: Vec2::ZERO,
        })
    }

    pub(super) fn duration(&self) -> usize {
        self.paths
            .iter()
            .map(Path::duration)
            .chain(self.liquids.iter().map(super::liquid::Liquid::duration))
            .chain(self.lone.iter().map(Lone::duration))
            .max()
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(super) fn repositories(&self) -> Vec<usize> {
        self.pairs()
            .flatten()
            .chain(self.lone.iter().map(Lone::guest))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn contains(&self, repository: usize) -> bool {
        self.pairs().any(|pair| pair.contains(&repository))
            || self
                .lone
                .as_ref()
                .is_some_and(|lone| lone.guest() == repository)
    }

    pub(super) fn sample(&self, tick: usize) -> Layout {
        if tick >= self.duration() {
            return self.target.clone();
        }
        let mut frame = self.from.clone();
        if tick == 0 {
            return frame;
        }
        self.resize_bystanders(
            &self.from,
            &self.target,
            &mut frame,
            tick,
            &self.participants(),
        );
        for path in &self.paths {
            let cells = path.frame(tick);
            for (index, &repository) in path.pair.iter().enumerate() {
                frame.gutters[repository] = Some(cells[index * 2]);
                frame.tiles[repository] = Some(path.inset(cells[index * 2]));
            }
        }
        for liquid in &self.liquids {
            liquid.apply(&mut frame, tick);
        }
        if let Some(lone) = &self.lone {
            lone.apply(&mut frame, tick);
        }
        frame
    }

    /// How far a swap that carries the share resize after it has resized every other
    /// tile on `tick`; `None` for a swap that lands in its pair's own cells.
    fn drift_at(&self, tick: usize) -> Option<Vec2> {
        match &self.lone {
            Some(Lone::Slide(slide)) => slide.drift_at(tick),
            _ => self
                .paths
                .iter()
                .find(|path| path.retarget.is_some())
                .map(|path| path.drift_at(tick))
                .or_else(|| {
                    self.liquids.iter().find_map(|liquid| liquid.drift_at(tick))
                }),
        }
    }

    /// Resizes every tile of `frame` but `movers` from `from` towards `to` as far
    /// as a retargeted swap has carried its resize on `tick`.
    pub(super) fn resize_bystanders(
        &self,
        from: &Layout,
        to: &Layout,
        frame: &mut Layout,
        tick: usize,
        movers: &[usize],
    ) {
        let Some(s) = self.drift_at(tick) else {
            return;
        };
        let ease = |from: Option<Tile>, to: Option<Tile>| {
            Some(eased(from?, to?, s * self.reach))
        };
        for id in (0..frame.gutters.len()).filter(|id| !movers.contains(id)) {
            if let Some(cell) = ease(from.gutters[id], to.gutters[id]) {
                frame.gutters[id] = Some(cell);
            }
            if let Some(tile) = ease(from.tiles[id], to.tiles[id]) {
                frame.tiles[id] = Some(tile);
            }
        }
    }

    /// How far a retargeted swap has carried its resize along `axis` on `tick`.
    pub(super) fn carried(&self, tick: usize, axis: usize) -> f32 {
        self.drift_at(tick).map_or(0.0, |drift| drift[axis])
    }

    /// This swap carrying on into `target`, a share resize of its own end, so the
    /// pair lands straight in its resized cells while every other tile resizes
    /// alongside; `None` when this swap cannot.
    pub(super) fn retargeted(&self, target: &Layout) -> Option<Self> {
        self.retargeted_within(target, farthest(&self.target, target))
    }

    /// The farthest any edge moves on each axis between two layouts, for a move that
    /// carries a resize of more tiles than its own.
    pub(super) fn reach(from: &Layout, to: &Layout) -> Vec2 {
        farthest(from, to)
    }

    /// [`Self::retargeted`] with edges moving at most `reach` on each axis, shared
    /// with tiles outside this swap.
    pub(super) fn retargeted_within(
        &self,
        target: &Layout,
        reach: Vec2,
    ) -> Option<Self> {
        let (paths, liquids, lone) =
            match (self.paths.as_slice(), self.liquids.as_slice(), &self.lone) {
                ([path], [], None) => (
                    vec![path.retargeted(&self.target, target, reach)?],
                    Vec::new(),
                    None,
                ),
                ([], [liquid], None) => (
                    Vec::new(),
                    vec![liquid.retargeted(&self.from, target, reach)?],
                    None,
                ),
                ([], [], Some(Lone::Slide(slide))) => (
                    Vec::new(),
                    Vec::new(),
                    Some(Lone::Slide(slide.retargeted(target, reach)?)),
                ),
                _ => return None,
            };
        Some(Self {
            from: self.from.clone(),
            target: target.clone(),
            paths,
            liquids,
            lone,
            reach,
        })
    }

    pub(super) fn trails(&self, tick: usize) -> Vec<(usize, Tile)> {
        self.paths
            .iter()
            .flat_map(|path| path.trails(tick))
            .chain(self.liquids.iter().flat_map(|liquid| liquid.trails(tick)))
            .chain(self.lone.iter().flat_map(|lone| lone.trails(tick)))
            .collect()
    }

    pub(super) fn phase_window(&self, tick: usize) -> Option<(usize, usize, usize)> {
        let [path] = self.paths.as_slice() else {
            return None;
        };
        let mut remaining = tick;
        for (phase, &span) in path.spans.iter().enumerate() {
            if remaining < span {
                return Some((phase, tick - remaining, tick - remaining + span));
            }
            remaining = remaining.saturating_sub(span);
        }
        None
    }

    #[cfg(test)]
    pub(super) fn rolling_phase(&self, tick: usize) -> Option<usize> {
        self.phase_window(tick).map(|(phase, _, _)| phase)
    }

    pub(super) fn raw_parts(&self, tick: usize) -> Vec<(usize, Tile)> {
        assert!(self.lone.is_none() && self.liquids.is_empty());
        self.paths
            .iter()
            .flat_map(|path| {
                path.frame(tick)
                    .into_iter()
                    .enumerate()
                    .map(|(index, cell)| (path.pair[index / 2], cell))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[cfg(test)]
    pub(super) fn gutter_cells(&self, tick: usize) -> Vec<(Tile, Vec2)> {
        self.paths
            .iter()
            .flat_map(|path| path.frame(tick).map(|cell| (cell, path.padding)))
            .chain(
                self.liquids
                    .iter()
                    .flat_map(|liquid| liquid.gutter_cells(tick)),
            )
            .chain(self.lone.iter().flat_map(|lone| lone.gutter_cells(tick)))
            .collect()
    }
}

impl Path {
    fn plan(
        from: &Layout,
        target: &Layout,
        [mut a, mut b]: [usize; 2],
        space: Space,
        ticks: usize,
    ) -> Option<Self> {
        let gap = space.gap;
        if from.tiles.len() != target.tiles.len()
            || from.gutters.len() != target.gutters.len()
        {
            return None;
        }
        let mut first = from.gutters[a]?;
        let mut second = from.gutters[b]?;
        let axis = (0..2).find(|&axis| {
            let cross = 1 - axis;
            (first.low[cross] - second.low[cross]).abs() < 1e-6
                && (first.high[cross] - second.high[cross]).abs() < 1e-6
                && ((first.high[axis] - second.low[axis]).abs() < 1e-6
                    || (second.high[axis] - first.low[axis]).abs() < 1e-6)
        })?;
        if first.low[axis] > second.low[axis] {
            std::mem::swap(&mut first, &mut second);
            std::mem::swap(&mut a, &mut b);
        }
        if !from.head_fits(a, from.tiles[a]?) || !from.head_fits(b, from.tiles[b]?) {
            return None;
        }
        let union = Tile {
            low: first.low.min(second.low),
            high: first.high.max(second.high),
        };
        let end_a = target.gutters[a]?;
        let end_b = target.gutters[b]?;
        let cross_axis = 1 - axis;
        let close = |a: Vec2, b: Vec2| (a - b).abs().max_element() < 1e-6;
        let lower_rotation = close(end_a.low, union.low)
            && close(end_b.high, union.high)
            && (end_a.high[axis] - union.high[axis]).abs() < 1e-6
            && (end_b.low[axis] - union.low[axis]).abs() < 1e-6
            && (end_a.high[cross_axis] - end_b.low[cross_axis]).abs() < 1e-6;
        let upper_rotation = close(end_b.low, union.low)
            && close(end_a.high, union.high)
            && (end_a.low[axis] - union.low[axis]).abs() < 1e-6
            && (end_b.high[axis] - union.high[axis]).abs() < 1e-6
            && (end_b.high[cross_axis] - end_a.low[cross_axis]).abs() < 1e-6;
        let rotation = lower_rotation || upper_rotation;
        let exchange = close(end_b.low, union.low)
            && close(end_a.high, union.high)
            && (end_a.low[cross_axis] - union.low[cross_axis]).abs() < 1e-6
            && (end_b.high[cross_axis] - union.high[cross_axis]).abs() < 1e-6
            && (end_b.high[axis] - end_a.low[axis]).abs() < 1e-6;
        if (!rotation && !exchange)
            || !target.head_fits(a, target.tiles[a]?)
            || !target.head_fits(b, target.tiles[b]?)
        {
            return None;
        }
        let mut swap = Self {
            pair: [a, b],
            union,
            field: geometry::gutter_bounds(from)?,
            glass: geometry::rectangle_bounds(&from.tiles)?,
            padding: Vec2::splat(gap) / framing::VIEWPORT,
            axis,
            cut: first.high[axis] - first.low[axis],
            end_cut: end_a.low[axis] - union.low[axis],
            cross_cut: if upper_rotation {
                union.high[cross_axis] - end_a.low[cross_axis]
            } else if rotation {
                end_a.high[cross_axis] - union.low[cross_axis]
            } else {
                (union.high[cross_axis] - union.low[cross_axis]) * 0.5
            },
            rotation,
            flip_cross: upper_rotation,
            spans: [0; 4],
            minimum_heads: [from.minimum_head(a), from.minimum_head(b)],
            retarget: None,
        };
        let phases = if rotation { 2 } else { 4 };
        if !(0..phases).all(|phase| swap.heads_fit(phase)) {
            return None;
        }
        let travels: [f32; 4] = std::array::from_fn(|phase| {
            if phase < phases {
                swap.phase_travel(phase)
            } else {
                0.0
            }
        });
        swap.spans = super::super::timing::split(ticks, travels);
        Some(swap)
    }

    /// The longest edge travel of a phase, in reference pixels.
    fn phase_travel(&self, phase: usize) -> f32 {
        self.quads(phase, 0.0)
            .iter()
            .zip(self.quads(phase, 1.0))
            .map(|(a, b)| {
                ((a.low - b.low).abs().max((a.high - b.high).abs())
                    * framing::VIEWPORT
                    * 0.5)
                    .max_element()
            })
            .fold(0.0_f32, f32::max)
    }

    /// Whether both heads clear their floors at the start and end of `phase`.
    fn heads_fit(&self, phase: usize) -> bool {
        [self.quads(phase, 0.0), self.quads(phase, 1.0)]
            .into_iter()
            .all(|rectangles| {
                [0, 2].into_iter().all(|index| {
                    !self
                        .inset(rectangles[index])
                        .pixels()
                        .cmplt(self.minimum_heads[index / 2])
                        .any()
                })
            })
    }

    pub(super) fn duration(&self) -> usize {
        self.spans.iter().sum()
    }

    /// The phase's four rectangles in pair-local coordinates: the first tile's head and
    /// tail, then the second's.
    fn local(
        phase: usize,
        t: f32,
        [along, cross]: [f32; 2],
        [cut, middle, end]: [f32; 3],
    ) -> [[f32; 4]; 4] {
        let length = match phase {
            0 | 3 => middle.max(cross - middle),
            1 => cut.max(along - cut),
            _ => end.max(along - end),
        };
        let advance =
            |from: f32, to: f32| from + (to - from).clamp(-length * t, length * t);
        match phase {
            0 => [
                [0.0, 0.0, cut, advance(cross, middle)],
                [0.0, advance(cross, middle), cut, cross],
                [cut, advance(0.0, middle), along, cross],
                [cut, 0.0, along, advance(0.0, middle)],
            ],
            1 => {
                let p = advance(cut, along);
                let q = advance(cut, 0.0);
                [
                    [0.0, 0.0, p, middle],
                    [0.0, middle, q, cross],
                    [q, middle, along, cross],
                    [p, 0.0, along, middle],
                ]
            }
            2 => {
                let p = advance(0.0, end);
                let q = advance(along, end);
                [
                    [p, 0.0, along, middle],
                    [0.0, 0.0, p, middle],
                    [0.0, middle, q, cross],
                    [q, middle, along, cross],
                ]
            }
            _ => [
                [end, 0.0, along, advance(middle, cross)],
                [0.0, 0.0, end, advance(middle, 0.0)],
                [0.0, advance(middle, 0.0), end, cross],
                [end, advance(middle, cross), along, cross],
            ],
        }
    }

    fn quads(&self, phase: usize, t: f32) -> [Tile; 4] {
        let (origin, scale, rectangles) = if let Some(retarget) = self.retarget {
            let room = eased(
                self.union,
                retarget.end,
                self.drift(phase, t) * retarget.reach,
            );
            let unit = Self::local(
                phase,
                t,
                [1.0, 1.0],
                [retarget.cut, retarget.middle, retarget.finish],
            );
            (room.low, room.high - room.low, unit)
        } else {
            let size = self.union.high - self.union.low;
            let along = size[self.axis];
            let cross = size[1 - self.axis];
            let local = Self::local(
                phase,
                t,
                [along, cross],
                [self.cut, self.cross_cut, self.end_cut],
            );
            (self.union.low, Vec2::ONE, local)
        };
        let cross = if self.retarget.is_some() {
            1.0
        } else {
            (self.union.high - self.union.low)[1 - self.axis]
        };
        rectangles.map(|r| {
            let r = if self.flip_cross {
                [r[0], cross - r[3], r[2], cross - r[1]]
            } else {
                r
            };
            let local = if self.axis == 0 {
                r
            } else {
                [r[1], r[0], r[3], r[2]]
            };
            Tile {
                low: origin + Vec2::new(local[0], local[1]) * scale,
                high: origin + Vec2::new(local[2], local[3]) * scale,
            }
        })
    }

    /// How far a retargeted pair has grown towards its final rectangle at `t` through
    /// `phase`, on each world axis. Each axis moves only in the phases whose heads
    /// move along it, so no edge turns back where one phase hands over to the next.
    fn drift(&self, phase: usize, t: f32) -> Vec2 {
        let (along, cross) = match (self.rotation, phase) {
            (true, 0) => (0.0, t),
            (true, 1) => (t, 1.0),
            (false, 0) => (0.0, 0.5 * t),
            (false, 1) => (0.5 * t, 0.5),
            (false, 2) => (0.5 + 0.5 * t, 0.5),
            (false, 3) => (1.0, 0.5 + 0.5 * t),
            _ => (1.0, 1.0),
        };
        let mut drift = Vec2::splat(cross);
        drift[self.axis] = along;
        smoothstep(drift)
    }

    fn drift_at(&self, mut tick: usize) -> Vec2 {
        for (phase, &span) in self.spans.iter().enumerate() {
            if tick < span {
                return self.drift(phase, super::super::timing::progress(tick, span));
            }
            tick -= span;
        }
        Vec2::ONE
    }

    /// Lands the pair in its cells of `target`, which resizes this swap's own end, and
    /// shares the swap's ticks among its phases again; `None` when the pair's final
    /// cells are not this swap's arrangement or a head would cross its floor.
    fn retargeted(
        &self,
        landing: &Layout,
        target: &Layout,
        reach: Vec2,
    ) -> Option<Self> {
        let [a, b] = self.pair;
        let pick = |layout: &Layout| Some([layout.gutters[a]?, layout.gutters[b]?]);
        let [land_a, land_b] = pick(landing)?;
        let [end_a, end_b] = pick(target)?;
        let envelope = |x: Tile, y: Tile| Tile {
            low: x.low.min(y.low),
            high: x.high.max(y.high),
        };
        let start = envelope(land_a, land_b);
        let end = envelope(end_a, end_b);
        let axis = self.axis;
        let cross_axis = 1 - axis;
        let start_size = start.high - start.low;
        let end_size = end.high - end.low;
        if (start.low - self.union.low).abs().max_element() > 1e-6
            || (start.high - self.union.high).abs().max_element() > 1e-6
            || !end_size.cmpgt(Vec2::ZERO).all()
        {
            return None;
        }
        let middle = if self.rotation {
            let along_end = if self.flip_cross {
                end.high[cross_axis] - end_a.low[cross_axis]
            } else {
                end_a.high[cross_axis] - end.low[cross_axis]
            };
            along_end / end_size[cross_axis]
        } else {
            0.5
        };
        let mut path = Self {
            retarget: Some(Retarget {
                end,
                reach,
                cut: self.cut / start_size[axis],
                middle,
                finish: (end_a.low[axis] - end.low[axis]) / end_size[axis],
            }),
            pair: self.pair,
            union: self.union,
            field: self.field,
            glass: self.glass,
            padding: self.padding,
            axis,
            cut: self.cut,
            end_cut: self.end_cut,
            cross_cut: self.cross_cut,
            rotation: self.rotation,
            flip_cross: self.flip_cross,
            spans: self.spans,
            minimum_heads: self.minimum_heads,
        };
        let phases = if self.rotation { 2 } else { 4 };
        let landed = path.quads(phases - 1, 1.0);
        let close = |x: Tile, y: Tile| {
            (x.low - y.low)
                .abs()
                .max(x.high - y.high)
                .abs()
                .max_element()
                < 1e-5
        };
        if !close(landed[0], end_a) || !close(landed[2], end_b) {
            return None;
        }
        let fits = (0..phases).all(|phase| {
            (0..=8_u8).all(|step| {
                let rectangles = path.quads(phase, f32::from(step) / 8.0);
                [0, 2].into_iter().all(|index| {
                    !path
                        .inset(rectangles[index])
                        .pixels()
                        .cmplt(path.minimum_heads[index / 2])
                        .any()
                })
            })
        });
        if !fits {
            return None;
        }
        let travels: [f32; 4] = std::array::from_fn(|phase| {
            if phase < phases {
                // Every other tile resizes too; an eased drift peaks at 1.5 times its mean.
                let drift = (path.drift(phase, 1.0) - path.drift(phase, 0.0)).abs();
                let pixels = drift * reach * framing::VIEWPORT * 0.5;
                path.phase_travel(phase).max(1.5 * pixels.max_element())
            } else {
                0.0
            }
        });
        path.spans = super::super::timing::split(self.duration(), travels);
        Some(path)
    }

    fn frame(&self, mut tick: usize) -> [Tile; 4] {
        for (phase, &span) in self.spans.iter().enumerate() {
            if tick < span {
                return self.quads(phase, super::super::timing::progress(tick, span));
            }
            tick -= span;
        }
        self.quads(if self.rotation { 1 } else { 3 }, 1.0)
    }

    fn inset(&self, cell: Tile) -> Tile {
        moving_glass(cell, self.field, self.glass, self.padding)
    }

    pub(super) fn trails(&self, tick: usize) -> Vec<(usize, Tile)> {
        if tick == 0 || tick >= self.duration() {
            return Vec::new();
        }
        let cells = self.frame(tick);
        self.pair
            .iter()
            .enumerate()
            .filter_map(|(index, &repository)| {
                let raw_head = cells[index * 2];
                let head = self.inset(raw_head);
                let raw = cells[index * 2 + 1];
                if !raw.high.cmpgt(raw.low).all() {
                    return None;
                }
                let mut tail = self.inset(raw);
                for axis in 0..2 {
                    let cross = 1 - axis;
                    if raw.high[cross].min(raw_head.high[cross])
                        <= raw.low[cross].max(raw_head.low[cross])
                    {
                        continue;
                    }
                    if (raw.high[axis] - raw_head.low[axis]).abs() < 1e-6 {
                        tail.high[axis] = head.low[axis];
                    } else if (raw.low[axis] - raw_head.high[axis]).abs() < 1e-6 {
                        tail.low[axis] = head.high[axis];
                    } else {
                        continue;
                    }
                    let shift = 0.0_f32
                        .max(head.low[cross] - tail.low[cross])
                        .min(head.high[cross] - tail.high[cross]);
                    tail.low[cross] += shift;
                    tail.high[cross] += shift;
                }
                (tail.high.cmpgt(tail.low).all()).then_some((repository, tail))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::geometry::glass_in_cell;
    use super::*;

    fn from_cells(cells: &[[f64; 4]]) -> Layout {
        Layout {
            minimum_heads: std::sync::Arc::default(),
            columns: Vec::new(),
            gutters: cells
                .iter()
                .map(|r| {
                    Some(
                        Rect {
                            low: DVec2::new(r[0], r[1]),
                            high: DVec2::new(r[2], r[3]),
                        }
                        .tile(),
                    )
                })
                .collect(),
            tiles: cells
                .iter()
                .map(|r| {
                    Some(
                        Rect {
                            low: DVec2::new(r[0] + 2.0, r[1] + 2.0),
                            high: DVec2::new(r[2] - 2.0, r[3] - 2.0),
                        }
                        .tile(),
                    )
                })
                .collect(),
        }
    }

    fn assert_disjoint(cells: &[Tile]) {
        for (index, cell) in cells.iter().enumerate() {
            for other in &cells[..index] {
                assert!(
                    (cell.high.min(other.high) - cell.low.max(other.low)).min_element()
                        <= 1e-6
                );
            }
        }
    }

    fn certify(swap: &Swap) {
        let mut previous = swap.sample(0);
        for tick in 0..=swap.duration() {
            let frame = swap.sample(tick);
            assert!(edge_travel(&previous, &frame) <= jump_px());
            for path in &swap.paths {
                let cells = path.frame(tick);
                assert!(
                    (cells.iter().map(|cell| cell.area()).sum::<f32>()
                        - path.union.area())
                    .abs()
                        < 1e-6
                );
                assert_disjoint(&cells);
            }
            assert!(
                frame
                    .tiles
                    .iter()
                    .flatten()
                    .all(|tile| tile.pixels().min_element() >= 16.0)
            );
            previous = frame;
        }
        assert_eq!(previous.tiles, swap.target.tiles);
    }

    #[test]
    fn thin_rolling_tails_cover_the_field_outside_configured_gutters() {
        let from = from_cells(&[[0.0, 0.0, 240.0, 360.0], [240.0, 0.0, 480.0, 360.0]]);
        let swap =
            Swap::plan(&from, &from.swapped(0, 1), Space::new(4.0, 1.0)).unwrap();
        let field = Rect {
            low: DVec2::ZERO,
            high: DVec2::new(480.0, 360.0),
        };
        for tick in 0..=swap.duration() {
            let frame = swap.sample(tick);
            let rectangles: Vec<_> = frame
                .tiles
                .iter()
                .flatten()
                .copied()
                .chain(swap.trails(tick).into_iter().map(|(_, tail)| tail))
                .map(|tile| {
                    let rect = Rect::from_tile(tile);
                    Rect {
                        low: rect.low - DVec2::splat(2.0),
                        high: rect.high + DVec2::splat(2.0),
                    }
                    .tile()
                })
                .collect();
            assert!(
                super::super::coverage::uncovered(field.tile(), &rectangles) < 1e-6,
                "uncovered glass at {tick}"
            );
        }
    }

    fn tail_is_attached(head: Tile, tail: Tile) -> bool {
        (0..2).any(|axis| {
            let cross = 1 - axis;
            let length = head.high[cross].min(tail.high[cross])
                - head.low[cross].max(tail.low[cross]);
            length > 0.0
                && tail.low[cross] >= head.low[cross] - 1e-6
                && tail.high[cross] <= head.high[cross] + 1e-6
                && ((head.high[axis] - tail.low[axis]).abs() < 1e-6
                    || (tail.high[axis] - head.low[axis]).abs() < 1e-6)
        })
    }

    #[test]
    fn rolling_tail_changes_direction_at_its_own_head_corner() {
        for cells in [
            [[0.0, 0.0, 240.0, 360.0], [240.0, 0.0, 480.0, 360.0]],
            [[0.0, 0.0, 360.0, 240.0], [0.0, 240.0, 360.0, 480.0]],
        ] {
            let from = from_cells(&cells);
            let swap =
                Swap::plan(&from, &from.swapped(0, 1), Space::new(4.0, 1.0)).unwrap();
            let path = &swap.paths[0];
            let outgoing = path.quads(1, 1.0);
            let incoming = path.quads(2, 0.0);
            for index in [1, 3] {
                assert!(
                    outgoing[index].corners().iter().any(|a| {
                        incoming[index]
                            .corners()
                            .iter()
                            .any(|b| a.distance(*b) < 1e-6)
                    }),
                    "tail {index} jumps to the opposite end of its head"
                );
            }
            for tick in 0..=swap.duration() {
                let frame = swap.sample(tick);
                for (id, tail) in swap.trails(tick) {
                    let head = frame.tiles[id].unwrap();
                    assert!(
                        tail_is_attached(head, tail),
                        "detached tail for {id} at {tick}"
                    );
                }
            }
        }
    }

    #[test]
    fn changing_the_final_cut_preserves_unequal_tile_areas() {
        let from = from_cells(&[[0.0, 0.0, 200.0, 360.0], [200.0, 0.0, 480.0, 360.0]]);
        let target =
            from_cells(&[[280.0, 0.0, 480.0, 360.0], [0.0, 0.0, 280.0, 360.0]]);
        let swap = Swap::plan(&from, &target, Space::new(4.0, 1.0)).unwrap();
        certify(&swap);
        for (a, b) in from.tiles.iter().zip(&target.tiles) {
            assert!((a.unwrap().area() - b.unwrap().area()).abs() < 1e-6);
        }
    }

    #[test]
    fn perpendicular_rows_stop_after_the_first_half_of_an_exchange() {
        let from = from_cells(&[[0.0, 0.0, 240.0, 360.0], [240.0, 0.0, 480.0, 360.0]]);
        let target =
            from_cells(&[[0.0, 0.0, 480.0, 180.0], [0.0, 180.0, 480.0, 360.0]]);
        let swap = Swap::plan(&from, &target, Space::new(4.0, 1.0)).unwrap();
        assert!(swap.paths[0].rotation);
        certify(&swap);
    }

    #[test]
    fn a_row_rotation_keeps_the_downward_snake_order() {
        let from = from_cells(&[[0.0, 0.0, 240.0, 360.0], [240.0, 0.0, 480.0, 360.0]]);
        let target =
            from_cells(&[[0.0, 180.0, 480.0, 360.0], [0.0, 0.0, 480.0, 180.0]]);
        let swap = Swap::plan(&from, &target, Space::new(4.0, 1.0)).unwrap();
        certify(&swap);
    }

    #[test]
    fn disjoint_pairs_finish_in_one_round() {
        let from = from_cells(&[
            [0.0, 0.0, 240.0, 360.0],
            [240.0, 0.0, 480.0, 360.0],
            [0.0, 360.0, 240.0, 720.0],
            [240.0, 360.0, 480.0, 720.0],
        ]);
        let target = from.swapped(0, 1).swapped(2, 3);
        let swap = Swap::parallel(
            &from,
            &target,
            &[[0, 1], [2, 3]],
            Space::new(4.0, 1.0),
            Move::Swap,
        )
        .unwrap();
        assert_eq!(swap.duration(), swap.paths[0].duration());
        assert_eq!(swap.repositories().len(), 4);
        certify(&swap);
        assert!(
            Swap::parallel(
                &from,
                &target,
                &[[0, 1], [1, 2]],
                Space::new(4.0, 1.0),
                Move::Swap
            )
            .is_none()
        );
    }

    fn layout() -> Layout {
        let cells = [0.0, 240.0, 480.0].map(|x| Rect {
            low: DVec2::new(x, 0.0),
            high: DVec2::new(x + 240.0, 240.0),
        });
        Layout {
            columns: Vec::new(),
            tiles: cells
                .iter()
                .map(|r| {
                    Some(
                        Rect {
                            low: r.low + DVec2::splat(2.0),
                            high: r.high - DVec2::splat(2.0),
                        }
                        .tile(),
                    )
                })
                .collect(),
            gutters: cells.iter().map(|r| Some(r.tile())).collect(),
            minimum_heads: std::sync::Arc::default(),
        }
    }

    #[test]
    fn phases_share_the_swap_duration_by_travel() {
        let from = from_cells(&[[0.0, 0.0, 240.0, 48.0], [240.0, 0.0, 480.0, 48.0]]);
        let swap =
            Swap::plan(&from, &from.swapped(0, 1), Space::new(4.0, 1.0)).unwrap();
        let path = &swap.paths[0];
        let travel: Vec<_> = (0..4).map(|phase| path.phase_travel(phase)).collect();
        assert!((travel[0] - 24.0).abs() < 1e-3, "{travel:?}");
        assert_eq!(path.spans, [4, 26, 26, 4]);
        assert_eq!(
            swap.duration(),
            Space::new(4.0, 1.0).motion.speed.ticks(Move::Swap)
        );
        certify(&swap);
    }

    #[test]
    fn pair_covers_its_union_and_leaves_the_outsider_fixed() {
        let from = layout();
        let mut target = from.clone();
        target.tiles.swap(0, 1);
        target.gutters.swap(0, 1);
        let swap = Swap::plan(&from, &target, Space::new(4.0, 1.0)).unwrap();
        let mut previous = swap.sample(0);
        for tick in 1..=swap.duration() {
            let frame = swap.sample(tick);
            assert_eq!(frame.tiles[2], from.tiles[2]);
            assert!(edge_travel(&previous, &frame) <= jump_px());
            assert!(
                frame
                    .tiles
                    .iter()
                    .flatten()
                    .all(|t| t.pixels().min_element() >= 16.0)
            );
            let cells = swap.paths[0].frame(tick);
            let covered: f32 = cells.iter().map(|r| r.area()).sum();
            assert!((covered - swap.paths[0].union.area()).abs() < 1e-6);
            for (i, a) in cells.iter().enumerate() {
                for b in &cells[..i] {
                    assert!(
                        (a.high.min(b.high) - a.low.max(b.low)).min_element() <= 1e-6
                    );
                }
            }
            previous = frame;
        }
        assert_eq!(previous.tiles, target.tiles);
        assert!(!swap.contains(2));
        assert_eq!(swap.trails(swap.duration() / 3).len(), 2);
    }

    #[test]
    fn unequal_vertical_pair_keeps_rendered_quads_disjoint() {
        let cells = [(0.0, 200.0), (200.0, 440.0)].map(|(low, high)| Rect {
            low: DVec2::new(0.0, low),
            high: DVec2::new(320.0, high),
        });
        let field = Rect {
            low: DVec2::ZERO,
            high: DVec2::new(320.0, 440.0),
        }
        .tile();
        let from = Layout {
            columns: Vec::new(),
            minimum_heads: std::sync::Arc::default(),
            tiles: cells
                .iter()
                .map(|cell| {
                    Some(glass_in_cell(
                        cell.tile(),
                        field,
                        field,
                        Vec2::splat(4.0) / framing::VIEWPORT,
                    ))
                })
                .collect(),
            gutters: cells.iter().map(|cell| Some(cell.tile())).collect(),
        };
        let mut target = from.clone();
        target.tiles.swap(0, 1);
        target.gutters.swap(0, 1);
        let swap = Swap::plan(&from, &target, Space::new(4.0, 1.0)).unwrap();
        let mut previous = from.clone();
        for tick in 1..=swap.duration() {
            let frame = swap.sample(tick);
            assert!(edge_travel(&previous, &frame) <= jump_px());
            let quads: Vec<_> = frame
                .tiles
                .iter()
                .flatten()
                .copied()
                .chain(swap.trails(tick).into_iter().map(|(_, tail)| tail))
                .collect();
            for (i, quad) in quads.iter().enumerate() {
                assert!(quad.low.cmpge(field.low).all());
                assert!(quad.high.cmple(field.high).all());
                for other in &quads[..i] {
                    assert!(
                        (quad.high.min(other.high) - quad.low.max(other.low))
                            .min_element()
                            <= 1e-6
                    );
                }
            }
            previous = frame;
        }
        assert_eq!(previous.tiles, target.tiles);
    }

    #[test]
    fn rejects_a_nonadjacent_pair_and_a_whole_field_permutation() {
        let from = layout();
        let mut target = from.clone();
        target.tiles.swap(0, 2);
        target.gutters.swap(0, 2);
        assert!(Swap::plan(&from, &target, Space::new(4.0, 1.0)).is_none());
        target = from.clone();
        target.tiles.rotate_left(1);
        target.gutters.rotate_left(1);
        assert!(Swap::plan(&from, &target, Space::new(4.0, 1.0)).is_none());
    }
}
