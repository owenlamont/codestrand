use serde::Serialize;

use super::{HALF, Simulation, Target, framing, project, segment, view_direction};
use bevy::math::{Rect, Vec2, Vec3};

#[derive(Default, Serialize)]
pub(crate) struct MovingBeams {
    pub wordmark_avatar_observations: u64,
    pub wordmark_label_observations: u64,
    pub first_wordmark_overlap: Option<serde_json::Value>,
    pub label_label_pairs: u64,
    pub label_joint_avoidable_frames: u64,
    pub label_joint_exhausted_frames: u64,
    pub parked_close_pairs: u64,
    pub label_nearest_violations: u64,
    pub label_parked_violations: u64,
    pub label_avoidable_parked: u64,
    pub label_parked_max_distance: f32,
    pub label_clipped_frames: u64,
    pub label_violation_examples: Vec<serde_json::Value>,
    pub label_gap_max: f32,
    pair_frames: u64,
    endpoint_inside_foreign: u64,
    origin_inside_foreign: u64,
    first: Option<serde_json::Value>,
    missing_tile_beams: u64,
    travelling_disc_foreign_tile: u64,
    travelling_disc_max_depth_world: f32,
    travelling_avatar_frames: u64,
    travelling_avatar_overlaps: u64,
    avatar_overlap_max_px: f32,
    worst_overlap_tick: u64,
    travelling_centre_interior: u64,
    own_centre_interior: u64,
    first_interior: Option<serde_json::Value>,
    travelling_off_network: u64,
    maximum_travel_speed_world_per_second: f32,
    maximum_travel_speed_tick: Option<u64>,
    maximum_travel_speed_author: Option<usize>,
    first_disc: Option<serde_json::Value>,
    first_overlap: Option<serde_json::Value>,
    observed_beams: u64,
    avatar_content_frames: u64,
    name_content_frames: u64,
    avatar_content_max_px: f32,
    name_content_max_px: f32,
    worst_avatar_tick: u64,
    worst_name_tick: u64,
    visible_avatar_frames: u64,
    visible_name_frames: u64,
    #[serde(skip)]
    previous: std::collections::BTreeMap<usize, (u64, Vec2)>,
}

impl MovingBeams {
    fn overlap_depth(&mut self, depth: f32, tick: u64) {
        if depth > self.avatar_overlap_max_px {
            self.avatar_overlap_max_px = depth;
            self.worst_overlap_tick = tick;
        }
    }
    #[cfg(test)]
    pub(crate) fn assert_clear(&self, speed: f32) {
        assert_eq!(self.wordmark_avatar_observations, 0, "avatar over wordmark");
        assert_eq!(self.wordmark_label_observations, 0, "label over wordmark");
        assert_eq!(self.pair_frames, 0, "beam/foreign tile intersections");
        assert!(
            self.observed_beams > 0,
            "diagnostic must observe live beams"
        );
        assert_eq!(self.missing_tile_beams, 0, "beam before tile birth");
        assert_eq!(
            self.travelling_centre_interior, 0,
            "route cut across tile interior: {:?}",
            self.first_interior
        );
        assert_eq!(
            self.own_centre_interior, 0,
            "avatar inside its own tile: {:?}",
            self.first_interior
        );
        assert_eq!(
            self.travelling_off_network, 0,
            "travel outside gutter centrelines"
        );

        let speed = speed * framing::WORLD_UNITS_PER_REFERENCE_PIXEL;
        assert!(
            self.maximum_travel_speed_world_per_second <= speed + 0.01,
            "maximum travel speed {} exceeds {speed}",
            self.maximum_travel_speed_world_per_second
        );
    }
    fn observe_content(
        &mut self,
        state: &crate::model::State,
        avatar: &crate::model::Avatar,
        point: bevy::math::Vec2,
        content: &[(usize, Rect)],
    ) {
        let presence = avatar.display_presence();
        if presence > 0.0 {
            let wordmark = crate::model::caption::frame_text_rects()[0]
                .inflate(crate::model::caption::BUFFER);
            let right = Vec3::X;
            let draw_radius = state.geometry.avatar_radius
                * state.scale()
                * state.avatar_scale
                * state.avatar_size
                * avatar.projection_scale
                * avatar.lifecycle_scale
                * presence;
            let edge = state
                .screen(avatar.position + right * draw_radius)
                .expect("visible avatar");
            let radius = edge.distance(point);
            let avatar_overlap = radius
                > point.distance(point.clamp(wordmark.min, wordmark.max)) + 0.001;
            self.wordmark_avatar_observations += u64::from(avatar_overlap);
            if avatar_overlap && self.first_wordmark_overlap.is_none() {
                self.first_wordmark_overlap = Some(
                    serde_json::json!({"seconds":crate::model::tick_time(state.tick).lossy_secs_f32(),"avatar":avatar.name,"kind":"avatar"}),
                );
            }
            self.visible_avatar_frames += 1;
            let depth = content
                .iter()
                .map(|(_, r)| {
                    (radius - point.distance(point.clamp(r.min, r.max))).max(0.0)
                })
                .fold(0.0_f32, f32::max);
            self.avatar_content_frames += u64::from(depth > 0.001);
            if depth > self.avatar_content_max_px {
                self.avatar_content_max_px = depth;
                self.worst_avatar_tick = state.tick;
            }
            if let Some(name) = &avatar.name_visibility.placement {
                self.visible_name_frames += 1;
                let bounds = name.bounds(state.geometry.label_height);
                let depth = content
                    .iter()
                    .map(|(_, r)| bounds.intersect(*r).size().min_element().max(0.0))
                    .fold(0.0_f32, f32::max);
                self.name_content_frames += u64::from(depth > 0.001);
                if avatar.name_visibility.opacity > 0.0
                    && !bounds.intersect(wordmark).is_empty()
                {
                    self.wordmark_label_observations += 1;
                    self.first_wordmark_overlap.get_or_insert_with(|| serde_json::json!({"seconds":crate::model::tick_time(state.tick).lossy_secs_f32(),"avatar":avatar.name,"kind":"label"}));
                }
                if depth > self.name_content_max_px {
                    self.name_content_max_px = depth;
                    self.worst_name_tick = state.tick;
                }
            }
        }
    }
    fn classify_label_violation(
        &mut self,
        state: &crate::model::State,
        other: usize,
        body: bevy::math::Vec2,
        point: bevy::math::Vec2,
        moving: bool,
    ) {
        if moving {
            return;
        }
        self.label_parked_max_distance =
            self.label_parked_max_distance.max(body.distance(point));
        let name = state.avatars[other]
            .name_visibility
            .placement
            .as_ref()
            .unwrap();
        let size = crate::model::names::rect(
            bevy::math::Vec2::ZERO,
            &name.text,
            name.scale,
            state.geometry.label_height,
        )
        .size();
        let distance = state.name_radius() + 4.0 / 3.0;
        let possible = (0..32_u8).any(|attachment| {
            let rect = super::labels::tangent_rect(
                body,
                size,
                distance,
                f32::from(attachment) * std::f32::consts::TAU / 32.0,
            );
            rect.min.cmpge(-HALF + bevy::math::Vec2::splat(0.5)).all()
                && rect.max.cmple(HALF - bevy::math::Vec2::splat(0.5)).all()
                && state
                    .avatars
                    .iter()
                    .enumerate()
                    .filter(|(i, a)| *i != other && a.display_presence() > 0.0)
                    .all(|(_, a)| {
                        let p = state.screen(a.position).unwrap();
                        p.distance(p.clamp(rect.min, rect.max)) > distance + 0.001
                    })
        });
        self.label_avoidable_parked += u64::from(possible);
    }
    fn record_label_violation(&mut self, example: serde_json::Value) {
        if self.label_violation_examples.len() < 12 {
            self.label_violation_examples.push(example);
        }
    }
    fn observe_labels(
        &mut self,
        simulation: &Simulation,
        author: usize,
        point: bevy::math::Vec2,
        radius: f32,
        projected: &[Option<bevy::math::Vec2>],
    ) {
        let state = &simulation.state;
        let avatar = &state.avatars[author];
        if avatar.display_presence() <= 0.0 {
            return;
        }
        let bounds = |name: &crate::model::names::Placement| {
            name.bounds(state.geometry.label_height)
        };
        let distance = |rect: Rect| {
            (point.distance(point.clamp(rect.min, rect.max)) - radius).max(0.0)
        };
        if let Some(name) = &avatar.name_visibility.placement {
            let gap = distance(bounds(name));
            self.label_gap_max = self.label_gap_max.max(gap);
            let rect = bounds(name);
            self.label_clipped_frames += u64::from(
                rect.min.cmplt(-HALF + bevy::math::Vec2::splat(0.25)).any()
                    || rect.max.cmpgt(HALF - bevy::math::Vec2::splat(0.25)).any(),
            );
            for (i, other) in state
                .avatars
                .iter()
                .enumerate()
                .filter(|(i, a)| *i != author && a.display_presence() > 0.0)
            {
                if let Some(other_name) = &other.name_visibility.placement
                    && let Some(other_body) = projected[i]
                    && distance(bounds(other_name)) <= gap + 0.0001
                {
                    self.label_nearest_violations += 1;
                    let moving =
                        simulation.travel.travelling(author, simulation.state.tick)
                            || simulation.travel.travelling(i, simulation.state.tick);
                    self.label_parked_violations += u64::from(!moving);
                    self.classify_label_violation(state, i, other_body, point, moving);
                    self.record_label_violation(serde_json::json!({"tick":state.tick,"author":author,"other":i,"moving":moving,"distance":other_body.distance(point)}));
                    break;
                }
            }
        }
        for (other, position) in projected.iter().enumerate().skip(author + 1) {
            self.parked_close_pairs += u64::from(
                state.avatars[other].display_presence() > 0.0
                    && !simulation.travel.travelling(author, simulation.state.tick)
                    && !simulation.travel.travelling(other, simulation.state.tick)
                    && position.is_some_and(|p| p.distance(point) < 3.0 * radius),
            );
        }
    }
    fn observe_label_pairs(&mut self, state: &crate::model::State) {
        let before = self.label_label_pairs;
        self.label_joint_exhausted_frames +=
            u64::from(state.avatars.iter().any(|a| {
                a.display_presence() > 0.0 && a.name_visibility.joint_exhausted
            }));
        let labels: Vec<_> = state
            .avatars
            .iter()
            .filter(|a| a.display_presence() > 0.0)
            .filter_map(|a| a.name_visibility.placement.as_ref())
            .map(|name| name.bounds(state.geometry.label_height))
            .collect();
        for (i, rect) in labels.iter().enumerate() {
            self.label_label_pairs += u64::try_from(
                labels[i + 1..]
                    .iter()
                    .filter(|other| !rect.intersect(**other).is_empty())
                    .count(),
            )
            .expect("bounded avatars");
        }
        self.label_joint_avoidable_frames += u64::from(
            self.label_label_pairs > before
                && state
                    .avatars
                    .iter()
                    .filter(|a| a.display_presence() > 0.0)
                    .all(|a| a.name_visibility.joint_clear),
        );
    }
    fn observe_speed(&mut self, author: usize, tick: u64, position: Option<Vec2>) {
        let Some(position) = position else {
            self.previous.remove(&author);
            return;
        };
        if let Some((before, previous)) = self.previous.insert(author, (tick, position))
            && tick > before
        {
            let speed = position.distance(previous)
                / crate::model::ticks_duration(tick - before);
            if speed > self.maximum_travel_speed_world_per_second {
                self.maximum_travel_speed_world_per_second = speed;
                self.maximum_travel_speed_tick = Some(tick);
                self.maximum_travel_speed_author = Some(author);
            }
        }
    }

    fn observe_overview(&mut self, simulation: &Simulation) {
        let state = &simulation.state;
        let content = super::content_obstacles(state, state.overview());
        let radius = state.name_radius();
        let screen: Vec<_> = state
            .avatars
            .iter()
            .map(|avatar| state.screen(avatar.position))
            .collect();
        for (author, avatar) in state.avatars.iter().enumerate() {
            if let Some(point) = screen[author] {
                self.observe_labels(simulation, author, point, radius, &screen);
                self.observe_content(state, avatar, point, &content);
            }
        }
    }

    fn observe_avatars(&mut self, simulation: &Simulation) {
        let state = &simulation.state;
        let field = simulation.field_space();
        let units_per_pixel = framing::WORLD_UNITS_PER_REFERENCE_PIXEL * field.scale();
        let radius = state.avatar_radius();
        let planner: Vec<_> = project(
            view_direction() * framing::DISTANCE,
            Vec3::ZERO,
            &state.avatars.iter().map(|a| a.position).collect::<Vec<_>>(),
        )
        .collect();
        for (author, avatar) in state.avatars.iter().enumerate() {
            let moving = avatar.presence > 0.0
                && simulation.travel.travelling(author, state.tick);
            let walking = moving && simulation.travel.walking(author, state.tick);
            self.observe_speed(
                author,
                state.tick,
                (walking && avatar.display_presence() > 0.0).then(|| {
                    field.ground_to_world(Vec2::new(
                        avatar.position.x,
                        avatar.position.z,
                    ))
                }),
            );
            let Some(point) = planner[author].map(|p| p * HALF) else {
                continue;
            };
            self.travelling_avatar_frames += u64::from(moving);
            if walking {
                let cells = super::super::travel::network(
                    state.layout.repositories.iter().filter_map(|r| r.gutter),
                );
                let on_network =
                    |point| super::super::travel::on_network(point, &cells);
                let near_source = |source| point.distance(source) < 4.0 * radius;
                if !on_network(point) {
                    // A seat can be offset from its dock while leaving room for another avatar.
                    let joining = (avatar.gutter_entry.is_some_and(on_network)
                        || simulation
                            .travel
                            .departure_connector(author, state.tick)
                            .is_some_and(near_source))
                        && simulation
                            .travel
                            .sample(author, state.tick)
                            .is_some_and(|(point, _)| on_network(point));
                    self.travelling_off_network += u64::from(!joining);
                }
            }
            for (other, position) in planner.iter().enumerate().skip(author + 1) {
                if avatar.presence > 0.0
                    && state.avatars[other].presence > 0.0
                    && position
                        .is_some_and(|p| (p * HALF).distance(point) < 2.0 * radius)
                {
                    self.travelling_avatar_overlaps += 1;
                    let depth =
                        2.0 * radius - (position.unwrap() * HALF).distance(point);
                    self.overlap_depth(depth, state.tick);
                    self.first_overlap.get_or_insert_with(|| serde_json::json!({"frame":state.tick,"author":author,"other":other,"point":point.to_array(),"other_point":position.map(|p| (p * HALF).to_array()),"radius":radius,"distance":position.map(|p| (p * HALF).distance(point)),"sample":simulation.travel.sample(author,state.tick).map(|(p,a)| (p.to_array(),a)),"other_sample":simulation.travel.sample(other,state.tick).map(|(p,a)| (p.to_array(),a))}));
                }
            }
        }
        self.observe_interiors(simulation, &planner, radius, units_per_pixel);
    }

    /// Counts avatars centred inside a tile, drawn or not: any tile on a trip, otherwise
    /// deeper into their own than a seat reaches.
    fn observe_interiors(
        &mut self,
        simulation: &Simulation,
        planner: &[Option<Vec2>],
        radius: f32,
        units_per_pixel: f32,
    ) {
        let state = &simulation.state;
        for (author, avatar) in state
            .avatars
            .iter()
            .enumerate()
            .filter(|(_, a)| a.presence > 0.0)
        {
            let Some(point) = planner[author].map(|p| p * HALF) else {
                continue;
            };
            let travelling = simulation.travel.travelling(author, state.tick);
            // A circle's rim starts one radius outside its dock, and a held circle keeps
            // the size it had before the avatars shrank.
            let reach = avatar.group.map_or(0.0, |group| {
                let full = (radius - 1.0) / state.avatar_scale + 1.0;
                let seats = state.avatars[group.lead].ring_capacity;
                2.0 * super::group_radius(seats, full) - full
            });
            for (index, tile) in state
                .layout
                .repositories
                .iter()
                .enumerate()
                .filter_map(|(i, r)| r.tile.map(|t| (i, t)))
            {
                let own = index == avatar.repository;
                let deep = crate::model::travel::field_rect(tile)
                    .inflate(-reach.max(2.0 * radius) - 0.2);
                let inside = if travelling {
                    crate::model::travel::in_guard(tile, radius + 0.05, point)
                } else {
                    own && deep.min.cmplt(deep.max).all() && deep.contains(point)
                };
                if inside {
                    self.travelling_centre_interior += u64::from(travelling);
                    self.own_centre_interior += u64::from(!travelling);
                    self.first_interior.get_or_insert_with(|| serde_json::json!({
                        "tick": state.tick, "author": author, "commit": avatar.commit,
                        "point": point.to_array(), "radius": radius, "tile": index,
                        "bounds": [tile.low.to_array(), tile.high.to_array()],
                        "sample": simulation.travel.sample(author, state.tick).map(|(p,a)| (p.to_array(),a)),
                    }));
                }
                if own || !travelling {
                    continue;
                }
                let nearest = point.clamp(tile.low * HALF, tile.high * HALF);
                if point.distance(nearest) > radius {
                    continue;
                }
                self.travelling_disc_foreign_tile += 1;
                self.travelling_disc_max_depth_world = self
                    .travelling_disc_max_depth_world
                    .max((radius - point.distance(nearest)) * units_per_pixel);
                self.first_disc.get_or_insert_with(|| serde_json::json!({"frame":state.tick,"author":author,"commit":avatar.commit,"point":point.to_array(),"radius":radius,"foreign":index,"tile":[tile.low.to_array(),tile.high.to_array()],"travel_sample":simulation.travel.sample(author,state.tick).map(|(p,a)| (p.to_array(),a))}));
            }
        }
    }

    pub(crate) fn observe(&mut self, simulation: &Simulation) {
        let state = &simulation.state;
        let field = simulation.field_space();
        self.observe_overview(simulation);
        self.observe_avatars(simulation);
        self.observe_label_pairs(state);
        for (pulse, target) in state
            .pulses
            .iter()
            .filter(|p| {
                simulation.pulse_beams_visible(p)
                    && super::super::envelope(
                        simulation.seconds() - p.start,
                        p.end - p.start,
                    ) > 0.0
            })
            .flat_map(|p| p.targets.iter().map(move |&(target, ..)| (p, target)))
        {
            let Some((from, to)) = simulation.visible_ray(pulse, target) else {
                continue;
            };
            self.observed_beams += 1;
            let own = match target {
                Target::File(id) => {
                    state
                        .layout
                        .dir(state.layout.file(id).expect("existing beam file").dir)
                        .repository
                }
                Target::Dir(index) => state.layout.dir(index).repository,
            };
            self.missing_tile_beams +=
                u64::from(state.layout.repositories[own].tile.is_none());
            let from = bevy::math::Vec2::new(from.x, from.z);
            let to = bevy::math::Vec2::new(to.x, to.z);
            let footprint = match target {
                Target::File(id) => {
                    let file = state.layout.file(id).expect("existing beam file");
                    let scale = file.visible_scale(state.layout.dir(file.dir));
                    let low = state.geometry.file_min;
                    let high = state.geometry.file_max;
                    Rect::from_corners(
                        to + bevy::math::Vec2::new(low.x, low.z) * scale,
                        to + bevy::math::Vec2::new(high.x, high.z) * scale,
                    )
                }
                Target::Dir(_) => Rect::from_corners(to, to),
            };
            for (index, region) in state.layout.repositories.iter().enumerate() {
                let Some(tile) = region.tile.filter(|_| index != own) else {
                    continue;
                };
                let ground = tile.ground();
                let bounds = Rect::from_corners(ground[0], ground[2]);
                let endpoint_inside = to.cmpgt(bounds.min).all()
                    && to.cmplt(bounds.max).all()
                    || footprint
                        .intersect(bounds)
                        .size()
                        .cmpgt(bevy::math::Vec2::ZERO)
                        .all();
                if !segment(from, to, bounds) && !endpoint_inside {
                    continue;
                }
                self.pair_frames += 1;
                self.endpoint_inside_foreign += u64::from(endpoint_inside);
                self.origin_inside_foreign += u64::from(
                    from.cmpgt(bounds.min).all() && from.cmplt(bounds.max).all(),
                );
                self.first.get_or_insert_with(|| {
                    let point = |p| field.ground_to_world(p).to_array();
                    serde_json::json!({
                        "frame": state.tick,
                        "seconds": simulation.seconds().lossy_secs_f32(),
                        "commit": simulation.commit(),
                        "target_repository": own,
                        "crossed_repository": index,
                        "from": point(from),
                        "to": point(to),
                        "coordinate_space": "world_ground",
                        "target_tile": state.layout.repositories[own].tile.map(|tile| tile.ground().map(point)),
                        "tile_low": point(bounds.min),
                        "tile_high": point(bounds.max),
                    })
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walking_speed_excludes_the_jump_between_walks() {
        let mut audit = MovingBeams::default();
        audit.observe_speed(3, 10, Some(Vec2::ZERO));
        audit.observe_speed(3, 11, Some(Vec2::new(0.5, 0.0)));
        audit.observe_speed(3, 12, None);
        audit.observe_speed(3, 13, Some(Vec2::new(32.0, 0.0)));
        assert!((audit.maximum_travel_speed_world_per_second - 30.0).abs() < 1e-5);
        assert_eq!(audit.maximum_travel_speed_tick, Some(11));
        assert_eq!(audit.maximum_travel_speed_author, Some(3));
    }
}
