//! Presses a legal drawing together a little at a time.
use super::{
    cells::{self, Cell},
    geometry::{Nearby, OWN_SHARE, Topology},
    minimise::{Pose, minimise},
};
use glam::DVec2;
use num_traits::ToPrimitive;
use std::{
    cell::RefCell,
    f64::consts::{PI, TAU},
    time::Instant,
};

/// How far a site may go, in slots, before the pairs near each other are found again.
const SKIN: f64 = 1.0;
/// The room between a file and an edge that is not its directory's, in slots.
const EDGE: f64 = 0.12;

/// A repeatable stream of numbers from -1, inclusive, to 1, exclusive.
pub(super) struct Random(pub(super) u64);

impl Random {
    pub(super) fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        let bits = ((z ^ (z >> 31)) >> 40).to_f64().expect("a few bits");
        bits / f64::from(1_u32 << 23) - 1.0
    }

    pub(super) fn point(&mut self) -> DVec2 {
        DVec2::new(self.next(), self.next())
    }
}

/// The least angle, in radians, between two branches of a directory.
const LEAST: f64 = 0.009;

struct Turn {
    site: usize,
    from: usize,
    to: usize,
    first: DVec2,
    second: DVec2,
    span: f64,
}

impl Turn {
    /// Whether the branches, now along `first` and `second`, are plainly farther apart
    /// than they need be, which is cheaper to tell than by how much.
    fn open(&self, first: DVec2, second: DVec2) -> bool {
        // Neither has turned by a quarter, so together they lost less than a half turn.
        self.first.dot(first) > 0.0
            && self.second.dot(second) > 0.0
            && (self.span > PI + LEAST || {
                let across = first.perp_dot(second);
                across > 0.0
                    && across * across
                        > LEAST
                            * LEAST
                            * first.length_squared()
                            * second.length_squared()
            })
    }

    fn penalty(&self, sites: &[DVec2], gradient: &mut [DVec2]) -> f64 {
        let first = sites[self.from] - sites[self.site];
        let second = sites[self.to] - sites[self.site];
        if self.open(first, second) {
            return 0.0;
        }
        let angle =
            self.span + self.second.angle_to(second) - self.first.angle_to(first);
        let gap = (angle - LEAST).min(0.0);
        let torque = 32.0 * gap;
        let a = torque * first.perp() / (first.length_squared() + 1e-12);
        let b = torque * second.perp() / (second.length_squared() + 1e-12);
        gradient[self.from] -= a;
        gradient[self.to] += b;
        gradient[self.site] += a - b;
        torque * gap
    }
}

fn turns(tree: &Topology<'_>, sites: &[DVec2]) -> Vec<Turn> {
    let mut turns = Vec::new();
    for site in 0..sites.len() {
        let ring: Vec<_> = tree.neighbours(site).collect();
        if ring.len() < 3 {
            continue;
        }
        for (index, &from) in ring.iter().enumerate() {
            let to = ring[(index + 1) % ring.len()];
            let first = sites[from] - sites[site];
            let second = sites[to] - sites[site];
            turns.push(Turn {
                site,
                from,
                to,
                first,
                second,
                span: first.angle_to(second).rem_euclid(TAU),
            });
        }
    }
    turns
}

struct Cost<'a> {
    radii: &'a [f64],
    aspect: DVec2,
    turns: Vec<Turn>,
    cells: Option<&'a [Cell]>,
}

impl Cost<'_> {
    /// What directories pay for reaching out of a box of the pose's height, over each
    /// other's share of the way and over edges, by the pairs in `near`.
    fn of(&self, near: &Nearby, pose: &Pose, gradient: &mut Pose) -> f64 {
        let sites = &pose.sites;
        let g = &mut gradient.sites;
        gradient.height = 0.0;
        let bounds = self.aspect * pose.height * 0.5;
        let mut sum = 0.0;
        for (i, &p) in sites.iter().enumerate() {
            let (low, high) = self.cells.map_or_else(
                || (DVec2::splat(-self.radii[i]), DVec2::splat(self.radii[i])),
                |cells| (cells[i].low, cells[i].high),
            );
            let low = (p + low + bounds).min(DVec2::ZERO);
            let high = (p + high - bounds).max(DVec2::ZERO);
            g[i] = low + high;
            sum += low.length_squared() + high.length_squared();
        }
        for &(i, j) in &near.pairs {
            sum += self.pair(sites, g, i, j);
        }
        for &(k, a, b) in &near.edges {
            sum += match self.cells {
                Some(cells) => cell_by_edge(sites, g, &cells[k], [k, a, b]),
                None => disc_by_edge(sites, g, self.radii[k], [k, a, b]),
            };
        }
        for turn in &self.turns {
            sum += turn.penalty(sites, g);
        }
        0.5 * sum
    }

    fn pair(&self, sites: &[DVec2], g: &mut [DVec2], i: usize, j: usize) -> f64 {
        let delta = sites[j] - sites[i];
        let d = delta.length() + 1.0e-13;
        let unit = delta / d;
        let Some(cells) = self.cells else {
            // The larger disc of a pair comes first and needs the most room.
            let gap = (d - self.radii[i] / OWN_SHARE).min(0.0);
            g[i] -= gap * unit;
            g[j] += gap * unit;
            return gap * gap;
        };
        let mut sum = 0.0;
        for (cell, unit, side) in [(&cells[i], unit, 1.0), (&cells[j], -unit, -1.0)] {
            if OWN_SHARE * d >= cell.radius {
                continue;
            }
            let edge = cell.edge(unit);
            let projection = edge.dot(unit);
            let gap = (OWN_SHARE * d - projection).min(0.0);
            let force =
                side * gap * (OWN_SHARE * unit - (edge - unit * projection) / d);
            g[i] -= force;
            g[j] += force;
            sum += gap * gap;
        }
        sum
    }
}

/// What edge `a` to `b` pays for passing within `clear` of site `k`.
fn disc_by_edge(
    sites: &[DVec2],
    g: &mut [DVec2],
    clear: f64,
    [k, a, b]: [usize; 3],
) -> f64 {
    let delta = sites[b] - sites[a];
    let length = delta.length();
    let unit = delta / (length + 1e-13);
    let relative = sites[k] - sites[a];
    let along = relative.dot(unit);
    let across = relative.dot(unit.perp());
    let error = across.abs() - clear;
    if along <= 0.0 || along >= length || error >= 0.0 {
        return 0.0;
    }
    let force = unit.perp() * across.signum() * error;
    let part = along / length;
    g[k] += force;
    g[a] -= force * (1.0 - part);
    g[b] -= force * part;
    error * error
}

/// The same for the files of `cell`.
fn cell_by_edge(
    sites: &[DVec2],
    g: &mut [DVec2],
    cell: &Cell,
    [k, a, b]: [usize; 3],
) -> f64 {
    let delta = sites[b] - sites[a];
    let length = delta.length().max(1e-12);
    let unit = delta / length;
    let relative = sites[k] - sites[a];
    let along = relative.dot(unit);
    let distance = relative.dot(unit.perp());
    if along <= 0.0 || along >= length || distance.abs() >= cell.radius + EDGE {
        return 0.0;
    }
    let facing = unit.perp() * distance.signum();
    let point = relative + cell.edge(-facing);
    let gap = (point.dot(facing) - EDGE).min(0.0);
    let fraction = point.dot(unit) / length;
    let force = facing * gap;
    g[k] += force;
    g[a] -= (1.0 - fraction) * force;
    g[b] -= fraction * force;
    gap * gap
}

/// How finely a drawing is pressed: the shares of its size between which each step stays.
#[derive(Clone, Copy)]
pub(super) struct Steps {
    least: f64,
    most: f64,
}

pub(super) const COARSE: Steps = Steps {
    least: 0.03,
    most: 0.2,
};
pub(super) const FINE: Steps = Steps {
    least: 0.002,
    most: 0.3,
};

/// A drawing whose directories stand clear as discs of `radii`, or as the cells they
/// have.
struct Drawing {
    sites: Vec<DVec2>,
    cells: Option<Vec<Cell>>,
    height: f64,
}

/// What a drawing is pressed for: a box as wide to its height as `aspect`.
pub(super) struct Press<'a> {
    pub(super) tree: &'a Topology<'a>,
    pub(super) radii: &'a [f64],
    pub(super) aspect: DVec2,
    pub(super) deadline: Option<Instant>,
}

impl Press<'_> {
    /// `sites` pressed together as discs.
    pub(super) fn discs(
        &self,
        mut sites: Vec<DVec2>,
        steps: Steps,
        random: &mut Random,
    ) -> Vec<DVec2> {
        let need = |i: usize, normal: DVec2, _| self.radii[i] * normal.length();
        let factor = self.tree.parting(&sites, self.radii, 0.0, need).max(1.0);
        for p in &mut sites {
            *p *= factor;
        }
        self.pressed(sites, None, &[], steps, random).sites
    }

    /// `sites` pressed together with the files where they stand best. `measure` gives the
    /// factor that makes a drawing legal and hears of the first and the last.
    pub(super) fn files(
        &self,
        mut sites: Vec<DVec2>,
        counts: &[usize],
        random: &mut Random,
        mut measure: impl FnMut(&[DVec2], &[Cell]) -> f64,
    ) {
        let packed: Vec<_> = counts.iter().map(|&n| Cell::packed(n)).collect();
        let factor = measure(&sites, &packed);
        for p in &mut sites {
            *p *= factor;
        }
        let last = self.pressed(sites, Some(packed), counts, FINE, random);
        measure(&last.sites, last.cells.as_deref().expect("placed files"));
    }

    fn height(&self, sites: &[DVec2], cells: Option<&[Cell]>) -> (DVec2, DVec2, f64) {
        let (low, high) = cells.map_or_else(
            || {
                sites.iter().zip(self.radii).fold(
                    (DVec2::INFINITY, DVec2::NEG_INFINITY),
                    |(low, high), (&p, &r)| (low.min(p - r), high.max(p + r)),
                )
            },
            |cells| cells::bounds(sites, cells),
        );
        (low, high, ((high - low) / self.aspect).max_element())
    }

    /// The factor that parts the discs, at least one.
    fn parted(&self, normals: &[Vec<DVec2>]) -> f64 {
        let need = normals.iter().zip(self.radii);
        need.flat_map(|(normals, r)| normals.iter().map(move |n| n.length() * r))
            .fold(1.0, f64::max)
    }

    /// Shrinks the box of a legal drawing for as long as what gives way fits, taking
    /// longer steps while that works and shorter ones once it does not.
    fn pressed(
        &self,
        sites: Vec<DVec2>,
        cells: Option<Vec<Cell>>,
        counts: &[usize],
        Steps { least, most }: Steps,
        random: &mut Random,
    ) -> Drawing {
        let height = self.height(&sites, cells.as_deref()).2;
        let mut drawing = Drawing {
            sites,
            cells,
            height,
        };
        let mut step = 0.04;
        while step > least && !super::expired(self.deadline) {
            if let Some(next) = self.shrunk(&drawing, counts, step, random) {
                drawing = next;
                step = f64::min(step * 1.3, most);
            } else {
                step *= 0.6;
            }
        }
        drawing
    }

    /// `drawing` in a box smaller by the share `step`, or at least by a part of that.
    fn shrunk(
        &self,
        drawing: &Drawing,
        counts: &[usize],
        step: f64,
        random: &mut Random,
    ) -> Option<Drawing> {
        const NUDGE: f64 = 0.2;
        const ROUNDS: usize = 4;
        let cells = drawing.cells.as_deref();
        let (low, high, _) = self.height(&drawing.sites, cells);
        let aim = drawing.height * (1.0 - step);
        let stretch = (self.aspect * aim / (high - low)).min(DVec2::splat(1.0 + step));
        let middle = low.midpoint(high);
        let place = |&p: &DVec2| (p - middle) * stretch;
        let from: Vec<_> = drawing.sites.iter().map(place).collect();
        let reach: Vec<_> = cells.map_or_else(
            || self.radii.to_vec(),
            |cells| cells.iter().map(|cell| cell.radius + EDGE).collect(),
        );
        // Directories pressed in a straight line need a nudge to give way.
        let mut to: Vec<_> = from.iter().map(|&p| p + random.point() * NUDGE).collect();
        let near = Nearby::new(self.tree, &from, &reach, SKIN);
        let nudged = self.tree.mended(&near, &from, &mut to);
        let mut pose = Pose {
            sites: if nudged { to } else { from },
            height: aim,
        };
        // The nudge has used up some of the room to move that `near` allows.
        let mut near = Nearby::new(self.tree, &pose.sites, &reach, SKIN);
        for _ in 0..ROUNDS {
            self.relax(&mut pose, cells, &reach, near);
            if super::expired(self.deadline) {
                return None;
            }
            near = Nearby::new(self.tree, &pose.sites, &reach, SKIN);
            let normals = cells::normals(&near, &pose.sites);
            let (cells, factor) = if cells.is_some() {
                let reach: Vec<_> = reach.iter().map(|r| r + SKIN).collect();
                let extent = self.aspect * pose.height * 0.5;
                let seated = cells::seat(
                    &normals,
                    &pose.sites,
                    counts,
                    &reach,
                    extent,
                    self.deadline,
                )?;
                let factor = cells::clearing(&normals, &seated);
                (Some(seated), factor)
            } else {
                (None, self.parted(&normals))
            };
            let sites: Vec<_> = pose.sites.iter().map(|&p| p * factor).collect();
            let height = self.height(&sites, cells.as_deref()).2;
            if height < drawing.height * (1.0 - 0.1 * step) {
                return Some(Drawing {
                    sites,
                    cells,
                    height,
                });
            }
        }
        None
    }

    /// Moves the sites apart where they press on each other, no edge crossing another.
    /// `near` must hold for `pose`.
    fn relax(
        &self,
        pose: &mut Pose,
        cells: Option<&[Cell]>,
        reach: &[f64],
        near: Nearby,
    ) {
        const ITERATIONS: usize = 20;
        let cost = Cost {
            radii: self.radii,
            aspect: self.aspect,
            turns: turns(self.tree, &pose.sites),
            cells,
        };
        let near = RefCell::new(near);
        let mend = |from: &Pose, to: &mut Pose| {
            if !near.borrow().holds(&to.sites) {
                let mut ways = from.sites.iter().zip(&to.sites);
                if ways.any(|(a, b)| a.distance_squared(*b) > SKIN * SKIN) {
                    return false;
                }
                near.replace(Nearby::new(self.tree, &from.sites, reach, SKIN));
            }
            self.tree.mended(&near.borrow(), &from.sites, &mut to.sites)
        };
        minimise(pose, ITERATIONS, self.deadline, mend, |pose, gradient| {
            cost.of(&near.borrow(), pose, gradient)
        });
    }
}

#[cfg(test)]
#[test]
fn branches_told_to_be_open_have_the_angle_they_need() {
    let mut random = Random(7);
    let mut open = 0;
    for _ in 0..2_000 {
        let (first, second) = (random.point(), random.point());
        let [a, b] = [first, second].map(|p| p + random.point());
        let turn = Turn {
            site: 0,
            from: 1,
            to: 2,
            first,
            second,
            span: first.angle_to(second).rem_euclid(TAU),
        };
        if turn.open(a, b) {
            open += 1;
            assert!(turn.span + second.angle_to(b) - first.angle_to(a) > LEAST);
        }
    }
    assert!(open > 500, "only {open} pairs of branches were open");
}
