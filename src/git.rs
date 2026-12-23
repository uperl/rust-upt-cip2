//! Making a copy of the project a Git repository in its own right.
//!
//! In a linked worktree or a submodule, `.git` is a file naming a directory
//! elsewhere on the host, which a copy in a container cannot reach.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::docker;

/// Repository metadata outside the checkout.
#[derive(Debug, PartialEq, Eq)]
struct External {
    /// The repository itself.
    repository: PathBuf,
    /// What is specific to a linked worktree, such as its `HEAD` and index.
    worktree: Option<PathBuf>,
}

/// Turns the metadata in `git` and `git-worktree` into the copy's own `.git`.
const ASSEMBLE: &str = r#"
set -e
rm -rf git/worktrees
if [ -d git-worktree ]; then
    rm -f git-worktree/commondir git-worktree/gitdir git-worktree/locked
    cp -a git-worktree/. git
fi
rm -rf git-worktree src/.git
mv git src/.git
# The settings of a submodule and of a bare repository with worktrees.
git config --file src/.git/config --unset-all core.worktree || true
git config --file src/.git/config core.bare false
"#;

/// Not every build needs Git, so a repository that does not work is reported
/// without failing.
const CHECK: &str = r#"
if [ -e .git ] && ! error=$(git status --porcelain 2>&1 > /dev/null); then
    echo "upt-cip2: warning: Git does not work in the copy of the project: $error" >&2
fi
"#;

/// Complete the Git metadata of the copy of `root` at `dir`/src.
pub fn stage(root: &Path, container: &str, dir: &str) -> Result<()> {
    if let Some(external) = External::find(root)? {
        let copy = |from: &Path, to: &str| -> Result<()> {
            let to = format!("{dir}/{to}");
            docker::capture(&["exec", container, "mkdir", &to])?;
            docker::copy_in(container, from, &to)
                .with_context(|| format!("copying Git metadata from {}", from.display()))
        };
        copy(&external.repository, "git")?;
        if let Some(worktree) = &external.worktree {
            copy(worktree, "git-worktree")?;
        }
        // docker cp does not give the files to the container's user.
        docker::capture(&[
            "exec",
            "--user=root",
            container,
            "chown",
            "-R",
            "cip:cip",
            dir,
        ])?;
        docker::capture(&["exec", "--workdir", dir, container, "sh", "-c", ASSEMBLE])
            .context("preparing Git metadata")?;
    }
    let src = format!("{dir}/src");
    docker::run(&["exec", "--workdir", &src, container, "sh", "-c", CHECK])
}

impl External {
    /// `None` if the checkout has its own metadata, has none, or names a
    /// directory that is missing (so that Git does not work on the host either).
    fn find(root: &Path) -> Result<Option<Self>> {
        let file = root.join(".git");
        if !file.is_file() {
            return Ok(None);
        }
        let Some(dir) = read_path(&file, "gitdir:")?.map(|dir| root.join(dir)) else {
            return Ok(None);
        };
        if !dir.is_dir() {
            return Ok(None);
        }
        let common = dir.join("commondir");
        if !common.exists() {
            return Ok(Some(External {
                repository: dir,
                worktree: None,
            }));
        }
        Ok(read_path(&common, "")?.map(|common| External {
            repository: dir.join(common),
            worktree: Some(dir),
        }))
    }
}

/// The path in a one-line file, after `prefix`.
fn read_path(file: &Path, prefix: &str) -> Result<Option<PathBuf>> {
    let text =
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    Ok(text
        .strip_prefix(prefix)
        .map(|path| PathBuf::from(path.trim())))
}
