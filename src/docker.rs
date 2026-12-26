//! A thin layer over the `docker` command line.

use std::ffi::OsStr;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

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

/// Run docker and collect its output and status.
pub fn output<S: AsRef<OsStr>>(args: &[S]) -> Result<Output> {
    command(args)
        .stdin(Stdio::null())
        .output()
        .context("running docker")
}

/// Run docker and return its trimmed stdout. On failure, the error carries
/// docker's own message.
pub fn capture<S: AsRef<OsStr>>(args: &[S]) -> Result<String> {
    text(output(args)?)
}

/// As [`capture`], with a file as standard input.
pub fn capture_with_input<S: AsRef<OsStr>>(args: &[S], input: &Path) -> Result<String> {
    let input = File::open(input).with_context(|| format!("reading {}", input.display()))?;
    let output = command(args)
        .stdin(input)
        .output()
        .context("running docker")?;
    text(output)
}

/// Run docker with its output going to a new file.
pub fn capture_to_file<S: AsRef<OsStr>>(args: &[S], to: &Path) -> Result<()> {
    let file = File::create(to).with_context(|| format!("writing {}", to.display()))?;
    let output = command(args)
        .stdin(Stdio::null())
        .stdout(file)
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|child| child.wait_with_output())
        .context("running docker")?;
    text(output).map(drop)
}

fn text(output: Output) -> Result<String> {
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8(output.stdout)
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

/// The immutable ID of a local image, or `None` if there is no such image.
pub fn image_id(image: &str) -> Result<Option<String>> {
    // `images` rather than `inspect`: it succeeds with no output for a missing
    // image, so a docker failure is not mistaken for one.
    let ids = capture(&["images", "--quiet", "--no-trunc", image])?;
    Ok(ids.lines().next().map(String::from))
}

/// Pull `image` unless it is already here, and return a reference to exactly
/// the image its tag names now.
pub fn pin(image: &str, platform: &str) -> Result<String> {
    if image_id(image)?.is_none() {
        eprintln!("upt-cip2: pulling {image}");
        capture(&["pull", "--quiet", "--platform", platform, image])
            .with_context(|| format!("pulling {image}"))?;
    }
    let format = "{{range .RepoDigests}}{{println .}}{{end}}";
    let digests = capture(&["image", "inspect", "--format", format, image])?;
    let repository = image.rsplit_once(':').map_or(image, |(name, _)| name);
    digests
        .lines()
        .find(|digest| {
            digest
                .strip_prefix(repository)
                .is_some_and(|rest| rest.starts_with('@'))
        })
        .map(String::from)
        .with_context(|| format!("{image} has no registry digest; remove it to have it pulled"))
}

/// Whether the value of `DOCKER_BUILDKIT` asks for BuildKit, or `None` if it
/// leaves that open. Docker accepts these same values.
fn chosen_builder(setting: &str) -> Result<Option<bool>> {
    match setting {
        "" => Ok(None),
        "1" | "t" | "T" | "true" | "True" | "TRUE" => Ok(Some(true)),
        "0" | "f" | "F" | "false" | "False" | "FALSE" => Ok(Some(false)),
        other => bail!("DOCKER_BUILDKIT must be 0 or 1, not '{other}'"),
    }
}

/// Build an image for `platform` from a Dockerfile that needs no context, and
/// that names the platform of each stage. Progress goes to stderr, keeping
/// stdout for the command the user asked for.
pub fn build(image: &str, platform: &str, dockerfile: &str) -> Result<()> {
    let mut args = vec!["build", "--tag", image];
    // BuildKit labels the image with the platform given here, whatever the last
    // stage has. The legacy builder uses that of the last stage, and given one
    // here, refuses to copy from a stage with another.
    let setting = std::env::var_os("DOCKER_BUILDKIT").unwrap_or_default();
    let buildkit = match chosen_builder(&setting.to_string_lossy())? {
        Some(buildkit) => buildkit,
        None => succeeds(&["buildx", "version"])?,
    };
    if buildkit {
        args.extend(["--platform", platform]);
    }
    args.push("-");
    let mut child = command(&args)
        .env("DOCKER_BUILDKIT", if buildkit { "1" } else { "0" })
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

/// The ID of the image that a container was made from.
pub fn image_of(container: &str) -> Result<String> {
    capture(&["container", "inspect", "--format", "{{.Image}}", container])
}

/// The label of an image, which containers made from it have too.
pub fn image_label(image: &str, name: &str) -> Result<String> {
    let format = format!("{{{{index .Config.Labels {name:?}}}}}");
    capture(&["image", "inspect", "--format", &format, image])
}

/// Whether any command runs in a container, other than the one it was made with.
/// That includes a command whose `docker exec` was killed.
pub fn busy(container: &str) -> Result<bool> {
    let format = "{{len .ExecIDs}}";
    let running = capture(&["container", "inspect", "--format", format, container])?;
    Ok(running != "0")
}

/// Run docker for its effect. Its output goes to stderr, keeping stdout for the
/// command's own result.
pub fn run<S: AsRef<OsStr>>(args: &[S]) -> Result<()> {
    let status = command(args)
        .stdin(Stdio::null())
        .stdout(std::io::stderr())
        .status()
        .context("running docker")?;
    if !status.success() {
        bail!("{status}");
    }
    Ok(())
}

/// Copy a file from a container to the absolute path `to`.
pub fn copy_out(container: &str, from: &str, to: &Path) -> Result<()> {
    capture(&[
        OsStr::new("cp"),
        OsStr::new(&format!("{container}:{from}")),
        to.as_os_str(),
    ])
    .map(drop)
}

/// Copy the contents of a directory into an existing one in a container.
pub fn copy_in(container: &str, from: &Path, to: &str) -> Result<()> {
    capture(&[
        OsStr::new("cp"),
        from.join(".").as_os_str(),
        OsStr::new(&format!("{container}:{to}")),
    ])
    .map(drop)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_choice_of_builder_is_honored() {
        for (setting, want) in [
            ("", None),
            ("0", Some(false)),
            ("false", Some(false)),
            ("1", Some(true)),
            ("true", Some(true)),
        ] {
            assert_eq!(chosen_builder(setting).unwrap(), want, "{setting:?}");
        }
        assert!(chosen_builder("legacy").is_err());
    }
}
