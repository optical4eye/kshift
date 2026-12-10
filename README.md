# kshift

**A terminal picker for Kubernetes contexts on macOS and Linux.**

Browse your kubeconfigs, inspect a context, and open it in an isolated shell. Keep development and production open in separate terminals while using your usual `kubectl`, Helm, and authentication plugins.

![kshift terminal demo showing grouped contexts, search, a certificate warning, and a confirmed switch to production](docs/kshift.gif)

## What kshift does

- **Isolates each shell.** Selecting a context opens a child shell with a temporary kubeconfig. Switching inside that shell updates the session in place. Exiting removes its temporary config.
- **Keeps source kubeconfigs read-only.** Each file is an independent source. Contexts with the same name stay distinct, and cluster and user definitions are resolved within their source file.
- **Lets you inspect contexts offline.** The picker shows the API server, namespace, authentication method, and expiry of the cluster CA, OIDC CA, and client certificate when available. It reads local files and embedded data without contacting clusters or running authentication plugins.
- **Groups contexts and protects switches.** Use exact names or glob patterns to organise the picker. Require explicit confirmation for groups such as production.

## Installation

The [GitHub Releases](https://github.com/optical4eye/kshift/releases) page is where published builds are available. The release workflow builds `.tar.gz` archives for macOS and Linux on ARM64 and x86_64, plus `.deb` and `.rpm` for both Linux architectures. `SHA256SUMS` contains the checksums. Linux binaries target glibc.

If you use an archive, extract it and place the `kshift` binary in a directory on your `PATH`.

### Homebrew

```sh
brew tap optical4eye/kshift
brew install optical4eye/kshift/kshift
```

### Cargo

For versions published on [crates.io](https://crates.io/crates/kshift), install with:

```sh
cargo install kshift --locked
```

## Quick start

Run `kshift` to open the picker. Use the arrow keys or Page Up and Page Down to move, `/` to search, and Enter to switch. A blue cursor marks the selected row, and a green check marks the active context. Press Esc to clear and close search, `?` for help, or `q` to quit the picker.

| Command | What it does |
| --- | --- |
| `kshift` or `kshift ctx` | Opens the interactive context picker |
| `kshift list` | Lists available contexts and their source files |
| `kshift ctx development` | Opens or switches to the named context |
| `kshift ctx development --source /path/to/config.yaml` | Selects a named context from a specific source file |
| `kshift current` | Prints the context and namespace of the active kshift shell |

The namespace comes from the selected kubeconfig context. Run `exit` or press Ctrl+D to leave the isolated shell.

## Configuration

The default configuration file is `~/.config/kshift/kshift.yaml`. The app works without it and looks for `~/.kube/config` and YAML files directly under `~/.kube/` and `~/.kube/configs/`. See the [example configuration](kshift.yaml) for all settings.

```yaml
kubeconfig:
  include:
    - ~/.kube/config
    - ~/.kube/configs
  exclude:
    - ~/.kube/configs/legacy.yaml

groups:
  production:
    contexts: ["production", "prod-*"]
    confirm: true
  development:
    contexts: ["dev-*", "local-*"]
```

Include and exclude entries accept paths and glob patterns. A directory include reads its immediate YAML files and a file named `config`. Use `**` for recursive patterns. Paths starting with `~/` resolve from home, and other relative patterns resolve from the settings file's directory. An explicit `include: []` disables discovery.

Set `KSHIFT_CONFIG` to use a different file. Relative configuration paths resolve from your working directory.

```sh
KSHIFT_CONFIG="$HOME/configs/work.yaml" kshift list
```

### Context groups

Groups are optional and appear in declaration order. Empty groups are hidden, and unmatched contexts appear under **Other**. A context can belong to several groups. Press Space on a group heading to collapse or expand it. Search temporarily expands matching groups and restores their previous state when you clear it.

If any matching group sets `confirm: true`, switching requires `y` in an interactive terminal. Press `n` or Esc to cancel. This also applies when switching directly with `kshift ctx <name>`.

### How sessions work

kshift sets `KUBECONFIG` in the child shell, pointing it at a private temporary file with the selected context and its referenced cluster and user. Bash, Zsh, Fish, sh and dash restore that value after startup and before accepting commands. For sh and dash, use a literal path in `ENV`. Relative certificate, key, and token paths are resolved from the source file. Discovery uses only the configured include and exclude entries or the built-in defaults.

Every directory in the resolved temporary path must be owned by the current user or root. A directory writable by group or others must have the sticky bit set. kshift removes the session directory when the shell exits or when kshift receives `SIGHUP` or `SIGTERM`. A forced stop with `SIGKILL` can leave the directory behind.

The certificate panel checks expiry dates locally for file-based and embedded certificates. Files larger than 1 MiB show an unknown status. OIDC CA checks support the kubeconfig auth provider and the CA flags of `kubectl oidc-login get-token`. Relative kubelogin arguments resolve from the working directory. The panel warns at 30 days remaining. Trust chains and revocation are outside its scope.

## Shell completion

Add the line for your shell to its startup file to complete kshift commands and flags.

| Shell | Startup file | Command |
| --- | --- | --- |
| Bash | `~/.bashrc` | `source <(kshift completion bash)` |
| Zsh | `~/.zshrc`, after `compinit` | `source <(kshift completion zsh)` |
| Fish | `~/.config/fish/config.fish` | `kshift completion fish \| source` |

## Development

Docker runs the formatter check, Clippy, and offline tests with Rust 1.100.1. Tests use synthetic kubeconfigs and isolated temporary directories.

```sh
make test       # Check formatting, lint, and run tests
make build      # Write the Linux release binary to target/docker/kshift
make lockfile   # Regenerate Cargo.lock
```

CI runs on pull requests and pushes to `main`, with Docker checks on Linux and native tests on macOS. To publish a release, push a `vX.Y.Z` tag that matches the version in `Cargo.toml`. Linux release builds use Docker and macOS release builds run on macOS.

For the first crates.io publication, run `cargo publish --dry-run --locked` from the release commit, then publish manually with `cargo login` and `cargo publish --locked`. On crates.io, configure [Trusted Publishing](https://crates.io/docs/trusted-publishing) for `optical4eye/kshift`, workflow `release.yml`, and GitHub environment `release`. Set the GitHub Actions repository variable `PUBLISH_CRATES_IO` to `true` for subsequent releases. The workflow then publishes to crates.io after uploading the GitHub release assets.

## Acknowledgements

kshift was inspired by [kubie](https://github.com/kubie-org/kubie), especially its approach to keeping Kubernetes contexts independent across shell sessions.

## License

Licensed under either the [MIT License](LICENSE) or the [Apache License, Version 2.0](LICENSE-APACHE), at your option.
