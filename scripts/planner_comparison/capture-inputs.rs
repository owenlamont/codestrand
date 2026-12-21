fn snapshot_release_inputs(
    path: std::ffi::OsString,
    timeline: Timeline<'_>,
    space: Space,
    look_ahead: usize,
    memory_limit: u128,
    services: crate::tile_planner::Services<'_>,
) {
    use std::io::Write as _;
    let mut out = std::io::BufWriter::new(std::fs::File::create_new(path).unwrap());
    let motion = space.motion;
    let header = serde_json::json!({
        "ticks":timeline.live_items.len(), "births":timeline.births,
        "archives":timeline.archives.iter().map(|a|a.map(|e|(e.start,e.end))).collect::<Vec<_>>(),
        "gap":space.gap,"growth":space.growth,"limit":memory_limit, "look_ahead":look_ahead,
        "services":services.commits.iter().map(|c|(c.tick,c.repository)).collect::<Vec<_>>(),
        "lifetime":services.lifetime,"flight":services.flight,
        "motion":{"speed":motion.speed.0, "lag":motion.max_reorder_lag, "overdue":motion.overdue_commits,
          "hold":motion.order_hold_ticks, "stable":motion.stable_commits,"pause":motion.pause_ticks}
    });
    writeln!(out, "{header}").unwrap();
    for (tick, row) in timeline.live_items.iter().enumerate() {
        if tick == 0 || row != &timeline.live_items[tick - 1] {
            serde_json::to_writer(&mut out, &(tick, row)).unwrap();
            writeln!(out).unwrap();
        }
    }
    out.flush().unwrap();
    eprintln!(
        "snapshot ticks={} commits={} motion={motion:?}",
        timeline.live_items.len(),
        services.commits.len()
    );
}
