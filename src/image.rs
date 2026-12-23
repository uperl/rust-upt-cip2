//! Choosing and preparing the container image for a target.
//!
//! Perls currently come from the prebuilt `plicease/ciperl` images. What is
//! specific to them is confined to [`Recipe::new`] and [`ciperl_tag`], so that
//! UPT-provisioned Perls can replace them. On top of that base, the prepared
//! image adds UPT and the target's system packages.

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::config::Arch;
use crate::docker;
use crate::perl::Selector;
use crate::target::{PerlTarget, Target};

/// The UPT release installed in every container.
pub const UPT_VERSION: &str = "0.1.5";

/// Where the image keeps Dist::Zilla, apart from the target's modules.
const DIST_ZILLA: &str = "/opt/dzil";

/// Prints the build configuration of the Perl that runs it, in the form of
/// [`Recipe::expected`].
const PROBE: &str = r#"use Config; printf "%vd threads=%d debug=%d nv=%s ptrsize=%d\n", $^V, $Config{usethreads} ? 1 : 0, $Config{ccflags} =~ /-DDEBUGGING\b/ ? 1 : 0, $Config{nvtype} =~ /128|quad/ ? "quadmath" : $Config{nvtype} eq "long double" ? "longdouble" : "double", $Config{ptrsize}"#;

/// Checks everything a prepared image provides: the Perl on `PATH`, UPT, and
/// the Perl that UPT uses. `$1` is [`PROBE`].
const CHECK: &str = r#"set -e; perl -e "$1"; upt --version; upt perl exec -- -e "$1""#;

/// Where everything that needs the network happens. Not the multi-platform
/// image: Docker's legacy builder does not tell its platforms apart in its
/// cache, and would copy in a UPT built for another architecture.
const BUILDER: &str = "--platform=linux/amd64 amd64/rust:1-bookworm";

/// Everything that determines a prepared image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipe {
    pub platform: &'static str,
    arch: Arch,
    base: String,
    /// What [`PROBE`] must print.
    expected: String,
    packages: Vec<String>,
    dist_zilla: bool,
}

impl Recipe {
    pub fn new(target: &Target, arch: Arch) -> Result<Self> {
        let platform = match arch {
            Arch::X86_64 => "linux/amd64",
            Arch::I686 => "linux/386",
            other => bail!("the container backend does not support {other} yet"),
        };
        Ok(Recipe {
            platform,
            arch,
            base: format!("plicease/ciperl:{}", ciperl_tag(&target.perl, arch)?),
            expected: expected(&target.perl, arch),
            packages: target.packages.clone(),
            dist_zilla: target.dist_zilla,
        })
    }

    /// The prepared image's name, which changes whenever the recipe does. The
    /// expected Perl is part of it: the base is named by selector, and the
    /// release a selector means can change.
    pub fn image(&self) -> String {
        let hash = digest(&[self.platform, &self.expected, &self.dockerfile(&self.base)]);
        format!("upt-cip2:{}", &hash[..16])
    }

    /// Build the image unless it already exists, and return its immutable ID.
    /// The result still has to pass [`Recipe::check`].
    pub fn prepare(&self) -> Result<String> {
        let image = self.image();
        if let Some(id) = docker::image_id(&image)? {
            return Ok(id);
        }

        // The tag can move, so everything from here on uses what it is now.
        let base = docker::pin(&self.base, self.platform)?;
        eprintln!("upt-cip2: checking the Perl in {}", self.base);
        // The finished image is checked too. This finds the most likely
        // problem before spending minutes compiling UPT.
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

        eprintln!("upt-cip2: preparing the image; the first time, this compiles UPT");
        let built = docker::build(&image, self.platform, &self.dockerfile(&base));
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
        compare(upt_perl, &self.expected).context("the Perl that UPT uses is wrong")
    }

    fn dockerfile(&self, base: &str) -> String {
        // UPT's published Linux binaries need a newer glibc than these images
        // have, so it is compiled on the same Debian release.
        let upt = format!(
            "--locked --git https://github.com/uperl/rust-upt --tag v{UPT_VERSION} --root /upt upt"
        );
        let platform = self.platform;
        let mut text = if self.arch == Arch::I686 {
            self.dockerfile_i686(base, &upt)
        } else {
            format!(
                r#"FROM {BUILDER} AS upt
RUN cargo install {upt}
FROM --platform={platform} {base}
COPY --from=upt /upt/bin/upt /usr/local/bin/upt
"#
            )
        };
        if !self.packages.is_empty() {
            text += &if self.arch == Arch::I686 {
                self.install_packages(&["apt-get", "--no-download"])
            } else {
                String::from("RUN [\"apt-get\", \"update\"]\n")
                    + &self.install_packages(&["apt-get"])
            };
        }
        // Modules are installed for whatever the container is for. With
        // Dist::Zilla, that is Dist::Zilla itself, so that its plugins, hooks
        // and interactive installs all see the same modules.
        let (local_lib, bin) = if self.dist_zilla {
            ("/home/cip/dzil", format!("{DIST_ZILLA}/bin:"))
        } else {
            ("/home/cip/perl5", String::new())
        };
        // UPT runs Perl with only the directories in its own configuration, so
        // that has to list all of these, including where it installs.
        let mut lib = vec![format!("{local_lib}/lib/perl5")];
        if self.dist_zilla {
            lib.push(format!("{DIST_ZILLA}/lib/perl5"));
        }
        let perl5lib = lib.join(":");
        let lib = serde_json::json!(lib);
        // Every variable set here is in `target::PROVISIONED_ENV`.
        text += &format!(
            r#"USER cip
RUN mkdir -p {local_lib} ~/.config/upt && printf '%s\n' '[perl]' 'default = "target"' '[perl.target]' 'install-base = "{local_lib}"' 'lib = {lib}' > ~/.config/upt/config.toml
ENV PATH={local_lib}/bin:{bin}$PATH PERL5LIB={perl5lib} PERL_MM_OPT=INSTALL_BASE={local_lib} PERL_MB_OPT="--install_base {local_lib}"
"#
        );
        // Each stage's platform is fixed on purpose. This has to come first; the
        // legacy builder takes it for a comment.
        format!("# check=skip=FromPlatformFlagConstDisallowed\n{text}")
    }

    /// The stages before the packages are installed, for a 32-bit image. The
    /// default seccomp profile of some Docker versions blocks socketcall(2),
    /// which 32-bit glibc uses for all networking, and a build cannot choose
    /// another. So UPT is cross-compiled, and packages are downloaded by a
    /// 64-bit apt that is told what the image has and where it gets packages.
    fn dockerfile_i686(&self, base: &str, upt: &str) -> String {
        let platform = self.platform;
        let mut text = format!(
            r#"FROM --platform={platform} {base} AS base
FROM {BUILDER} AS upt
RUN apt-get update && apt-get install -y --no-install-recommends gcc-multilib && rustup target add i686-unknown-linux-gnu
RUN cargo install --target i686-unknown-linux-gnu {upt}
"#
        );
        if !self.packages.is_empty() {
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
            text += &format!(
                r#"FROM {BUILDER} AS packages
COPY --from=base /etc/apt /base/apt
COPY --from=base /var/lib/dpkg/status /base/status
RUN mkdir -p /base/lists/partial /base/archives/partial
RUN {update}
"#
            );
            text += &self.install_packages(&[&apt[..], &["--download-only"]].concat());
        }
        text += "FROM base\nCOPY --from=upt /upt/bin/upt /usr/local/bin/upt\n";
        if !self.packages.is_empty() {
            text += "COPY --from=packages /base/lists /var/lib/apt/lists\n";
            text += "COPY --from=packages /base/archives /var/cache/apt/archives\n";
        }
        text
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
        let old = Recipe::new(&old, Arch::X86_64).unwrap();
        let new = Recipe::new(&new, Arch::X86_64).unwrap();
        assert_eq!(old.base, new.base);
        assert_ne!(old.image(), new.image());
    }

    #[test]
    fn packages_change_the_image_and_do_not_reach_a_shell() {
        let plain = Recipe::new(&target("perl = '5.40'"), Arch::X86_64).unwrap();
        let odd = "perl = '5.40'\npackages = [\"a\\nRUN evil\", \"$(b)\"]";
        let odd = Recipe::new(&target(odd), Arch::X86_64).unwrap();
        assert_ne!(plain.image(), odd.image());
        let dockerfile = odd.dockerfile("base");
        assert!(dockerfile.contains(r#""--","a\nRUN evil","$(b)"]"#));
    }

    #[test]
    fn nothing_uses_the_network_in_a_32_bit_stage() {
        let target = target("perl = '5.40'\npackages = ['zsh']");
        let dockerfile = Recipe::new(&target, Arch::I686).unwrap().dockerfile("base");
        let mut stage = "";
        for line in dockerfile.lines() {
            if line.starts_with("FROM ") {
                stage = line;
            } else if !stage.starts_with("FROM --platform=linux/amd64 ") {
                let online = line.contains("apt-get") && !line.contains("--no-download")
                    || line.contains("cargo");
                assert!(!online, "{stage}: {line}");
            }
        }
        assert!(stage.starts_with("FROM base"), "{dockerfile}");
    }
}
