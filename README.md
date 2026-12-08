# kshift

Use `kshift list` to see the available contexts and `kshift current` to see the current context and namespace. In the picker, an arrow marks the selected row and a green check marks the context active in the current kshift shell.

Run `kshift` or `kshift ctx` in a terminal to open the context picker. Press `/` to open search, use the arrow keys or Page Up and Page Down to navigate, and press Enter to switch. Press Esc to clear and close the search. While browsing, press `q` to quit or `?` for help.

The picker reads certificate dates from local files and embedded kubeconfig data. It shows time remaining or time since expiration for the cluster CA, the OIDC CA, and the client certificate. For OIDC, it reads `idp-certificate-authority` and `idp-certificate-authority-data` from the auth provider or the `--certificate-authority` and `--certificate-authority-data` arguments of `kubectl oidc-login get-token`. Relative kubelogin arguments use the working directory. The warning starts at 30 days remaining. This is a local date check. Trust chains and revocation are outside its scope.

Run `kshift ctx <name>` to start an isolated interactive shell. Inside the shell, the same command switches context. If several files define that name, use `kshift ctx <name> --source <path>` with a path from `kshift list`. The namespace comes from the selected kubeconfig context and is shown in the picker and `kshift current`. Exit the shell to remove its temporary kubeconfig.

## Configuration

kshift discovers source files from [`~/.config/kshift/kshift.yaml`](kshift.yaml) using `kubeconfig.include` and `kubeconfig.exclude`. Set `KSHIFT_CONFIG` to use another YAML file, for example `KSHIFT_CONFIG="$HOME/configs/work.yaml" kshift list`. Relative config paths resolve from the working directory. Paths starting with `~/` resolve from home. An explicit config path must point to a readable file.

The built-in include list covers `~/.kube/config` and YAML files directly under `~/.kube/` and `~/.kube/configs/`. An explicit `include: []` disables discovery. Copy the example to the configuration directory to customise it.

Includes can be files, directories, or glob patterns. A directory includes its immediate YAML files and a file named `config`. Glob patterns support `*`, `?`, character ranges, and `**` for recursion. Patterns starting with `~/` resolve from home. Other relative include and exclude patterns resolve from the directory containing the settings file. kshift reads matches in pattern order, sorts within each pattern, skips duplicates, and filters exclusions before opening kubeconfigs. Wildcard traversal skips symlinked directories.

kshift treats each discovered kubeconfig as an independent, read-only source. Context identity is its source path and name. Each referenced cluster and user must be defined in that same file. The temporary kubeconfig contains one selected context and its dependencies. Relative certificate, key and token file paths are resolved from the source directory.

`KUBECONFIG` is set in the child shell for Kubernetes commands. Active sessions read their source paths and selected context identity from `session.lock`. Outside a session, `kshift current` exits with an error and leaves stdout empty.

### Optional context groups

Add a top-level `groups` mapping to `kshift.yaml` to organise the picker. Omit it or use `groups: {}` for the flat list. kshift displays groups in declaration order. Each group needs a `contexts` list of exact names or case-sensitive glob patterns such as `prod-*`. Patterns match the full context name. The optional `description` is for notes in the file.

Unmatched contexts appear under **Other**, and empty groups are hidden. A context can appear in several groups, once per group. Same-name contexts from different sources remain separate and both count toward group and search totals. Press Space on a group heading to collapse or expand it. Search temporarily expands all matching groups and restores their previous state when the query is cleared.

With `confirm: true`, switching to any context in that group requires pressing `y`. Press `n` or Esc to cancel. This also applies to `kshift ctx <name>` and to contexts selected from another group. A protected switch requires an interactive terminal.

## Shell completion

Add the command for your shell to its startup file to complete kshift commands and flags.

| Shell | Startup file | Command |
| --- | --- | --- |
| Bash | `~/.bashrc` | `source <(kshift completion bash)` |
| Zsh | `~/.zshrc`, after `compinit` | `source <(kshift completion zsh)` |
| Fish | `~/.config/fish/config.fish` | `kshift completion fish \| source` |

## Development

Run formatting, Clippy, and offline unit and integration tests in Docker with Rust 1.100.1. The tests use local kubeconfig fixtures and isolated temporary directories.

```sh
make test
```

To generate `Cargo.lock` in Docker:

```sh
make lockfile
```

To build the Linux release binary at `target/docker/kshift`:

```sh
make build
```

## Releases

GitHub Actions runs the Docker checks on pull requests and pushes to `main`.
To publish a release, tag a commit as `vX.Y.Z` using the version in `Cargo.toml`, then push the tag to GitHub.
The release contains `.tar.gz` archives for macOS and Linux on x86_64 and ARM64, plus `.deb` and `.rpm` packages for both Linux architectures and a `SHA256SUMS` file.
The Linux builds use Debian Bookworm and target glibc. The macOS builds use native runners.

## License

kshift is licensed under the [MIT License](LICENSE).
