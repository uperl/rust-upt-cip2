//! A thin layer over the `docker` command line.

use std::ffi::OsStr;
use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::config::Arch;

/// A container, as reported by `docker ps`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Container {
    #[serde(rename = "ID")]
    pub id: String,
    pub state: String,
}

fn command<S: AsRef<OsStr>>(args: &[S]) -> Command {
    let mut command = Command::new("docker");
    command.args(args);
    command
}

/// Run docker and return its trimmed stdout. On failure, the error carries
/// docker's own message.
pub fn capture<S: AsRef<OsStr>>(args: &[S]) -> Result<String> {
    let out = command(args)
        .stdin(Stdio::null())
        .output()
        .context("running docker")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8(out.stdout)
        .context("docker wrote invalid UTF-8")?
        .trim()
        .to_string())
}

/// Whether docker succeeds, for commands whose failure is an answer.
pub fn succeeds<S: AsRef<OsStr>>(args: &[S]) -> Result<bool> {
    let status = command(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("running docker")?;
    Ok(status.success())
}

pub fn image_exists(image: &str) -> Result<bool> {
    // `images` rather than `inspect`: it succeeds with no output for a missing
    // image, so a docker failure is not mistaken for one.
    Ok(!capture(&["images", "--quiet", image])?.is_empty())
}

/// Build an image from a Dockerfile that needs no context. Progress goes to
/// stderr, keeping stdout for the command the user asked for.
pub fn build(image: &str, platform: &str, dockerfile: &str) -> Result<()> {
    let mut child = command(&["build", "--platform", platform, "--tag", image, "-"])
        .stdin(Stdio::piped())
        .stdout(std::io::stderr())
        .spawn()
        .context("running docker")?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let written = stdin.write_all(dockerfile.as_bytes());
    drop(stdin);
    let status = child.wait().context("waiting for docker build")?;
    if !status.success() {
        bail!("docker build failed ({status})");
    }
    written.context("sending the Dockerfile to docker build")
}

/// The architecture docker runs natively.
pub fn native_arch() -> Result<Arch> {
    match capture(&["version", "--format", "{{.Server.Arch}}"])?.as_str() {
        "amd64" => Ok(Arch::X86_64),
        "386" => Ok(Arch::I686),
        "arm64" => Ok(Arch::Aarch64),
        other => bail!("unrecognized docker architecture '{other}'; set `arch` for this target"),
    }
}

/// Containers, running or not, that carry every one of `labels`.
pub fn containers(labels: &[(&str, &str)]) -> Result<Vec<Container>> {
    let mut args = ["ps", "--all", "--no-trunc", "--format", "{{json .}}"]
        .map(String::from)
        .to_vec();
    for (name, value) in labels {
        args.extend(["--filter".to_string(), format!("label={name}={value}")]);
    }
    capture(&args)?
        .lines()
        .map(|line| serde_json::from_str(line).context("reading docker ps output"))
        .collect()
}

pub fn label(container: &str, name: &str) -> Result<String> {
    let format = format!("{{{{index .Config.Labels {name:?}}}}}");
    capture(&["container", "inspect", "--format", &format, container])
}

/// Run docker attached to our own stdin, stdout and stderr, and return its
/// exit status. On Unix this replaces the process, and returns only on error.
pub fn attach<S: AsRef<OsStr>>(args: &[S]) -> Result<u8> {
    let mut command = command(args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec()).context("running docker")
    }
    #[cfg(not(unix))]
    {
        let status = command.status().context("running docker")?;
        Ok(status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or(1))
    }
}
