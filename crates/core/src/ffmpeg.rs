//! Finding and running ffmpeg and ffprobe.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
        let mut command = Command::new(&self.ffmpeg);
        command.args(["-hide_banner", "-nostdin", "-nostats", "-v", "error"]);
        command
    }

    pub fn ffprobe(&self) -> Command {
        let mut command = Command::new(&self.ffprobe);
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
pub fn output(mut command: Command) -> Result<Vec<u8>> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| missing(Path::new(command.get_program()), e))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(failure(&output.stderr))
    }
}

/// Runs ffmpeg, reporting how much audio it has written.
/// Returns the final amount.
pub fn run_with_progress(mut command: Command, mut progress: impl FnMut(Length)) -> Result<Length> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| missing(Path::new(command.get_program()), e))?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    // Read both pipes at once, or ffmpeg could block on a full one.
    let errors = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        buffer
    });

    let mut written = Length::ZERO;
    for line in BufReader::new(stdout).lines().map_while(|line| line.ok()) {
        if let Some(us) = line.strip_prefix("out_time_us=")
            && let Ok(us) = us.trim().parse::<u64>()
        {
            written = Length::from_ms((us + 500) / 1000);
            progress(written);
        }
    }
    let status = child.wait().map_err(|e| Error::Ffmpeg(e.to_string()))?;
    let errors = errors.join().unwrap_or_default();
    if status.success() {
        Ok(written)
    } else {
        Err(failure(&errors))
    }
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
