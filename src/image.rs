//! Choosing and preparing the container image for a target.
//!
//! Perls currently come from the prebuilt `plicease/ciperl` images. What is
//! specific to them is confined to [`Recipe::new`] and [`ciperl_tag`], so that
//! UPT-provisioned Perls can replace them. On top of that base, the prepared
//! image adds UPT and the target's system packages.

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

use crate::config::Arch;
use crate::docker;
use crate::target::{PerlTarget, Target};

/// The UPT release installed in every container.
pub const UPT_VERSION: &str = "0.1.5";

/// Where the container user's CPAN modules are installed.
const LOCAL_LIB: &str = "/home/cip/perl5";

/// Prints the build configuration of the Perl that runs it, for [`verify`].
const PROBE: &str = r#"use Config; printf "%vd %d %d %s %d", $^V, $Config{usethreads} ? 1 : 0, $Config{ccflags} =~ /-DDEBUGGING\b/ ? 1 : 0, $Config{nvtype} =~ /128|quad/ ? "quadmath" : $Config{nvtype} eq "long double" ? "longdouble" : "double", $Config{ptrsize}"#;

/// Everything that determines a prepared image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recipe {
    pub platform: &'static str,
    pub base: String,
    pub dockerfile: String,
}

impl Recipe {
    pub fn new(target: &Target, arch: Arch) -> Result<Self> {
        // The architecture-specific Rust images: Docker's legacy builder does
        // not tell the platforms of a multi-platform image apart in its cache,
        // and would copy in a UPT built for another architecture.
        let (platform, builder) = match arch {
            Arch::X86_64 => ("linux/amd64", "amd64/rust:1-bookworm"),
            Arch::I686 => ("linux/386", "i386/rust:1-bookworm"),
            other => bail!("the container backend does not support {other} yet"),
        };
        let base = format!("plicease/ciperl:{}", ciperl_tag(&target.perl, arch)?);
        let dockerfile = dockerfile(builder, &base, &target.packages)?;
        Ok(Recipe {
            platform,
            base,
            dockerfile,
        })
    }

    /// The prepared image's name, which changes whenever the recipe does.
    pub fn image(&self) -> String {
        let hash = digest(&[self.platform, &self.dockerfile]);
        format!("upt-cip2:{}", &hash[..16])
    }

    /// Build the image unless it already exists.
    pub fn prepare(&self, target: &Target, arch: Arch) -> Result<String> {
        let image = self.image();
        if docker::image_exists(&image)? {
            return Ok(image);
        }
        eprintln!("upt-cip2: checking the Perl in {}", self.base);
        let probed = docker::capture(&[
            "run",
            "--rm",
            "--platform",
            self.platform,
            &self.base,
            "perl",
            "-e",
            PROBE,
        ])
        .with_context(|| format!("no usable image for target '{}'", target.id))?;
        verify(&probed, &target.perl, arch)
            .with_context(|| format!("{} does not match target '{}'", self.base, target.id))?;

        eprintln!("upt-cip2: preparing the image; the first time, this compiles UPT");
        match docker::build(&image, self.platform, &self.dockerfile) {
            Ok(()) => Ok(image),
            // Another command may have finished building the same image, which
            // makes this one fail to name its own. The name identifies the
            // contents, so either will do.
            Err(_) if docker::image_exists(&image)? => Ok(image),
            Err(err) => Err(err.context(format!("preparing the image for target '{}'", target.id))),
        }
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

/// Compare the output of [`PROBE`] with what was asked for.
fn verify(probed: &str, perl: &PerlTarget, arch: Arch) -> Result<()> {
    let [version, threads, debug, nv, ptrsize] = probed.split_whitespace().collect::<Vec<_>>()[..]
    else {
        bail!("unexpected output from its Perl: {probed:?}");
    };

    let release = perl.release.to_string();
    if version != release {
        return Err(anyhow!(
            "it has Perl {version}, not {release}; to test with that one, ask for \"{version}\""
        ));
    }
    let nv_wanted = if perl.quadmath {
        "quadmath"
    } else if perl.longdouble {
        "longdouble"
    } else {
        "double"
    };
    let flag = |on: bool| if on { "1" } else { "0" };
    let ptrsize_wanted = if arch == Arch::I686 { "4" } else { "8" };
    for (what, got, want) in [
        ("threads", threads, flag(perl.threads)),
        ("debug", debug, flag(perl.debug)),
        ("floating point type", nv, nv_wanted),
        ("pointer size", ptrsize, ptrsize_wanted),
    ] {
        if got != want {
            bail!("its Perl has {what} {got}, not {want}");
        }
    }
    Ok(())
}

fn dockerfile(builder: &str, base: &str, packages: &[String]) -> Result<String> {
    // UPT's published Linux binaries need a newer glibc than these images
    // have, so it is compiled on the same Debian release.
    let mut text = format!(
        r#"FROM {builder} AS upt
RUN cargo install --locked --git https://github.com/uperl/rust-upt --tag v{UPT_VERSION} --root /upt upt
FROM {base}
COPY --from=upt /upt/bin/upt /usr/local/bin/upt
RUN ["upt", "--version"]
"#
    );
    if !packages.is_empty() {
        let mut install = vec!["apt-get", "install", "-y", "--no-install-recommends", "--"];
        install.extend(packages.iter().map(String::as_str));
        // The JSON form: package names never reach a shell.
        text += "RUN [\"apt-get\", \"update\"]\n";
        text += &format!("RUN {}\n", serde_json::to_string(&install)?);
    }
    text += &format!(
        r#"USER cip
RUN mkdir -p {LOCAL_LIB} ~/.config/upt && printf '%s\n' '[perl]' 'default = "target"' '[perl.target]' 'install-base = "{LOCAL_LIB}"' > ~/.config/upt/config.toml
ENV PATH={LOCAL_LIB}/bin:$PATH PERL5LIB={LOCAL_LIB}/lib/perl5 PERL_MM_OPT=INSTALL_BASE={LOCAL_LIB} PERL_MB_OPT="--install_base {LOCAL_LIB}"
"#
    );
    Ok(text)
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
        let perl = target("perl = '5.38'").perl;
        verify("5.38.5 0 0 double 8", &perl, Arch::X86_64).unwrap();
        let err = verify("5.38.2 0 0 double 8", &perl, Arch::X86_64).unwrap_err();
        assert!(err.to_string().contains("ask for \"5.38.2\""), "{err}");
        for probed in [
            "",
            "5.38.5 1 0 double 8",
            "5.38.5 0 1 double 8",
            "5.38.5 0 0 longdouble 8",
            "5.38.5 0 0 double 4",
        ] {
            assert!(verify(probed, &perl, Arch::X86_64).is_err(), "{probed}");
        }
    }

    #[test]
    fn packages_change_the_image_and_do_not_reach_a_shell() {
        let plain = Recipe::new(&target("perl = '5.40'"), Arch::X86_64).unwrap();
        let odd = "perl = '5.40'\npackages = [\"a\\nRUN evil\", \"$(b)\"]";
        let odd = Recipe::new(&target(odd), Arch::X86_64).unwrap();
        assert_ne!(plain.image(), odd.image());
        assert!(odd.dockerfile.contains(r#""--","a\nRUN evil","$(b)"]"#));
    }
}
