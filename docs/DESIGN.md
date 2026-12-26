# CIP2 design

## Purpose

CIP2 (CI Perl Mark II) is the spiritual successor to [CIP](https://github.com/uperl/cip).
It is a tool for developing and testing Perl distributions across Perl versions,
build configurations, operating systems and architectures, with the same
configuration and execution model for local development and CI.

The project lives in `uperl/rust-upt-cip2` and is implemented in Rust.
The standalone executable is `upt-cip2`; UPT's external command dispatch
also makes it available as `upt cip2`. It is not compiled into UPT itself.

This document describes the initial design. Command names and TOML examples
are proposed interfaces, not a claim that these interfaces are implemented.
Requirements expressed here are intended to guide implementation and subsequent
changes to the design.

## Goals

- Preserve CIP's convenient local reproduction of CI failures, including
  interactive access to a matching test environment.
- Reuse persistent local containers; use ephemeral environments by default
  in CI.
- Support historical Perl releases and non-default Perl configurations,
  including debugging, threads, 32-bit builds, long double and quadmath.
- Support multiple Linux distributions, architectures and native hosts.
  XS and FFI distributions are particularly important use cases.
- Build a distribution once and test the same distribution artifact on
  multiple targets, including hosts that cannot use Docker.
- Use a single declarative project configuration, `cip2.toml`, in place of
  image-tag conventions, environment-variable-driven job definitions,
  project-specific CIP maintenance scripts and duplicated CI matrices.
- Integrate with UPT for Perl provisioning and CPAN dependency management
  rather than implement a competing Perl toolchain.
- Provide useful diagnostics, reproducible target selection and safe caching.

### Non-goals

- Reimplement UPT, a CPAN client, Perl's build system or Dist::Zilla.
- Provide a general-purpose container orchestrator, Compose replacement,
  Nix-like package/environment manager or general CI runner.
- Require a preinstalled Perl merely to invoke CIP2.
- Reproduce obsolete CI-provider integrations (such as Travis), CIP's
  package-building command, or registry login as a CIP2 feature.
- Require Docker for all platforms, or introduce CIP2 into the installation
  requirements of a published Perl distribution.
- Preserve exact compatibility with every CIP command, image tag or hook.

## Division of responsibilities

CIP2 owns project configuration, target resolution, environment lifecycle,
orchestration of builds and tests, artifacts and reporting. UPT owns
provisioning a Perl executable and its associated toolchain, installing CPAN
distributions and their dependencies, and related package handling.

CIP2 should reuse UPT facilities for tasks such as Perl source builds and
patching older Perls, installing CPAN prerequisites and operating on
distribution artifacts where those facilities exist. The exact UPT
command/library integration is an implementation decision; missing UPT
capabilities should be identified rather than silently recreated as a second
package manager.

The distribution's normal build system remains responsible for building and
testing it. Dist::Zilla remains responsible for authoring Dist::Zilla
distributions. Other project types, such as a normal ExtUtils::MakeMaker or
Module::Build distribution, should not be forced to adopt Dist::Zilla.

Neither CIP2 nor invoking initial UPT provisioning should require Perl to
already be installed on the host. An authoring environment may of course
require a recent Perl and author-only modules.

## Project configuration

A root-level `cip2.toml` is the authoritative project configuration for CIP2.
Ordinary projects should need little configuration; absence of the file should
permit sensible defaults where a project can be detected. No implicit matrix
of expensive historical builds should be run without a configured or
explicitly requested target.

The configuration describes:

- Distribution authoring and build strategy, including the authoring Perl.
- Target environment: backend, operating system/distribution, architecture,
  Perl version and Perl build options.
- A base Perl version matrix and named profiles for special configurations.
- System package and CPAN dependencies in addition to normal distribution
  prerequisites, where required.
- Project-specific environment variables and optional command hooks.
- Author-test settings consumed by the relevant Dist::Zilla plugins.

Prefer orthogonal options over image tag naming conventions. A named profile
can express a combination that is not part of a Cartesian product. The
expanded job matrix must be deterministic and use stable, distinguishable job
identities, including when several jobs use the same Perl version.

Use typed TOML values, validation with useful diagnostics and a schema
version. Unknown CIP2 settings should be reported rather than silently
accepted; independently owned author configuration must remain extensible.
Do not put credentials in checked-in configuration.

### Illustrative configuration

This abridged example is based on FFI::Platypus. It is not a complete
conversion of that project's CI and is illustrative of the intended
semantics; the precise schema will be finalized before implementation.

```toml
schema = 1

[build]
type = "dist-zilla"
perl = "5.44"

[test]
install_dependencies = true
packages = ["libffi-dev"]
cpan = ["version"]

[matrix]
perl = [
    "5.8.4", "5.8.8", "5.8.9",
    "5.10", "5.12", "5.14", "5.16", "5.18",
    "5.20", "5.22", "5.24", "5.26", "5.28",
    "5.30", "5.32", "5.34", "5.36", "5.38",
    "5.40", "5.42", "5.44", "5.45",
]

[profile.threads]
perl = "5.40"
threads = true

[profile.debug32]
perl = "5.44"
debug = true
arch = "i686"

[profile.longdouble]
perl = "5.40"
longdouble = true

[profile.quadmath]
perl = "5.40"
quadmath = true

[profile.no-alloca]
perl = "5.40"
env.FFI_PLATYPUS_NO_ALLOCA = "1"

[profile.call-plan]
perl = "5.40"
env.ALIEN_INSTALL_TYPE = "share"
env.FFI_PLATYPUS_TEST_REQUIRE_CALL_PLAN = "1"

[profile.examples]
perl = "5.40"
env.FFI_PLATYPUS_TEST_EXAMPLES = "1"
packages = ["libtcod1", "libnotify4", "libzmq5"]
cpan = ["Capture::Tiny", "Test::Script", "FFI::C"]
post_test = [
    ["prove", "-vm", "xt/author/example.t"],
]

[author.pod_spelling_system]
skip = false
stopwords = ["libffi", "longdouble", "ithreads", "xsub"]

[author.pod_coverage]
skip = false
private = [
    "FFI::Platypus::Internal",
    "FFI::Platypus::Type::.*",
    "FFI::Platypus::Closure#get_data",
]
```

A short Perl version selector such as `5.40` should resolve to a concrete
release according to a documented policy; exact release selectors must be
supported. The resolved release and build flags are recorded in diagnostics
and environment identity. The configuration must not silently substitute
a different Perl configuration when a requested configuration is unavailable.

### Hooks and maintenance scripts

Typical operations should be built in so no project-specific CIP scripts are
necessary: provisioning, dependency installation, distribution authoring,
testing, author tests, diagnostics and cache management.

Allow hooks for genuinely project-specific operations, preferably using
argument vectors instead of implicit shell evaluation:

```toml
[hooks]
pre_build = [
    ["perl", "tools/generate.pl"],
]
post_test = [
    ["perl", "tools/verify.pl"],
]
```

Explicit shell execution must be possible where necessary, with an explicit
shell selection. Define the execution phase, working directory, environment,
failure behavior and ordering of each hook. A target post-test hook runs in
the target test context (not the authoring context). Avoid ambiguous implicit
working directories or shell quoting differences across platforms.

The goal is to remove boilerplate CIP-specific scripts, not to prohibit
distribution-specific scripts.

## Author configuration and migration

Projects currently using the Dist::Zilla `Author::Plicease::...` plugins
often have an `author.yml` that controls author tests such as POD spelling
and POD coverage. These settings belong in `cip2.toml` under
`[author.*]`, rather than in a second project configuration file.

Update the affected Dist::Zilla plugins to consult `cip2.toml` first and
fall back to `author.yml` during the migration:

1. If `cip2.toml` exists, use its relevant `[author.*]` configuration.
2. Otherwise, if `author.yml` exists, read it using the existing behavior.
3. Otherwise, use the existing plugin defaults.

The proposed precedence is file-level, not a merge of settings from the two
files. An omitted author setting in TOML gets its default rather than a
potentially stale value from YAML. Malformed or invalid TOML must produce
an error, not a silent YAML fallback.

Preserve the existing setting names and semantics where possible. For example:

```yaml
pod_coverage:
  skip: 0
  private:
    - FFI::Platypus::Internal
```

becomes:

```toml
[author.pod_coverage]
skip = false
private = ["FFI::Platypus::Internal"]
```

Centralize loading in a shared Perl configuration reader where practical.
The TOML parser is an authoring-environment dependency, not a runtime
dependency of the resulting CPAN distribution. Dist::Zilla must not depend
on the presence of the CIP2 executable to read configuration.

Author tooling continues to own the author-specific checks themselves.
CIP2 orchestrates those checks; it does not need to duplicate them in Rust.

These Dist::Zilla changes can proceed independently once the author schema
is agreed, allowing projects to migrate even before CIP2 is fully available.
Retain YAML compatibility throughout the transition. Replacing `dist.ini`
or Dist::Zilla itself is out of scope.

## Authoring versus target testing

Authoring and target testing are independent phases. In particular, the
authoring Perl does not need to have the same version or options as the
Perl used for target testing.

1. Prepare a suitable authoring environment with a modern Perl and the
   required author dependencies.
2. Run the project's normal authoring/build process (e.g. `dzil build`)
   to produce a CPAN-format distribution archive. Run author checks in
   the author environment as appropriate.
3. Retain the archive and its identity (including a content checksum).
4. For each selected test target, prepare the target Perl and dependencies.
5. Extract the identical archive in a clean per-target working directory,
   install prerequisites using that target's Perl and run the normal
   configure, build and test phases, followed by configured target checks.
6. Report each target's results and relevant diagnostics independently.

CI builds the distribution once per source revision/build invocation and
passes the artifact to all target jobs, regardless of backend. The target's
Perl must not need Dist::Zilla or modern author-only dependencies. Do not run
tests for different targets against a shared compiled build tree or reuse
one target's XS binaries for another.

Local development uses the same distribution flow by default. A local test
of a changed working tree must not inadvertently test a stale tarball.
A target test of an explicitly supplied artifact should also be possible,
without needing the original authoring environment.

Native target environments are first-class: an archive authored on Linux
can be tested on macOS, native Windows (including Strawberry Perl/MSWin32)
or FreeBSD without requiring a Linux container on those hosts.

## Execution backends

CIP2 should have a backend abstraction around environment preparation,
command execution, interactive access, diagnostics, filesystem/artifact
access and cleanup. Backend-specific details must not leak into normal
project test hooks.

### OCI/container backend

Linux OCI containers are the initial natural backend, with Docker as a
candidate first implementation. Support different Linux base distributions,
architecture selection, system dependencies and UPT-provisioned Perls.

Every CIP2-managed OCI environment (authoring or target testing) must have
`upt` installed inside the container and available on PATH. This applies to
both interactive local environments and ephemeral CI jobs. UPT must run in
the target environment when provisioning Perl and installing CPAN modules,
so that it sees the container's OS, architecture, libraries and filesystem.
The developer must also be able to run `upt` directly from a CIP2 shell.
A host installation or host-side invocation is not a substitute for this;
provision the appropriate UPT executable as part of preparing the container,
without requiring an existing Perl in the image. Record the installed UPT
version in diagnostics and account for it in toolchain/environment identity.

Separate the base image and toolchain configuration from project-specific
test configuration. Avoid a forest of hand-maintained Dockerfiles and
symlinks representing every Perl version and flags combination. Build
or reuse toolchain environments from structured inputs; existing images
may be useful during the transition where appropriate.

Support interactive shells with a real terminal (TTY), correct working
directory, environment, signal forwarding and exit status. Mount the local
working tree into the container for development; keep compiled target test
trees isolated. Where practical, avoid leaving root-owned files in a user's
checkout.

### Native backend

Execute directly on a selected host with an appropriately provisioned
Perl, system prerequisites and target-specific working directory. The
native backend does not start a container and may depend on host provisioning
or an existing Perl when compilation of the requested variant is not
supported. Resolve and validate the actual target; do not claim unsupported
variants were tested. A native job cannot offer container-level isolation
or persistent-container lifecycle operations.

Use the same artifact, dependency and testing conventions as the OCI
backend, with platform-appropriate command execution and paths. Backends
need not provide identical capabilities, but unsupported operations must
fail clearly. Additional OCI runtimes and non-container backends can be
added later; no general virtualization manager is required.

## Local lifecycle and interactive development

Preserve the useful lifecycle and interactive convenience of CIP:

- The target environment is prepared and the container started on first use.
  No explicit `start` is required.
- Local containers persist by default, including installed packages and
  filesystem changes inside them, across commands and shell exits.
- Later commands for the same project and compatible target reuse the same
  environment. Independent targets may be active concurrently.
- Expose the project's local checkout to an interactive shell, not just a
  detached copy of the distribution.
- Track environments by project identity and resolved configuration; changing
  the configuration must not silently reuse an incompatible container.
- `status` lists tracked environments, including stopped/stale state where
  applicable and their resolved targets.
- `stop` tears down the selected local container; `stop-all` tears down all
  CIP2 containers for the current project. Other projects and unrelated
  containers are never affected.
- Teardown discards the transient writable container layer; it does not delete
  the user's checkout or the separately managed reusable toolchain caches.
  Interactive changes that must survive a teardown belong in the checkout or
  explicitly persistent storage.
- Clearly report failures to create, attach to or stop a container. Clean up
  incomplete state without destroying unrelated environments.

Use explicit CI/ephemeral execution, or a reliable CI-mode default, to clean
up CI containers at job completion even when tests fail. Local mode keeps
the environment available after a failure so the developer can investigate.

## Proposed CLI

Both forms invoke the same executable and behavior:

```sh
upt cip2 test --perl 5.8.4
upt-cip2 test --perl 5.8.4
```

Representative operations:

```sh
# Run a selected test target or the full configured matrix.
upt cip2 test --profile threads
upt cip2 test --all

# Interactive development; shell exit does not stop a local container.
upt cip2 shell --profile debug32
upt cip2 bash --profile debug32
upt cip2 zsh --profile threads

# Execute an arbitrary command in the matching environment.
upt cip2 exec --profile threads -- perl -V

# Author checks.
upt cip2 author
upt cip2 author perlcritic

# Manage local environments.
upt cip2 status
upt cip2 stop --profile threads
upt cip2 stop-all
```

`bash` and `zsh` are convenience forms of interactive shell selection and
should have parity with the general `shell` command. An explicitly selected
shell must be available or the tool must explain why it cannot be launched.

Provide operations for build-only, archive-only target testing, configuration
validation and matrix expansion suitable for CI. Final command names and
options can be settled in the CLI design. Default selection when no target
is specified should be predictable and documented. All commands should
produce meaningful exit codes, and non-interactive test commands must
propagate failures.

## CI integration

A project's GitHub Actions workflow should become a thin wrapper around CIP2,
rather than the authoritative definition of its test matrix or containing
project-specific test scripts.

The intended workflow:

1. Check out the revision and obtain an appropriate release of UPT and CIP2.
2. Ask CIP2 to validate the project configuration and emit the resolved CI
   matrix in a machine-readable format.
3. Build the distribution once and upload the archive as a CI artifact.
4. Fan out across the selected runners and target configurations, downloading
   the exact artifact and invoking CIP2 for each target.
5. Retain diagnostics and logs as appropriate; publish an aggregate result
   that fails if a required job fails or is unexpectedly skipped.

Keep CI jobs independent so failures in one historical Perl version need not
abort diagnostics for other versions. Preserve a stable aggregate check
name for branch protection even when the matrix changes. CI must be able
to run native jobs as well as container jobs. CI provider adapters and
workflow-generation details are separate from the core execution model.

## Caching and state

Caching should improve local and CI performance without changing test
semantics. Distinguish reusable toolchain/download caches, installed CPAN
dependency caches, persistent local environments and temporary target
build/test artifacts.

Cache/environment identity should account for resolved Perl version and
build options, backend/base OS or image, architecture, toolchain and
dependency inputs. In particular, an Alien build that installs a bundled
libffi must not contaminate a test intended to exercise system libffi.
Build-affecting environment variables and explicit cache partitioning,
where needed, must be accounted for. A changed source tree should invalidate
or regenerate its distribution artifact, not necessarily the toolchain.

Do not restore incompatible compiled Perl modules or native binaries from
another architecture, ABI or Perl configuration. Avoid reusing untrusted
cache content across different trust boundaries (e.g. a PR and a privileged
release job). Caching is optional for correctness: a clean run must also work.

Use structured local metadata to track projects, environments, toolchain
identity and cached artifacts. SQLite is a candidate for managed state (or
integration with existing UPT state), not a commitment to a particular schema.
The exact state locations, locking, cache format, cache retention and CI
cache protocol should be designed alongside the implementation. Generated state
belongs outside version-controlled project configuration.

Installed CPAN modules are cached as one archive per project, target and identity,
outside of the containers. README.md says what the identity has. An archive is written after a successful
installation and before anything is tested, and gets its name only when it is
complete. A container records what CIP2 installed in it and for which identity.
Modules that something else changed are never cached, and those for another identity
are removed. Locks on the host, for each environment, keep other commands away while
modules are installed and saved. In GitHub Actions, the archives are kept with
GitHub's own cache, for a month at most.

Upstream Rust, Go and Zig toolchains are part of the prepared image. CIP2 resolves a
selector such as `stable` with the upstream release index, using a container for the
download, and the image's name depends on the result. A separate 64-bit build stage
downloads and verifies them, for 32-bit targets as well, so an image is never left
with a part of one. A container is labelled with the versions it has. Whether its
configuration is current depends only on the selectors, so a new upstream release
does not make existing environments unusable.

Looking up a target's cache creates its container without starting it. The container
gets its modules when it first starts. So a cache that something else puts in place,
as the GitHub workflow does, is always for the toolchains that will be used. If the
toolchains in a container change after that, its modules are not cached, and those
that were installed before the change are removed. Only one command at a time creates,
starts or removes a container, and others see it once it has its modules. If that
command is killed, the next one does it again.

## Diagnostics and validation

For each run, report the selected profile, actual backend and environment,
resolved Perl release and build configuration, artifact identity, relevant
environment overrides, and build/test command results. Include useful Perl
configuration information (such as `perl -V`) and logs of failed dependency
installations. Preserve exit statuses. Do not print credentials.

Provide a way to inspect the expanded matrix and resolved configuration
without provisioning or executing tests. Invalid configurations should fail
early with actionable messages. Use clear errors rather than silently
skipping a requested target or using a differently configured Perl.

Project configuration and hooks can execute project-controlled code. No
automatic privileged host operations, secret exposure, or trust in job
configuration from unrelated projects should be implicit. Never assume a
container alone is a sufficient security boundary for untrusted code.
Treat native execution as execution on the host.

## Implementation roadmap

Suggested incremental milestones:

1. Configuration schema, validation, deterministic target resolution and
   command-line scaffold.
2. Author configuration migration in the affected Dist::Zilla plugins,
   including TOML-first/YAML-fallback compatibility tests.
3. UPT integration for Perl and CPAN dependency provisioning; identify any
   missing UPT primitives.
4. OCI backend with persistent local mode, interactive shells, command
   execution and lifecycle management.
5. Independent author artifact creation and archive-based target testing.
6. Native backend and platform-specific provisioning integration.
7. CI matrix/artifact integration, cache identity and diagnostics.
8. Migrate representative CIP projects (notably FFI::Platypus) and prove
   parity with their existing test coverage before removing the old
   configuration and scripts.

Tests should include config parsing and precedence, matrix expansion,
unsupported target errors, persistent shell/exec reattachment and cleanup,
container isolation between projects, availability of UPT in local and CI
containers, distinct Perl/ABI caches, command
failure propagation, and delivery of an identical archive to different
backend targets. The migration should check author settings, historical
Perl coverage, special profiles and existing required CI checks.

## Open design questions

- Exact TOML schema, platform selection and inheritance/default rules.
- Exact UPT integration APIs and which provisioning mechanisms require
  additions to UPT.
- Supported OCI runtime(s), base image strategy and first distribution/
  architecture combinations; whether/how to reuse existing CIP images
  during transition.
- Native provisioning mechanisms and capability matrix on each supported OS.
- Version resolution/locking policy for release series and development Perls.
- Environment state storage and concurrency, precise cache keys/eviction
  and explicit cache partitions.
- Local default target selection, stale container handling and an explicit
  force-clean/rebuild interface.
- Stable artifact layout and CLI contract for author-only, test-only and
  machine-readable matrix operations.
- How generic CI workflow templates are maintained/distributed.
- Deprecation schedule for `author.yml` after the TOML migration.

These questions should be resolved through focused follow-up design and
implementation issues, without expanding the project into a general
environment manager.
