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

use crate::image::{self, Recipe};
use crate::target::{self, Target};
use crate::{build, docker};

/// Where to keep caches, instead of the user's cache directory.
const DIR_VARIABLE: &str = "UPT_CIP2_CACHE_DIR";

/// Change this if the files' format or meaning does.
const FORMAT: u32 = 1;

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

/// Writes `$2` as the state in [`Dependencies::open`].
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

impl Cache {
    pub fn new() -> Result<Self> {
        let dir = match std::env::var_os(DIR_VARIABLE).filter(|dir| !dir.is_empty()) {
            Some(dir) => std::path::absolute(dir)?,
            None => dirs::cache_dir()
                .with_context(|| format!("there is no cache directory; set {DIR_VARIABLE}"))?
                .join("upt-cip2"),
        };
        Ok(Cache(Some(dir.join("dependencies"))))
    }

    pub fn disabled() -> Self {
        Cache(None)
    }

    /// The directory for a project's caches.
    fn project(&self, root: &str) -> Option<PathBuf> {
        let dir = self.0.as_ref()?;
        Some(dir.join(&image::digest(&[root])[..16]))
    }

    /// The cache for a target, in an image or container with this base.
    pub fn entry(
        &self,
        root: &str,
        target: &Target,
        recipe: &Recipe,
        base: &str,
    ) -> Result<Option<Entry>> {
        let Some(project) = self.project(root) else {
            return Ok(None);
        };
        let identity = identity(target, &recipe.image(), base)?;
        Ok(Some(Entry {
            path: project.join(&target.id).join(format!("{identity}.tar.gz")),
            identity,
        }))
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
/// packages. `base` is exactly the image that it was made from.
fn identity(target: &Target, image: &str, base: &str) -> Result<String> {
    let inputs = serde_json::to_string(&(
        FORMAT,
        &target.id,
        image,
        base,
        &target.env,
        &target.cpan,
        &target.pre_build,
    ))?;
    Ok(image::digest(&[&inputs])[..32].to_string())
}

/// The modules installed in a target's container.
pub struct Dependencies<'a> {
    target: &'a Target,
    container: &'a str,
    /// The directory they are in.
    lib: &'static str,
    /// Known even if no cache is used, as a later command may use one.
    identity: String,
    entry: Option<Entry>,
    /// [`TREE`] when CIP2 last changed them.
    recorded: String,
    /// Whether nothing else has changed them since, and they are for the target as
    /// it is configured now. Otherwise, only the user knows what they are.
    managed: bool,
}

impl<'a> Dependencies<'a> {
    /// Take over a container that was just created, with modules from the cache if
    /// there are any.
    pub fn create(
        cache: &Cache,
        root: &str,
        target: &'a Target,
        recipe: &Recipe,
        container: &'a str,
    ) -> Result<()> {
        let mut new = Self::new(cache, root, target, recipe, container)?;
        if let Some(entry) = &new.entry {
            new.restore(&entry.path);
        }
        new.recorded = new.tree()?;
        new.record(&new.recorded)
    }

    /// The modules in a container that CIP2 is about to install more in.
    pub fn open(
        cache: &Cache,
        root: &str,
        target: &'a Target,
        recipe: &Recipe,
        container: &'a str,
        pass_env: &[String],
    ) -> Result<Self> {
        let mut found = Self::new(cache, root, target, recipe, container)?;
        found.recorded = found.tree()?;
        let state = found
            .script("cat ~/.upt-cip2/state", "")
            .unwrap_or_default();
        found.managed = state == found.state(&found.recorded)
            // This decides whether an Alien uses the system's library or its own,
            // and is not part of the identity. The target's `env` is.
            && !pass_env.iter().any(|name| name.starts_with("ALIEN_INSTALL_"));
        Ok(found)
    }

    fn new(
        cache: &Cache,
        root: &str,
        target: &'a Target,
        recipe: &Recipe,
        container: &'a str,
    ) -> Result<Self> {
        let base = docker::label(container, image::BASE)?;
        Ok(Dependencies {
            target,
            container,
            lib: recipe.local_lib(),
            identity: identity(target, &recipe.image(), &base)?,
            entry: cache.entry(root, target, recipe, &base)?,
            recorded: String::new(),
            managed: true,
        })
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

    /// What is recorded for a tree. If the configuration changes, modules that were
    /// installed because of the old one do not belong in the new one's cache.
    fn state(&self, tree: &str) -> String {
        format!("{} {tree}", self.identity)
    }

    fn record(&self, tree: &str) -> Result<()> {
        self.script(RECORD, &self.state(tree)).map(drop)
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

    /// Note which modules were installed because something asked for them by name.
    pub fn requested(&self, modules: &[String]) -> Result<()> {
        let script = r#"echo "$2" >> ~/.upt-cip2/requested"#;
        self.script(script, &modules.join("\n")).map(drop)
    }

    /// If modules are here only because of something that is no longer required,
    /// remove all of them, and return whether that was done. Otherwise the tests
    /// would pass even if the distribution still uses what it no longer requires.
    pub fn discard_unless_required(&self, required: &[&str]) -> Result<bool> {
        if !self.managed {
            return Ok(false);
        }
        let requested = self.script("cat ~/.upt-cip2/requested", "")?;
        let extra: Vec<_> = requested
            .lines()
            .filter(|module| !module.is_empty() && !required.contains(module))
            .collect();
        if extra.is_empty() {
            return Ok(false);
        }
        self.announce(&format!(
            "installing everything again, as this is no longer required: {}",
            extra.join(" ")
        ));
        self.script(RESET, "")?;
        self.record(EMPTY)?;
        Ok(true)
    }

    /// Save what is installed now, which must be all of what was needed. Being
    /// unable to does not matter to the caller.
    pub fn save(&self) {
        if let Err(err) = self.try_save() {
            self.announce(&format!("cannot cache the installed modules: {err:#}"));
        }
    }

    fn try_save(&self) -> Result<()> {
        if !self.managed {
            if self.entry.is_some() {
                self.announce(&format!(
                    "not caching the installed modules, as something other than CIP2 changed them \
                     or the configuration did; 'upt cip2 stop {}' starts over",
                    self.target.option()
                ));
            }
            return Ok(());
        }
        let tree = self.tree()?;
        self.record(&tree)?;
        let Some(entry) = &self.entry else {
            return Ok(());
        };
        if tree == EMPTY || (tree == self.recorded && entry.path.exists()) {
            return Ok(());
        }

        let dir = entry.path.parent().context("the cache has no directory")?;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        // It gets its name only once it is complete. If there are several writers,
        // the last one wins.
        let partial = dir.join(format!("{}.{}.partial", entry.identity, std::process::id()));
        let args = ["exec", self.container, "sh", "-c", SAVE, "sh", self.lib];
        let saved = docker::capture_to_file(&args, &partial).and_then(|()| {
            std::fs::rename(&partial, &entry.path)
                .with_context(|| format!("writing {}", entry.path.display()))
        });
        if saved.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        saved?;
        self.announce(&format!("cached the modules in {}", entry.path.display()));
        self.remove_others(dir, &entry.path)
    }

    /// Remove what was saved for earlier configurations of this target.
    fn remove_others(&self, dir: &Path, keep: &Path) -> Result<()> {
        for file in std::fs::read_dir(dir)? {
            let path = file?.path();
            if path != keep && path.extension().is_some_and(|ext| ext == "gz") {
                self.announce(&format!("deleting the outdated {}", path.display()));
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
        identity(&target(body), "image", "base").unwrap()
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
        ] {
            assert_ne!(id(plain), id(other), "{other}");
        }
        assert_ne!(
            id("[profile.x]\nperl = '5.40'\nenv.ALIEN_INSTALL_TYPE = 'system'"),
            id("[profile.x]\nperl = '5.40'\nenv.ALIEN_INSTALL_TYPE = 'share'")
        );
        let target = target(plain);
        let of = |image, base| identity(&target, image, base).unwrap();
        assert_ne!(of("image", "base"), of("image", "newer base"));
        assert_ne!(of("image", "base"), of("other image", "base"));
    }

    /// The rest of the identity: these are in the image's name.
    #[test]
    fn perls_platforms_packages_and_mirrors_have_different_images() {
        let image = |body: &str| {
            let target = target(body);
            let arch = target.arch.unwrap_or(crate::config::Arch::X86_64);
            Recipe::new(&target, arch).unwrap().image()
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
            identity(&author, "image", "base").unwrap()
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
