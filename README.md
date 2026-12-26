# upt-cip2

**CI Perl Mark II** — develop and test Perl distributions across Perl versions
and build configurations, with the same configuration locally and in CI. It is
the successor to [CIP](https://github.com/uperl/cip). See
[docs/DESIGN.md](docs/DESIGN.md) for the full design.

> **Status:** early development. CIP2 can build a distribution and test it in
> containers, locally and in GitHub Actions. Native targets are still to come.

The executable is `upt-cip2`; with [UPT](https://github.com/uperl/upt) installed
it is also available as `upt cip2`.

## Commands

| Command | Description |
|---------|-------------|
| `upt cip2 check` | Validate the project configuration |
| `upt cip2 matrix [--json]` | List every configured test target |
| `upt cip2 show [TARGET] [--json]` | Show one test target, fully resolved |
| `upt cip2 build [--output DIR] [--json]` | Build the distribution archive |
| `upt cip2 test [TARGET \| --all] [--archive FILE]` | Test the distribution |
| `upt cip2 exec [TARGET] -- COMMAND...` | Run a command in a target's environment |
| `upt cip2 shell [TARGET] [--shell NAME]` | Open an interactive shell, `bash` by default |
| `upt cip2 bash [TARGET]`, `zsh [TARGET]` | Open that shell |
| `upt cip2 status` | List this project's environments |
| `upt cip2 stop [TARGET]` | Discard one environment, but not its cached modules |
| `upt cip2 stop-all` | Discard all of this project's environments, in the same way |
| `upt cip2 cache [TARGET] [--json]` | Show where a target's modules are cached, creating its environment if there is none |
| `upt cip2 clean [TARGET]` | Discard one environment and its cached modules |
| `upt cip2 clean-all` | Discard all of this project's environments and cached modules |

`TARGET` is `--profile NAME`, `--perl VERSION`, or `--author` for the environment
that `build` uses.

`--config FILE` names a configuration file. Without it, CIP2 uses the nearest
`cip2.toml` at or above the current directory, looking no higher than the root of
the repository.

`--perl` accepts any Perl, whether or not it is in the matrix. With neither
`--profile` nor `--perl`, a project's only target is selected (for `stop` and
`clean`, its only environment); if there are several, that is an error.

Exit status is 0 on success, 1 on failure and 2 for a command line error. `exec`
and the shells exit with the status of what they ran.
`test` fails if any target does. `matrix` and `test --all` fail if no targets are
configured, so that CI cannot pass by testing nothing.

## Environments

Each target of each project has its own Docker container, created on first use.
It persists, with anything installed in it, until `stop` or `stop-all`. The
project is mounted at `/work`, and commands run in the directory matching the
current one. If the configuration changes, CIP2 refuses to use the old
container until it is discarded with `stop`.

Perls come from the [`plicease/ciperl`](https://hub.docker.com/r/plicease/ciperl)
images, on `x86_64` and `i686`, with at most one of the special build options (on
`i686`, only `debug`). Before creating a container, CIP2 checks that Perl and UPT
work in it, with the target's `env`, and that the Perl is exactly what the target
asks for.

[UPT](https://github.com/uperl/rust-upt) is installed in every container, set up
to install modules for the target's Perl or, in the authoring environment of a
Dist::Zilla project, for Dist::Zilla. CIP2 downloads a fixed release of it and
verifies the checksum. Images are built with BuildKit if Docker has it; set
`DOCKER_BUILDKIT` to `0` or `1` to choose.

Commands run as the container's `cip` user, whose user ID is 1000. If yours
differs, they may not be able to write to the project. `i686` containers run
without Docker's seccomp filter, which would block their networking.

## Toolchains

A distribution that needs a compiler newer than the one in Debian, or one that Debian
does not have, can use Rust, Go and Zig from upstream:

```toml
[test.toolchains]               # for every target
rust = "stable"
go = "1.26"

[build.toolchains]              # for the authoring environment
zig = "0.14.1"

[profile.rust-nightly]
perl = "5.44"
toolchains.rust = "nightly"     # and Go 1.26, as for every target
```

| | Newest | Series | Exact |
|---|---|---|---|
| `rust` | `stable`, `beta`, `nightly` | `1.85` | `1.85.1`, `nightly-2026-12-01` |
| `go` | `stable` | `1.26` | `1.26.3`, `1.28rc1` |
| `zig` | `stable`, `master` | | `0.14.1` |

They work on `x86_64` and `i686`, if upstream has that version for it. A toolchain
that is not available is an error; nothing else is used instead. They come before
system packages in `PATH`, and are there for prerequisites, hooks, tests and shells.
Rust has `rustc`, `cargo`, `rustfmt` and `rustup`. That can add more, but then CIP2
does not cache the modules in that environment.

CIP2 finds out what `stable`, or any selector that is not exact, means when it creates
an environment, which needs the network. The environment keeps that version until
`stop`; the next one gets the newest again. `upt cip2 status` and `show` have the
versions that are installed. A new version also means other
[cached modules](#cached-modules), so with `nightly` or `master` expect to start
without any often. An exact release stays the same, except that Zig does not keep
builds of `master`.

Go and Zig are verified with the checksums in their release indexes, and Rust by
`rustup`, a fixed release of which CIP2 verifies. `GOTOOLCHAIN` and `RUSTUP_TOOLCHAIN`
are set, so that a `go.mod` or `rust-toolchain.toml` cannot replace the version being
tested. A target's `env` and `--pass-env` cannot set those, nor `GOROOT`,
`RUSTUP_HOME` and `CARGO_HOME`, if it has that toolchain.

Toolchains are part of the image for each Perl, and need several hundred megabytes in
each. `docker image prune` does not remove these images, as they have names.

## Cached modules

`build` and `test` save the CPAN modules that they install, with everything that
belongs to them, such as the libraries of an Alien. A new container for the same
target starts with those, so after `stop` nothing has to be compiled again. They
are only a starting point: what is missing or too old is installed as usual, and a
run without a cache works the same way.

Each target of each project has its own cache, and so does the authoring
environment. It is used only if all of these are the same:

* the target's name
* the exact Perl, its build options and its architecture
* the exact image that the container is made from, the version of every system
  package in it, and the version of UPT
* `packages`, `cpan`, `cpan.mirror`, `env` and `install_dependencies`, and for the
  authoring environment, `hooks.pre_build`
* the toolchains, both as configured and their exact versions

So give a profile that tests an Alien with the system's library, using
`env.ALIEN_INSTALL_TYPE = "system"`, a name of its own, and it never sees a library
that was built for another one.

Modules are saved after all of them were installed, and before any test runs. They
are not saved if anything else changed them, such as a command in `upt cip2 shell`
or a hook or test, or if such a command is still running. Nor are they if system
packages changed while they were installed, for example because of a hook, or if
anything changed the [toolchains](#toolchains) or the configuration of Cargo or Go
in the container. CIP2 says so, and `stop` starts over.

All of them are removed and installed again, even in a container that you kept:

* if the distribution no longer requires one of them. Otherwise the tests would not
  notice that it still uses that module.
* if they were installed for another configuration.
* if the [toolchains](#toolchains) in the container, or the configuration of Cargo or
  Go, changed since they were installed.
* for `test --pass-env`, and in the next run without it, as a variable such as `CC`
  or `ALIEN_INSTALL_TYPE` can change what gets installed. These runs do not use the
  cache. `ALIEN_BUILD_GITHUB_TOKEN`, `GH_TOKEN` and `GITHUB_TOKEN` have no such
  effect. For any variable that is not secret, use `env` in a profile instead.

`build`, `test`, `stop` and `clean` wait for each other if they are for the same
environment, and `exec` and `shell` wait until modules are installed.

Modules stay as they are while they meet the requirements. To get newer releases,
use `clean`. `--no-cache` makes `build` and `test` neither use nor save a cache; it
has no effect on modules that a container has already.

Caches are in `upt-cip2/dependencies` in the user's cache directory (on Linux,
`~/.cache`), or in `dependencies` in the directory that `UPT_CIP2_CACHE_DIR` names.
Only the newest one of each target is kept. The locks that commands wait for are
always in `upt-cip2/locks` in the user's state directory (on Linux,
`~/.local/state`).

## Building

`upt cip2 build` builds the distribution's `.tar.gz` archive in the authoring
environment, a container with the Perl set by `build.perl`. It puts the archive in
the current directory, or in `DIR`, replacing any archive of the same name, and
prints its path; `--json` prints the path and SHA-256 checksum.

The build runs in a fresh copy of the project, so it always reflects the current
files and never changes them. That includes files that Dist::Zilla plugins copy
back to the project, such as `README.md`: use `dzil build` to update those.

Earlier builds of the same distribution, such as `Foo-1.00.tar.gz` or a
`Foo-1.00` directory, are left out of the copy and reported, unless Git tracks
them or `MANIFEST` lists them. Git works in the copy, including for a linked
worktree or a submodule.

* `dist-zilla` installs missing author dependencies, and those of an `alienfile`,
  including the plugins it uses, then runs `dzil build`.
* `module-build` and `makemaker` build the `dist` target, first creating a
  `MANIFEST` if there is none.

`hooks.pre_build` commands run in the copy, after author dependencies are
installed, with the same modules available as the build. They are also the place to install anything else the build needs:

```toml
[hooks]
pre_build = [["upt", "cpan", "install", "File::ShareDir::Install"]]
```

If a build fails, its directory is kept, and the error says where to find it with
`upt cip2 shell --author`.

## Testing

`upt cip2 test` builds the archive once, then tests that same archive in the
environment of each selected target, one after another. `--archive FILE` tests an
existing archive instead, and needs no authoring environment. For each target:

1. The archive is unpacked in a new directory in the container.
2. The target's `cpan` modules and, unless `test.install_dependencies` is false,
   the distribution's required modules are installed with UPT, without running
   their own tests. Modules that are already good enough are left as they are.
3. The distribution is configured, built and tested. If it requires another version
   of Perl, the target fails, whether or not dependencies are installed.
4. The `post_test` hooks run in the unpacked distribution. It is built there but
   not installed, so use `prove -b` to test it.

`--pass-env NAME` passes a variable from your environment to steps 2 to 4, for
example a token that the tests need. It is not saved in the container or in the
configuration, but anything that is installed or tested can read it.

A target that fails does not stop the others. A line for each goes to standard
output, and everything else to standard error:

```
PASS  perl-5.8.4  5.8.4
FAIL  threads     5.40.5
```

The directory of a failed test is kept, and the error says where to find it.

The distribution's tests and hooks run with `PERL_USE_UNSAFE_INC=0`, so that tests
relying on `.` in `@INC` fail, unless the target's `env` sets it.

## Continuous integration

This repository has a reusable GitHub Actions workflow. A project with a
`cip2.toml` needs only this, in a file such as `.github/workflows/cip2.yml`:

```yaml
name: CIP2

on:
  push:
    branches: [main]
  pull_request:

permissions:
  contents: read

jobs:
  cip2:
    uses: uperl/rust-upt-cip2/.github/workflows/distribution.yml@v0
```

One job builds the archive. Then each target has its own job, which checks that it
has that same archive, by its checksum, and tests it. A target that fails does not
stop the others. The archive is kept as an artifact of the run.

For branch protection, require only the check `cip2 / result`. It fails unless
every other job succeeded, and its name stays the same when the targets change.
(`cip2` is the name of the job above.)

`directory` and `artifact` can be set using `with`: the directory of the
distribution, if it is not the root of the repository, and the name of the
artifact, which must differ if one workflow uses this more than once.

GitHub's API allows few requests without a token, which can make tests fail at
random if they, or an `alienfile` using `Download::GitHub`, need it. To pass them
the token of the workflow run as `ALIEN_BUILD_GITHUB_TOKEN`, add this to the job:

```yaml
    with:
      github-token: true
```

The token can only read, and expires when the job ends, but every module that is
installed could use it until then. If the repository is private, that includes
reading its contents.

The modules that a run installs are [kept](#cached-modules) in the repository's
GitHub Actions cache for later runs. Each month (in UTC) starts without any, so that
newer releases get tested. GitHub does not let other branches use what a
pull request saves, and the workflow does not use the cache at all for the events
`pull_request_target` and `workflow_run`. A job that publishes something should not
use this cache. To install everything in every run, use `cache: false` in the same
way as `github-token` above. To start over once, delete the caches, for example
with `gh cache delete --all`.

`v0` is the newest release 0.x of CIP2. To keep the version from changing, use the
tag of one release, such as `v0.2.0`, or a commit. The workflow downloads CIP2 if
its own revision is a release, and otherwise, as with `main`, compiles it.

## Configuration

```toml
schema = 1                      # required

[build]
type = "dist-zilla"             # or "module-build", "makemaker"
perl = "5.44"                   # the Perl used for authoring

[cpan]
mirror = "https://www.cpan.org/"  # where to get modules, instead of MetaCPAN

[test]
install_dependencies = true     # the default
packages = ["libffi-dev"]       # system packages for every target
cpan = ["version"]              # extra CPAN modules for every target

[test.toolchains]               # also: [build.toolchains]
rust = "stable"                 # also: go, zig

[matrix]
perl = ["5.8.4", "5.38", "5.40"]

[profile.threads]
perl = "5.40"                   # required
threads = true                  # also: debug, longdouble, quadmath
arch = "i686"
env.MY_VARIABLE = "1"
packages = ["libzmq5"]          # added to those in [test]
cpan = ["Capture::Tiny"]        # added to those in [test]
toolchains.rust = "nightly"     # instead of the one in [test.toolchains]
post_test = [["prove", "-v", "xt/example.t"]]

[hooks]
pre_build = [["perl", "tools/generate.pl"]]
post_test = [{ shell = "bash", script = "ls blib | wc -l" }]
```

* Each `matrix.perl` entry is a target named `perl-VERSION`; each profile is a
  target with the profile's name, which cannot be `author` or start
  with `perl-`. Profiles do not multiply the matrix.
* `build.type` is detected from `dist.ini`, `Build.PL` or `Makefile.PL`, in that
  order, when omitted. `build.perl` defaults to the latest stable series.
* `test.packages`, `test.cpan` and `test.toolchains` apply to every target, including any Perl given
  with `--perl`, but not to the authoring environment. A profile's own come after
  them.
* `cpan.mirror` is where every environment, including the authoring one, gets
  modules. It can be an overlay, which has distributions that are not on CPAN as
  well. By default UPT finds modules with MetaCPAN, and verifies their checksums. It
  cannot verify those from a mirror, so the URL must be an `https://` one. It is
  kept in images and shown in logs, so it cannot have a user name or password.
* `arch` is one of `x86_64`, `i686`, `aarch64`, `armv7`, `ppc64le`, `riscv64` or
  `s390x`. When omitted, it is the native architecture of wherever the target
  runs.
* `env` cannot set `HOME`, `PATH`, `PERL5LIB`, `PERL_MB_OPT`, `PERL_MM_OPT` or
  `XDG_CONFIG_HOME`, which CIP2 uses to provide Perl, its modules and UPT.
* A hook is an array of arguments, run without a shell, or a table naming the
  shell to use, which must accept a script with `-c`. `hooks.post_test` applies
  to every target and comes before the profile's own `post_test`.
* Unknown settings are errors, except under `[author]`, which belongs to the
  author tooling.

### Perl versions

A version is a quoted string: either an exact release (`"5.40.2"`), used as
given, or a series (`"5.40"`), which means the newest release of that series known
to the installed version of CIP2. The list is compiled in, so resolving a version
needs no network. For a series CIP2 does not know, give an exact release.

## Development

`cargo test` runs the tests that need nothing but Rust. The tests that create
containers need Docker and network access:

```sh
cargo test -- --ignored
```

CI does not run those. It does test the distribution in `examples/sample` in real
containers, using the same workflow as other projects.
