//! Finding and running ffmpeg and ffprobe.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::cancel::CancelToken;
use crate::options::Speed;
use crate::planner::Segment;
use crate::time::Length;
use crate::{Error, Result};

#[cfg(windows)]
pub const INSTALL_HELP: &str =
    "Install FFmpeg with `winget install Gyan.FFmpeg`, then open a new terminal.";
#[cfg(target_os = "macos")]
pub const INSTALL_HELP: &str = "Install FFmpeg with `brew install ffmpeg`.";
#[cfg(not(any(windows, target_os = "macos")))]
pub const INSTALL_HELP: &str = "Install FFmpeg with your package manager, for example `sudo apt install ffmpeg` \
     or `sudo pacman -S ffmpeg`.";

/// How often to look for a cancellation while a process has nothing to say.
const CANCEL_CHECK: Duration = Duration::from_millis(50);
/// How long to wait for a cancelled process to be gone. It normally takes a moment.
const STOP_LIMIT: Duration = Duration::from_secs(5);

/// A command that does not open a console window when the desktop app runs it on Windows.
fn quiet(program: &Path) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[derive(Debug, Clone)]
pub struct Tools {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
}

impl Tools {
    /// Prefers copies next to the application, then whatever is on `PATH`.
    pub fn locate() -> Self {
        let beside_app = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_owned));
        let find = |name: &str| {
            let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
            beside_app
                .as_ref()
                .map(|dir| dir.join(&name))
                .filter(|path| path.is_file())
                .unwrap_or_else(|| name.into())
        };
        Self {
            ffmpeg: find("ffmpeg"),
            ffprobe: find("ffprobe"),
        }
    }

    pub fn ffmpeg(&self) -> Command {
        let mut command = quiet(&self.ffmpeg);
        command.args(["-hide_banner", "-nostdin", "-nostats", "-v", "error"]);
        command
    }

    pub fn ffprobe(&self) -> Command {
        let mut command = quiet(&self.ffprobe);
        command.args(["-hide_banner", "-v", "error"]);
        command
    }

    pub fn check_mp3_encoder(&self) -> Result<()> {
        let output = self.ffmpeg().arg("-encoders").output();
        let output = output.map_err(|e| missing(&self.ffmpeg, e))?;
        if String::from_utf8_lossy(&output.stdout).contains("libmp3lame") {
            Ok(())
        } else {
            Err(Error::NoMp3Encoder)
        }
    }
}

/// Adds the inputs and filters that turn segments into one mono stream.
pub fn add_audio(
    command: &mut Command,
    segments: &[Segment],
    files: &[PathBuf],
    rate: u32,
    speed: Speed,
) {
    for segment in segments {
        // Before -i, so ffmpeg jumps there instead of decoding everything up to it.
        command.args(["-ss", &segment.offset.ffmpeg_seconds()]);
        if let Some(length) = segment.length {
            command.args(["-t", &length.ffmpeg_seconds()]);
        }
        command.arg("-i").arg(&files[segment.file]);
    }

    // Give every part the same format first: files within a book can differ.
    // Some files also have many tiny holes. `async` fills them with silence, so that
    // the audio does not run ahead of the saved positions.
    let count = segments.len();
    let mut filter = String::new();
    for i in 0..count {
        filter += &format!(
            "[{i}:a:0]aresample={rate}:async=1:min_hard_comp=0.03,\
             aformat=sample_fmts=fltp:channel_layouts=mono[a{i}];"
        );
    }
    for i in 0..count {
        filter += &format!("[a{i}]");
    }
    filter += &format!("concat=n={count}:v=0:a=1");
    match speed.as_percent() {
        100 => {}
        // A single step above 2x would skip audio instead of blending it.
        percent if percent > 200 => {
            filter += &format!(",atempo=2,atempo={}", f64::from(percent) / 200.0);
        }
        percent => filter += &format!(",atempo={}", f64::from(percent) / 100.0),
    }
    filter += "[out]";
    command.args(["-filter_complex", &filter, "-map", "[out]"]);
}

fn missing(program: &Path, source: std::io::Error) -> Error {
    Error::FfmpegMissing {
        program: program.display().to_string(),
        source,
    }
}

/// Runs a command to completion and returns its standard output.
pub fn output(command: Command, cancel: &CancelToken) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    run(command, cancel, |line| output.extend(line))?;
    Ok(output)
}

/// Runs ffmpeg, reporting how much audio it has written.
/// Returns the final amount.
pub fn run_with_progress(
    command: Command,
    cancel: &CancelToken,
    mut progress: impl FnMut(Length),
) -> Result<Length> {
    let mut written = Length::ZERO;
    run(command, cancel, |line| {
        if let Ok(line) = std::str::from_utf8(&line)
            && let Some(us) = line.strip_prefix("out_time_us=")
            && let Ok(us) = us.trim().parse::<u64>()
        {
            written = Length::from_ms((us + 500) / 1000);
            progress(written);
        }
    })?;
    Ok(written)
}

/// Runs a command, passing on its standard output line by line. The lines keep their ends, so
/// that together they are the whole output, even if it is not text.
///
/// If `cancel` is used, the process is gone when this returns.
fn run(
    mut command: Command,
    cancel: &CancelToken,
    mut received: impl FnMut(Vec<u8>),
) -> Result<()> {
    cancel.check()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| missing(Path::new(command.get_program()), e))?;
    #[expect(clippy::expect_used, reason = "`stdout` is set to a pipe just above")]
    let stdout = child.stdout.take().expect("stdout is piped");
    #[expect(clippy::expect_used, reason = "`stderr` is set to a pipe just above")]
    let mut stderr = child.stderr.take().expect("stderr is piped");
    // Read both pipes at once, or ffmpeg could block on a full one.
    let errors = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        buffer
    });
    // And not on this thread, which would not notice `cancel` while waiting for output.
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stdout = BufReader::new(stdout);
        loop {
            let mut line = Vec::new();
            match stdout.read_until(b'\n', &mut line) {
                Ok(1..) if sender.send(line).is_ok() => {}
                _ => break,
            }
        }
    });

    loop {
        if cancel.is_cancelled() {
            stop(&mut child);
            // The output ends when everything that could write to it is gone.
            let deadline = Instant::now() + STOP_LIMIT;
            while Instant::now() < deadline
                && lines
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .is_ok()
            {}
            return Err(Error::Cancelled);
        }
        match lines.recv_timeout(CANCEL_CHECK) {
            Ok(line) => received(line),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait().map_err(|e| Error::Ffmpeg(e.to_string()))?;
    let errors = errors.join().unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        Err(failure(&errors))
    }
}

/// Errors do not matter here: it may have ended by itself just now, which is as good.
fn stop(child: &mut Child) {
    // The `ffmpeg.exe` of some package managers, such as Chocolatey, only starts the real one,
    // which would run on. This has to come first, while the launcher still links the two.
    #[cfg(windows)]
    let _ = quiet(Path::new("taskkill"))
        .args(["/T", "/F", "/PID", &child.id().to_string()])
        .stdin(Stdio::null())
        .output();
    let _ = child.kill();
    let _ = child.wait();
}

fn failure(stderr: &[u8]) -> Error {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text.lines().collect();
    let tail = lines[lines.len().saturating_sub(5)..].join("\n");
    Error::Ffmpeg(if tail.is_empty() {
        "it stopped without saying why".into()
    } else {
        tail
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The program that was started can be a small launcher for the real ffmpeg, as with
    /// Chocolatey on Windows, which must not live on.
    #[test]
    fn cancelling_stops_a_process_that_would_never_end() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("endless.wav");
        // Without `-progress`, it prints nothing that could wake us up.
        let mut command = Tools::locate().ffmpeg();
        command.args([
            "-re",
            "-f",
            "lavfi",
            "-i",
            "anullsrc",
            "-flush_packets",
            "1",
        ]);
        command.arg(&file);
        let size = || std::fs::read(&file).map_or(0, |bytes| bytes.len());

        let cancel = CancelToken::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let start = Instant::now();
                while size() < 10_000 && start.elapsed() < Duration::from_secs(20) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                cancel.cancel();
            });
            assert!(matches!(output(command, &cancel), Err(Error::Cancelled)));
        });
        let written = size();
        assert!(written >= 10_000, "it never started");
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(size(), written, "it is still running");
    }

    #[test]
    fn output_is_passed_on_unchanged() {
        let noise = || {
            let mut command = Tools::locate().ffmpeg();
            command.args([
                "-f",
                "lavfi",
                "-i",
                "anoisesrc=seed=1:d=2",
                "-f",
                "s16le",
                "-",
            ]);
            command
        };
        let expected = noise().output().unwrap().stdout;
        assert!(expected.contains(&b'\n') && !expected.ends_with(b"\n"));
        let actual = output(noise(), &CancelToken::new()).unwrap();
        assert!(actual == expected);
    }
}
