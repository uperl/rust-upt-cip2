# upt-cip2

**CI Perl Mark II** — develop and test Perl distributions across Perl versions
and build configurations, with the same configuration locally and in CI. It is
the successor to [CIP](https://github.com/uperl/cip). See
[docs/DESIGN.md](docs/DESIGN.md) for the full design.

> **Status:** early development. CIP2 can read, validate and expand a project's
> configuration. It cannot build or test anything yet.

The executable is `upt-cip2`; with [UPT](https://github.com/uperl/upt) installed
it is also available as `upt cip2`.

## Commands

| Command | Description |
|---------|-------------|
| `upt cip2 check` | Validate the project configuration |
| `upt cip2 matrix [--json]` | List every configured test target |
| `upt cip2 show [--profile NAME \| --perl VERSION] [--json]` | Show one test target, fully resolved |

`--config FILE` names a configuration file. Without it, CIP2 uses the nearest
`cip2.toml` at or above the current directory, looking no higher than the root of
the repository.

`show --perl` accepts any Perl, whether or not it is in the matrix. With neither
`--profile` nor `--perl`, a project's only target is selected; if there are
several, that is an error.

Exit status is 0 on success, 1 on failure and 2 for a command line error.
`matrix` fails if no targets are configured, so that CI cannot pass by testing
nothing.

## Configuration

```toml
schema = 1                      # required

[build]
type = "dist-zilla"             # or "module-build", "makemaker"
perl = "5.44"                   # the Perl used for authoring

[test]
install_dependencies = true     # the default

[matrix]
perl = ["5.8.4", "5.38", "5.40"]

[profile.threads]
perl = "5.40"                   # required
threads = true                  # also: debug, longdouble, quadmath
arch = "i686"
env.MY_VARIABLE = "1"
packages = ["libzmq5"]          # system packages
cpan = ["Capture::Tiny"]        # extra CPAN modules
post_test = [["prove", "-v", "xt/example.t"]]

[hooks]
pre_build = [["perl", "tools/generate.pl"]]
post_test = [{ shell = "bash", script = "ls blib | wc -l" }]
```

* Each `matrix.perl` entry is a target named `perl-VERSION`; each profile is a
  target with the profile's name, which cannot start with `perl-`. Profiles do
  not multiply the matrix.
* `build.type` is detected from `dist.ini`, `Build.PL` or `Makefile.PL`, in that
  order, when omitted. `build.perl` defaults to the latest stable series.
* `arch` is one of `x86_64`, `i686`, `aarch64`, `armv7`, `ppc64le`, `riscv64` or
  `s390x`. When omitted, it is the native architecture of wherever the target
  runs.
* A hook is an array of arguments, run without a shell, or a table naming the
  shell to use. `hooks.post_test` applies to every target and comes before the
  profile's own `post_test`.
* Unknown settings are errors, except under `[author]`, which belongs to the
  author tooling.

### Perl versions

A version is a quoted string: either an exact release (`"5.40.2"`), used as
given, or a series (`"5.40"`), which means the newest release of that series known
to the installed version of CIP2. The list is compiled in, so resolving a version
needs no network. For a series CIP2 does not know, give an exact release.
