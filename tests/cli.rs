#![forbid(unsafe_code)]
#![deny(clippy::all, clippy::pedantic)]

use std::{fmt::Write as _, path::Path, process::Command};

/// A codestrand command run in `directory` without inherited Git variables.
fn codestrand_in(directory: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codestrand"));
    command.current_dir(directory);
    for (key, _) in
        std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("GIT_"))
    {
        command.env_remove(key);
    }
    command
}

#[test]
fn stable_rank_must_outlast_the_overdue_threshold() {
    let scratch = tempfile::tempdir().unwrap();
    for stable in ["99", "100"] {
        let output = codestrand_in(scratch.path())
            .args([
                "layout-quality",
                "unused",
                "--overdue-tile-commits",
                "100",
                "--min-stable-rank-commits",
                stable,
            ])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(&format!("--min-stable-rank-commits {stable} must exceed --overdue-tile-commits 100")), "{stderr}");
    }
}

#[test]
fn omitted_repository_outside_git_explains_how_to_supply_one() {
    let scratch = tempfile::tempdir().unwrap();
    for arguments in [&["export", "frames"][..], &["preview"]] {
        let output = codestrand_in(scratch.path())
            .args(arguments)
            .output()
            .unwrap();
        assert!(!output.status.success());
        // A lone error line shows no renderer started, so no window opened.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert!(stderr.contains("pass --repository PATH"), "{stderr}");
    }
    assert!(!scratch.path().join("frames").exists());
}

#[test]
fn omitted_repository_plays_the_repository_holding_the_current_directory() {
    let scratch = tempfile::tempdir().unwrap();
    let repository = scratch.path().join("played");
    let nested = repository.join("src");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(
        nested.join("main.rs"),
        "fn main() {}
",
    )
    .unwrap();
    for arguments in [
        &["init", "--quiet"][..],
        &["add", "src/main.rs"],
        &["commit", "--quiet", "--message", "Add main"],
    ] {
        let status = Command::new("git")
            .current_dir(&repository)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                if cfg!(windows) { "NUL" } else { "/dev/null" },
            )
            .args([
                "-c",
                "user.name=Author",
                "-c",
                "user.email=author@example.invalid",
            ])
            .args(arguments)
            .status()
            .unwrap();
        assert!(status.success(), "git {arguments:?}");
    }
    let output = codestrand_in(&nested)
        .args(["layout-quality", "quality.jsonl", "--no-cache"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = std::fs::read_to_string(nested.join("quality.jsonl")).unwrap();
    let header: serde_json::Value =
        serde_json::from_str(report.lines().next().unwrap()).unwrap();
    assert_eq!(header["history_events"], 1);
}

#[test]
fn camera_targets_fail_before_output_is_created() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("camera.toml");
    let output = directory.path().join("frames");
    for (target, expected) in [
        ("avatar='Nobody'", "contributor \"Nobody\" not found"),
        ("file='absent.rs'", "path \"absent.rs\" not found"),
    ] {
        std::fs::write(&path, format!("fps=30\n[[key]]\nframe=0\neye={{{target},offset=[0,6,8]}}\nfocus={{point=[0,0,0]}}\n")).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_codestrand"))
            .arg("export")
            .arg(&output)
            .args(["--test-input", "synthetic"])
            .arg("--camera-path")
            .arg(&path)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("unexpected argument"), "{error}");
        assert!(!output.exists());
    }
}

#[test]
fn more_than_thirty_repositories_reach_contributor_loading() {
    let scratch = tempfile::tempdir().unwrap();
    for index in 0..60 {
        std::fs::create_dir(scratch.path().join(format!("repo-{index}"))).unwrap();
    }
    let manifest = scratch.path().join("repos.toml");
    for flags in [0, 30] {
        let mut text = String::new();
        for i in flags..60 {
            writeln!(text, "[[repositories]]\npath='repo-{i}'").unwrap();
        }
        std::fs::write(&manifest, text).unwrap();
        let destination = scratch.path().join(format!("quality-{flags}.jsonl"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_codestrand"));
        command
            .arg("layout-quality")
            .arg(&destination)
            .arg("--repositories-file")
            .arg(&manifest)
            .arg("--contributors")
            .arg(scratch.path().join("missing.toml"))
            .arg("--no-cache");
        for index in 0..flags {
            command
                .arg("--repository")
                .arg(scratch.path().join(format!("repo-{index}")));
        }
        let output = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(stderr.contains("read contributors file"), "{stderr}");
        assert!(!stderr.contains("repository="), "{stderr}");
        assert!(!destination.exists());
    }
}

#[test]
fn usage_error_preserves_clap_layout_and_exit_status() {
    let output = Command::new(env!("CARGO_BIN_EXE_codestrand"))
        .args(["inspect", "--bogus", "x"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let name = std::path::Path::new(env!("CARGO_BIN_EXE_codestrand"))
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        format!(
            "error: unexpected argument '--bogus' found\n\n  tip: to pass '--bogus' as a value, use '-- --bogus'\n\nUsage: {name} inspect [OPTIONS] <REPOSITORY>\n\nFor more information, try '--help'.\n"
        )
    );
    assert_eq!(output.stdout, [] as [u8; 0]);
}

#[test]
fn value_errors_print_clap_message_once() {
    let output = Command::new(env!("CARGO_BIN_EXE_codestrand"))
        .args(["export", "x", "--fps", "0"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(stderr.matches("0 is not in 1..=240").count(), 1, "{stderr}");
    assert!(
        stderr.ends_with("For more information, try '--help'.\n"),
        "{stderr}"
    );
}

#[test]
fn invalid_cli_values_cannot_emit_terminal_controls() {
    let output = Command::new(env!("CARGO_BIN_EXE_codestrand"))
        .args(["preview", "--seconds-per-day", "\u{1b}[31m\u{7}"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(!output.stderr.contains(&0x1b));
    assert!(!output.stderr.contains(&7));
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid value"));
}

#[test]
fn help_is_available_without_initialising_the_renderer() {
    let output = Command::new(env!("CARGO_BIN_EXE_codestrand"))
        .arg("--help")
        .output()
        .expect("CLI can start");
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).expect("help is UTF-8");
    assert!(help.contains("preview"));
    assert!(help.contains("export"));
    assert_eq!(output.stderr, [] as [u8; 0]);
}

#[test]
fn playback_help_describes_calendar_controls_and_rejects_old_flag() {
    for command in ["preview", "export"] {
        let output = Command::new(env!("CARGO_BIN_EXE_codestrand"))
            .args([command, "--help"])
            .output()
            .expect("CLI can start");
        assert!(output.status.success());
        let help = String::from_utf8(output.stdout).expect("help is UTF-8");
        assert!(help.contains("--no-diff-samples"));
        assert!(help.contains("--seconds-per-day"));
        assert!(help.contains("--max-idle-seconds"));
        assert!(!help.contains("--commit-seconds"));
    }
    let output = Command::new(env!("CARGO_BIN_EXE_codestrand"))
        .args(["preview", "--commit-seconds", "0.5"])
        .output()
        .expect("CLI can start");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn playback_docs_describe_overview_framing_and_the_fixed_world_field() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let playback = std::fs::read_to_string(root.join("docs/playback.md")).unwrap();
    let home = std::fs::read_to_string(root.join("docs/index.md")).unwrap();
    let skill =
        std::fs::read_to_string(root.join("skills/codestrand/SKILL.md")).unwrap();
    let index = std::fs::read_to_string(root.join("docs/llms.txt")).unwrap();
    let full = std::fs::read_to_string(root.join("docs/llms-full.txt")).unwrap();
    for guide in [&home, &skill, &full] {
        assert!(guide.contains("fixed field"));
    }
    for guide in [&playback, &index, &full] {
        assert!(guide.contains("static overview"));
        assert!(!guide.contains("detail scale"));
    }
    for guide in [&playback, &full] {
        assert!(
            guide.contains(
                "The repository field keeps the same size in world coordinates"
            )
        );
        assert!(guide.contains("every repository still active from before"));
        assert!(
            guide.contains(
                "If none are active, the first repository has a lead-in tile"
            )
        );
    }
}

#[test]
fn guides_describe_the_packaged_version() {
    let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
    for page in ["getting-started/installation.md", "troubleshooting.md"] {
        let guide = std::fs::read_to_string(docs.join(page)).unwrap();
        let version = env!("CARGO_PKG_VERSION");
        assert!(guide.contains(version), "{page} should describe {version}");
    }
}

#[test]
fn invalid_timing_is_rejected_before_creating_output() {
    for (flag, value) in [
        ("--fps", "0"),
        ("--frames", "1"),
        ("--fps", "241"),
        ("--seconds-per-day", "0"),
        ("--seconds-per-day", "NaN"),
        ("--seconds-per-day", "86401"),
        ("--seconds-per-day", "inf"),
        ("--max-idle-seconds", "0"),
        ("--max-idle-seconds", "0.01"),
        ("--max-idle-seconds", "0.016666665"),
        ("--max-idle-seconds", "86401"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_codestrand"))
            .args(["export", ".", flag, value])
            .output()
            .expect("CLI can start");
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("invalid value"));
    }
}

#[test]
fn export_options_are_checked_before_history_loads() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    std::fs::write(root.join("unparsed.toml"), "fps = [").unwrap();
    std::fs::write(
        root.join("two-targets.toml"),
        "fps=30
[[key]]
frame=0
eye={point=[0,6,8],avatar='A'}
focus={point=[0,0,0]}
",
    )
    .unwrap();
    for (arguments, expected) in [
        (
            &[".", "--resolution", "64x64"][..],
            "export directory already exists",
        ),
        (&["missing/frames"], "parent is not a directory: missing"),
        (
            &["frames", "--video", "missing/out.mkv"],
            "parent is not a directory: missing",
        ),
        (
            &["frames", "--camera-path", "unparsed.toml"],
            "parse camera path",
        ),
        (
            &["frames", "--camera-path", "two-targets.toml"],
            "frame 0 eye: choose a point, avatar, file or directory",
        ),
        (
            &["frames", "--video", "out.mkv", "--ffmpeg", "missing-ffmpeg"],
            "cannot run FFmpeg",
        ),
        (&["frames"], "open local repository"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_codestrand"))
            .current_dir(root)
            .arg("export")
            .args(arguments)
            .args(["--repository", "."])
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(error.contains(expected), "{arguments:?}: {error}");
        assert!(!root.join("frames").exists());
    }
}

#[test]
fn failed_import_leaves_no_export_directory() {
    let scratch = tempfile::tempdir().expect("temporary directory is available");
    let output_dir = scratch.path().join("frames");
    let output = Command::new(env!("CARGO_BIN_EXE_codestrand"))
        .arg("export")
        .arg(&output_dir)
        .arg("--repository")
        .arg(scratch.path())
        .output()
        .expect("CLI can start");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("open local repository"));
    assert!(!output_dir.exists());
}

#[test]
fn planning_trace_lines_follow_the_environment_variable() {
    let scratch = tempfile::tempdir().unwrap();
    let stderr = |traced: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codestrand"));
        command
            .current_dir(scratch.path())
            .args([
                "layout-quality",
                "quality.jsonl",
                "--test-input",
                "synthetic",
            ])
            .env_remove("CODESTRAND_TRACE_PLANNING");
        if traced {
            command.env("CODESTRAND_TRACE_PLANNING", "1");
        }
        let output = command.output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stderr).unwrap()
    };
    let lines = [
        "planning_trace window=global",
        "planning_memory_limit_bytes=",
        "planning_memory_parts ",
        "travel_capture_seconds=",
        "travel_replan ",
        "committing_overlap_observations=",
    ];
    let (quiet, traced) = (stderr(false), stderr(true));
    for line in lines {
        assert!(!quiet.contains(line), "{line} in {quiet}");
        assert!(traced.contains(line), "{line} missing from {traced}");
    }
}

#[test]
fn planning_limits_show_defaults_reject_bad_values_and_report_an_explicit_cap() {
    let scratch = tempfile::tempdir().unwrap();
    let run = |arguments: &[&str]| {
        let output = codestrand_in(scratch.path())
            .args(arguments)
            .output()
            .unwrap();
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };

    let (_, help, _) = run(&["export", "--help"]);
    let (_, limits) = help.split_once("--max-planning-time").unwrap();
    let (time, memory) = limits.split_once("--max-memory").unwrap();
    assert!(time.contains("[default: 5]"), "{time}");
    assert!(!memory.contains("[default"), "{memory}");
    for text in [time, memory] {
        assert!(text.contains("both endpoints inclusive"), "{text}");
    }

    let seconds = "expected seconds between 0.01 and 86400";
    for (key, value, reason) in [
        ("max-planning-time", "0", seconds),
        ("max-planning-time", "86401", seconds),
        ("max-memory", "0", "0 is not in 1..=1048576"),
        ("max-memory", "1048577", "1048577 is not in 1..=1048576"),
    ] {
        let flag = format!("--{key}");
        let (code, _, error) = run(&["export", "frames", &flag, value]);
        assert_eq!(code, Some(2), "{error}");
        let expected = format!("invalid value '{value}' for '{flag} <");
        assert!(
            error.contains(&expected) && error.contains(reason),
            "{error}"
        );

        std::fs::write(
            scratch.path().join("limits.toml"),
            format!("{key} = {value}"),
        )
        .unwrap();
        let (code, _, error) = run(&["export", "frames", "--config", "limits.toml"]);
        assert_eq!(code, Some(1), "{error}");
        let expected = format!("key `{key}`: invalid value '{value}': {reason}");
        assert!(error.contains(&expected), "{error}");
    }

    std::fs::write(scratch.path().join("limits.toml"), "max-memory = 1").unwrap();
    for limit in [&["--max-memory", "1"], &["--config", "limits.toml"]] {
        let planning = [
            "layout-quality",
            "quality.jsonl",
            "--test-input",
            "synthetic",
        ];
        let (code, _, error) = run(&[&planning[..], limit].concat());
        assert_eq!(code, Some(1), "{error}");
        assert!(
            error.contains("explicit --max-memory cap is 1 MiB"),
            "{error}"
        );
    }
    assert!(!scratch.path().join("frames").exists());
}
