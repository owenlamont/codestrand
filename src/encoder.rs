use std::{
    ffi::OsString,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};

const TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_ENCODING: [&str; 6] = [
    "-c:v",
    "libx264",
    "-vf",
    concat!(
        "scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,",
        "setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv"
    ),
    "-crf",
    "18",
];
/// Frames handed to the stdin writer and not yet acknowledged, so encoding overlaps
/// rendering without letting memory grow when `FFmpeg` falls behind.
const MAX_QUEUED_FRAMES: usize = 4;
const STDERR_LIMIT: usize = 65_536;
const INSTALL: &str = "install FFmpeg (Windows: winget install Gyan.FFmpeg; macOS: brew install ffmpeg; Linux: your distribution's ffmpeg package), or set --ffmpeg / CODESTRAND_FFMPEG; PNG export still works without --video";

#[derive(clap::Args, Default)]
pub(super) struct Options {
    /// Stream video instead of PNGs; the directory still receives frames.csv.
    #[arg(long)]
    video: Option<PathBuf>,
    /// Installed `FFmpeg` executable; overrides `CODESTRAND_FFMPEG` and PATH.
    #[arg(long, requires = "video", value_hint = clap::ValueHint::CommandName)]
    ffmpeg: Option<PathBuf>,
    /// Replace default encoding options; repeat once per argument, e.g. --ffmpeg-arg=-crf.
    #[arg(long, requires = "video", allow_hyphen_values = true)]
    ffmpeg_arg: Vec<OsString>,
}

fn executable(explicit: Option<&Path>, environment: Option<OsString>) -> PathBuf {
    explicit.map_or_else(
        || environment.map_or_else(|| PathBuf::from("ffmpeg"), PathBuf::from),
        Path::to_path_buf,
    )
}

impl Options {
    fn executable(&self) -> PathBuf {
        executable(
            self.ffmpeg.as_deref(),
            std::env::var_os("CODESTRAND_FFMPEG"),
        )
    }

    /// Runs `FFmpeg` and, with the default options, encodes one blank frame.
    pub(super) fn check(
        &self,
        fps: u16,
        resolution: crate::resolution::Resolution,
    ) -> anyhow::Result<()> {
        let Some(output) = &self.video else {
            return Ok(());
        };
        if output.exists() {
            bail!(
                "video output already exists: {} (choose a new filename)",
                output.display()
            );
        }
        crate::export::check_parent(output)?;
        let path = self.executable();
        let mut version = command(&path);
        version.arg("-version");
        Encoder::spawn(&mut version)
            .and_then(|mut process| process.finish())
            .with_context(|| {
                format!("cannot run FFmpeg at {}; {INSTALL}", path.display())
            })?;
        if !self.ffmpeg_arg.is_empty() {
            return Ok(());
        }
        let mut probe = command(&path);
        probe.args(input_args(fps, &resolution.to_string()));
        probe.args(DEFAULT_ENCODING).args(["-f", "null", "-"]);
        let mut encoder = Encoder::spawn(&mut probe)?;
        let frame = usize::from(resolution.width) * usize::from(resolution.height) * 4;
        encoder
            .write(vec![0; frame])
            .and_then(|()| encoder.finish())
            .with_context(|| format!("FFmpeg could not encode a {resolution} frame with libx264; install a libx264-enabled build or select another encoder with repeated --ffmpeg-arg options"))
    }

    pub(super) fn start(
        &self,
        fps: u16,
        resolution: crate::resolution::Resolution,
    ) -> anyhow::Result<Option<Encoder>> {
        let Some(output) = &self.video else {
            return Ok(None);
        };
        let mut encode = command(&self.executable());
        encode.args(input_args(fps, &resolution.to_string()));
        encode.args(output_args(&self.ffmpeg_arg));
        encode.arg(output);
        let mut encoder = Encoder::spawn(&mut encode)?;
        encoder.output = Some(output.clone());
        Ok(Some(encoder))
    }
}

fn command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command.env_remove("GH_TOKEN").env_remove("GITHUB_TOKEN");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

fn input_args(fps: u16, size: &str) -> Vec<OsString> {
    [
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-n",
        "-f",
        "rawvideo",
        "-pixel_format",
        "rgb24",
        "-video_size",
        size,
        "-framerate",
        &fps.to_string(),
        "-i",
        "pipe:0",
    ]
    .into_iter()
    .map(OsString::from)
    .collect()
}

fn output_args(custom: &[OsString]) -> Vec<OsString> {
    if custom.is_empty() {
        DEFAULT_ENCODING
            .into_iter()
            .chain(["-movflags", "+faststart"])
            .map(OsString::from)
            .collect()
    } else {
        custom.to_vec()
    }
}

pub(super) struct Encoder {
    child: Child,
    output: Option<PathBuf>,
    input: Option<Sender<Vec<u8>>>,
    written: Receiver<std::io::Result<()>>,
    queued: usize,
    timeout: Duration,
    stderr: Receiver<std::io::Result<Vec<u8>>>,
}

impl Encoder {
    fn spawn(command: &mut Command) -> anyhow::Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("start FFmpeg subprocess")?;
        let mut stdin = child.stdin.take().context("open FFmpeg stdin")?;
        let mut stderr = child.stderr.take().context("open FFmpeg stderr")?;
        let (input, frames) = mpsc::channel::<Vec<u8>>();
        let (ack, written) = mpsc::channel();
        thread::spawn(move || {
            let mut rgb = Vec::new();
            for frame in frames {
                rgb.clear();
                rgb.extend(
                    frame
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .flat_map(|pixel| &pixel[..3]),
                );
                let result = stdin.write_all(&rgb);
                let failed = result.is_err();
                if ack.send(result).is_err() || failed {
                    break;
                }
            }
        });
        let (errors, diagnostics) = mpsc::channel();
        thread::spawn(move || {
            let _ = errors.send(read_tail(&mut stderr));
        });
        Ok(Self {
            child,
            output: None,
            input: Some(input),
            written,
            queued: 0,
            timeout: TIMEOUT,
            stderr: diagnostics,
        })
    }

    /// Queues one tightly packed RGBA8 frame; `FFmpeg` receives it as rgb24.
    pub(super) fn write(&mut self, frame: Vec<u8>) -> anyhow::Result<()> {
        if let Err(error) = self.queue(frame) {
            let finish = self.finish();
            bail!(
                "{error:#}; {}",
                finish.err().map_or_else(
                    || "FFmpeg closed its input early".to_owned(),
                    |error| format!("{error:#}")
                )
            );
        }
        Ok(())
    }

    fn queue(&mut self, frame: Vec<u8>) -> anyhow::Result<()> {
        while self.queued > 0 {
            let result = if self.queued < MAX_QUEUED_FRAMES {
                match self.written.try_recv() {
                    Ok(result) => result,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        bail!("FFmpeg frame writer stopped")
                    }
                }
            } else {
                self.written
                    .recv_timeout(self.timeout)
                    .context("FFmpeg frame delivery timed out or disconnected")?
            };
            self.acknowledge(result)?;
        }
        self.input
            .as_ref()
            .context("FFmpeg input is closed")?
            .send(frame)?;
        self.queued += 1;
        Ok(())
    }

    fn drain(&mut self) -> anyhow::Result<()> {
        while self.queued > 0 {
            let result = self
                .written
                .recv_timeout(self.timeout)
                .context("FFmpeg stopped reading queued frames")?;
            self.acknowledge(result)?;
        }
        Ok(())
    }

    fn acknowledge(&mut self, result: std::io::Result<()>) -> anyhow::Result<()> {
        self.queued -= 1;
        result.context("write frame to FFmpeg")
    }

    pub(super) fn finish(&mut self) -> anyhow::Result<()> {
        self.finish_with_quiet_period(TIMEOUT)
    }

    fn finish_with_quiet_period(&mut self, quiet: Duration) -> anyhow::Result<()> {
        self.input.take();
        // The output can stay unchanged while FFmpeg reads queued frames.
        let delivered = self.drain();
        let status = wait_for_output(&mut self.child, self.output.as_deref(), quiet);
        if status.is_err() {
            let _ = self.child.kill();
            let _ = wait(&mut self.child, Duration::from_secs(2));
        }
        let stderr = self
            .stderr
            .recv_timeout(Duration::from_secs(2))
            .context("FFmpeg stderr did not close")??;
        let diagnostic = String::from_utf8_lossy(&stderr);
        let status = status
            .with_context(|| format!("FFmpeg did not finish: {diagnostic}"))
            .map_err(|error| match &delivered {
                Err(undelivered) => error.context(format!("{undelivered:#}")),
                Ok(()) => error,
            })?;
        if !status.success() {
            bail!("FFmpeg exited with {status}: {diagnostic}");
        }
        delivered
    }
}

fn wait_for_output(
    child: &mut Child,
    output: Option<&Path>,
    quiet: Duration,
) -> anyhow::Result<ExitStatus> {
    let mut quiet_for = output_progress(output, Instant::now);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if quiet_for() >= quiet {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            bail!("FFmpeg output made no progress for {quiet:?}");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn output_progress(
    output: Option<&Path>,
    now: impl FnMut() -> Instant,
) -> impl FnMut() -> Duration {
    track_progress(
        move || {
            output
                .and_then(|path| std::fs::metadata(path).ok())
                .map(|metadata| (metadata.len(), metadata.modified().ok()))
        },
        now,
    )
}

fn track_progress<T: PartialEq>(
    mut fingerprint: impl FnMut() -> T,
    mut now: impl FnMut() -> Instant,
) -> impl FnMut() -> Duration {
    let mut previous = fingerprint();
    let mut last_progress = now();
    move || {
        let current = fingerprint();
        let now = now();
        if current != previous {
            previous = current;
            last_progress = now;
        }
        now - last_progress
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = wait(&mut self.child, Duration::from_secs(2));
    }
}

fn wait(child: &mut Child, timeout: Duration) -> anyhow::Result<ExitStatus> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if start.elapsed() >= timeout {
            bail!("timed out waiting for FFmpeg after {timeout:?}");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn read_tail(reader: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut tail = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Ok(tail);
        }
        tail.extend_from_slice(&buffer[..count]);
        if tail.len() > STDERR_LIMIT {
            tail.drain(..tail.len() - STDERR_LIMIT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_encoder_does_not_inherit_the_github_token() {
        let command = command(Path::new("ffmpeg"));
        let removed: Vec<_> = command.get_envs().collect();
        for name in ["GH_TOKEN", "GITHUB_TOKEN"] {
            assert!(removed.contains(&(name.as_ref(), None)), "{name}");
        }
    }

    #[test]
    fn discovery_precedence_and_encoding_arguments() {
        assert_eq!(
            executable(Some(Path::new("explicit")), Some("environment".into())),
            PathBuf::from("explicit")
        );
        assert_eq!(
            executable(None, Some("environment".into())),
            PathBuf::from("environment")
        );
        assert_eq!(executable(None, None), PathBuf::from("ffmpeg"));
        let input = input_args(24, "1280x720");
        assert!(input.windows(2).any(|pair| pair == ["-framerate", "24"]));
        assert!(
            input
                .windows(2)
                .any(|pair| pair == ["-pixel_format", "rgb24"])
        );
        assert_eq!(input.last().unwrap(), "pipe:0");
        let defaults = output_args(&[]);
        assert!(defaults.windows(2).any(|pair| pair == ["-c:v", "libx264"]));
        let filter = defaults.windows(2).find(|pair| pair[0] == "-vf").unwrap()[1]
            .to_str()
            .unwrap();
        assert_eq!(
            filter.split(',').collect::<Vec<_>>(),
            [
                "scale=out_color_matrix=bt709:out_range=tv",
                "format=yuv420p",
                "setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709:range=tv"
            ]
        );
        let custom = vec!["-c:v".into(), "ffv1".into()];
        assert_eq!(output_args(&custom), custom);
    }

    #[test]
    fn stderr_tail_is_bounded() {
        let mut bytes = vec![b'x'; STDERR_LIMIT * 3];
        bytes.extend_from_slice(b"final diagnostic");
        let tail = read_tail(&mut bytes.as_slice()).unwrap();
        assert_eq!(tail.len(), STDERR_LIMIT);
        assert!(tail.ends_with(b"final diagnostic"));
    }

    fn fake_ffmpeg() -> (tempfile::TempDir, PathBuf) {
        let scratch = tempfile::tempdir().unwrap();
        let source = scratch.path().join("fake.rs");
        let binary = scratch
            .path()
            .join(format!("fake{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(
            &source,
            r#"
use std::io::{Read, Write};
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "-version") { return; }
    if std::env::current_exe().unwrap().file_stem().unwrap() == "no-x264" {
        eprintln!("Unknown encoder 'libx264'");
        std::process::exit(1);
    }
    if args.iter().any(|arg| arg == "fail") {
        let mut stderr = std::io::stderr().lock();
        stderr.write_all(&vec![b'x'; 200_000]).unwrap();
        writeln!(stderr, "deliberate encoder failure").unwrap();
        std::process::exit(7);
    }
    if args.iter().any(|arg| arg == "slow") {
        let mut frame = vec![0; 3 << 20];
        while std::io::stdin().read_exact(&mut frame).is_ok() {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        return;
    }
    if args.iter().any(|arg| arg == "late-fail") {
        std::thread::sleep(std::time::Duration::from_millis(600));
        eprintln!("deliberate late failure");
        std::process::exit(7);
    }
    if args.iter().any(|arg| arg == "stall") {
        std::thread::sleep(std::time::Duration::from_secs(60));
        return;
    }
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes).unwrap();
    if let Some(path) = args.last().filter(|path| path.as_str() != "-") {
        std::fs::write(path, bytes).unwrap();
    }
}
"#,
        )
        .unwrap();
        let status = Command::new("rustc")
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .status()
            .unwrap();
        assert!(status.success());
        (scratch, binary)
    }

    #[test]
    fn fake_ffmpeg_handles_streaming_failures_and_discovery() {
        let (scratch, binary) = fake_ffmpeg();
        let output = scratch.path().join("video with spaces.mp4");
        let options = Options {
            video: Some(output.clone()),
            ffmpeg: Some(binary.clone()),
            ffmpeg_arg: vec!["custom".into()],
        };
        let mut encoder = options
            .start(30, crate::resolution::Resolution::default())
            .unwrap()
            .unwrap();
        encoder.write(vec![1, 2, 3, 255]).unwrap();
        encoder.write(vec![4, 5, 6, 255]).unwrap();
        encoder.finish().unwrap();
        assert_eq!(std::fs::read(&output).unwrap(), [1, 2, 3, 4, 5, 6]);
        assert!(
            options
                .check(30, crate::resolution::Resolution::default())
                .err()
                .unwrap()
                .to_string()
                .contains("already exists")
        );
        let mut failing = command(&binary);
        failing.arg("fail");
        let mut encoder = Encoder::spawn(&mut failing).unwrap();
        encoder.write(vec![0; 2_000_000]).unwrap();
        let error = encoder.finish().unwrap_err();
        assert!(format!("{error:#}").contains("deliberate encoder failure"));
        let mut stalled = command(&binary);
        stalled.arg("stall");
        let mut encoder = Encoder::spawn(&mut stalled).unwrap();
        assert!(wait(&mut encoder.child, Duration::from_millis(20)).is_err());
        drop(encoder);
        let options = Options {
            video: Some(scratch.path().join("missing.mp4")),
            ffmpeg: Some(scratch.path().join("missing")),
            ffmpeg_arg: Vec::new(),
        };
        let error = options
            .check(30, crate::resolution::Resolution::default())
            .unwrap_err();
        assert!(format!("{error:#}").contains("PNG export still works"));
        Options::default()
            .check(30, crate::resolution::Resolution::default())
            .unwrap();
        assert!(
            Options::default()
                .start(30, crate::resolution::Resolution::default())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn stalled_encoder_queues_a_bounded_number_of_frames() {
        let (_scratch, binary) = fake_ffmpeg();
        let mut stalled = command(&binary);
        stalled.arg("stall");
        let mut encoder = Encoder::spawn(&mut stalled).unwrap();
        encoder.timeout = Duration::from_millis(200);
        // Each frame outgrows the pipe buffer, so the unread first one blocks the writer.
        for _ in 0..MAX_QUEUED_FRAMES {
            encoder.queue(vec![0; 1 << 20]).unwrap();
        }
        let error = encoder.queue(vec![0; 1 << 20]).unwrap_err();
        assert!(format!("{error:#}").contains("timed out"));
        assert_eq!(encoder.queued, MAX_QUEUED_FRAMES);
    }

    #[test]
    fn finishing_keeps_the_diagnostic_of_an_encoder_that_stops_reading() {
        let (_scratch, binary) = fake_ffmpeg();
        let mut late = command(&binary);
        late.arg("late-fail");
        let mut encoder = Encoder::spawn(&mut late).unwrap();
        encoder.timeout = Duration::from_millis(200);
        encoder.write(vec![0; 4 << 20]).unwrap();
        let error = encoder
            .finish_with_quiet_period(Duration::from_secs(5))
            .unwrap_err();
        assert!(format!("{error:#}").contains("deliberate late failure"));
    }

    #[test]
    fn finishing_waits_for_queued_frames_before_timing_output() {
        let (_scratch, binary) = fake_ffmpeg();
        let mut slow = command(&binary);
        slow.arg("slow");
        let mut encoder = Encoder::spawn(&mut slow).unwrap();
        // Reading the queue takes over a second, longer than the quiet period.
        for _ in 0..MAX_QUEUED_FRAMES {
            encoder.write(vec![0; 4 << 20]).unwrap();
        }
        encoder
            .finish_with_quiet_period(Duration::from_millis(500))
            .unwrap();
    }

    #[test]
    fn selected_encoder_is_checked_before_planning() {
        let (scratch, binary) = fake_ffmpeg();
        let mut options = Options {
            video: Some(scratch.path().join("default.mp4")),
            ffmpeg: Some(binary.clone()),
            ffmpeg_arg: Vec::new(),
        };
        options
            .check(30, crate::resolution::Resolution::default())
            .unwrap();
        assert!(!scratch.path().join("default.mp4").exists());
        let mut encoder = options
            .start(30, crate::resolution::Resolution::default())
            .unwrap()
            .unwrap();
        encoder.write(vec![5; 12]).unwrap();
        encoder.finish().unwrap();
        let no_x264 = scratch
            .path()
            .join(format!("no-x264{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(&binary, &no_x264).unwrap();
        let output = scratch.path().join("unavailable.mp4");
        options.video = Some(output.clone());
        options.ffmpeg = Some(no_x264);
        let error = options
            .check(30, crate::resolution::Resolution::default())
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("Unknown encoder 'libx264'"));
        assert!(message.contains("--ffmpeg-arg"));
        assert!(!output.exists());
        options.ffmpeg = Some(binary);
        options.ffmpeg_arg = vec!["fail".into()];
        options
            .check(30, crate::resolution::Resolution::default())
            .unwrap();
        assert!(!output.exists());
    }

    #[test]
    fn finishing_tracks_growing_output() {
        let output = tempfile::NamedTempFile::new().unwrap();
        let modified = output.as_file().metadata().unwrap().modified().unwrap();
        let start = Instant::now();
        let interval = Duration::from_millis(900);
        let mut clock = (0..=4).map(|step| start + interval * step);
        let mut quiet_for =
            output_progress(Some(output.path()), || clock.next().unwrap());

        for size in 1..=3 {
            std::fs::write(output.path(), vec![0; size]).unwrap();
            output.as_file().set_modified(modified).unwrap();
            assert_eq!(quiet_for(), Duration::ZERO);
        }

        assert_eq!(quiet_for(), interval);
    }

    #[test]
    fn finishing_tracks_output_whose_modification_time_alone_changes() {
        let output = tempfile::NamedTempFile::new().unwrap();
        let start = Instant::now();
        let interval = Duration::from_millis(900);
        let mut clock = (0..=4).map(|step| start + interval * step);
        let mut quiet_for =
            output_progress(Some(output.path()), || clock.next().unwrap());

        for step in 1_u64..=3 {
            let modified = std::time::UNIX_EPOCH + Duration::from_secs(step * 2);
            output.as_file().set_modified(modified).unwrap();
            assert_eq!(quiet_for(), Duration::ZERO);
        }

        assert_eq!(quiet_for(), interval);
    }

    #[test]
    fn slow_metadata_read_resets_quiet_interval_when_output_grows() {
        use std::cell::Cell;

        let start = Instant::now();
        let quiet = Duration::from_secs(1);
        let clock = Cell::new(start);
        let mut size = [0, 1, 1, 1].into_iter();
        let mut quiet_for = track_progress(
            || {
                let size = size.next().unwrap();
                if clock.get() == start + quiet / 2 {
                    clock.set(start + quiet * 2);
                }
                size
            },
            || clock.get(),
        );

        clock.set(start + quiet / 2);
        assert_eq!(quiet_for(), Duration::ZERO);
        clock.set(start + quiet * 2 + quiet / 2);
        assert_eq!(quiet_for(), quiet / 2);
        clock.set(start + quiet * 3);
        assert_eq!(quiet_for(), quiet);
    }

    #[test]
    fn finishing_reaps_a_quiet_encoder() {
        let (_scratch, binary) = fake_ffmpeg();
        let mut stalled = command(&binary);
        stalled.arg("stall");
        let mut encoder = Encoder::spawn(&mut stalled).unwrap();
        let error = encoder
            .finish_with_quiet_period(Duration::from_millis(500))
            .unwrap_err();
        assert!(format!("{error:#}").contains("output made no progress"));
        assert!(encoder.child.try_wait().unwrap().is_some());
    }
}
