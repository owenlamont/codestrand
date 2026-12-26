use glam::DVec2;
use std::{collections::VecDeque, time::Instant};

#[derive(Clone)]
pub(super) struct Pose {
    pub(super) sites: Vec<DVec2>,
    pub(super) height: f64,
}

impl Pose {
    fn dot(&self, other: &Self) -> f64 {
        self.height * other.height
            + self
                .sites
                .iter()
                .zip(&other.sites)
                .map(|(a, b)| a.dot(*b))
                .sum::<f64>()
    }

    fn add(&mut self, direction: &Self, factor: f64) {
        self.height += factor * direction.height;
        for (point, delta) in self.sites.iter_mut().zip(&direction.sites) {
            *point += factor * *delta;
        }
    }

    fn difference(&self, previous: &Self) -> Self {
        let mut change = self.clone();
        change.add(previous, -1.0);
        change
    }
}

struct Step {
    dx: Pose,
    dg: Pose,
    curvature: f64,
    alpha: f64,
}

fn descent(gradient: &Pose, history: &mut VecDeque<Step>) -> Pose {
    let mut direction = gradient.clone();
    for step in history.iter_mut().rev() {
        step.alpha = step.dx.dot(&direction) / step.curvature;
        direction.add(&step.dg, -step.alpha);
    }
    let scale = history
        .back()
        .map_or(1.0, |step| step.curvature / step.dg.dot(&step.dg));
    direction.height *= scale;
    for point in &mut direction.sites {
        *point *= scale;
    }
    for step in history {
        let beta = step.dg.dot(&direction) / step.curvature;
        direction.add(&step.dx, step.alpha - beta);
    }
    direction
}

/// Descends `cost` from `pose`. `mend` makes a trial step from the first pose to the
/// second legal, or refuses it.
pub(super) fn minimise(
    pose: &mut Pose,
    iterations: usize,
    deadline: Option<Instant>,
    mend: impl Fn(&Pose, &mut Pose) -> bool,
    cost: impl Fn(&Pose, &mut Pose) -> f64,
) {
    let mut history = VecDeque::with_capacity(10);
    let mut gradient = pose.clone();
    let mut trial = pose.clone();
    let mut next = gradient.clone();
    let mut value = cost(pose, &mut gradient);
    for _ in 0..iterations {
        let direction = descent(&gradient, &mut history);
        let slope = direction.dot(&gradient);
        if slope < 1.0e-15 || super::expired(deadline) {
            break;
        }
        let mut length = 1.0;
        let mut improved = false;
        for _ in 0..18 {
            trial.clone_from(pose);
            trial.add(&direction, -length);
            if super::expired(deadline) {
                return;
            }
            if !mend(pose, &mut trial) {
                length *= 0.5;
                continue;
            }
            let proposal = cost(&trial, &mut next);
            if proposal < value - 1.0e-4 * length * slope {
                value = proposal;
                improved = true;
                break;
            }
            length *= 0.5;
        }
        if !improved {
            break;
        }
        let dx = trial.difference(pose);
        let dg = next.difference(&gradient);
        let curvature = dx.dot(&dg);
        if curvature > 1.0e-16 {
            if history.len() == 10 {
                history.pop_front();
            }
            history.push_back(Step {
                dx,
                dg,
                curvature,
                alpha: 0.0,
            });
        }
        std::mem::swap(pose, &mut trial);
        std::mem::swap(&mut gradient, &mut next);
    }
}
