//! Building the distribution archive that every target tests.
//!
//! The build runs in the authoring environment, on a copy of the project: a
//! build can change its own source tree (Dist::Zilla plugins commonly do), and
//! must not pick up or leave behind anything in the user's checkout.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::config::{BuildType, Hook};
use crate::project::Project;
use crate::{docker, environment, target};

/// Copies the project and prints the directory that holds the copy.
const COPY: &str = r#"
set -e
dir=$(mktemp -d ~/build.XXXXXXXX)
mkdir "$dir/src"
cp -a /work/. "$dir/src"
echo "$dir"
"#;

/// Dist::Zilla's own modules are apart from the target's, in the image's
/// `/opt/dzil`; what a project adds goes in `~/dzil`. Everything runs with the
/// `perl` on `PATH`, which has been checked, rather than a script's `#!` line.
const DZIL: &str = r#"
set -e
export PATH="$HOME/dzil/bin:/opt/dzil/bin:$PATH"
export PERL5LIB="$HOME/dzil/lib/perl5:/opt/dzil/lib/perl5"
export PERL_MM_OPT="INSTALL_BASE=$HOME/dzil"
export PERL_MB_OPT="--install_base $HOME/dzil"
dzil() { perl /opt/dzil/bin/dzil "$@"; }
"#;

const DZIL_DEPENDENCIES: &str = r#"
mkdir -p ~/dzil
cat > ../upt.toml <<END
[perl]
default = "author"
[perl.author]
perl = "$(command -v perl)"
install-base = "$HOME/dzil"
lib = ["/opt/dzil/lib/perl5"]
END
install() {
    if [ -s ../missing ]; then
        xargs upt --config ../upt.toml cpan install --no-test < ../missing
    fi
}
if [ -f alienfile ]; then
    for phase in configure any; do
        perl /opt/dzil/bin/af missing -p "$phase" > ../missing
        install
    done
fi
dzil authordeps --missing > ../missing
install
"#;

const MODULE_BUILD_DEPENDENCIES: &str = r#"
set -e
perl -MModule::Build -e 1 2> /dev/null || upt cpan install --no-test Module::Build
"#;

const MODULE_BUILD: &str = r#"
set -e
perl Build.PL
[ -f MANIFEST ] || perl Build manifest
perl Build dist
"#;

const MAKEMAKER: &str = r#"
set -e
perl Makefile.PL
[ -f MANIFEST ] || make manifest
make dist
"#;

/// Prints the archives the build made. A project can contain older ones, which
/// the copy left with their original times.
const FIND: &str = r#"
find . -maxdepth 1 -type f -name '*.tar.gz' -newer ../started
"#;

/// A built distribution archive.
#[derive(Debug, Serialize)]
pub struct Archive {
    pub path: PathBuf,
    pub sha256: String,
}

/// Build the project's archive and put it in the directory `output`, replacing
/// any archive of the same name.
pub fn build(project: &Project, output: &Path) -> Result<Archive> {
    let kind = project.build_type()?;
    let author = target::author(&project.config).map_err(anyhow::Error::msg)?;
    let container = environment::ensure(&project.root, &author)?;

    let dir = docker::capture(&["exec", &container, "sh", "-c", COPY])
        .context("copying the project into the authoring environment")?;
    let archive = build_in(project, kind, &container, &dir)
        .and_then(|name| fetch(&container, &format!("{dir}/src/{name}"), &name, output))
        .with_context(|| {
            format!("the build failed; to look into it, see {dir} in 'upt cip2 shell --author'")
        })?;
    docker::capture(&["exec", &container, "rm", "-rf", &dir])
        .context("removing the build directory")?;
    Ok(archive)
}

/// Build in the copy at `dir`, and return the archive's file name.
fn build_in(project: &Project, kind: BuildType, container: &str, dir: &str) -> Result<String> {
    let src = format!("{dir}/src");
    let script = |what: &str, script: &str| {
        eprintln!("upt-cip2: {what}");
        run(container, &src, &["sh", "-c", script]).with_context(|| format!("{what} failed"))
    };

    match kind {
        BuildType::DistZilla => script(
            "installing author dependencies",
            &format!("{DZIL}{DZIL_DEPENDENCIES}"),
        )?,
        BuildType::ModuleBuild => script("installing Module::Build", MODULE_BUILD_DEPENDENCIES)?,
        BuildType::Makemaker => {}
    }
    for hook in &project.config.hooks.pre_build {
        eprintln!("upt-cip2: running pre_build hook {hook}");
        let command = match hook {
            Hook::Command(argv) => argv.iter().map(String::as_str).collect(),
            Hook::Shell(hook) => vec![hook.shell.as_str(), "-c", &hook.script],
        };
        run(container, &src, &command).with_context(|| format!("pre_build hook {hook} failed"))?;
    }

    docker::capture(&["exec", container, "touch", &format!("{dir}/started")])?;
    match kind {
        BuildType::DistZilla => script("building with Dist::Zilla", &format!("{DZIL}dzil build"))?,
        BuildType::ModuleBuild => script("building with Module::Build", MODULE_BUILD)?,
        BuildType::Makemaker => script("building with ExtUtils::MakeMaker", MAKEMAKER)?,
    }

    let found = docker::capture(&["exec", "--workdir", &src, container, "sh", "-c", FIND])?;
    match found.lines().collect::<Vec<_>>()[..] {
        [name] => Ok(name.trim_start_matches("./").to_string()),
        [] => bail!("the build did not produce a .tar.gz archive"),
        _ => bail!("the build produced more than one archive:\n{found}"),
    }
}

fn run(container: &str, dir: &str, command: &[&str]) -> Result<()> {
    let mut args = vec!["exec", "--workdir", dir, container];
    args.extend(command);
    docker::run(&args)
}

/// Copy the archive out of the container. It appears under its own name only
/// once it is complete.
fn fetch(container: &str, from: &str, name: &str, output: &Path) -> Result<Archive> {
    let output = std::path::absolute(output)?;
    std::fs::create_dir_all(&output).with_context(|| format!("creating {}", output.display()))?;
    let path = output.join(name);
    let partial = output.join(format!(".{name}.{}.partial", std::process::id()));

    let result = docker::copy_out(container, from, &partial)
        .and_then(|()| sha256(&partial))
        .and_then(|sha256| {
            std::fs::rename(&partial, &path)
                .with_context(|| format!("writing {}", path.display()))?;
            Ok(sha256)
        });
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    Ok(Archive {
        sha256: result?,
        path,
    })
}

fn sha256(path: &Path) -> Result<String> {
    let reading = || format!("reading {}", path.display());
    let mut file = std::fs::File::open(path).with_context(reading)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match file.read(&mut buffer).with_context(reading)? {
            0 => return Ok(format!("{:x}", hash.finalize())),
            n => hash.update(&buffer[..n]),
        }
    }
}
