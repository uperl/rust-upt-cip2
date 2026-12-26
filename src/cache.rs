//! Keeping installed CPAN modules when an environment is discarded.
//!
//! What CIP2 installs with UPT goes in one directory of a container. That
//! directory is saved as one file outside of it, after everything was installed
//! and before anything is tested. A new container for the same target starts from
//! that file. Whatever is still missing gets installed as usual, so a cache is
//! never needed, and having one does not mean that nothing is missing.
//!
//! The file's path has the project, the target and the [`identity`] of everything
//! else that compiled modules depend on. So no two targets ever share one, and a
//! project can keep dependencies apart by using profiles.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::environment::IMAGE;
use crate::image::{self, Recipe};
use crate::lock::Run;
use crate::target::{self, Target};
use crate::{build, docker};

/// Where to keep caches, instead of the user's cache directory.
const DIR_VARIABLE: &str = "UPT_CIP2_CACHE_DIR";

/// Change this if the files' format or meaning does.
const FORMAT: u32 = 1;

/// Variables that can be passed on without an effect on what gets installed. All
/// others may have one, such as `CC` or `ALIEN_INSTALL_TYPE`.
const HARMLESS: [&str; 3] = ["ALIEN_BUILD_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"];

/// The identity of modules that were installed with other variables than those. The
/// variables are not part of it, as they may be secret.
const PASSED: &str = "passed-env";

/// Prints a digest of the system packages and their versions, including those that
/// were not asked for.
const PACKAGES: &str = r#"
set -e
packages=$(dpkg-query --show --showformat '${Package}:${Architecture} ${Version} ${Status}\n')
echo "$packages" | LC_ALL=C sort | sha256sum | cut -d ' ' -f 1
"#;

/// Prints a digest of what decides how the toolchains of `image` compile, apart from
/// the environment. Not what they download, or anything else that they keep. The time
/// of the last change, which nothing can set, is much faster than reading everything.
/// It is different in each container.
const TOOLCHAINS: &str = r#"
set -e
cd
found=$(find /opt/cip2 .rustup/toolchains .cargo/bin .cargo/config .cargo/config.toml \
    .config/go/env ! -type d -printf '%p %y %m %s %l %C@\n' 2> /dev/null || true)
echo "$found" | LC_ALL=C sort | sha256sum | cut -d ' ' -f 1
"#;

const TOOLCHAINS_CHANGED: &str = "something changed the toolchains or their configuration";

/// What [`TREE`] prints if there are no modules.
const EMPTY: &str = "empty";

/// Prints a digest of the files in the directory `$1`: their names, permissions and
/// contents. Not their times, as installing a module again changes those, nor the log
/// that Perl keeps of installations.
const TREE: &str = r#"
set -e
cd "$1"
if [ -z "$(find . ! -type d | head -n 1)" ]; then
    echo empty
    exit
fi
{
    find . -mindepth 1 ! -name perllocal.pod -printf '%P %y %m %l\n'
    find . -type f ! -name perllocal.pod -exec sha256sum {} +
} | LC_ALL=C sort | sha256sum | cut -d ' ' -f 1
"#;

/// Writes `$2` as the state in [`Modules::record`].
const RECORD: &str = r#"
set -e
mkdir -p ~/.upt-cip2
touch ~/.upt-cip2/requested
echo "$2" > ~/.upt-cip2/state
"#;

/// Writes the directory `$1`, and the names of the modules that were asked for, to
/// standard output.
const SAVE: &str = r#"
set -e
cd "${1%/*}"
exec tar -I 'gzip -1' -cf - "${1##*/}" .upt-cip2/requested
"#;

/// Replaces the directory `$1` with the one that [`SAVE`] wrote, or if anything is
/// wrong with that, leaves it alone.
const RESTORE: &str = r#"
set -e
new=$(mktemp -d ~/restore.XXXXXXXX)
trap 'rm -rf "$new"' EXIT
tar -xzf - -C "$new"
test -d "$new/${1##*/}"
test -f "$new/.upt-cip2/requested"
rm -rf "$1" ~/.upt-cip2
mv "$new/${1##*/}" "$1"
mv "$new/.upt-cip2" ~/.upt-cip2
"#;

/// Removes everything in the directory `$1`.
const RESET: &str = r#"
set -e
find "$1" -mindepth 1 -delete
: > ~/.upt-cip2/requested
"#;

/// Where caches are kept, or `None` to not use any.
pub struct Cache(Option<PathBuf>);

/// One target's cache, whether or not it exists.
#[derive(Serialize)]
pub struct Entry {
    pub path: PathBuf,
    pub identity: String,
}

/// CIP2's own directory for caches.
fn dir() -> Result<PathBuf> {
    Ok(
        match std::env::var_os(DIR_VARIABLE).filter(|dir| !dir.is_empty()) {
            Some(dir) => std::path::absolute(dir)?,
            None => dirs::cache_dir()
                .with_context(|| format!("there is no cache directory; set {DIR_VARIABLE}"))?
                .join("upt-cip2"),
        },
    )
}

/// Whether these variables, passed on to the installation of modules, may have an
/// effect on it.
pub fn affected_by(pass_env: &[String]) -> bool {
    pass_env.iter().any(|name| !HARMLESS.contains(&&**name))
}

impl Cache {
    pub fn new() -> Result<Self> {
        Ok(Cache(Some(dir()?.join("dependencies"))))
    }

    pub fn disabled() -> Self {
        Cache(None)
    }

    /// The directory for a project's caches.
    fn project(&self, root: &str) -> Option<PathBuf> {
        let dir = self.0.as_ref()?;
        Some(dir.join(&image::digest(&[root])[..16]))
    }

    /// The cache for a target, in containers made from the image with this name and ID.
    pub fn entry(
        &self,
        root: &str,
        target: &Target,
        image: &str,
        id: &str,
    ) -> Result<Option<Entry>> {
        let base = docker::image_label(id, image::BASE)?;
        let packages = docker::capture(&["run", "--rm", id, "sh", "-c", PACKAGES])
            .context("listing the system packages")?;
        let identity = identity(target, image, &base, &packages)?;
        Ok(self.at(root, target, identity))
    }

    fn at(&self, root: &str, target: &Target, identity: String) -> Option<Entry> {
        Some(Entry {
            path: self
                .project(root)?
                .join(&target.id)
                .join(format!("{identity}.tar.gz")),
            identity,
        })
    }

    /// Delete a project's caches: those of one target, or of all of them.
    pub fn clean(&self, root: &str, id: Option<&str>) -> Result<()> {
        let Some(mut dir) = self.project(root) else {
            return Ok(());
        };
        if let Some(id) = id {
            // It is about to be part of a path to delete.
            if !target::valid_id(id) {
                bail!("invalid target name {id:?}");
            }
            dir.push(id);
        }
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => eprintln!("upt-cip2: deleted {}", dir.display()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("deleting {}", dir.display())),
        }
        Ok(())
    }
}

/// A digest of what installed modules depend on. The image's name covers the Perl
/// and how it was built, the platform, UPT, the CPAN mirror and the system
/// packages that were asked for. `base` is exactly the image that it was made from,
/// and `packages` a digest of all [`PACKAGES`], as those that were added to it are
/// whichever were the newest then.
fn identity(target: &Target, image: &str, base: &str, packages: &str) -> Result<String> {
    let inputs = serde_json::to_string(&(
        FORMAT,
        &target.id,
        image,
        base,
        packages,
        &target.env,
        &target.cpan,
        // The image has their versions.
        &target.toolchains,
        &target.pre_build,
        // Without it, the tests should fail if something has to be installed.
        target.install_dependencies,
    ))?;
    Ok(image::digest(&[&inputs])[..32].to_string())
}

/// The directory of modules in a target's container.
struct Modules<'a> {
    target: &'a Target,
    container: &'a str,
    lib: &'static str,
    /// What [`PACKAGES`] printed, which is part of the identity.
    packages: String,
    /// Known even if no cache is used, as a later command may use one.
    identity: String,
    /// What [`TOOLCHAINS`] printed, or nothing if the target has none.
    toolchains: String,
}

fn packages(container: &str) -> Result<String> {
    docker::capture(&["exec", container, "sh", "-c", PACKAGES])
        .context("listing the system packages")
}

fn toolchains(target: &Target, container: &str) -> Result<String> {
    if target.toolchains.is_empty() {
        return Ok(String::new());
    }
    docker::capture(&["exec", container, "sh", "-c", TOOLCHAINS]).context("reading the toolchains")
}

impl<'a> Modules<'a> {
    fn new(target: &'a Target, recipe: &Recipe, container: &'a str) -> Result<Self> {
        let base = docker::label(container, image::BASE)?;
        let packages = packages(container)?;
        Ok(Modules {
            target,
            container,
            lib: recipe.local_lib(),
            // Not what its recipe is now, as toolchains may have newer versions.
            identity: identity(target, &docker::label(container, IMAGE)?, &base, &packages)?,
            packages,
            toolchains: toolchains(target, container)?,
        })
    }

    /// Whether the toolchains are no longer those that the environment was created
    /// with, for example because of `rustup`. Its image has only their versions.
    fn toolchains_changed(&self) -> Result<bool> {
        if self.target.toolchains.is_empty() {
            return Ok(false);
        }
        let original = self.script("cat ~/.upt-cip2/toolchains", "")?;
        Ok(self.toolchains != original)
    }

    fn announce(&self, what: &str) {
        eprintln!("upt-cip2: {}: {what}", self.target.id);
    }

    /// Run a script with the modules' directory and one other argument.
    fn script(&self, script: &str, argument: &str) -> Result<String> {
        let args = ["sh", "-c", script, "sh", self.lib, argument];
        docker::capture(&[&["exec", self.container], &args[..]].concat())
    }

    fn tree(&self) -> Result<String> {
        self.script(TREE, "")
            .context("reading the installed modules")
    }

    fn record(&self, tree: &str) -> Result<()> {
        let state = format!("{} {tree}", self.identity);
        self.script(RECORD, &state).map(drop)
    }

    /// Remove all of them, unless that would be while something else may use them.
    fn discard(&self, busy: bool, why: &str) -> Result<()> {
        if busy || docker::busy(self.container)? {
            bail!(
                "everything has to be installed again, as {why}; but another command is running \
                 in the environment, so close that first, or use 'upt cip2 stop {}'",
                self.target.option()
            );
        }
        self.announce(&format!("installing everything again, as {why}"));
        self.reset()
    }

    fn reset(&self) -> Result<()> {
        self.script(RESET, "")?;
        self.record(EMPTY)
    }

    fn restore(&self, path: &Path) {
        if !path.exists() {
            self.announce("no cached modules");
            return;
        }
        let args = ["exec", "--interactive", self.container];
        let args = [&args[..], &["sh", "-c", RESTORE, "sh", self.lib]].concat();
        match docker::capture_with_input(&args, path) {
            Ok(_) => self.announce(&format!("using the modules in {}", path.display())),
            Err(err) => {
                self.announce(&format!("deleting {}: {err:#}", path.display()));
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// Take over a container that was just started for the first time, with modules from
/// the cache if there are any.
pub fn create(
    cache: &Cache,
    root: &str,
    target: &Target,
    recipe: &Recipe,
    container: &str,
) -> Result<()> {
    let modules = Modules::new(target, recipe, container)?;
    if let Some(entry) = cache.at(root, target, modules.identity.clone()) {
        modules.restore(&entry.path);
    }
    let script = r#"mkdir -p ~/.upt-cip2; echo "$2" > ~/.upt-cip2/toolchains"#;
    modules.script(script, &modules.toolchains)?;
    // Last, for `is_created`.
    modules.record(&modules.tree()?)
}

/// Whether [`create`] was completed for a running container.
pub fn is_created(container: &str) -> Result<bool> {
    let script = "test -s ~/.upt-cip2/state && echo yes || echo no";
    Ok(docker::capture(&["exec", container, "sh", "-c", script])? == "yes")
}

/// The modules in a container that CIP2 is about to install more in.
pub struct Dependencies<'a> {
    modules: Modules<'a>,
    run: &'a Run,
    entry: Option<Entry>,
    /// [`TREE`] when CIP2 last changed them.
    recorded: String,
    /// Whether nothing else has changed them since. Otherwise, only the user knows
    /// what they are.
    managed: bool,
    /// Whether something else that runs in the container could change them.
    busy: bool,
}

impl<'a> Dependencies<'a> {
    /// If they were installed for another configuration, with toolchains that were
    /// changed since, or with variables that were passed on then or will be now, they
    /// are removed.
    pub fn open(
        cache: &Cache,
        root: &str,
        target: &'a Target,
        recipe: &Recipe,
        container: &'a str,
        run: &'a Run,
        pass_env: &[String],
    ) -> Result<Self> {
        let passed = affected_by(pass_env);
        let mut modules = Modules::new(target, recipe, container)?;
        let mut entry = cache.at(root, target, modules.identity.clone());
        if passed {
            modules.identity = PASSED.to_string();
            entry = None;
        }
        let changed = modules.toolchains_changed()?;
        if changed {
            if entry.take().is_some() {
                modules.announce(&format!(
                    "not caching the installed modules, as {TOOLCHAINS_CHANGED}; \
                     'upt cip2 stop {}' starts over",
                    target.option()
                ));
            }
            // What is installed from now on is for the toolchains as they are, so it
            // can stay in this container until they change again.
            modules.identity = image::digest(&[&modules.identity, &modules.toolchains]);
        }

        let busy = !run.alone() || docker::busy(container)?;
        let mut tree = modules.tree()?;
        let state = modules.script("cat ~/.upt-cip2/state", "")?;
        let (identity, recorded) = state.split_once(' ').unwrap_or_default();
        if passed || identity != modules.identity {
            if tree != EMPTY {
                modules.discard(
                    busy,
                    if passed {
                        "--pass-env may have an effect on it"
                    } else if changed {
                        TOOLCHAINS_CHANGED
                    } else {
                        "the installed modules are for another configuration"
                    },
                )?;
            }
            // Also if there are none, for the rest of what is recorded.
            modules.reset()?;
            tree = EMPTY.to_string();
        }
        Ok(Dependencies {
            managed: tree == EMPTY || tree == recorded,
            recorded: tree,
            modules,
            run,
            entry,
            busy,
        })
    }

    /// Note which modules were installed because something asked for them by name.
    pub fn requested(&self, modules: &[String]) -> Result<()> {
        let script = r#"echo "$2" >> ~/.upt-cip2/requested"#;
        self.modules.script(script, &modules.join("\n")).map(drop)
    }

    /// If modules are here only because of something that is no longer required,
    /// remove all of them, and return whether that was done. Otherwise the tests
    /// would pass even if the distribution still uses what it no longer requires.
    pub fn discard_unless_required(&self, required: &[&str]) -> Result<bool> {
        if !self.managed {
            return Ok(false);
        }
        let requested = self.modules.script("cat ~/.upt-cip2/requested", "")?;
        let extra: Vec<_> = requested
            .lines()
            .filter(|module| !module.is_empty() && !required.contains(module))
            .collect();
        if extra.is_empty() {
            return Ok(false);
        }
        let why = format!("this is no longer required: {}", extra.join(" "));
        self.modules.discard(self.busy, &why)?;
        Ok(true)
    }

    /// Save what is installed now, which must be all of what was needed. Being
    /// unable to does not matter to the caller.
    pub fn save(&self) {
        if let Err(err) = self.try_save() {
            self.modules
                .announce(&format!("cannot cache the installed modules: {err:#}"));
        }
        self.run.installed();
    }

    fn refuse(&self, why: &str) {
        if self.entry.is_some() {
            self.modules
                .announce(&format!("not caching the installed modules, as {why}"));
        }
    }

    fn try_save(&self) -> Result<()> {
        // Since they were used. The next command notices too, and removes the modules.
        if toolchains(self.modules.target, self.modules.container)? != self.modules.toolchains {
            self.refuse(&format!(
                "{TOOLCHAINS_CHANGED}; 'upt cip2 stop {}' starts over",
                self.modules.target.option()
            ));
            return Ok(());
        }
        if !self.managed {
            self.refuse(&format!(
                "something other than CIP2 changed them; 'upt cip2 stop {}' starts over",
                self.modules.target.option()
            ));
            return Ok(());
        }
        let tree = self.modules.tree()?;
        let saved = self.entry.as_ref().is_none_or(|entry| entry.path.exists());
        if tree == self.recorded && (saved || tree == EMPTY) {
            return Ok(());
        }
        // Not recorded either, so that no later command takes them for CIP2's own.
        if self.busy || docker::busy(self.modules.container)? {
            self.refuse("another command is running in the environment");
            return Ok(());
        }
        // With the old identity still recorded, the next command removes them.
        if packages(self.modules.container)? != self.modules.packages {
            self.refuse("the system packages changed in the meantime");
            return Ok(());
        }
        self.modules.record(&tree)?;
        let Some(entry) = &self.entry else {
            return Ok(());
        };

        let dir = entry.path.parent().context("the cache has no directory")?;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        // It gets its name only once it is complete.
        let partial = dir.join(format!("{}.{}.partial", entry.identity, std::process::id()));
        let lib = self.modules.lib;
        let args = ["exec", self.modules.container, "sh", "-c", SAVE, "sh", lib];
        let saved = docker::capture_to_file(&args, &partial).and_then(|()| {
            std::fs::rename(&partial, &entry.path)
                .with_context(|| format!("writing {}", entry.path.display()))
        });
        if saved.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        saved?;
        self.modules
            .announce(&format!("cached the modules in {}", entry.path.display()));
        self.remove_others(dir, &entry.path)
    }

    /// Remove what was saved for earlier configurations of this target.
    fn remove_others(&self, dir: &Path, keep: &Path) -> Result<()> {
        for file in std::fs::read_dir(dir)? {
            let path = file?.path();
            if path != keep && path.extension().is_some_and(|ext| ext == "gz") {
                self.modules
                    .announce(&format!("deleting the outdated {}", path.display()));
                std::fs::remove_file(&path)?;
            }
        }
        Ok(())
    }
}

/// One line on the state of a cache.
pub fn describe(entry: &Entry) -> String {
    match build::sha256(&entry.path) {
        Ok(sha256) => format!("sha256 {sha256}"),
        Err(_) => "none yet".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BuildType, Config};

    fn target(body: &str) -> Target {
        let config = Config::parse(&format!("schema = 1\n{body}")).unwrap();
        target::expand(&config).unwrap().remove(0)
    }

    fn id(body: &str) -> String {
        identity(&target(body), "image", "base", "packages").unwrap()
    }

    #[test]
    fn everything_that_modules_depend_on_is_part_of_the_identity() {
        let plain = "[profile.x]\nperl = '5.40'";
        assert_eq!(id(plain), id(plain));
        for other in [
            "[profile.y]\nperl = '5.40'",
            "[profile.x]\nperl = '5.40'\nenv.ALIEN_INSTALL_TYPE = 'system'",
            "[profile.x]\nperl = '5.40'\nenv.ALIEN_INSTALL_TYPE = 'share'",
            "[profile.x]\nperl = '5.40'\ncpan = ['Foo']",
            "[profile.x]\nperl = '5.40'\ntoolchains.go = 'stable'",
            "[profile.x]\nperl = '5.40'\n[test]\ninstall_dependencies = false",
        ] {
            assert_ne!(id(plain), id(other), "{other}");
        }
        assert_ne!(
            id("[profile.x]\nperl = '5.40'\nenv.ALIEN_INSTALL_TYPE = 'system'"),
            id("[profile.x]\nperl = '5.40'\nenv.ALIEN_INSTALL_TYPE = 'share'")
        );
        let target = target(plain);
        let of = |image, base, packages| identity(&target, image, base, packages).unwrap();
        let usual = of("image", "base", "packages");
        assert_ne!(usual, of("other image", "base", "packages"));
        assert_ne!(usual, of("image", "newer base", "packages"));
        assert_ne!(usual, of("image", "base", "newer packages"));
    }

    #[test]
    fn only_known_variables_have_no_effect_on_modules() {
        let affected = |names: &[&str]| {
            let names: Vec<_> = names.iter().map(|name| name.to_string()).collect();
            affected_by(&names)
        };
        assert!(!affected(&[]));
        assert!(!affected(&["ALIEN_BUILD_GITHUB_TOKEN", "GH_TOKEN"]));
        for name in ["ALIEN_INSTALL_TYPE", "CC", "PKG_CONFIG_PATH", "ANYTHING"] {
            assert!(affected(&[name]), "{name}");
            assert!(affected(&["GITHUB_TOKEN", name]), "{name}");
        }
    }

    /// The rest of the identity: these are in the image's name.
    #[test]
    fn perls_platforms_packages_and_mirrors_have_different_images() {
        let image = |body: &str| {
            let target = target(body);
            let arch = target.arch.unwrap_or(crate::config::Arch::X86_64);
            let mut recipe = Recipe::new(&target, arch).unwrap();
            recipe.resolve().unwrap();
            recipe.image().unwrap()
        };
        let mut images: Vec<_> = [
            "[profile.x]\nperl = '5.40'",
            "[profile.x]\nperl = '5.38'",
            "[profile.x]\nperl = '5.40'\nthreads = true",
            "[profile.x]\nperl = '5.40'\ndebug = true",
            "[profile.x]\nperl = '5.40'\nlongdouble = true",
            "[profile.x]\nperl = '5.40'\nquadmath = true",
            "[profile.x]\nperl = '5.40'\narch = 'i686'",
            "[profile.x]\nperl = '5.40'\npackages = ['libffi-dev']",
            "[profile.x]\nperl = '5.40'\n[cpan]\nmirror = 'https://x/'",
        ]
        .map(image)
        .to_vec();
        images.sort();
        images.dedup();
        assert_eq!(images.len(), 9);
    }

    #[test]
    fn author_hooks_are_part_of_the_identity() {
        let id = |hooks: &str| {
            let config = Config::parse(&format!("schema = 1\n{hooks}")).unwrap();
            let author = target::author(&config, BuildType::DistZilla).unwrap();
            identity(&author, "image", "base", "packages").unwrap()
        };
        assert_ne!(id(""), id("[hooks]\npre_build = [['a']]"));
        // These run after the modules are saved.
        assert_eq!(id(""), id("[hooks]\npost_test = [['a']]"));
    }

    #[test]
    fn cleaning_stays_within_the_project_and_target() {
        let dir = std::env::temp_dir().join(format!("upt-cip2-cache-{}", std::process::id()));
        let cache = Cache(Some(dir.clone()));
        let file = |root: &str, id: &str| {
            let dir = cache.project(root).unwrap().join(id);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("x.tar.gz"), "").unwrap();
            dir
        };
        let (a, b) = (file("/a", "one"), file("/a", "two"));
        let other = file("/b", "one");

        for id in ["..", "../two", "/", "", "."] {
            assert!(cache.clean("/a", Some(id)).is_err(), "{id:?}");
        }
        cache.clean("/a", Some("none")).unwrap();
        assert!(a.exists() && b.exists());
        cache.clean("/a", Some("one")).unwrap();
        assert!(!a.exists() && b.exists() && other.exists());
        cache.clean("/a", None).unwrap();
        assert!(!b.exists() && other.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
