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

use crate::cache::{Cache, Dependencies};
use crate::config::BuildType;
use crate::project::Project;
use crate::{docker, environment, git};

/// Copies the project and prints the directory that holds the copy.
const COPY: &str = r#"
set -e
dir=$(mktemp -d ~/build.XXXXXXXX)
mkdir "$dir/src"
cp -a /work/. "$dir/src"
echo "$dir"
"#;

/// Everything runs with the `perl` on `PATH`, which has been checked, rather
/// than the one a script's `#!` line names.
const DIST_ZILLA_DEPENDENCIES: &str = r#"
set -e
install() {
    if [ -s ../missing ]; then
        xargs upt cpan install --no-test < ../missing
    fi
}
# List what the alienfile needs in a phase. Listing it loads the alienfile, which
# fails if a plugin or module that it uses is missing: install that and try again,
# but only once for each module, as installing one may not make it load.
missing() {
    tried=" "
    until perl /opt/dzil/bin/af missing -p "$1" > ../missing 2> ../errors; do
        module=$(perl -ne 'if (m{^Can.t locate (\S+)\.pm in \@INC}) { print $1 =~ s{/}{::}gr; exit }' ../errors)
        case "$tried" in *" $module "*) module= ;; esac
        if [ -z "$module" ]; then
            cat ../errors >&2
            return 1
        fi
        tried="$tried$module "
        echo "upt-cip2: alienfile uses $module, which is missing" >&2
        if ! upt cpan install --no-test "$module"; then
            cat ../errors >&2
            return 1
        fi
    done
    cat ../errors >&2
}
if [ -f alienfile ]; then
    for phase in configure any; do
        missing "$phase"
        install
    done
fi
# Plugins under inc:: are the project's own.
perl /opt/dzil/bin/dzil authordeps --missing > ../all
sed '/^inc::/d' ../all > ../missing
install
"#;

const MODULE_BUILD_DEPENDENCIES: &str = r#"
set -e
perl -MModule::Build -e 1 2> /dev/null || upt cpan install --no-test Module::Build
"#;

/// Removes earlier builds of the distribution named by the first argument, so
/// that a build that packages whatever it finds does not include them. A file
/// that Git tracks or `MANIFEST` lists is there on purpose, and is kept.
const PRUNE: &str = r#"
use strict;
use warnings;
use File::Find;
my $name = shift;
defined $name && length $name or exit;
my %keep;
sub keep {
    my $path = shift;
    do { $keep{$path} = 1 } while $path =~ s{/[^/]*\z}{};
}
if (-e '.git' && open my $git, '-|', 'git ls-files -z 2> /dev/null') {
    local $/ = "\0";
    while (<$git>) { chomp; keep($_) }
}
if (-f 'MANIFEST') {
    # The parser that `make dist` uses, so that both read it the same way.
    require ExtUtils::Manifest;
    keep($_) for keys %{ ExtUtils::Manifest::maniread('MANIFEST') || {} };
}
my $build = qr/\Q$name\E-v?[0-9][0-9._]*(?:-TRIAL[0-9]*)?/;
my @found;
find({ no_chdir => 1, wanted => sub {
    (my $path = $_) =~ s{^\./}{};
    if ($path eq '.git') { $File::Find::prune = 1; return }
    (my $base = $path) =~ s{.*/}{};
    my $old = -l $_ || !-d _
        ? $base =~ /\A(?:$build\.tar\.gz|\.$build\.tar\.gz\.[0-9]+\.partial)\z/
        : $base =~ /\A$build\z/;
    return if !$old || $keep{$path};
    $File::Find::prune = 1;
    push @found, $path;
} }, '.');
if (@found) {
    print STDERR "upt-cip2: leaving out an earlier build: $_\n" for @found;
    system('rm', '-rf', '--', @found) == 0 or die "cannot remove earlier builds\n";
}
"#;

// Each of these passes the distribution's name to PRUNE, which is `$1`, as soon
// as it is known and before anything lists the project's files.

const DIST_ZILLA: &str = r#"
set -e
perl -e "$1" "$(perl -ne 'last if /^\s*\[/; if (/^\s*name\s*=\s*([^\s;]+)/) { print $1; last }' dist.ini)"
perl /opt/dzil/bin/dzil build
"#;

const MODULE_BUILD: &str = r#"
set -e
perl Build.PL
perl -e "$1" "$(perl -MModule::Build -e 'print Module::Build->current->dist_name')"
[ -f MANIFEST ] || perl Build manifest
perl Build dist
"#;

const MAKEMAKER: &str = r#"
set -e
perl Makefile.PL
perl -e "$1" "$(perl -ne 'print $1 if /^DISTNAME = (\S+)/' Makefile)"
[ -f MANIFEST ] || make manifest
make dist
"#;

/// Lists the archives in the current directory: inode, modification time,
/// checksum and name. Building one changes at least one of the first three.
/// Which of two times is later says nothing, as a copied file can have any. The
/// change time will not do: `make dist` can hard link files, which alters it.
const LIST: &str = r#"
find . -maxdepth 1 -type f -name '*.tar.gz' -printf '%i %T@ ' -exec sha256sum {} \;
"#;

/// A built distribution archive.
#[derive(Debug, Serialize)]
pub struct Archive {
    pub path: PathBuf,
    pub sha256: String,
}

impl Archive {
    /// An archive that has already been built.
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Archive {
            sha256: sha256(path)?,
            path: path.to_path_buf(),
        })
    }
}

/// Build the project's archive and put it in the directory `output`, replacing
/// any archive of the same name.
pub fn build(project: &Project, output: &Path, cache: &Cache) -> Result<Archive> {
    let kind = project.build_type()?;
    let author = project.author()?;
    let run = environment::lock(&project.root, &author)?;
    let container = environment::ensure(&project.root, &author, cache)?;
    let modules = environment::dependencies(&project.root, &author, &container, cache, &run, &[])?;

    let dir = docker::capture(&["exec", &container, "sh", "-c", COPY])
        .context("copying the project into the authoring environment")?;
    let archive = git::stage(&project.root, &container, &dir)
        .and_then(|()| build_in(project, kind, &container, &dir, &modules))
        .and_then(|name| fetch(&container, &format!("{dir}/src/{name}"), &name, output))
        .with_context(|| {
            format!("the build failed; to look into it, see {dir} in 'upt cip2 shell --author'")
        })?;
    docker::capture(&["exec", &container, "rm", "-rf", &dir])
        .context("removing the build directory")?;
    Ok(archive)
}

/// Build in the copy at `dir`, and return the archive's file name.
fn build_in(
    project: &Project,
    kind: BuildType,
    container: &str,
    dir: &str,
    modules: &Dependencies,
) -> Result<String> {
    let src = format!("{dir}/src");
    let script = |what: &str, script: &str| {
        eprintln!("upt-cip2: {what}");
        run(container, &src, &["sh", "-c", script, "sh", PRUNE])
            .with_context(|| format!("{what} failed"))
    };

    match kind {
        BuildType::DistZilla => script("installing author dependencies", DIST_ZILLA_DEPENDENCIES)?,
        BuildType::ModuleBuild => script("installing Module::Build", MODULE_BUILD_DEPENDENCIES)?,
        BuildType::Makemaker => {}
    }
    for hook in &project.config.hooks.pre_build {
        eprintln!("upt-cip2: running pre_build hook {hook}");
        run(container, &src, &hook.argv())
            .with_context(|| format!("pre_build hook {hook} failed"))?;
    }

    // Hooks install modules too, and are part of what identifies the cache.
    modules.save();

    let list = || docker::capture(&["exec", "--workdir", &src, container, "sh", "-c", LIST]);
    let before = list()?;
    match kind {
        BuildType::DistZilla => script("building with Dist::Zilla", DIST_ZILLA)?,
        BuildType::ModuleBuild => script("building with Module::Build", MODULE_BUILD)?,
        BuildType::Makemaker => script("building with ExtUtils::MakeMaker", MAKEMAKER)?,
    }
    built(&before, &list()?)
}

/// The one archive that is new or changed between two outputs of [`LIST`].
fn built(before: &str, after: &str) -> Result<String> {
    let before: Vec<_> = before.lines().collect();
    let names: Vec<_> = after
        .lines()
        .filter(|line| !before.contains(line))
        .filter_map(|line| line.split_once(" ./").map(|(_, name)| name))
        .collect();
    match names[..] {
        [name] => Ok(name.to_string()),
        [] => bail!("the build did not produce a .tar.gz archive"),
        _ => bail!(
            "the build produced more than one archive: {}",
            names.join(", ")
        ),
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

pub fn sha256(path: &Path) -> Result<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_archive_is_the_one_that_changed() {
        let before = "1 9.5 aa  ./Foo-1.00.tar.gz\n2 9.5 bb  ./Other File-9.tar.gz";
        let new = format!("{before}\n3 5.0 cc  ./Foo-1.01.tar.gz");
        assert_eq!(built(before, &new).unwrap(), "Foo-1.01.tar.gz");
        for changed in ["7 9.5 aa", "1 9.4 aa", "1 9.5 dd"] {
            let after = before.replace("1 9.5 aa", changed);
            assert_eq!(built(before, &after).unwrap(), "Foo-1.00.tar.gz");
        }
        assert!(built(before, before).is_err());
        assert!(built("", before).is_err());
    }
}
