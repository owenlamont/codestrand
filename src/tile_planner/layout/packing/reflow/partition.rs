use super::{Layout, swap::Rect};

pub(super) fn admits_window(
    from: &Layout,
    to: &Layout,
    live: &[Vec<f32>],
    gap: f32,
) -> bool {
    admits_members(from, to, live, None, gap)
}

pub(super) fn admits_members(
    from: &Layout,
    to: &Layout,
    live: &[Vec<f32>],
    members: Option<&[usize]>,
    gap: f32,
) -> bool {
    Window::new(from, live, gap).is_some_and(|window| window.admits(to, members))
}

pub(super) struct Window {
    active: Vec<usize>,
    history: Vec<Vec<f64>>,
    growth: Vec<f64>,
}

impl Window {
    pub(super) fn new(from: &Layout, live: &[Vec<f32>], gap: f32) -> Option<Self> {
        let active: Vec<_> = from
            .tiles
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.map(|_| i))
            .collect();
        let growth = growth_shares(from, &active, live);
        let history = entitlements(from, live, &active, f64::from(gap))?;
        Some(Self {
            active,
            history,
            growth,
        })
    }

    pub(super) fn admits(&self, to: &Layout, members: Option<&[usize]>) -> bool {
        let after = to
            .tiles
            .iter()
            .flatten()
            .map(|t| f64::from(t.area()))
            .sum::<f64>();
        let pixels =
            f64::from(crate::tile_planner::model::framing::VIEWPORT.element_product());
        let minimum = f64::from(super::super::MIN_TILE_SIDE_PX).powi(2);
        let Some(bounds) =
            Bounds::new(&self.history, &self.growth, after * pixels, minimum)
        else {
            return false;
        };
        self.active.iter().zip(bounds.lower).zip(bounds.upper).all(
            |((&i, lower), upper)| {
                if members.is_some_and(|members| !members.contains(&i)) {
                    return true;
                }
                let Some(b) = to.tiles[i] else {
                    return false;
                };
                let lower = lower / pixels / after;
                let upper = upper / pixels / after;
                let share = f64::from(b.area()) / after;
                share + 1e-6 >= lower && share <= upper + 1e-6
            },
        )
    }
}

fn counts(live: &[Vec<f32>], active: &[usize]) -> Vec<Vec<f64>> {
    let mut rows: Vec<_> = live
        .iter()
        .map(|row| active.iter().map(|&i| f64::from(row[i])).collect())
        .collect();
    rows.dedup();
    rows
}

fn entitlements(
    from: &Layout,
    live: &[Vec<f32>],
    active: &[usize],
    gap: f64,
) -> Option<Vec<Vec<f64>>> {
    let field = Rect::from_tile(super::geometry::rectangle_bounds(&from.tiles)?);
    counts(live, active)
        .iter()
        .map(|row| super::entitlement::shares(field.high - field.low, gap, row))
        .collect()
}

fn shares(weights: &[f64], total: f64, minimum: f64) -> Vec<f64> {
    let mut result = vec![0.0; weights.len()];
    let mut free: Vec<_> = (0..weights.len()).collect();
    let mut available = total;
    while !free.is_empty() {
        let unit = available / free.iter().map(|&i| weights[i]).sum::<f64>();
        let mut pinned = false;
        free.retain(|&i| {
            result[i] = (unit * weights[i]).max(minimum);
            if result[i] <= minimum {
                available -= minimum;
                pinned = true;
                false
            } else {
                true
            }
        });
        if !pinned {
            break;
        }
    }
    result
}

struct Bounds {
    lower: Vec<f64>,
    upper: Vec<f64>,
}

impl Bounds {
    fn new(
        history: &[Vec<f64>],
        growth: &[f64],
        total: f64,
        minimum: f64,
    ) -> Option<Self> {
        let mut lower = vec![minimum; growth.len()];
        let mut upper = vec![total; growth.len()];
        if lower.iter().sum::<f64>() > total {
            return None;
        }
        for row in history {
            for ((low, high), fair) in lower
                .iter_mut()
                .zip(&mut upper)
                .zip(shares(row, total, minimum))
            {
                *low = low.max(0.8 * fair);
                *high = high.min(1.2 * fair);
            }
        }
        let available = total - lower.iter().sum::<f64>();
        if available < -1e-6
            || upper.iter().sum::<f64>() + 1e-6 < total
            || lower.iter().zip(&upper).any(|(low, high)| low > high)
        {
            return None;
        }
        let claims: Vec<_> = lower
            .iter()
            .zip(&upper)
            .zip(growth)
            .map(|((&low, &high), &share)| ((share * total).min(high) - low).max(0.0))
            .collect();
        let claimed = claims.iter().sum::<f64>();
        let fraction = if claimed > 0.0 {
            (available.max(0.0) / claimed).min(1.0)
        } else {
            1.0
        };
        for (low, claim) in lower.iter_mut().zip(claims) {
            *low += fraction * claim;
        }
        history.last()?;
        Some(Self { lower, upper })
    }
}

fn growth_shares(from: &Layout, active: &[usize], live: &[Vec<f32>]) -> Vec<f64> {
    let total = from
        .tiles
        .iter()
        .flatten()
        .map(|tile| f64::from(tile.area()))
        .sum::<f64>();
    active
        .iter()
        .map(|&index| {
            if live.windows(2).any(|rows| rows[1][index] > rows[0][index]) {
                f64::from(from.tiles[index].expect("active tile").area()) / total
            } else {
                0.0
            }
        })
        .collect()
}
