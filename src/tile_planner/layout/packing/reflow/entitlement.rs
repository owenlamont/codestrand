use std::{cell::RefCell, collections::VecDeque};

use super::swap::Rect;
use glam::DVec2;

const SEARCH_NODES: usize = 4_096;

fn small_partition(size: DVec2, gap: f64, fair: &[f64]) -> Vec<Vec<DVec2>> {
    if fair.len() == 1 {
        return vec![vec![size]];
    }
    if fair.len() != 2 {
        return Vec::new();
    }
    (0..2)
        .filter_map(|axis| {
            let span = size[1 - axis];
            let available = size[axis] - gap;
            let minimum = f64::from(super::super::MIN_TILE_SIDE_PX).max(span / 3.5);
            let maximum = span * 3.5;
            let low = minimum.max(available - maximum);
            let high = maximum.min(available - minimum);
            if span < f64::from(super::super::MIN_TILE_SIDE_PX) || low > high {
                return None;
            }
            let mut cut = (available * fair[0]).clamp(low, high);
            if low < high {
                if cut <= low {
                    cut = cut.next_up();
                }
                if cut >= high {
                    cut = cut.next_down();
                }
            }
            let mut a = size;
            let mut b = size;
            a[axis] = cut;
            b[axis] = available - cut;
            Some(vec![a, b])
        })
        .collect()
}

#[derive(Clone, PartialEq, Eq)]
struct Key(Vec<u64>);

#[derive(Clone)]
pub(super) struct Solution {
    pub shares: Vec<f64>,
    pub rectangles: Vec<Rect>,
}

type Entry = (Key, Option<Solution>);

thread_local! {
    static CACHE: RefCell<VecDeque<Entry>> = const { RefCell::new(VecDeque::new()) };
}

#[derive(Clone)]
enum Tree {
    Leaf(usize),
    Cut {
        axis: usize,
        fraction: f64,
        left: Box<Self>,
        right: Box<Self>,
    },
}

#[derive(Clone, Copy)]
enum Seed {
    Weighted,
    Balanced,
    Peel,
}

impl Tree {
    fn seed(ids: &[usize], weights: &[f64], size: DVec2, seed: Seed) -> Self {
        if ids.len() == 1 {
            return Self::Leaf(ids[0]);
        }
        let total: f64 = ids.iter().map(|&i| weights[i]).sum();
        let split = if matches!(seed, Seed::Peel) {
            1
        } else if matches!(seed, Seed::Balanced) {
            ids.len() / 2
        } else {
            (1..ids.len())
                .min_by(|&a, &b| {
                    let sum = |end| ids[..end].iter().map(|&i| weights[i]).sum::<f64>();
                    (sum(a) - total * 0.5)
                        .abs()
                        .total_cmp(&(sum(b) - total * 0.5).abs())
                })
                .expect("at least two leaves")
        };
        let fraction = if matches!(seed, Seed::Balanced) {
            f64::from(crate::tile_planner::model::count(split))
                / f64::from(crate::tile_planner::model::count(ids.len()))
        } else {
            ids[..split].iter().map(|&i| weights[i]).sum::<f64>() / total
        };
        let axis = usize::from(size.y > size.x);
        let mut a = size;
        let mut b = size;
        a[axis] *= fraction;
        b[axis] *= 1.0 - fraction;
        Self::Cut {
            axis,
            fraction,
            left: Box::new(Self::seed(&ids[..split], weights, a, seed)),
            right: Box::new(Self::seed(&ids[split..], weights, b, seed)),
        }
    }

    fn rectangles(&self, field: Rect, gap: f64, output: &mut [Rect]) {
        match self {
            Self::Leaf(id) => output[*id] = field,
            Self::Cut {
                axis,
                fraction,
                left,
                right,
            } => {
                let mut a = field;
                let mut b = field;
                a.high[*axis] = field.low[*axis]
                    + (field.high[*axis] - field.low[*axis] - gap) * fraction;
                b.low[*axis] = a.high[*axis] + gap;
                left.rectangles(a, gap, output);
                right.rectangles(b, gap, output);
            }
        }
    }

    fn cut_mut(&mut self, index: &mut usize) -> Option<(&mut usize, &mut f64)> {
        let Self::Cut {
            axis,
            fraction,
            left,
            right,
        } = self
        else {
            return None;
        };
        if *index == 0 {
            return Some((axis, fraction));
        }
        *index -= 1;
        left.cut_mut(index).or_else(|| right.cut_mut(index))
    }
}

struct Search<'a> {
    size: DVec2,
    gap: f64,
    fair: &'a [f64],
    nodes: usize,
    best: Option<((f64, f64), Solution)>,
}

impl Search<'_> {
    fn evaluate(&mut self, tree: &Tree) -> (f64, f64) {
        if self.nodes == SEARCH_NODES {
            return (f64::INFINITY, f64::INFINITY);
        }
        self.nodes += 1;
        let field = Rect {
            low: DVec2::ZERO,
            high: self.size,
        };
        let mut rectangles = vec![field; self.fair.len()];
        tree.rectangles(field, self.gap, &mut rectangles);
        self.consider(&rectangles)
    }

    fn consider(&mut self, rectangles: &[Rect]) -> (f64, f64) {
        let sizes: Vec<_> = rectangles.iter().map(|r| r.high - r.low).collect();
        if sizes.iter().any(|s| s.min_element() <= 0.0) {
            return (f64::INFINITY, f64::INFINITY);
        }
        let total: f64 = sizes.iter().map(|s| s.element_product()).sum();
        let shares: Vec<_> =
            sizes.iter().map(|s| s.element_product() / total).collect();
        let error = shares
            .iter()
            .zip(self.fair)
            .map(|(a, b)| (a / b - 1.0).abs())
            .fold(0.0, f64::max);
        let secondary = shares
            .iter()
            .zip(self.fair)
            .map(|(a, b)| (a / b - 1.0).powi(2))
            .sum();
        let score = (error, secondary);
        let violation = sizes
            .iter()
            .map(|s| {
                (16.0 / s.min_element() - 1.0)
                    .max(s.max_element() / (3.5 * s.min_element()) - 1.0)
                    .max(0.0)
            })
            .fold(0.0, f64::max);
        if violation == 0.0 && self.best.as_ref().is_none_or(|(old, _)| score < *old) {
            self.best = Some((
                score,
                Solution {
                    shares,
                    rectangles: rectangles.to_vec(),
                },
            ));
        }
        (error + violation * 10_000.0, secondary)
    }

    fn optimise(&mut self, mut tree: Tree, allowance: usize) {
        let end = (self.nodes + allowance).min(SEARCH_NODES);
        let mut cost = self.evaluate(&tree);
        let mut step = 0.125;
        while self.nodes < end
            && step > 1e-7
            && crate::tile_planner::budget::available()
        {
            let mut improved = false;
            for index in 0..self.fair.len().saturating_sub(1) {
                if !crate::tile_planner::budget::available() {
                    break;
                }
                improved |= self.optimise_cut(&mut tree, &mut cost, index, step, end);
            }
            if !improved {
                step *= 0.5;
            }
            if self.best.as_ref().is_some_and(|(score, _)| score.0 < 1e-7) {
                break;
            }
        }
    }

    fn improve(
        &mut self,
        tree: &mut Tree,
        cost: &mut (f64, f64),
        candidate: Tree,
    ) -> bool {
        let next = self.evaluate(&candidate);
        if next < *cost {
            *tree = candidate;
            *cost = next;
            true
        } else {
            false
        }
    }

    fn optimise_cut(
        &mut self,
        tree: &mut Tree,
        cost: &mut (f64, f64),
        index: usize,
        step: f64,
        end: usize,
    ) -> bool {
        let mut improved = false;
        if self.nodes < end {
            let mut candidate = tree.clone();
            let (axis, _) = candidate
                .cut_mut(&mut { index })
                .expect("internal cut index");
            *axis = 1 - *axis;
            improved |= self.improve(tree, cost, candidate);
        }
        for direction in [-1.0, 1.0] {
            if self.nodes >= end {
                break;
            }
            let mut candidate = tree.clone();
            let (_, fraction) = candidate
                .cut_mut(&mut { index })
                .expect("internal cut index");
            *fraction = (*fraction + direction * step).clamp(0.000_001, 0.999_999);
            improved |= self.improve(tree, cost, candidate);
        }
        improved
    }
}

pub(super) fn shares(size: DVec2, gap: f64, weights: &[f64]) -> Option<Vec<f64>> {
    solution(size, gap, weights).map(|result| result.shares)
}

pub(super) fn solution(size: DVec2, gap: f64, weights: &[f64]) -> Option<Solution> {
    if weights.is_empty() {
        return None;
    }
    let key = Key([size.x, size.y, gap]
        .into_iter()
        .chain(weights.iter().copied())
        .map(f64::to_bits)
        .collect());
    if let Some(result) = CACHE.with(|cache| {
        cache
            .borrow()
            .iter()
            .find(|(old, _)| *old == key)
            .map(|(_, value)| value.clone())
    }) {
        return result;
    }
    let result = search_solution(size, gap, weights);
    if !crate::tile_planner::budget::available() {
        return result;
    }
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() == SEARCH_NODES {
            cache.pop_front();
        }
        cache.push_back((key, result.clone()));
    });
    result
}

fn reference_shares(size: DVec2, weights: &[f64]) -> Option<Vec<f64>> {
    let total: f64 = weights.iter().sum();
    if weights.iter().any(|w| *w < 0.0 || !w.is_finite()) {
        return None;
    }
    let zero_share =
        f64::from(super::super::MIN_TILE_SIDE_PX).powi(2) / size.element_product();
    let zeros = f64::from(crate::tile_planner::model::count(
        weights.iter().filter(|w| **w == 0.0).count(),
    ));
    let available = 1.0 - zeros * zero_share;
    if available <= 0.0 {
        return None;
    }
    Some(
        weights
            .iter()
            .map(|w| {
                if total == 0.0 {
                    1.0 / f64::from(crate::tile_planner::model::count(weights.len()))
                } else if *w == 0.0 {
                    zero_share
                } else {
                    available * w / total
                }
            })
            .collect(),
    )
}

fn search_solution(size: DVec2, gap: f64, weights: &[f64]) -> Option<Solution> {
    let fair = reference_shares(size, weights)?;
    let mut order: Vec<_> = (0..weights.len()).collect();
    order.sort_by(|&a, &b| weights[b].total_cmp(&weights[a]).then(a.cmp(&b)));
    let mut search = Search {
        size,
        gap,
        fair: &fair,
        nodes: 0,
        best: None,
    };
    for sizes in small_partition(size, gap, &fair) {
        search.nodes += 1;
        let mut rectangles = vec![Rect {
            low: DVec2::ZERO,
            high: sizes[0],
        }];
        if sizes.len() == 2 {
            rectangles.push(Rect {
                low: size - sizes[1],
                high: size,
            });
        }
        search.consider(&rectangles);
    }
    if weights.len() > 2
        && let Some(rectangles) =
            super::reference_columns::proportional_rectangles(size, gap, &fair)
    {
        search.nodes += 64;
        search.consider(&rectangles);
    }
    if weights.len() > super::super::MAX_REBALANCE_TILES {
        eprintln!(
            "entitlement search skipped for {} repositories; proportional certificate only",
            weights.len()
        );
        return search.best.map(|(_, solution)| solution);
    }
    for reverse in [false, true] {
        if weights.len() <= 2
            || search
                .best
                .as_ref()
                .is_some_and(|(score, _)| score.0 < 1e-7)
        {
            break;
        }
        if reverse {
            order.reverse();
        }
        for seed in [Seed::Weighted, Seed::Balanced, Seed::Peel] {
            let tree = Tree::seed(&order, &fair, size, seed);
            search.optimise(tree, SEARCH_NODES / 6);
            if search
                .best
                .as_ref()
                .is_some_and(|(score, _)| score.0 < 1e-7)
            {
                break;
            }
        }
        if search
            .best
            .as_ref()
            .is_some_and(|(score, _)| score.0 < 1e-7)
        {
            break;
        }
    }
    if let Some(((deviation, _), _)) = &search.best {
        let proven = weights.len() <= 2 || *deviation < 1e-7;
        if !proven || *deviation > 0.2 {
            eprintln!(
                "density entitlement exception: weights={weights:?} size={size:?} gap={gap} nodes={} deviation={deviation} proven={proven}",
                search.nodes
            );
        }
    } else {
        eprintln!(
            "density entitlement search found no legal partition: weights={weights:?} size={size:?} gap={gap} nodes={}",
            search.nodes
        );
    }
    search.best.map(|(_, solution)| solution)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expired_search_does_not_replace_a_later_entitlement() {
        CACHE.with(|cache| cache.borrow_mut().clear());
        let size = DVec2::new(1232.0, 620.0);
        crate::tile_planner::budget::expired(|| {
            shares(size, 4.0, &[200.0, 20.0, 1.0, 1.0])
        });
        let result = shares(size, 4.0, &[200.0, 20.0, 1.0, 1.0]).unwrap();
        assert!(result[0] > 0.8);
    }

    #[test]
    fn infeasible_proportions_have_a_legal_slicing_entitlement() {
        let size = DVec2::new(1232.0, 620.0);
        let witness = solution(size, 4.0, &[200.0, 20.0, 1.0, 1.0]).unwrap();
        let result = witness.shares;
        assert!((result.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        assert!(result[1] > 1.2 * 20.0 / 222.0);
        assert!(result[0] > 0.8);
        for (index, rectangle) in witness.rectangles.iter().enumerate() {
            let sides = rectangle.high - rectangle.low;
            assert!(rectangle.low.cmpge(DVec2::ZERO).all());
            assert!(rectangle.high.cmple(size).all());
            assert!(sides.min_element() >= 16.0);
            assert!(sides.max_element() <= 3.5 * sides.min_element());
            for other in &witness.rectangles[..index] {
                let overlap =
                    rectangle.high.min(other.high) - rectangle.low.max(other.low);
                assert!(overlap.min_element() <= 0.0);
            }
        }
    }

    #[test]
    fn exact_fair_witness_stays_fair() {
        let result = shares(DVec2::new(100.0, 100.0), 4.0, &[1.0; 4]).unwrap();
        assert!(result.iter().all(|share| (share - 0.25).abs() < 1e-7));
    }

    #[test]
    fn too_small_field_has_no_entitlement() {
        assert!(shares(DVec2::splat(16.0), 4.0, &[1.0; 2]).is_none());
    }
}
