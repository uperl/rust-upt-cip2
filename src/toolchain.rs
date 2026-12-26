//! Upstream Rust, Go and Zig toolchains.
//!
//! A selector such as `stable` is resolved with the project's own release index to
//! one version, which then is part of the image that has it. All downloads happen in
//! a stage of the image's build that does not depend on the Perl. So an image either
//! has complete and verified toolchains, or it does not exist.

use std::collections::BTreeMap;
use std::fmt;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::config::Arch;
use crate::perl;

const GO_INDEX: &str = "https://go.dev/dl/?mode=json&include=all";
const ZIG_INDEX: &str = "https://ziglang.org/download/index.json";
const RUST_CHANNELS: &str = "https://static.rust-lang.org/dist/channel-rust-";

/// The release of rustup that installs Rust, and the SHA-256 checksums of its
/// `rustup-init`, by architecture.
const RUSTUP_VERSION: &str = "1.29.4";
const RUSTUP_X86_64: &str = "dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13";
const RUSTUP_I686: &str = "09a2d27c8ff885f355a83bf66cd1a40954db00515a6951dc47fae9512a3f9f78";

/// The stage that downloads toolchains.
const STAGE: &str = "toolchains";

/// Where Go and Zig are installed. Rust is in the home directory, as is usual, since
/// `rustup` and `cargo` write there.
const DIR: &str = "/opt/cip2";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Go,
    Rust,
    Zig,
}

impl fmt::Display for Tool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.serialize(f)
    }
}

impl Tool {
    /// Variables that select a toolchain, or where it is. CIP2 sets these, or needs
    /// them to be unset, for a target that has this one.
    fn env(self) -> &'static [&'static str] {
        match self {
            Tool::Go => &["GOROOT", "GOTOOLCHAIN"],
            Tool::Rust => &["CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN"],
            Tool::Zig => &[],
        }
    }

    fn check_selector(self, text: &str) -> Result<(), String> {
        let parts = numbers(text).map(|parts| parts.len());
        let (valid, expected) = match self {
            Tool::Go => (
                text == "stable" || matches!(parts, Some(2 | 3)) || is_go_prerelease(text),
                "\"stable\", a series such as \"1.26\" or an exact release such as \"1.26.3\"",
            ),
            Tool::Rust => {
                let dated = ["beta-", "nightly-"]
                    .iter()
                    .any(|channel| text.strip_prefix(channel).is_some_and(is_date));
                (
                    ["stable", "beta", "nightly"].contains(&text)
                        || matches!(parts, Some(2 | 3))
                        || dated,
                    "\"stable\", \"beta\", \"nightly\", a dated one such as \
                     \"nightly-2026-12-01\", a series such as \"1.85\" or an exact release such \
                     as \"1.85.1\"",
                )
            }
            Tool::Zig => (
                ["stable", "master"].contains(&text) || parts == Some(3),
                "\"stable\", \"master\" or an exact release such as \"0.14.1\"",
            ),
        };
        if valid {
            Ok(())
        } else {
            Err(format!(
                "invalid {self} version '{text}': expected {expected}"
            ))
        }
    }
}

/// `1.2.3` as numbers, if each has only one spelling.
fn numbers(text: &str) -> Option<Vec<u32>> {
    text.split('.').map(perl::component).collect()
}

/// Such as `1.28rc1`.
fn is_go_prerelease(text: &str) -> bool {
    ["rc", "beta"].iter().any(|kind| {
        text.split_once(kind).is_some_and(|(release, count)| {
            matches!(numbers(release).as_deref(), Some([_, _])) && perl::component(count).is_some()
        })
    })
}

fn is_date(text: &str) -> bool {
    text.len() == 10
        && text.bytes().enumerate().all(|(i, byte)| match i {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// The toolchains that were asked for, and the selector for each.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "BTreeMap<Tool, String>")]
pub struct Toolchains(BTreeMap<Tool, String>);

impl TryFrom<BTreeMap<Tool, String>> for Toolchains {
    type Error = String;

    fn try_from(selectors: BTreeMap<Tool, String>) -> Result<Self, String> {
        for (tool, selector) in &selectors {
            tool.check_selector(selector)?;
        }
        Ok(Toolchains(selectors))
    }
}

impl Toolchains {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// These, with the selectors in `own` instead of or in addition to them.
    pub fn with(&self, own: &Self) -> Self {
        let mut all = self.0.clone();
        all.extend(own.0.clone());
        Toolchains(all)
    }

    /// Whether one of them needs CIP2 to be in charge of this variable.
    pub fn reserve(&self, variable: &str) -> bool {
        self.0.keys().any(|tool| tool.env().contains(&variable))
    }

    /// Find out which version each selector means now. `fetch` gets the text at a URL.
    pub fn resolve(
        &self,
        arch: Arch,
        fetch: impl Fn(&str) -> Result<String>,
    ) -> Result<Vec<Resolved>> {
        self.0
            .iter()
            .map(|(&tool, selector)| {
                let (version, archive) = match tool {
                    Tool::Go => {
                        let (version, archive) = go(&fetch(GO_INDEX)?, selector, arch)?;
                        (version, Some(archive))
                    }
                    Tool::Rust => (rust(selector, arch, &fetch)?, None),
                    Tool::Zig => {
                        let (version, archive) = zig(&fetch(ZIG_INDEX)?, selector, arch)?;
                        (version, Some(archive))
                    }
                };
                if *selector != version {
                    eprintln!("upt-cip2: {tool} {selector} is {version}");
                }
                Ok(Resolved {
                    tool,
                    version,
                    archive,
                })
            })
            .collect()
    }
}

impl fmt::Display for Toolchains {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let all: Vec<_> = self.0.iter().map(|(t, s)| format!("{t} {s}")).collect();
        f.write_str(&all.join(", "))
    }
}

/// One version of a toolchain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub tool: Tool,
    pub version: String,
    /// Not for Rust, which rustup downloads and verifies.
    archive: Option<Archive>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Archive {
    url: String,
    sha256: String,
}

impl Archive {
    /// These are about to be part of a Dockerfile and its shell commands.
    fn new(site: &str, url: String, sha256: String) -> Result<Self> {
        let plain = |c: char| c.is_ascii_alphanumeric() || "-._/+".contains(c);
        if !url
            .strip_prefix(site)
            .is_some_and(|path| path.chars().all(plain))
        {
            bail!("the release index has an unexpected URL: {url:?}");
        }
        if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("the release index has no valid checksum for {url}");
        }
        Ok(Archive { url, sha256 })
    }
}

fn go(index: &str, selector: &str, arch: Arch) -> Result<(String, Archive)> {
    #[derive(Deserialize)]
    struct Release {
        version: String,
        stable: bool,
        files: Vec<File>,
    }
    #[derive(Deserialize)]
    struct File {
        filename: String,
        os: String,
        arch: String,
        sha256: String,
        kind: String,
    }

    let releases: Vec<Release> =
        serde_json::from_str(index).context("reading the index of Go releases")?;
    // The first release of a series had no third number until 1.21.
    let padded = |text: &str| {
        let mut parts = numbers(text)?;
        parts.resize(3, 0);
        Some(parts)
    };
    let series = numbers(selector).filter(|parts| parts.len() == 2);
    let release = releases
        .iter()
        .filter_map(|release| Some((release.version.strip_prefix("go")?, release)))
        .filter(|(version, release)| match (&series, padded(version)) {
            _ if selector == "stable" => release.stable && padded(version).is_some(),
            (Some(series), Some(parts)) => release.stable && parts.starts_with(series),
            (None, Some(parts)) => padded(selector) == Some(parts),
            (_, None) => *version == selector,
        })
        .max_by_key(|(version, _)| padded(version));
    let (version, release) =
        release.with_context(|| format!("there is no Go release for '{selector}'"))?;

    let name = match arch {
        Arch::X86_64 => "amd64",
        Arch::I686 => "386",
        Arch::Aarch64 => "arm64",
        Arch::Armv7 => "armv6l",
        Arch::Ppc64le => "ppc64le",
        Arch::Riscv64 => "riscv64",
        Arch::S390x => "s390x",
    };
    let file = release
        .files
        .iter()
        .find(|file| file.os == "linux" && file.arch == name && file.kind == "archive")
        .with_context(|| format!("Go {version} is not available for {arch}"))?;
    let site = "https://go.dev/dl/";
    let url = format!("{site}{}", file.filename);
    let archive = Archive::new(site, url, file.sha256.clone())?;
    Ok((version.to_string(), archive))
}

fn zig(index: &str, selector: &str, arch: Arch) -> Result<(String, Archive)> {
    #[derive(Deserialize)]
    struct File {
        tarball: String,
        shasum: String,
    }

    let index: BTreeMap<String, serde_json::Map<String, serde_json::Value>> =
        serde_json::from_str(index).context("reading the index of Zig releases")?;
    let release = if selector == "stable" {
        index
            .iter()
            .filter(|(name, _)| numbers(name).is_some())
            .max_by_key(|(name, _)| numbers(name))
    } else {
        index.get_key_value(selector)
    };
    let (name, release) =
        release.with_context(|| format!("there is no Zig release for '{selector}'"))?;
    // Only `master` has this, as its name is not a version.
    let version = match release.get("version") {
        Some(version) => version.as_str().context("reading the version of Zig")?,
        None if name == "master" => bail!("the index does not say which Zig master is"),
        None => name,
    };
    if !version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c))
    {
        bail!("the release index has an unexpected version: {version:?}");
    }

    // Some were renamed.
    let names: &[&str] = match arch {
        Arch::X86_64 => &["x86_64-linux"],
        Arch::I686 => &["x86-linux", "i386-linux"],
        Arch::Aarch64 => &["aarch64-linux"],
        Arch::Armv7 => &["arm-linux", "armv7a-linux"],
        Arch::Ppc64le => &["powerpc64le-linux"],
        Arch::Riscv64 => &["riscv64-linux"],
        Arch::S390x => &["s390x-linux"],
    };
    let file = names
        .iter()
        .find_map(|name| release.get(*name))
        .with_context(|| format!("Zig {version} is not available for {arch}"))?;
    let file = File::deserialize(file).context("reading the index of Zig releases")?;
    let archive = Archive::new("https://ziglang.org/", file.tarball, file.shasum)?;
    Ok((version.to_string(), archive))
}

fn rust_triple(arch: Arch) -> &'static str {
    match arch {
        Arch::X86_64 => "x86_64-unknown-linux-gnu",
        Arch::I686 => "i686-unknown-linux-gnu",
        Arch::Aarch64 => "aarch64-unknown-linux-gnu",
        Arch::Armv7 => "armv7-unknown-linux-gnueabihf",
        Arch::Ppc64le => "powerpc64le-unknown-linux-gnu",
        Arch::Riscv64 => "riscv64gc-unknown-linux-gnu",
        Arch::S390x => "s390x-unknown-linux-gnu",
    }
}

/// The name that rustup has for exactly the toolchain that a selector means now.
fn rust(selector: &str, arch: Arch, fetch: impl Fn(&str) -> Result<String>) -> Result<String> {
    #[derive(Deserialize)]
    struct Channel {
        date: String,
        pkg: BTreeMap<String, Package>,
    }
    #[derive(Deserialize)]
    struct Package {
        version: String,
        #[serde(default)]
        target: BTreeMap<String, Build>,
    }
    #[derive(Deserialize)]
    struct Build {
        available: bool,
    }

    if numbers(selector).is_some_and(|parts| parts.len() == 3) || selector.contains('-') {
        return Ok(selector.to_string());
    }
    let channel = fetch(&format!("{RUST_CHANNELS}{selector}.toml"))
        .with_context(|| format!("there may be no Rust release for '{selector}'"))?;
    // Without the error's text, which would quote a line of this large file.
    let channel: Channel = toml::from_str(&channel)
        .map_err(|_| anyhow!("cannot read the index of Rust {selector}"))?;
    let triple = rust_triple(arch);
    for name in ["rustc", "cargo", "rustfmt-preview"] {
        let build = channel.pkg.get(name).and_then(|pkg| pkg.target.get(triple));
        if !build.is_some_and(|build| build.available) {
            bail!(
                "Rust {selector} of {} has no {name} for {triple}",
                channel.date
            );
        }
    }

    if ["beta", "nightly"].contains(&selector) {
        if !is_date(&channel.date) {
            bail!("the index of Rust {selector} has an unexpected date");
        }
        return Ok(format!("{selector}-{}", channel.date));
    }
    channel
        .pkg
        .get("rust")
        .and_then(|pkg| pkg.version.split(' ').next())
        .filter(|version| numbers(version).is_some_and(|parts| parts.len() == 3))
        .map(String::from)
        .with_context(|| format!("the index does not say which release Rust {selector} is"))
}

/// The stage that downloads and verifies the toolchains. It always is a 64-bit one,
/// since a 32-bit one may have no network; see `Recipe::download_packages`.
pub fn stage(all: &[Resolved], arch: Arch) -> Result<String> {
    if all.is_empty() {
        return Ok(String::new());
    }
    let mut text = format!(
        r#"FROM --platform=linux/amd64 amd64/debian:bookworm-slim AS {STAGE}
RUN ["apt-get", "update"]
RUN ["apt-get", "install", "-y", "--no-install-recommends", "ca-certificates", "xz-utils"]
"#
    );
    for resolved in all {
        let Resolved { tool, version, .. } = resolved;
        if let Some(Archive { url, sha256 }) = &resolved.archive {
            let dir = format!("{DIR}/{tool}");
            text += &format!(
                r#"ADD {url} /tmp/{tool}
RUN echo "{sha256}  /tmp/{tool}" | sha256sum --check && mkdir -p {dir} && tar -xf /tmp/{tool} -C {dir} --no-same-owner --strip-components=1
"#
            );
            continue;
        }

        let own = match arch {
            Arch::X86_64 => RUSTUP_X86_64,
            Arch::I686 => RUSTUP_I686,
            other => bail!("CIP2 cannot install Rust for {other} yet"),
        };
        let triple = rust_triple(arch);
        let builder = rust_triple(Arch::X86_64);
        let site = format!("https://static.rust-lang.org/rustup/archive/{RUSTUP_VERSION}");
        // The commands in cargo/bin are links to rustup, which is the same program as
        // rustup-init. It has to be the target's own one.
        text += &format!(
            r#"ADD {site}/{builder}/rustup-init /tmp/rustup-init
ADD {site}/{triple}/rustup-init /tmp/rustup
RUN echo "{RUSTUP_X86_64}  /tmp/rustup-init" | sha256sum --check && echo "{own}  /tmp/rustup" | sha256sum --check && chmod 755 /tmp/rustup-init /tmp/rustup
RUN RUSTUP_HOME=/rust/rustup CARGO_HOME=/rust/cargo /tmp/rustup-init -y --quiet --no-modify-path --profile minimal --component rustfmt --default-host {triple} --default-toolchain {version}
RUN cd /rust/cargo/bin && for tool in *; do [ "$tool" = rustup ] || ln -sf rustup "$tool"; done && rm rustup && cp /tmp/rustup rustup
"#
        );
    }
    Ok(text)
}

/// The instructions that copy the toolchains to the target's image.
pub fn copy(all: &[Resolved]) -> String {
    let mut text = String::new();
    for Resolved { tool, .. } in all {
        text += &match tool {
            Tool::Rust => format!(
                "COPY --from={STAGE} --chown=cip:cip /rust/rustup /home/cip/.rustup\n\
                 COPY --from={STAGE} --chown=cip:cip /rust/cargo /home/cip/.cargo\n"
            ),
            _ => format!("COPY --from={STAGE} {DIR}/{tool} {DIR}/{tool}\n"),
        };
    }
    text
}

/// What goes in `PATH`, with a colon after each directory.
pub fn path(all: &[Resolved]) -> String {
    all.iter()
        .map(|resolved| match resolved.tool {
            Tool::Go => format!("{DIR}/go/bin:"),
            Tool::Rust => "/home/cip/.cargo/bin:".to_string(),
            Tool::Zig => format!("{DIR}/zig:"),
        })
        .collect()
}

/// Variables that keep these from being replaced by other versions, which a `go.mod`
/// or `rust-toolchain.toml` can ask for. Each has a space before it.
pub fn env(all: &[Resolved]) -> String {
    all.iter()
        .map(|resolved| match resolved.tool {
            Tool::Go => " GOTOOLCHAIN=local".to_string(),
            Tool::Rust => format!(" RUSTUP_TOOLCHAIN={}", resolved.version),
            Tool::Zig => String::new(),
        })
        .collect()
}

/// A script that prints one line for each toolchain, and those lines.
pub fn check(all: &[Resolved], arch: Arch) -> (String, Vec<String>) {
    let mut script = "set -e".to_string();
    let mut expected = Vec::new();
    for Resolved { tool, version, .. } in all {
        match tool {
            Tool::Go => {
                script += "; go version | cut -d ' ' -f 3";
                expected.push(format!("go{version}"));
            }
            Tool::Rust => {
                script += "; rustc --version > /dev/null; cargo --version > /dev/null; \
                           rustup show active-toolchain | cut -d ' ' -f 1";
                expected.push(format!("{version}-{}", rust_triple(arch)));
            }
            Tool::Zig => {
                script += "; zig version";
                expected.push(version.clone());
            }
        }
    }
    (script, expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUM: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn toolchains(selectors: &[(Tool, &str)]) -> Result<Toolchains, String> {
        let selectors = selectors.iter().map(|&(t, s)| (t, s.to_string()));
        selectors.collect::<BTreeMap<_, _>>().try_into()
    }

    /// Newest first in the real one, which must not matter.
    fn go_index() -> String {
        let release = |version: &str, stable: bool| {
            let files = ["amd64", "386", "arm64"].map(|arch| {
                format!(
                    r#"{{"filename": "go{version}.linux-{arch}.tar.gz", "os": "linux",
                    "arch": "{arch}", "version": "go{version}", "sha256": "{SUM}", "size": 1,
                    "kind": "archive"}}"#
                )
            });
            format!(
                r#"{{"version": "go{version}", "stable": {stable}, "files": [{}]}}"#,
                files.join(",")
            )
        };
        let all = [
            release("1.20", true),
            release("1.26.9", true),
            release("1.28rc1", false),
            release("1.26.10", true),
            release("1.27.5", true),
            release("1.9.7", true),
        ];
        format!("[{}]", all.join(","))
    }

    fn zig_index() -> String {
        let file = |name: &str| {
            format!(
                r#"{{"tarball": "https://ziglang.org/{name}.tar.xz", "shasum": "{SUM}", "size": "1"}}"#
            )
        };
        format!(
            r#"{{
            "master": {{"version": "0.18.0-dev.2015+515fccac4", "date": "x", "x86_64-linux": {}}},
            "0.9.1": {{"date": "x", "i386-linux": {}, "x86_64-linux": {}}},
            "0.17.1": {{"date": "x", "src": {}, "x86-linux": {}, "x86_64-linux": {}}}
            }}"#,
            file("builds/master"),
            file("0.9.1/32"),
            file("0.9.1/64"),
            file("src"),
            file("0.17.1/32"),
            file("0.17.1/64"),
        )
    }

    fn rust_channel(version: &str, i686: bool) -> String {
        let mut text = format!("date = '2026-12-24'\n[pkg.rust]\nversion = '{version} (abc x)'\n");
        for name in ["rustc", "cargo", "rustfmt-preview"] {
            text += &format!(
                "[pkg.{name}]\nversion = 'x'\n\
                 [pkg.{name}.target.x86_64-unknown-linux-gnu]\navailable = true\n\
                 [pkg.{name}.target.i686-unknown-linux-gnu]\navailable = {i686}\n"
            );
        }
        text
    }

    #[test]
    fn selectors_are_checked_for_each_tool() {
        for (tool, valid, invalid) in [
            (
                Tool::Go,
                &["stable", "1.26", "1.26.3", "1.28rc1", "1.9beta2"][..],
                &[
                    "",
                    "1",
                    "tip",
                    "master",
                    "go1.26",
                    "1.26.3rc1",
                    "1.026",
                    "rc1",
                ][..],
            ),
            (
                Tool::Rust,
                &[
                    "stable",
                    "beta",
                    "nightly",
                    "nightly-2026-12-01",
                    "1.85",
                    "1.85.1",
                ],
                &[
                    "",
                    "1",
                    "master",
                    "nightly-",
                    "nightly-26-12-01",
                    "nightly-2026-12-01-x",
                    "stable-x86_64-unknown-linux-gnu",
                    "1.85.1; evil",
                    "1.85.x",
                ],
            ),
            (
                Tool::Zig,
                &["stable", "master", "0.14.1"],
                &["", "0.14", "nightly", "0.18.0-dev.1+a", "v0.14.1"],
            ),
        ] {
            for selector in valid {
                toolchains(&[(tool, selector)]).unwrap();
            }
            for selector in invalid {
                let err = toolchains(&[(tool, selector)]).unwrap_err();
                assert!(
                    err.contains(&format!("invalid {tool} version '{selector}'")),
                    "{err}"
                );
                assert!(err.contains("expected \"stable\""), "{err}");
            }
        }
    }

    #[test]
    fn go_selectors_mean_the_newest_stable_release() {
        let resolve = |selector: &str| go(&go_index(), selector, Arch::X86_64);
        for (selector, want) in [
            ("stable", "1.27.5"),
            // By number, not as text.
            ("1.26", "1.26.10"),
            ("1.26.9", "1.26.9"),
            ("1.28rc1", "1.28rc1"),
            ("1.20", "1.20"),
            ("1.20.0", "1.20"),
        ] {
            assert_eq!(resolve(selector).unwrap().0, want, "{selector}");
        }
        // A series with only a prerelease has no stable release.
        for selector in ["1.28", "1.28.0", "1.26.11", "1.2"] {
            let err = resolve(selector).unwrap_err().to_string();
            assert!(
                err.contains(&format!("no Go release for '{selector}'")),
                "{err}"
            );
        }
    }

    #[test]
    fn zig_selectors_mean_one_version() {
        let resolve = |selector: &str| zig(&zig_index(), selector, Arch::X86_64);
        assert_eq!(resolve("stable").unwrap().0, "0.17.1");
        assert_eq!(resolve("0.9.1").unwrap().0, "0.9.1");
        assert_eq!(resolve("master").unwrap().0, "0.18.0-dev.2015+515fccac4");
        assert!(resolve("0.17.0").is_err());
        let unnamed = zig_index().replace("\"version\"", "\"other\"");
        assert!(zig(&unnamed, "master", Arch::X86_64).is_err());
    }

    #[test]
    fn rust_selectors_mean_one_toolchain() {
        let resolve = |selector: &str, version: &str| {
            rust(selector, Arch::I686, |url| {
                assert_eq!(url, format!("{RUST_CHANNELS}{selector}.toml"));
                Ok(rust_channel(version, true))
            })
        };
        assert_eq!(resolve("stable", "1.101.0").unwrap(), "1.101.0");
        assert_eq!(resolve("1.85", "1.85.1").unwrap(), "1.85.1");
        assert_eq!(
            resolve("beta", "1.102.0-beta.1").unwrap(),
            "beta-2026-12-24"
        );
        assert_eq!(
            resolve("nightly", "1.103.0-nightly").unwrap(),
            "nightly-2026-12-24"
        );
        assert!(resolve("stable", "1.101.0;evil").is_err());

        // These need no index.
        for exact in ["1.85.1", "nightly-2026-12-01"] {
            let found = rust(exact, Arch::X86_64, |_| bail!("not needed")).unwrap();
            assert_eq!(found, exact);
        }

        let err = rust("nightly", Arch::I686, |_| {
            Ok(rust_channel("1.103.0", false))
        });
        let err = err.unwrap_err().to_string();
        assert!(
            err.contains("has no rustc for i686-unknown-linux-gnu"),
            "{err}"
        );
    }

    #[test]
    fn archives_are_for_the_targets_architecture() {
        let url = |found: Result<(String, Archive)>| found.unwrap().1.url;
        assert_eq!(
            url(go(&go_index(), "1.27.5", Arch::I686)),
            "https://go.dev/dl/go1.27.5.linux-386.tar.gz"
        );
        assert_eq!(
            url(go(&go_index(), "1.27.5", Arch::Aarch64)),
            "https://go.dev/dl/go1.27.5.linux-arm64.tar.gz"
        );
        for version in ["0.17.1", "0.9.1"] {
            assert_eq!(
                url(zig(&zig_index(), version, Arch::I686)),
                format!("https://ziglang.org/{version}/32.tar.xz")
            );
        }
        let err = go(&go_index(), "stable", Arch::S390x)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("Go 1.27.5 is not available for s390x"),
            "{err}"
        );
        let err = zig(&zig_index(), "master", Arch::I686)
            .unwrap_err()
            .to_string();
        assert!(err.contains("is not available for i686"), "{err}");
    }

    #[test]
    fn an_index_cannot_put_anything_else_in_a_dockerfile() {
        for (old, new) in [
            (SUM, "abc"),
            (SUM, &SUM.replace('0', "$")),
            ("go1.27.5.linux-amd64.tar.gz", "x\\nRUN evil"),
            ("go1.27.5.linux-amd64.tar.gz", "x y"),
        ] {
            let index = go_index().replace(old, new);
            assert!(go(&index, "stable", Arch::X86_64).is_err(), "{new}");
        }
        for (old, new) in [
            ("https://ziglang.org/", "https://evil.example/"),
            ("https://ziglang.org/", "http://ziglang.org/"),
            ("dev.2015", "$(evil)"),
        ] {
            let index = zig_index().replace(old, new);
            assert!(zig(&index, "master", Arch::X86_64).is_err(), "{new}");
        }
    }

    #[test]
    fn nothing_is_unpacked_before_it_is_verified() {
        let all = toolchains(&[
            (Tool::Go, "stable"),
            (Tool::Rust, "1.85.1"),
            (Tool::Zig, "stable"),
        ]);
        let fetch = |url: &str| {
            Ok(if url == GO_INDEX {
                go_index()
            } else {
                zig_index()
            })
        };
        let all = all.unwrap().resolve(Arch::I686, fetch).unwrap();
        let stage = stage(&all, Arch::I686).unwrap();
        let mut verified = Vec::new();
        for line in stage.lines() {
            for step in line.split(" && ") {
                if step.ends_with("| sha256sum --check") {
                    let file = step.split('"').nth(1).unwrap().split("  ").nth(1).unwrap();
                    verified.push(file);
                } else if let Some(file) = step.split(' ').find(|word| word.starts_with("/tmp/")) {
                    assert!(
                        step.starts_with("ADD ") || verified.contains(&file),
                        "{step}"
                    );
                }
            }
        }
        assert_eq!(
            verified,
            ["/tmp/go", "/tmp/rustup-init", "/tmp/rustup", "/tmp/zig"]
        );
        assert!(stage.contains("--default-host i686-unknown-linux-gnu --default-toolchain 1.85.1"));
    }

    #[test]
    fn a_profile_overrides_only_its_own_selectors() {
        let shared = toolchains(&[(Tool::Go, "stable"), (Tool::Rust, "stable")]).unwrap();
        let own = toolchains(&[(Tool::Rust, "nightly"), (Tool::Zig, "master")]).unwrap();
        assert_eq!(
            shared.with(&own).to_string(),
            "go stable, rust nightly, zig master"
        );
        assert!(shared.reserve("GOTOOLCHAIN") && !shared.reserve("GOFLAGS"));
        assert!(!Toolchains::default().reserve("GOTOOLCHAIN"));
    }

    /// Builds the stage that every image gets its toolchains from.
    #[test]
    #[ignore = "needs docker"]
    fn a_wrong_checksum_fails_the_build() {
        let url = "https://go.dev/dl/go1.2.2.linux-386.tar.gz".to_string();
        let archive = Archive::new("https://go.dev/dl/", url, SUM.to_string()).unwrap();
        let all = [Resolved {
            tool: Tool::Go,
            version: "1.2.2".to_string(),
            archive: Some(archive),
        }];
        let image = format!("upt-cip2-test-checksum:{}", std::process::id());
        let dockerfile = stage(&all, Arch::I686).unwrap();
        assert!(crate::docker::build(&image, "linux/amd64", &dockerfile).is_err());
        assert_eq!(crate::docker::image_id(&image).unwrap(), None);
    }
}
