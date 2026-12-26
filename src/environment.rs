//! Persistent local environments: one container per project and target.
//!
//! Docker holds all the state. Each container is labelled with the project and
//! target it belongs to and a digest of the configuration it was created from.

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::{Component, Path};

use anyhow::{Context, Result, bail};

use crate::cache::{self, Cache, Dependencies, Entry};
use crate::config::Arch;
use crate::docker::{self, Container};
use crate::image::{self, Recipe, UPT_VERSION};
use crate::lock::{Run, Session, Start};
use crate::target::Target;
use crate::toolchain::Tool;

const PROJECT: &str = "org.uperl.cip2.project";
const TARGET: &str = "org.uperl.cip2.target";
const CONFIG: &str = "org.uperl.cip2.config";
const PERL: &str = "org.uperl.cip2.perl";
/// The name of the image, which depends on the versions of its toolchains.
pub const IMAGE: &str = "org.uperl.cip2.image";
/// Those versions, as JSON.
const TOOLCHAINS: &str = "org.uperl.cip2.toolchains";
const UPT: &str = "org.uperl.cip2.upt";

/// Where the project is mounted.
const WORK: &str = "/work";

/// What a target's container should be, whether or not it exists.
struct Spec {
    recipe: Recipe,
    /// Arguments that configure the container, apart from its identity.
    options: Vec<String>,
}

impl Spec {
    fn new(root: &str, target: &Target) -> Result<Self> {
        let recipe = recipe(target)?;
        // Quoted as a CSV field, since a path may contain commas.
        let source = format!("source={root}").replace('"', "\"\"");
        let mut options = vec![
            "--init".to_string(),
            format!("--platform={}", recipe.platform),
            format!("--mount=type=bind,\"{source}\",target={WORK}"),
            format!("--workdir={WORK}"),
        ];
        if recipe.arch == Arch::I686 {
            // Docker's default seccomp profile blocks socketcall(2), which
            // 32-bit glibc uses for all networking.
            options.push("--security-opt=seccomp=unconfined".to_string());
        }
        for (name, value) in &target.env {
            options.push(format!("--env={name}={value}"));
        }
        Ok(Spec { recipe, options })
    }

    /// Changes with the configuration, but not if a selector for a toolchain means a
    /// newer version than it did.
    fn digest(&self) -> Result<String> {
        let recipe = self.recipe.configuration()?;
        let mut parts = vec![recipe.as_str()];
        parts.extend(self.options.iter().map(String::as_str));
        Ok(image::digest(&parts))
    }
}

fn recipe(target: &Target) -> Result<Recipe> {
    let arch = target.arch.map_or_else(docker::native_arch, Ok)?;
    Recipe::new(target, arch)
}

/// The project's identity, and its path on the host.
fn root_str(root: &Path) -> Result<&str> {
    root.to_str()
        .with_context(|| format!("{} is not valid UTF-8", root.display()))
}

fn find(root: &str, id: &str) -> Result<Option<Container>> {
    let found = docker::containers(&[(PROJECT, root), (TARGET, id)])?;
    Ok(found.into_iter().next())
}

/// The running container for a target, created or started as needed. The first time
/// it starts, it gets the modules in the cache. The caller has a lock, a [`Run`] or a
/// [`Session`], but others may share that, so only one at a time does this.
pub fn ensure(root: &Path, target: &Target, cache: &Cache) -> Result<String> {
    let root = root_str(root)?;
    let _start = Start::new(root, &target.id)?;
    let container = find_or_create(root, target)?;
    let id = container.id;
    let fresh = container.state == "created";
    if container.state != "running" && !fresh {
        docker::capture(&["start", &id])
            .with_context(|| format!("restarting the environment for '{}'", target.id))?;
    }
    // If a command was killed while it did this, then no other one has used the
    // container. Restarting it stops whatever is left of that command.
    if fresh || !cache::is_created(&id)? {
        let recipe = recipe(target)?;
        let started = docker::capture(&["restart", "-t", "0", &id])
            .and_then(|_| cache::create(cache, root, target, &recipe, &id));
        if let Err(err) = started {
            // It has nothing in it yet that anyone could miss.
            let _ = docker::capture(&["rm", "--force", &id]);
            return Err(err.context(format!("starting the environment for '{}'", target.id)));
        }
    }
    Ok(id)
}

/// The container for a target, which may not be running. From when it is created, its
/// image and with it the versions of its toolchains are settled. The caller has the
/// lock [`Start`].
fn find_or_create(root: &str, target: &Target) -> Result<Container> {
    let mut spec = Spec::new(root, target)?;
    let digest = spec.digest()?;

    if let Some(container) = find(root, &target.id)? {
        if docker::label(&container.id, CONFIG)? != digest {
            // Not replaced automatically: it may hold interactive changes.
            bail!(
                "the environment for '{}' was created from a different configuration; \
                 discard it with 'upt cip2 stop {}'",
                target.id,
                target.option()
            );
        }
        return Ok(container);
    }

    // Checked before the container exists, and created from the same image ID,
    // so that no environment is ever left behind unchecked.
    let toolchains: BTreeMap<_, _> = spec
        .recipe
        .resolve()?
        .iter()
        .map(|found| (found.tool, found.version.as_str()))
        .collect();
    let toolchains = serde_json::to_string(&toolchains)?;
    let image = spec
        .recipe
        .prepare()
        .and_then(|image| spec.recipe.check(&image, &spec.options).map(|()| image))
        .with_context(|| format!("preparing the environment for '{}'", target.id))?;
    let mut args = vec!["create".to_string()];
    // The name is unique to the project and target, so that two concurrent
    // commands cannot both create the environment.
    args.push(format!("--name={}", container_name(root, &target.id)));
    for (name, value) in [
        (PROJECT, root),
        (TARGET, &target.id),
        (CONFIG, &digest),
        (PERL, &target.perl.release.to_string()),
        (IMAGE, &spec.recipe.image()?),
        (TOOLCHAINS, &toolchains),
        (UPT, UPT_VERSION),
    ] {
        args.push(format!("--label={name}={value}"));
    }
    args.extend(spec.options);
    args.extend([image, "sleep".to_string(), "infinity".to_string()]);

    let id = docker::capture(&args)
        .with_context(|| format!("creating the environment for '{}'", target.id))?;
    Ok(Container {
        id,
        state: "created".to_string(),
    })
}

/// Wait until no other command builds, tests or removes this environment.
pub fn lock(root: &Path, target: &Target) -> Result<Run> {
    Run::new(root_str(root)?, &target.id)
}

/// The modules in a target's container, before CIP2 installs more. `pass_env` has
/// the variables that this will be done with.
pub fn dependencies<'a>(
    root: &Path,
    target: &'a Target,
    container: &'a str,
    cache: &Cache,
    run: &'a Run,
    pass_env: &[String],
) -> Result<Dependencies<'a>> {
    let recipe = recipe(target)?;
    let root = root_str(root)?;
    let toolchains = toolchains_in(container)?;
    if !toolchains.is_empty() {
        eprintln!("upt-cip2: {}: with {}", target.id, list(&toolchains));
    }
    Dependencies::open(cache, root, target, &recipe, container, run, pass_env)
}

/// The versions of the toolchains in a container.
fn toolchains_in(container: &str) -> Result<BTreeMap<Tool, String>> {
    let versions = docker::label(container, TOOLCHAINS)?;
    if versions.is_empty() {
        return Ok(BTreeMap::new());
    }
    serde_json::from_str(&versions).context("reading the versions of the toolchains")
}

/// The versions of the toolchains in a target's environment, if it has any and the
/// environment exists.
pub fn toolchains(root: &Path, target: &Target) -> Result<BTreeMap<Tool, String>> {
    if target.toolchains.is_empty() {
        return Ok(BTreeMap::new());
    }
    match find(root_str(root)?, &target.id)? {
        Some(container) => toolchains_in(&container.id),
        None => Ok(BTreeMap::new()),
    }
}

/// Such as `go 1.27.5, zig 0.17.1`.
pub fn list(toolchains: &BTreeMap<Tool, String>) -> String {
    let all: Vec<_> = toolchains.iter().map(|(t, v)| format!("{t} {v}")).collect();
    all.join(", ")
}

/// Where the modules in a target's environment are cached. This depends on its image,
/// so the environment is created if necessary, but not started: until then, a cache
/// that is put there will be used.
pub fn cache_entry(root: &Path, target: &Target, cache: &Cache) -> Result<Option<Entry>> {
    let root = root_str(root)?;
    let (_session, container) = Session::new(root, &target.id, || {
        let _start = Start::new(root, &target.id)?;
        find_or_create(root, target)
    })?;
    let image = docker::label(&container.id, IMAGE)?;
    cache.entry(root, target, &image, &docker::image_of(&container.id)?)
}

fn container_name(root: &str, id: &str) -> String {
    let base = root.rsplit(['/', '\\']).next().unwrap_or_default();
    let base: String = base
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("cip2-{base}-{id}-{}", &image::digest(&[root])[..8])
}

/// Run a command in the target's environment, in the directory matching the
/// current one, and return its exit status.
pub fn exec(root: &Path, target: &Target, cache: &Cache, command: &[String]) -> Result<u8> {
    let (session, container) = open(root, target, cache)?;
    attach(root, &session, &container, command)
}

fn open(root: &Path, target: &Target, cache: &Cache) -> Result<(Session, String)> {
    Session::new(root_str(root)?, &target.id, || ensure(root, target, cache))
}

/// Run an interactive shell in the target's environment.
pub fn shell(root: &Path, target: &Target, cache: &Cache, shell: &str) -> Result<u8> {
    let (session, container) = open(root, target, cache)?;
    let probe = r#"command -v -- "$1""#;
    if !docker::succeeds(&["exec", &container, "sh", "-c", probe, "sh", shell])? {
        bail!(
            "'{shell}' is not available in the environment for '{}'",
            target.id
        );
    }
    attach(root, &session, &container, &[shell.to_string()])
}

fn attach(root: &Path, session: &Session, container: &str, command: &[String]) -> Result<u8> {
    let cwd = std::env::current_dir().context("reading the current directory")?;
    let mut args = vec!["exec".to_string(), "--interactive".to_string()];
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        args.push("--tty".to_string());
        args.push("--env=TERM".to_string());
    }
    args.push(format!("--workdir={}", workdir(root, &cwd)?));
    args.push(container.to_string());
    args.extend_from_slice(command);
    session.hand_over()?;
    docker::attach(&args)
}

/// The container's view of `cwd`, or the project root when `cwd` is outside
/// the project.
fn workdir(root: &Path, cwd: &Path) -> Result<String> {
    let mut dir = WORK.to_string();
    if let Ok(relative) = cwd.strip_prefix(root) {
        for part in relative.components() {
            if let Component::Normal(part) = part {
                let part = part
                    .to_str()
                    .with_context(|| format!("{} is not valid UTF-8", cwd.display()))?;
                dir.push('/');
                dir.push_str(part);
            }
        }
    }
    Ok(dir)
}

/// One line of `status`.
pub struct Status {
    pub target: String,
    pub perl: String,
    pub upt: String,
    pub toolchains: String,
    pub state: String,
}

/// The project's environments. `resolve` gives the current configuration of a
/// target by its identity, or `None` if it is no longer configured.
pub fn status(root: &Path, resolve: impl Fn(&str) -> Option<Target>) -> Result<Vec<Status>> {
    let root = root_str(root)?;
    let mut all = Vec::new();
    for container in docker::containers(&[(PROJECT, root)])? {
        let target = docker::label(&container.id, TARGET)?;
        let current = match resolve(&target).map(|target| Spec::new(root, &target)) {
            Some(Ok(spec)) => spec.digest()? == docker::label(&container.id, CONFIG)?,
            Some(Err(_)) | None => false,
        };
        all.push(Status {
            perl: docker::label(&container.id, PERL)?,
            upt: docker::label(&container.id, UPT)?,
            toolchains: list(&toolchains_in(&container.id)?),
            state: container.state + if current { "" } else { " (stale)" },
            target,
        });
    }
    all.sort_by(|a, b| a.target.cmp(&b.target));
    Ok(all)
}

/// Remove one environment. With no `id`, the project's only one.
pub fn stop(root: &Path, id: Option<&str>) -> Result<()> {
    let root = root_str(root)?;
    let id = match id {
        Some(id) => id.to_string(),
        None => only(root, "stop-all")?,
    };
    if !remove(root, &id, None)? {
        bail!("there is no environment for '{id}'");
    }
    Ok(())
}

/// Remove one environment, if there is one, and its cache. With no `id`, the
/// project's only one.
pub fn clean(root: &Path, id: Option<&str>, cache: &Cache) -> Result<()> {
    let root = root_str(root)?;
    let id = match id {
        Some(id) => id.to_string(),
        None => only(root, "clean-all")?,
    };
    remove(root, &id, Some(cache)).map(drop)
}

/// The target of the project's only environment.
fn only(root: &str, all: &str) -> Result<String> {
    match &docker::containers(&[(PROJECT, root)])?[..] {
        [] => bail!("this project has no environments"),
        [container] => docker::label(&container.id, TARGET),
        many => bail!(
            "this project has {} environments; select one, or use {all}",
            many.len()
        ),
    }
}

/// Remove every environment of this project, and its caches.
pub fn clean_all(root: &Path, cache: &Cache) -> Result<()> {
    stop_all(root)?;
    cache.clean(root_str(root)?, None)
}

/// Remove every environment of this project.
pub fn stop_all(root: &Path) -> Result<()> {
    let root = root_str(root)?;
    for container in docker::containers(&[(PROJECT, root)])? {
        remove(root, &docker::label(&container.id, TARGET)?, None)?;
    }
    Ok(())
}

/// Remove a target's environment, and its cache if that is given. Returns whether
/// there was an environment.
fn remove(root: &str, id: &str, cache: Option<&Cache>) -> Result<bool> {
    let _run = Run::new(root, id)?;
    let _start = Start::new(root, id)?;
    if let Some(cache) = cache {
        cache.clean(root, Some(id))?;
    }
    let Some(container) = find(root, id)? else {
        return Ok(false);
    };
    docker::capture(&["rm", "--force", &container.id]).context("removing the environment")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_names_are_valid_and_distinguish_projects() {
        let a = container_name("/a/My Dist", "perl-5.40");
        let b = container_name("/b/My Dist", "perl-5.40");
        assert!(a.starts_with("cip2-My-Dist-perl-5.40-"), "{a}");
        assert_ne!(a, b);
    }

    #[test]
    fn a_new_release_makes_an_environment_stale() {
        let text = "schema = 1\n[profile.x]\nperl = '5.44'\narch = 'x86_64'";
        let config = crate::config::Config::parse(text).unwrap();
        let old = crate::target::expand(&config).unwrap().remove(0);
        let mut new = old.clone();
        new.perl.release.patch += 1;
        let digest = |target| Spec::new("/p", target).unwrap().digest();
        assert_ne!(digest(&old).unwrap(), digest(&new).unwrap());
    }

    #[test]
    fn working_directories_map_into_the_container() {
        let map = |cwd| workdir(Path::new("/p"), Path::new(cwd)).unwrap();
        assert_eq!(map("/p"), "/work");
        assert_eq!(map("/p/lib/Foo"), "/work/lib/Foo");
        assert_eq!(map("/elsewhere"), "/work");
        // On Unix, a backslash is an ordinary character in a name.
        #[cfg(unix)]
        assert_eq!(map(r"/p/a\b/c"), r"/work/a\b/c");
    }
}
