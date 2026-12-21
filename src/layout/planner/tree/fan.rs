use super::geometry::{Topology, count};
use glam::DVec2;
use std::f64::consts::{PI, TAU};

// Reroot at a busy junction without changing the cyclic order, including the parent.
pub(super) fn branches(
    tree: &Topology<'_>,
    root: usize,
) -> (Vec<usize>, Vec<Vec<usize>>) {
    let mut queue = vec![root];
    let mut children = vec![Vec::new(); tree.parent.len()];
    children[root].extend(tree.neighbours(root));
    for index in 0..tree.parent.len() {
        let parent = queue[index];
        for offset in 0..children[parent].len() {
            let child = children[parent][offset];
            let ring = &mut children[child];
            ring.extend(tree.neighbours(child));
            let at = ring
                .iter()
                .position(|&j| j == parent)
                .expect("parent in ring");
            ring.rotate_left(at + 1);
            ring.pop();
            queue.push(child);
        }
    }
    (queue, children)
}

pub(super) fn seed(
    tree: &Topology<'_>,
    radii: &[f64],
    fan: f64,
    load: f64,
) -> Vec<DVec2> {
    let n = radii.len();
    let root = (0..n)
        .max_by_key(|&i| tree.neighbours(i).count())
        .expect("root");
    let (order, children) = branches(tree, root);
    let mut weight = radii.to_vec();
    for &i in order.iter().rev() {
        let area = children[i].iter().map(|&j| weight[j].powi(2)).sum::<f64>();
        weight[i] += load * area.sqrt();
    }
    let mut points = vec![DVec2::ZERO; n];
    let mut heading = vec![0.0; n];
    for i in order {
        let ring = &children[i];
        let k = ring.len();
        if k == 0 {
            continue;
        }
        let mut gaps = Vec::with_capacity(k);
        let mut largest = 0;
        let mut radius = 2.0 * radii[i];
        for (at, &j) in ring.iter().enumerate() {
            let next = ring[(at + 1) % k];
            gaps.push(2.0 * weight[j].max(weight[next]));
            radius = radius.max(2.0 * radii[j]);
            if weight[j] > weight[ring[largest]] {
                largest = at;
            }
        }
        let (span, mut angle) = if i == root {
            let sum = gaps.iter().sum::<f64>();
            (TAU, -TAU * gaps[..largest].iter().sum::<f64>() / sum)
        } else {
            gaps[k - 1] = 0.0;
            let span = PI * fan * count(k - 1) / count(k);
            (span, heading[i] - span * 0.5)
        };
        let step = span / gaps.iter().sum::<f64>().max(f64::EPSILON);
        if step > 0.0 {
            radius = radius.max(step.recip());
        }
        for (&j, gap) in ring.iter().zip(gaps) {
            points[j] = points[i] + DVec2::from_angle(angle) * radius;
            heading[j] = angle;
            angle += step * gap;
        }
    }
    points
}
