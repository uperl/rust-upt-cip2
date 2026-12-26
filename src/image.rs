//! Choosing and preparing the container image for a target.
//!
//! Perls currently come from the prebuilt `plicease/ciperl` images. What is
//! specific to them is confined to [`Recipe::new`] and [`ciperl_tag`], so that
//! UPT-provisioned Perls can replace them. On top of that base, the prepared
//! image adds UPT, the target's system packages and its toolchains.

use std::collections::BTreeMap;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::config::Arch;
use crate::docker;
use crate::perl::Selector;
use crate::target::{PerlTarget, Target};
use crate::toolchain::{self, Resolved, Toolchains};

/// The UPT release installed in every container.
pub const UPT_VERSION: &str = "0.1.7";

/// The label with the exact image that a prepared one was made from.
pub const BASE: &str = "org.uperl.cip2.base";

/// Where the image keeps Dist::Zilla, apart from the target's modules.
const DIST_ZILLA: &str = "/opt/dzil";

/// Prints the build configuration of the Perl that runs it, in the form of
/// [`Recipe::expected`].
const PROBE: &str = r#"use Config; printf "%vd threads=%d debug=%d nv=%s ptrsize=%d\n", $^V, $Config{usethreads} ? 1 : 0, $Config{ccflags} =~ /-DDEBUGGING\b/ ? 1 : 0, $Config{nvtype} =~ /128|quad/ ? "quadmath" : $Config{nvtype} eq "long double" ? "longdouble" : "double", $Config{ptrsize}"#;

/// Checks everything a prepared image provides: the Perl on `PATH`, UPT, and
/// the Perl that UPT uses. `$1` is [`PROBE`].
const CHECK: &str = r#"set -e; perl -e "$1"; upt --version; upt perl exec -- -e "$1""#;

/// The static binaries of that release: the target triple, and the SHA-256
/// checksum of its archive.
const UPT_X86_64: (&str, &str) = (
    "x86_64-unknown-linux-musl",
    "c38757ba5914f6417cdc51edb6fff25fd35fce6ecfd1204f8cbbf13c7a9a8208",
);
const UPT_I686: (&str, &str) = (
    "i686-unknown-linux-musl",
    "6184c9a23c9b5410614f47d69a65191f800f7c2a1a95c152332355b70a5fa280",
);

/// Everything that determines a prepared image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipe {
    pub platform: &'static str,
    pub arch: Arch,
    upt: (&'static str, &'static str),
    base: String,
    /// What [`PROBE`] must print.
    expected: String,
    packages: Vec<String>,
    cpan_mirror: Option<String>,
    dist_zilla: bool,
    toolchains: Toolchains,
    /// Those, after [`Recipe::resolve`].
    resolved: Option<Vec<Resolved>>,
}

impl Recipe {
    pub fn new(target: &Target, arch: Arch) -> Result<Self> {
        let (platform, upt) = match arch {
            Arch::X86_64 => ("linux/amd64", UPT_X86_64),
            Arch::I686 => ("linux/386", UPT_I686),
            other => bail!("the container backend does not support {other} yet"),
        };
        Ok(Recipe {
            platform,
            arch,
            upt,
            base: format!("plicease/ciperl:{}", ciperl_tag(&target.perl, arch)?),
            expected: expected(&target.perl, arch),
            packages: target.packages.clone(),
            cpan_mirror: target.cpan_mirror.clone(),
            dist_zilla: target.dist_zilla,
            toolchains: target.toolchains.clone(),
            resolved: None,
        })
    }

    /// Find out which versions of the toolchains to install, unless this was done
    /// already. That needs the network if there are any.
    pub fn resolve(&mut self) -> Result<&[Resolved]> {
        let resolved = match self.resolved.take() {
            Some(resolved) => resolved,
            None => self
                .toolchains
                .resolve(self.arch, |url| self.fetch(url))
                .context("choosing toolchains")?,
        };
        Ok(self.resolved.insert(resolved))
    }

    /// Get the text at a URL. Within a command, it does not change.
    fn fetch(&self, url: &str) -> Result<String> {
        static FETCHED: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
        let mut fetched = FETCHED.lock().expect("no other thread panicked");
        if let Some(text) = fetched.get(url) {
            return Ok(text.clone());
        }
        let base = docker::pin(&self.base, self.platform)?;
        let platform = format!("--platform={}", self.platform);
        let mut args = vec!["run", "--rm", &platform];
        if self.arch == Arch::I686 {
            // As in `environment`, for its networking.
            args.push("--security-opt=seccomp=unconfined");
        }
        args.extend([&*base, "curl", "--fail", "--silent", "--show-error"]);
        args.extend(["--location", "--proto", "=https", "--retry", "3"]);
        args.extend(["--max-time", "60", url]);
        let text = docker::capture(&args).with_context(|| format!("downloading {url}"))?;
        fetched.insert(url.to_string(), text.clone());
        Ok(text)
    }

    /// The prepared image's name, which changes whenever the recipe does. The
    /// expected Perl is part of it: the base is named by selector, and the
    /// release a selector means can change. Fails unless [`Recipe::resolve`] was
    /// called.
    pub fn image(&self) -> Result<String> {
        let dockerfile = self.dockerfile(&self.base)?;
        let hash = digest(&[self.platform, &self.expected, &dockerfile]);
        Ok(format!("upt-cip2:{}", &hash[..16]))
    }

    /// Identifies the recipe as it is configured, whatever its toolchains are now.
    pub fn configuration(&self) -> Result<String> {
        let plain = Recipe {
            resolved: Some(Vec::new()),
            ..self.clone()
        };
        let image = plain.image()?;
        if self.toolchains.is_empty() {
            return Ok(image);
        }
        Ok(digest(&[&image, &self.toolchains.to_string()]))
    }

    /// Where UPT installs modules. With Dist::Zilla, they are for Dist::Zilla
    /// itself, so that its plugins, hooks and interactive installs all see the
    /// same ones.
    pub fn local_lib(&self) -> &'static str {
        if self.dist_zilla {
            "/home/cip/dzil"
        } else {
            "/home/cip/perl5"
        }
    }

    /// Build the image unless it already exists, and return its immutable ID.
    /// The result still has to pass [`Recipe::check`].
    pub fn prepare(&self) -> Result<String> {
        let image = self.image()?;
        if let Some(id) = docker::image_id(&image)? {
            return Ok(id);
        }

        // The tag can move, so everything from here on uses what it is now.
        let base = docker::pin(&self.base, self.platform)?;
        eprintln!("upt-cip2: checking the Perl in {}", self.base);
        // The finished image is checked too. This finds the most likely
        // problem before building anything.
        let probed = docker::capture(&[
            "run",
            "--rm",
            "--platform",
            self.platform,
            &base,
            "perl",
            "-e",
            PROBE,
        ])?;
        compare(&probed, &self.expected).with_context(|| format!("{} is unsuitable", self.base))?;

        eprintln!("upt-cip2: preparing the image");
        let built = docker::build(&image, self.platform, &self.dockerfile(&base)?);
        match (docker::image_id(&image)?, built) {
            // Another command may have finished building the same image, which
            // makes this one fail to name its own. The name identifies the
            // contents, so either will do.
            (Some(id), _) => Ok(id),
            (None, Err(err)) => Err(err),
            (None, Ok(())) => bail!("docker build did not produce {image}"),
        }
    }

    /// Check what a container created from image `id` with `options` would
    /// really run, including the effect of the target's own environment.
    pub fn check(&self, id: &str, options: &[String]) -> Result<()> {
        let mut args = vec!["run", "--rm"];
        args.extend(options.iter().map(String::as_str));
        args.extend([id, "sh", "-c", CHECK, "sh", PROBE]);
        let output = docker::capture(&args)
            .context("Perl or UPT does not work in the target's environment")?;

        let lines: Vec<_> = output.lines().collect();
        let [perl, upt, upt_perl] = lines[..] else {
            bail!("unexpected output from Perl and UPT in the target's environment: {output:?}");
        };
        compare(perl, &self.expected).context("the Perl on PATH is wrong")?;
        if upt != format!("upt {UPT_VERSION}") {
            bail!("the container has {upt}, not upt {UPT_VERSION}");
        }
        compare(upt_perl, &self.expected).context("the Perl that UPT uses is wrong")?;

        let toolchains = self.resolved.as_deref().unwrap_or_default();
        if toolchains.is_empty() {
            return Ok(());
        }
        let (script, expected) = toolchain::check(toolchains, self.arch);
        let last = args.len() - 3;
        args.truncate(last);
        args.push(&script);
        let output = docker::capture(&args)
            .context("a toolchain does not work in the target's environment")?;
        if output.lines().ne(expected.iter()) {
            bail!("the target's environment has toolchains {output:?}, not {expected:?}");
        }
        Ok(())
    }

    fn dockerfile(&self, base: &str) -> Result<String> {
        let toolchains = self
            .resolved
            .as_deref()
            .context("the toolchains are not resolved yet")?;
        let platform = self.platform;
        let offline = self.arch == Arch::I686 && !self.packages.is_empty();
        let mut text = if offline {
            self.download_packages(base)
        } else {
            format!("FROM --platform={platform} {base}\n")
        };
        // Docker itself does the download, so the image needs no HTTPS client.
        let (triple, sha256) = self.upt;
        let name = format!("upt-v{UPT_VERSION}-{triple}");
        text += &format!(
            r#"ADD https://github.com/uperl/rust-upt/releases/download/v{UPT_VERSION}/{name}.tar.gz /tmp/upt.tar.gz
RUN echo "{sha256}  /tmp/upt.tar.gz" | sha256sum --check && tar -xzf /tmp/upt.tar.gz -C /usr/local/bin --no-same-owner --strip-components=1 {name}/upt && rm /tmp/upt.tar.gz
"#
        );
        if offline {
            text += &self.install_packages(&["apt-get", "--no-download"]);
        } else if !self.packages.is_empty() {
            text += "RUN [\"apt-get\", \"update\"]\n";
            text += &self.install_packages(&["apt-get"]);
        }
        text += &toolchain::copy(toolchains);
        let local_lib = self.local_lib();
        let bin = if self.dist_zilla {
            format!("{DIST_ZILLA}/bin:")
        } else {
            String::new()
        };
        // UPT runs Perl with only the directories in its own configuration, so
        // that has to list all of these, including where it installs.
        let mut lib = vec![format!("{local_lib}/lib/perl5")];
        if self.dist_zilla {
            lib.push(format!("{DIST_ZILLA}/lib/perl5"));
        }
        let perl5lib = lib.join(":");
        let lib = serde_json::json!(lib);
        let cpan = self.cpan_mirror.as_ref().map_or_else(String::new, |url| {
            format!(r#" '[cpan]' 'source = "mirror"' 'mirror-base-url = "{url}"'"#)
        });
        let path = toolchain::path(toolchains);
        let env = toolchain::env(toolchains);
        // Every variable set here is in `target::PROVISIONED_ENV`, or reserved by a
        // toolchain.
        text += &format!(
            r#"LABEL {BASE}={base}
USER cip
RUN mkdir -p {local_lib} ~/.config/upt && printf '%s\n' '[perl]' 'default = "target"' '[perl.target]' 'install-base = "{local_lib}"' 'lib = {lib}'{cpan} > ~/.config/upt/config.toml
ENV PATH={local_lib}/bin:{bin}{path}$PATH PERL5LIB={perl5lib} PERL_MM_OPT=INSTALL_BASE={local_lib} PERL_MB_OPT="--install_base {local_lib}"{env}
"#
        );
        // Each stage's platform is fixed on purpose. This has to come first; the
        // legacy builder takes it for a comment.
        let stage = toolchain::stage(toolchains, self.arch)?;
        Ok(format!(
            "# check=skip=FromPlatformFlagConstDisallowed\n{stage}{text}"
        ))
    }

    /// The start of a 32-bit image, with its packages downloaded and not yet
    /// installed. The default seccomp profile of some Docker versions blocks
    /// socketcall(2), which 32-bit glibc uses for all networking, and a build
    /// cannot choose another. So a 64-bit apt downloads them, told what the
    /// image has and where it gets packages.
    fn download_packages(&self, base: &str) -> String {
        let platform = self.platform;
        let apt = [
            "apt-get",
            "--option=APT::Architecture=i386",
            "--option=APT::Architectures=i386",
            "--option=Dir::Etc=/base/apt",
            "--option=Dir::State::status=/base/status",
            "--option=Dir::State::lists=/base/lists",
            "--option=Dir::Cache::archives=/base/archives",
        ];
        let update = serde_json::json!([&apt[..], &["update"]].concat());
        let download = self.install_packages(&[&apt[..], &["--download-only"]].concat());
        format!(
            r#"FROM --platform={platform} {base} AS base
FROM --platform=linux/amd64 amd64/debian:bookworm-slim AS packages
COPY --from=base /etc/apt /base/apt
COPY --from=base /var/lib/dpkg/status /base/status
RUN mkdir -p /base/lists/partial /base/archives/partial
RUN {update}
{download}FROM base
COPY --from=packages /base/lists /var/lib/apt/lists
COPY --from=packages /base/archives /var/cache/apt/archives
"#
        )
    }

    /// An instruction that installs the packages with the given apt command.
    fn install_packages(&self, apt: &[&str]) -> String {
        let mut install = apt.to_vec();
        install.extend(["install", "-y", "--no-install-recommends", "--"]);
        install.extend(self.packages.iter().map(String::as_str));
        // The JSON form: package names never reach a shell.
        format!("RUN {}\n", serde_json::json!(install))
    }
}

/// Hash a list of strings, unambiguously.
pub fn digest(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    format!("{:x}", hash.finalize())
}

/// The `plicease/ciperl` tag for a Perl. These images cover at most one
/// special build option each, and debug is the only one with a 32-bit variant.
fn ciperl_tag(perl: &PerlTarget, arch: Arch) -> Result<String> {
    let selector = perl.selector;
    match (perl.options().as_slice(), arch) {
        ([], Arch::I686) => Ok(format!("{selector}-bookworm32")),
        (["debug"], Arch::I686) => Ok(format!("{selector}-debug32")),
        ([], _) => Ok(selector.to_string()),
        ([option], Arch::X86_64) => Ok(format!("{selector}-{option}")),
        (options, _) => bail!(
            "no image provides a {arch} Perl with {}",
            options.join(" and ")
        ),
    }
}

/// What [`PROBE`] prints for exactly the Perl that was asked for.
fn expected(perl: &PerlTarget, arch: Arch) -> String {
    let nv = if perl.quadmath {
        "quadmath"
    } else if perl.longdouble {
        "longdouble"
    } else {
        "double"
    };
    format!(
        "{} threads={} debug={} nv={nv} ptrsize={}",
        perl.release,
        u8::from(perl.threads),
        u8::from(perl.debug),
        if arch == Arch::I686 { 4 } else { 8 },
    )
}

fn compare(probed: &str, expected: &str) -> Result<()> {
    if probed == expected {
        return Ok(());
    }
    let version = |text: &str| text.split(' ').next().unwrap_or_default().to_string();
    let (got, want) = (version(probed), version(expected));
    if got != want && got.parse::<Selector>().is_ok() {
        bail!("it has Perl {got}, not {want}; to test with that one, ask for \"{got}\"");
    }
    bail!("its Perl is \"{probed}\", not \"{expected}\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::target;

    fn target(profile: &str) -> Target {
        let text = format!("schema = 1\n[profile.x]\n{profile}");
        let config = Config::parse(&text).unwrap();
        target::expand(&config).unwrap().remove(0)
    }

    /// Without the network, so any toolchains must be exact.
    fn recipe(target: &Target, arch: Arch) -> Recipe {
        let mut recipe = Recipe::new(target, arch).unwrap();
        let resolved = recipe
            .toolchains
            .resolve(arch, |url| bail!("no index at {url}"))
            .unwrap();
        recipe.resolved = Some(resolved);
        recipe
    }

    fn base(profile: &str, arch: Arch) -> Result<String> {
        Recipe::new(&target(profile), arch).map(|recipe| recipe.base)
    }

    #[test]
    fn images_follow_the_ciperl_tags() {
        for (profile, arch, want) in [
            ("perl = '5.8.4'", Arch::X86_64, "5.8.4"),
            (
                "perl = '5.40'\nthreads = true",
                Arch::X86_64,
                "5.40-threads",
            ),
            ("perl = '5.44'\ndebug = true", Arch::I686, "5.44-debug32"),
            ("perl = '5.44'", Arch::I686, "5.44-bookworm32"),
        ] {
            assert_eq!(
                base(profile, arch).unwrap(),
                format!("plicease/ciperl:{want}")
            );
        }
    }

    #[test]
    fn combinations_without_an_image_are_errors() {
        for (profile, arch) in [
            ("perl = '5.40'\nthreads = true\ndebug = true", Arch::X86_64),
            ("perl = '5.40'\nquadmath = true", Arch::I686),
            ("perl = '5.40'", Arch::S390x),
        ] {
            assert!(base(profile, arch).is_err(), "{profile}");
        }
    }

    #[test]
    fn a_different_perl_is_never_accepted() {
        let expected = expected(&target("perl = '5.38.5'").perl, Arch::X86_64);
        compare("5.38.5 threads=0 debug=0 nv=double ptrsize=8", &expected).unwrap();
        let err = compare("5.38.2 threads=0 debug=0 nv=double ptrsize=8", &expected).unwrap_err();
        assert!(err.to_string().contains("ask for \"5.38.2\""), "{err}");
        for probed in [
            "",
            "5.38.5 threads=1 debug=0 nv=double ptrsize=8",
            "5.38.5 threads=0 debug=1 nv=double ptrsize=8",
            "5.38.5 threads=0 debug=0 nv=longdouble ptrsize=8",
            "5.38.5 threads=0 debug=0 nv=double ptrsize=4",
        ] {
            assert!(compare(probed, &expected).is_err(), "{probed}");
        }
    }

    #[test]
    fn a_selector_resolving_to_a_new_release_changes_the_image() {
        let old = target("perl = '5.44'");
        let mut new = old.clone();
        new.perl.release.patch += 1;
        let old = recipe(&old, Arch::X86_64);
        let new = recipe(&new, Arch::X86_64);
        assert_eq!(old.base, new.base);
        assert_ne!(old.image().unwrap(), new.image().unwrap());
    }

    #[test]
    fn packages_change_the_image_and_do_not_reach_a_shell() {
        let plain = recipe(&target("perl = '5.40'"), Arch::X86_64);
        let odd = "perl = '5.40'\npackages = [\"a\\nRUN evil\", \"$(b)\"]";
        let odd = recipe(&target(odd), Arch::X86_64);
        assert_ne!(plain.image().unwrap(), odd.image().unwrap());
        let dockerfile = odd.dockerfile("base").unwrap();
        assert!(dockerfile.contains(r#""--","a\nRUN evil","$(b)"]"#));
    }

    #[test]
    fn a_toolchains_version_changes_the_image_and_its_selector_the_configuration() {
        let recipe = |toolchain: &str, resolved: &str| {
            let with =
                |version: &str| target(&format!("perl = '5.40'\ntoolchains.rust = '{version}'"));
            let mut found = recipe(&with(resolved), Arch::X86_64);
            found.toolchains = with(toolchain).toolchains;
            found
        };
        let old = recipe("stable", "1.85.0");
        let new = recipe("stable", "1.85.1");
        let exact = recipe("1.85.1", "1.85.1");
        assert_ne!(old.image().unwrap(), new.image().unwrap());
        assert_eq!(new.image().unwrap(), exact.image().unwrap());
        let of = |recipe: &Recipe| recipe.configuration().unwrap();
        assert_eq!(of(&old), of(&new));
        assert_ne!(of(&new), of(&exact));

        // Without the network, there is a configuration but no image.
        let target = target("perl = '5.40'\ntoolchains.rust = 'stable'");
        let unresolved = Recipe::new(&target, Arch::X86_64).unwrap();
        assert_eq!(of(&unresolved), of(&old));
        assert!(unresolved.image().is_err());
    }

    #[test]
    fn nothing_uses_the_network_in_a_32_bit_stage() {
        let target = target("perl = '5.40'\npackages = ['zsh']\ntoolchains.rust = '1.85.1'");
        let dockerfile = recipe(&target, Arch::I686).dockerfile("base").unwrap();
        let mut stage = "";
        for line in dockerfile.lines() {
            if line.starts_with("FROM ") {
                stage = line;
            } else if !stage.starts_with("FROM --platform=linux/amd64 ") {
                let online = line.contains("apt-get") && !line.contains("--no-download")
                    || line.contains("rustup-init");
                assert!(!online, "{stage}: {line}");
            }
        }
        assert!(stage.starts_with("FROM base"), "{dockerfile}");
    }
}
