use super::super::{MIN_TILE_SIDE_PX, TILE_SPAN_EPSILON_PX, minimum_tile_span};
use super::{Layout, Tile, connected, retirement::best_slide};
use crate::{
    layout::packing::{Packing, Space},
    model::{count, framing, geometric_floor},
};
pub(in crate::layout::packing) fn bands(
    mut space: Space,
    weights: &[f32],
    births: &[usize],
) -> anyhow::Result<(Layout, Space)> {
    use super::super::FIELD_GROWTH_STEP;

    let mut active: Vec<_> = births
        .iter()
        .enumerate()
        .filter_map(|(repo, &birth)| (birth != usize::MAX).then_some(repo))
        .collect();
    if active.is_empty() {
        active.push(0);
    }
    loop {
        if let Some(layout) = band_layout(space, weights, &active) {
            return Ok((layout, space));
        }
        space.growth *= FIELD_GROWTH_STEP;
        anyhow::ensure!(
            space
                .field(framing::MARGIN)
                .pixels()
                .length_squared()
                .is_finite(),
            "repository field dimensions exceed finite layout arithmetic"
        );
    }
}

fn band_layout(space: Space, weights: &[f32], active: &[usize]) -> Option<Layout> {
    use super::super::log_density_error;
    let total = active
        .iter()
        .map(|&repo| weights[repo].max(1.0))
        .sum::<f32>();
    let mut best = None;
    let mut best_cost = f32::INFINITY;
    for axis in 0..2 {
        let centre = active.len().isqrt();
        let mut choices = [
            1,
            centre.saturating_sub(1).max(1),
            centre,
            (centre + 1).min(active.len()),
        ];
        choices.sort_unstable();
        for (i, &bands) in choices.iter().enumerate() {
            if i > 0 && choices[i - 1] == bands {
                continue;
            }
            let Some(layout) = build_bands(space, weights, active, axis, bands, true)
                .or_else(|| build_bands(space, weights, active, axis, bands, false))
            else {
                continue;
            };
            let area = layout
                .tiles
                .iter()
                .flatten()
                .copied()
                .map(Tile::area)
                .sum::<f32>();
            let cost = active
                .iter()
                .map(|&repo| {
                    let files = weights[repo].max(1.0);
                    files
                        * log_density_error(
                            layout.tiles[repo].unwrap(),
                            files,
                            total / area,
                        )
                })
                .sum::<f32>();
            if cost < best_cost {
                best = Some(layout);
                best_cost = cost;
            }
        }
    }
    best
}

pub(super) fn build_bands(
    space: Space,
    weights: &[f32],
    active: &[usize],
    axis: usize,
    bands: usize,
    weighted: bool,
) -> Option<Layout> {
    use super::super::{BOUND, GUTTER_MARGIN};

    let cross = 1 - axis;
    let glass = space.field(framing::MARGIN);
    let field = space.field(GUTTER_MARGIN);
    let pixels = glass.pixels();
    let gap = space.gap;
    let thickness = (pixels[cross] - count(bands - 1) * gap) / count(bands);
    if thickness < MIN_TILE_SIDE_PX {
        return None;
    }
    let mut layout = Layout {
        tiles: vec![None; weights.len()],
        gutters: vec![None; weights.len()],
    };
    let mut offset = 0;
    for band in 0..bands {
        let members = active.len() / bands + usize::from(band < active.len() % bands);
        let length = pixels[axis] - count(members - 1) * gap;
        let min = minimum_tile_span(thickness) + TILE_SPAN_EPSILON_PX;
        let max = thickness * BOUND - TILE_SPAN_EPSILON_PX;
        let repos = &active[offset..offset + members];
        let spans = if weighted {
            weighted_spans(repos, weights, length, min, max)?
        } else {
            vec![length / count(members); members]
        };
        let mut edge = 0.0;
        for (column, (&repo, span)) in repos.iter().zip(spans).enumerate() {
            let along = |px| glass.low[axis] + px * 2.0 / framing::VIEWPORT[axis];
            let across = |px| glass.low[cross] + px * 2.0 / framing::VIEWPORT[cross];
            let band_edge = count(band) * (thickness + gap);
            let next = edge + span + gap;
            let mut tile = glass;
            tile.low[axis] = along(edge);
            tile.low[cross] = across(band_edge);
            if column + 1 < members {
                tile.high[axis] = along(next - gap);
            }
            if band + 1 < bands {
                tile.high[cross] = across(band_edge + thickness);
            }
            let mut cell = field;
            if column > 0 {
                cell.low[axis] = along(edge - gap * 0.5);
            }
            if column + 1 < members {
                cell.high[axis] = along(next - gap * 0.5);
            }
            if band > 0 {
                cell.low[cross] = across(band_edge - gap * 0.5);
            }
            if band + 1 < bands {
                cell.high[cross] =
                    across(count(band + 1) * (thickness + gap) - gap * 0.5);
            }
            layout.tiles[repo] = Some(tile);
            layout.gutters[repo] = Some(cell);
            edge = next;
        }
        offset += members;
    }
    (layout
        .tiles
        .iter()
        .flatten()
        .copied()
        .all(Tile::is_settled_shape)
        && super::retirement::fills_field(&layout, field)
        && super::retirement::contained(&layout)
        && connected(&layout, &layout, false))
    .then_some(layout)
}

fn weighted_spans(
    repositories: &[usize],
    weights: &[f32],
    length: f32,
    min: f32,
    max: f32,
) -> Option<Vec<f32>> {
    let members = count(repositories.len());
    if !(min * members..=max * members).contains(&length) {
        return None;
    }
    let span =
        |repo: usize, scale: f32| (weights[repo].max(1.0) * scale).clamp(min, max);
    let mut lower = 0.0_f32;
    let mut upper = max;
    for _ in 0..40 {
        let scale = lower.midpoint(upper);
        let filled = repositories
            .iter()
            .map(|&repo| span(repo, scale))
            .sum::<f32>();
        if filled < length {
            lower = scale;
        } else {
            upper = scale;
        }
    }
    Some(
        repositories
            .iter()
            .map(|&repo| span(repo, lower.midpoint(upper)))
            .collect(),
    )
}

pub(in crate::layout::packing) fn glyph_scales(
    packing: &Packing,
    tick: usize,
) -> impl Fn(usize, Tile) -> f32 + '_ {
    let shapes: Vec<_> = packing.inputs[tick]
        .iter()
        .zip(&packing.rotated)
        .map(|(input, &rotated)| {
            let shape = input.shape(rotated);
            let center = packing.content_center(tick, &shape);
            (shape, center, input.height)
        })
        .collect();
    move |repo, tile| {
        let (shape, center, height) = &shapes[repo];
        packing.fit_scale(tile, shape, *height, *center).max(1e-6)
    }
}

pub(super) fn exchange_glyph_scales(
    packing: &Packing,
    tick: usize,
) -> impl Fn(usize, Tile) -> f32 + '_ {
    let shapes: Vec<_> = packing.inputs[tick]
        .iter()
        .map(|input| {
            let orientations = [false, true].map(|rotated| {
                let shape = input.shape(rotated);
                let center = packing.content_center(tick, &shape);
                (shape, center)
            });
            (orientations, input.height)
        })
        .collect();
    move |repo, tile| {
        let (orientations, height) = &shapes[repo];
        orientations
            .iter()
            .map(|(shape, center)| packing.fit_scale(tile, shape, *height, *center))
            .fold(1e-6, f32::max)
    }
}

pub(super) fn plan_shift(
    space: Space,
    current: &Layout,
    weights: &[f32],
    ticks: usize,
) -> Option<Layout> {
    if current.tiles.iter().flatten().take(2).count() < 2 {
        return None;
    }
    if aspect_excess(current) > 1e-6
        && let Some(restored) =
            best_slide(current, space, ticks, Some(weights), |layout| {
                -aspect_excess(layout)
            })
            .or_else(|| {
                super::retirement::best_partial_slide(current, space, ticks, weights)
            })
    {
        return Some(restored);
    }
    best_slide(current, space, ticks, Some(weights), |layout| {
        -density_cost(layout, weights)
    })
}

pub(super) fn aspect_excess(layout: &Layout) -> f32 {
    layout
        .tiles
        .iter()
        .flatten()
        .copied()
        .map(tile_aspect_excess)
        .sum()
}

pub(super) fn tile_aspect_excess(tile: Tile) -> f32 {
    let ratio = tile.ground_aspect();
    (ratio.max(ratio.recip()) - super::super::BOUND).max(0.0)
}

pub(super) fn density_cost(layout: &Layout, weights: &[f32]) -> f32 {
    let (area, total) = super::totals(&layout.tiles, weights);
    let density = total / area;
    layout
        .tiles
        .iter()
        .zip(weights)
        .filter(|&(_, &files)| files > 0.0)
        .filter_map(|(&tile, &files)| {
            tile.map(|tile| {
                files * super::super::log_density_error(tile, files, density)
            })
        })
        .sum()
}

pub(super) fn settled_density_error(
    layout: &Layout,
    field: Tile,
    weights: &[f32],
) -> (f32, f32) {
    let live_tiles = layout
        .tiles
        .iter()
        .copied()
        .zip(weights)
        .filter_map(|(tile, &files)| Some((tile.filter(|_| files > 0.0)?, files)));
    let (area, live) = live_tiles
        .clone()
        .fold((0.0, 0.0), |(a, n), (tile, files)| {
            (a + tile.area(), n + files)
        });
    live_tiles
        .map(|(tile, files)| {
            let target =
                geometric_floor::minimum_area(tile, field).max(area * files / live);
            ((tile.area() / target - 1.0).abs(), files)
        })
        .fold((0.0, 0.0_f32), |(mean, worst), (error, files)| {
            (mean + error * files / live, worst.max(error))
        })
}

pub(super) fn glyph_spreads(
    layout: &Layout,
    weights: &[f32],
    fit: impl Fn(usize, Tile) -> f32,
) -> [f32; 2] {
    let field = super::retirement::rectangle_bounds(&layout.tiles);
    let (area, total) = super::totals(&layout.tiles, weights);
    let mut least = [f32::INFINITY; 2];
    let mut most = [0.0_f32; 2];
    for (repository, (&tile, &files)) in layout.tiles.iter().zip(weights).enumerate() {
        let Some(tile) = tile.filter(|_| files > 0.0) else {
            continue;
        };
        let width = fit(repository, tile);
        least[0] = least[0].min(width);
        most[0] = most[0].max(width);
        if field.is_some_and(|field| {
            let floor = geometric_floor::minimum_area(tile, field);
            geometric_floor::bound(area * files / total, tile.area(), floor)
        }) {
            continue;
        }
        let cover = files * width * width / tile.area();
        least[1] = least[1].min(cover);
        most[1] = most[1].max(cover);
    }
    std::array::from_fn(|i| (most[i] / least[i]).max(1.0))
}
