"""Edits a checkout for measurement: `patch.py shard|time|live CHECKOUT`.

`live` drops each window once planned, as playback does, where `time` keeps them all.
"""

import sys
from pathlib import Path

SHARD = """
fn audit_shard(run: usize) -> bool {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
    let case = NEXT[run].fetch_add(1, Ordering::Relaxed);
    let read = |name| std::env::var(name).unwrap().parse::<usize>().unwrap();
    let mine = case % read("AUDIT_SHARDS") == read("AUDIT_SHARD");
    if mine {
        println!("AUDIT run={run} case={case}");
    }
    mine
}
"""
SKIP = "if !audit_shard({}) {{\n                return Ok(());\n            }}\n"
PLAIN = "|history| {\n            history.replay(CI_TICK_LIMIT).map(drop)"
VARIED = ".run(&cases, |case| {\n            let (events, labels, options, settled)"
STREAM = "        Stream::start(\n            self,\n            all_events,\n"
WHOLE = f"""        if std::env::var_os("BENCH_ALL_WINDOWS").is_some() {{
            return self.run_windows(
                &all_events,
                options,
                repositories,
                seconds,
                Vec::new(),
                None,
            );
        }}
{STREAM}"""
REFITS = "let rows = solve(&jobs, width, &mut available, progress)?;"
TIMED = f"""let started = std::time::Instant::now();
        {REFITS}
        eprintln!("directory_plan_seconds={{:.6}}", started.elapsed().as_secs_f64());"""


def replace(path: Path, old: str, new: str) -> None:
    text = path.read_text(encoding="utf-8")
    if text.count(old) != 1:
        raise SystemExit(f"{path.name}: {text.count(old)} matches of {old!r}")
    path.write_text(text.replace(old, new), encoding="utf-8", newline="\n")


def main() -> None:
    kind, checkout = sys.argv[1], Path(sys.argv[2])
    if kind in ("time", "live"):
        whole = WHOLE
        if kind == "live":
            whole = WHOLE.replace("None,", "Some(&mut |_| Ok(true)),")
        replace(checkout / "src/model/windows.rs", STREAM, whole)
        refits = checkout / "src/layout/packing/refit/schedule.rs"
        if refits.exists():
            replace(refits, REFITS, TIMED)
        return
    generated = checkout / "src/model/release_regressions/generated.rs"
    for run, anchor in enumerate((PLAIN, VARIED)):
        head, body = anchor.split("{\n", 1)
        replace(generated, anchor, f"{head}{{\n            {SKIP.format(run)}{body}")
    with generated.open("a", encoding="utf-8", newline="\n") as file:
        file.write(SHARD)


if __name__ == "__main__":
    main()
