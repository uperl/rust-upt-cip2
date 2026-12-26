//! Testing one distribution archive in the environment of each target.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::build::Archive;
use crate::cache::{self, Cache, Dependencies};
use crate::lock;
use crate::target::Target;
use crate::{docker, environment, requirement};

/// Unpacks the archive on standard input in a new directory, after checking
/// that it arrived intact. Prints that directory and the name of the one
/// directory in the archive.
const UNPACK: &str = r#"
set -e
dir=$(mktemp -d ~/test.XXXXXXXX)
trap 'test $? = 0 || rm -rf "$dir"' EXIT
cd "$dir"
cat > archive
echo "$1  archive" | sha256sum --check --quiet - >&2
mkdir dist
tar -xzf archive -C dist
rm archive
name=$(ls -A dist)
# A link could lead out of here, and into the checkout.
if [ -z "$name" ] || [ -L "dist/$name" ] || [ ! -d "dist/$name" ]; then
    echo "the archive does not contain exactly one directory" >&2
    exit 1
fi
echo "$dir"
echo "$name"
"#;

/// Prints the installed version of each module named, or nothing after the tab
/// for one that is not installed. MakeMaker is the one version parser that
/// every Perl comes with.
const INSTALLED: &str = r#"
use strict;
use ExtUtils::MakeMaker ();
for my $module (@ARGV) {
    (my $file = "$module.pm") =~ s{::}{/}g;
    my ($path) = grep { -f $_ } map { "$_/$file" } grep { !ref $_ } @INC;
    my $version = '';
    if (defined $path) {
        $version = MM->parse_version($path);
        $version = 'undef' unless defined $version && length $version;
    }
    print "$module\t$version\n";
}
"#;

/// Modules and the versions required of them.
type Requirements = BTreeMap<String, Vec<String>>;

/// What `upt dist STEP --json` prints.
#[derive(Deserialize)]
struct Step {
    output: String,
    success: bool,
    #[serde(default)]
    prereqs: BTreeMap<String, Vec<Prerequisite>>,
}

#[derive(Deserialize)]
struct Prerequisite {
    module: String,
    version: String,
    /// Absent for `pre-configure`, where every entry is required.
    relationship: Option<String>,
}

impl Step {
    /// What must be installed to configure, build and test.
    fn requirements(&self) -> Requirements {
        let mut all = Requirements::new();
        for (phase, prereqs) in &self.prereqs {
            for prereq in prereqs {
                let required = prereq.relationship.as_deref().unwrap_or("requires") == "requires";
                if phase != "develop" && required {
                    all.entry(prereq.module.clone())
                        .or_default()
                        .push(prereq.version.clone());
                }
            }
        }
        all
    }
}

/// Test `archive` in the target's environment. The variables named by `pass_env`
/// are passed on from our own environment, and are not kept in the target's.
pub fn test(
    root: &Path,
    target: &Target,
    archive: &Archive,
    pass_env: &[String],
    cache: &Cache,
) -> Result<()> {
    let none = Cache::disabled();
    let cache = if cache::affected_by(pass_env) {
        &none
    } else {
        cache
    };
    let run = environment::lock(root, target)?;
    let container = environment::ensure(root, target, cache)?;
    // The second time, there are no modules left to discard.
    while !attempt(root, target, archive, pass_env, cache, &container, &run)? {}
    Ok(())
}

/// Returns whether the test was completed. If not, all modules were discarded, and
/// it has to start again.
fn attempt(
    root: &Path,
    target: &Target,
    archive: &Archive,
    pass_env: &[String],
    cache: &Cache,
    container: &str,
    lock: &lock::Run,
) -> Result<bool> {
    let unpacked = docker::capture_with_input(
        &[
            "exec",
            "--interactive",
            container,
            "sh",
            "-c",
            UNPACK,
            "sh",
            &archive.sha256,
        ],
        &archive.path,
    )
    .with_context(|| format!("unpacking {}", archive.path.display()))?;
    let (dir, name) = unpacked
        .split_once('\n')
        .with_context(|| format!("unexpected output while unpacking: {unpacked:?}"))?;

    let run = Run {
        target,
        container,
        modules: environment::dependencies(root, target, container, cache, lock, pass_env)?,
        dir,
        dist: format!("{dir}/dist/{name}"),
        // Only the names. Docker reads the values from the environment, so that
        // they are not in its arguments, which other users can see.
        pass_env: pass_env.iter().map(|n| format!("--env={n}")).collect(),
    };
    let completed = run.all().with_context(|| {
        format!(
            "to look into it, see {} in 'upt cip2 shell {}'",
            run.dist,
            target.option()
        )
    })?;
    docker::capture(&["exec", container, "rm", "-rf", dir])
        .context("removing the test directory")?;
    Ok(completed)
}

struct Run<'a> {
    target: &'a Target,
    container: &'a str,
    modules: Dependencies<'a>,
    dir: &'a str,
    /// The unpacked distribution.
    dist: String,
    /// Options for `docker exec`.
    pass_env: Vec<String>,
}

impl Run<'_> {
    /// Returns as [`attempt`] does.
    fn all(&self) -> Result<bool> {
        let extra = self.target.cpan.iter().map(|m| (m.clone(), Vec::new()));
        self.install("configured CPAN modules", extra.collect())?;

        let mut names = self.target.cpan.clone();
        let required = self.upt_json("pre-configure")?.requirements();
        names.extend(required.keys().cloned());
        self.check_perl(&required)?;
        if self.target.install_dependencies {
            self.install("configure dependencies", required)?;
        }
        self.announce("configuring");
        let required = self.upt_json("configure")?.requirements();
        self.check_perl(&required)?;
        names.extend(required.keys().cloned());
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        if self.modules.discard_unless_required(&names)? {
            return Ok(false);
        }
        if self.target.install_dependencies {
            self.install("dependencies", required)?;
        }
        // Before anything that is being tested runs.
        self.modules.save();
        for (what, step) in [("building", "build"), ("testing", "test")] {
            self.announce(what);
            self.run(&["upt", "dist", step])
                .with_context(|| format!("{what} failed"))?;
        }
        for hook in &self.target.post_test {
            self.announce(&format!("running post_test hook {hook}"));
            self.run(&hook.argv())
                .with_context(|| format!("post_test hook {hook} failed"))?;
        }
        Ok(true)
    }

    fn announce(&self, what: &str) {
        eprintln!("upt-cip2: {}: {what}", self.target.id);
    }

    /// Arguments that run a command in the unpacked distribution.
    fn exec<'a>(&'a self, command: &[&'a str]) -> Vec<&'a str> {
        let mut args = vec!["exec", "--workdir", &self.dist];
        // As CIP does: find out if the tests rely on `.` in @INC, which
        // MakeMaker otherwise adds back.
        if !self.target.env.contains_key("PERL_USE_UNSAFE_INC") {
            args.push("--env=PERL_USE_UNSAFE_INC=0");
        }
        args.extend(self.pass_env.iter().map(String::as_str));
        args.push(self.container);
        args.extend(command);
        args
    }

    fn run(&self, command: &[&str]) -> Result<()> {
        docker::run(&self.exec(command))
    }

    /// Run a step whose prerequisites are wanted. UPT holds back its output.
    fn upt_json(&self, name: &str) -> Result<Step> {
        let output = docker::output(&self.exec(&["upt", "dist", name, "--json"]))?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        // When it fails before it can run the step, there is only stderr.
        let Ok(step) = serde_json::from_slice::<Step>(&output.stdout) else {
            bail!("'upt dist {name}' failed: {}", stderr.trim());
        };
        eprint!("{}", step.output);
        if !step.success || !output.status.success() {
            bail!("'upt dist {name}' failed: {}", stderr.trim());
        }
        Ok(step)
    }

    /// Fail if the distribution does not support this Perl. MakeMaker may only
    /// warn about it.
    fn check_perl(&self, required: &Requirements) -> Result<()> {
        let release = self.target.perl.release.to_string();
        for version in required.get("perl").into_iter().flatten() {
            if !requirement::satisfied(version, &release)? {
                bail!("the distribution requires Perl {version}, and this is {release}");
            }
        }
        Ok(())
    }

    /// Install whatever does not meet the requirements already.
    fn install(&self, what: &str, mut required: Requirements) -> Result<()> {
        // Perl itself is what is being tested, and is never replaced.
        required.remove("perl");
        let missing = self.unmet(&required)?;
        if missing.is_empty() {
            return Ok(());
        }
        self.announce(&format!("installing {what}: {}", missing.join(" ")));
        let mut command = vec!["exec"];
        command.extend(self.pass_env.iter().map(String::as_str));
        command.push(self.container);
        command.extend(["upt", "cpan", "install", "--no-test", "--"]);
        command.extend(missing.iter().map(String::as_str));
        docker::run(&command).with_context(|| format!("installing {what} failed"))?;

        self.modules.requested(&missing)?;

        // The newest release need not be one that a requirement allows.
        let missing = self.unmet(&required)?;
        if !missing.is_empty() {
            let wanted: Vec<_> = missing
                .iter()
                .map(|module| format!("{module} ({})", required[module].join(", ")))
                .collect();
            bail!(
                "still not satisfied after installing: {}",
                wanted.join(", ")
            );
        }
        Ok(())
    }

    fn unmet(&self, required: &Requirements) -> Result<Vec<String>> {
        if required.is_empty() {
            return Ok(Vec::new());
        }
        // Not in the distribution, which old Perls would search.
        let mut args = vec!["exec", "--workdir", self.dir, self.container];
        args.extend(["perl", "-e", INSTALLED, "--"]);
        args.extend(required.keys().map(String::as_str));
        let output = docker::capture(&args).context("looking for installed modules")?;

        let mut installed = BTreeMap::new();
        for line in output.lines() {
            if let Some((module, version)) = line.split_once('\t') {
                installed.insert(module, version);
            }
        }
        let mut unmet = Vec::new();
        for (module, versions) in required {
            let version = installed.get(module.as_str()).copied().unwrap_or_default();
            let mut met = !version.is_empty();
            for wanted in versions {
                met = met
                    && requirement::satisfied(wanted, version)
                        .with_context(|| format!("checking the version of {module}"))?;
            }
            if !met {
                unmet.push(module.clone());
            }
        }
        Ok(unmet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_testing_requires_is_installed() {
        let json = r#"{ "exit": 0, "success": true, "output": "", "prereqs": {
            "configure": [{ "module": "A", "version": "1" }],
            "runtime": [
                { "module": "A", "version": "2", "relationship": "requires" },
                { "module": "B", "version": "0", "relationship": "recommends" }
            ],
            "develop": [{ "module": "C", "version": "0", "relationship": "requires" }]
        } }"#;
        let step: Step = serde_json::from_str(json).unwrap();
        let want = [("A".to_string(), vec!["1".to_string(), "2".to_string()])];
        assert_eq!(step.requirements(), Requirements::from(want));
    }
}
