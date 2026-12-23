//! Persistent local environments: one container per project and target.
//!
//! Docker holds all the state. Each container is labelled with the project and
//! target it belongs to and a digest of the configuration it was created from.

use std::io::IsTerminal;
use std::path::{Component, Path};

use anyhow::{Context, Result, bail};

use crate::config::Arch;
use crate::docker::{self, Container};
use crate::image::{self, Recipe, UPT_VERSION};
use crate::target::Target;

const PROJECT: &str = "org.uperl.cip2.project";
const TARGET: &str = "org.uperl.cip2.target";
const CONFIG: &str = "org.uperl.cip2.config";
const PERL: &str = "org.uperl.cip2.perl";
const IMAGE: &str = "org.uperl.cip2.image";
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
        let arch = target.arch.map_or_else(docker::native_arch, Ok)?;
        let recipe = Recipe::new(target, arch)?;
        // Quoted as a CSV field, since a path may contain commas.
        let source = format!("source={root}").replace('"', "\"\"");
        let mut options = vec![
            "--init".to_string(),
            format!("--platform={}", recipe.platform),
            format!("--mount=type=bind,\"{source}\",target={WORK}"),
            format!("--workdir={WORK}"),
        ];
        if arch == Arch::I686 {
            // Docker's default seccomp profile blocks socketcall(2), which
            // 32-bit glibc uses for all networking.
            options.push("--security-opt=seccomp=unconfined".to_string());
        }
        for (name, value) in &target.env {
            options.push(format!("--env={name}={value}"));
        }
        Ok(Spec { recipe, options })
    }

    fn digest(&self) -> String {
        let image = self.recipe.image();
        let mut parts = vec![image.as_str()];
        parts.extend(self.options.iter().map(String::as_str));
        image::digest(&parts)
    }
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

/// The running container for a target, created or restarted as needed.
pub fn ensure(root: &Path, target: &Target) -> Result<String> {
    let root = root_str(root)?;
    let spec = Spec::new(root, target)?;
    let digest = spec.digest();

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
        if container.state != "running" {
            docker::capture(&["start", &container.id])
                .with_context(|| format!("restarting the environment for '{}'", target.id))?;
        }
        return Ok(container.id);
    }

    // Checked before the container exists, and created from the same image ID,
    // so that no environment is ever left behind unchecked.
    let image = spec
        .recipe
        .prepare()
        .and_then(|image| spec.recipe.check(&image, &spec.options).map(|()| image))
        .with_context(|| format!("preparing the environment for '{}'", target.id))?;
    if !target.cpan.is_empty() {
        eprintln!(
            "upt-cip2: note: `cpan` modules are not installed automatically yet: {}",
            target.cpan.join(" ")
        );
    }
    let mut args = vec!["create".to_string()];
    // The name is unique to the project and target, so that two concurrent
    // commands cannot both create the environment.
    args.push(format!("--name={}", container_name(root, &target.id)));
    for (name, value) in [
        (PROJECT, root),
        (TARGET, &target.id),
        (CONFIG, &digest),
        (PERL, &target.perl.release.to_string()),
        (IMAGE, &spec.recipe.image()),
        (UPT, UPT_VERSION),
    ] {
        args.push(format!("--label={name}={value}"));
    }
    args.extend(spec.options);
    args.extend([image, "sleep".to_string(), "infinity".to_string()]);

    let id = docker::capture(&args)
        .with_context(|| format!("creating the environment for '{}'", target.id))?;
    if let Err(err) = docker::capture(&["start", &id]) {
        // By id, so this can only be the container just created.
        let _ = docker::capture(&["rm", "--force", &id]);
        return Err(err.context(format!("starting the environment for '{}'", target.id)));
    }
    Ok(id)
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
pub fn exec(root: &Path, target: &Target, command: &[String]) -> Result<u8> {
    let container = ensure(root, target)?;
    attach(root, &container, command)
}

/// Run an interactive shell in the target's environment.
pub fn shell(root: &Path, target: &Target, shell: &str) -> Result<u8> {
    let container = ensure(root, target)?;
    let probe = r#"command -v -- "$1""#;
    if !docker::succeeds(&["exec", &container, "sh", "-c", probe, "sh", shell])? {
        bail!(
            "'{shell}' is not available in the environment for '{}'",
            target.id
        );
    }
    attach(root, &container, &[shell.to_string()])
}

fn attach(root: &Path, container: &str, command: &[String]) -> Result<u8> {
    let cwd = std::env::current_dir().context("reading the current directory")?;
    let mut args = vec!["exec".to_string(), "--interactive".to_string()];
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        args.push("--tty".to_string());
        args.push("--env=TERM".to_string());
    }
    args.push(format!("--workdir={}", workdir(root, &cwd)?));
    args.push(container.to_string());
    args.extend_from_slice(command);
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
            Some(Ok(spec)) => spec.digest() == docker::label(&container.id, CONFIG)?,
            Some(Err(_)) | None => false,
        };
        all.push(Status {
            perl: docker::label(&container.id, PERL)?,
            upt: docker::label(&container.id, UPT)?,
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
    let container = match id {
        Some(id) => {
            find(root, id)?.with_context(|| format!("there is no environment for '{id}'"))?
        }
        None => {
            let mut all = docker::containers(&[(PROJECT, root)])?;
            match all.len() {
                0 => bail!("this project has no environments"),
                1 => all.remove(0),
                n => bail!("this project has {n} environments; select one, or use stop-all"),
            }
        }
    };
    remove(&container)
}

/// Remove every environment of this project.
pub fn stop_all(root: &Path) -> Result<()> {
    for container in docker::containers(&[(PROJECT, root_str(root)?)])? {
        remove(&container)?;
    }
    Ok(())
}

fn remove(container: &Container) -> Result<()> {
    docker::capture(&["rm", "--force", &container.id])
        .map(drop)
        .context("removing the environment")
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
        assert_ne!(digest(&old), digest(&new));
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
