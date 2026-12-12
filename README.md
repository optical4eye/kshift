# kshift

**A terminal picker for Kubernetes contexts on macOS and Linux.**

Browse your kubeconfigs, inspect a context, and open it in an isolated shell. Keep development and production open in separate terminals while using your usual `kubectl`, Helm, and authentication plugins.

![kshift picker showing grouped contexts, fuzzy search, optional details, and the switch confirmation dialog](docs/kshift.gif)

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

Install via Cargo:

```sh
cargo install kshift
```

## Quick start

Run `kshift` and start typing to search. Use the arrow keys or Page Up and Page Down to move, and press Enter to switch. The `›` marker points to the selected row, and a green `✓` marks the active context. When the active context is selected, the `›` is green. The top-right corner shows the active context even when it is hidden from the list.

Fuzzy search matches context and group names case-insensitively and highlights matching characters. For example, `stg` matches `staging`. A group name match shows all its contexts, with matching context names ranked first and the other contexts in their original order. The result counter includes each context once, even when it appears in multiple groups. Press Tab to show or hide details. Backspace removes a character, Ctrl+U or Esc clears the query, and Esc with an empty query exits the picker.

| Command | What it does |
| --- | --- |
| `kshift` or `kshift ctx` | Opens the interactive context picker |
| `kshift list` | Lists available contexts and their source files |
| `kshift doctor` | Checks settings, context dependencies and certificates offline |
| `kshift ctx development` | Opens or switches to the named context |
| `kshift ctx --source /path/to/config.yaml development` | Selects a named context from a specific source file |
| `kshift ctx --source /path/to/config.yaml` | Selects the `current-context` from a discovered source file |
| `kshift current` | Prints the context and namespace of the active kshift shell |
| `kshift current --show-path` | Prints the absolute path to the active session's temporary kubeconfig |
| `kshift completion <SHELL>` | Prints a completion script for Bash, Zsh, Fish, or Nushell |
| `kshift help [COMMAND]` | Shows general help or help for a specific command |

When you supply only `--source`, the file must have a valid `current-context`. Protected contexts still require confirmation.

The namespace comes from the selected kubeconfig context. Run `exit` or press Ctrl+D to leave the isolated shell.

## Configuration

The default configuration file is `~/.config/kshift/kshift.yaml`. The app works without it and looks for `~/.kube/config` and YAML files directly under `~/.kube/` and `~/.kube/configs/`. See the [example configuration](kshift.yaml) for all settings.

```yaml
theme: tokyo-night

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

Set `theme` to `catppuccin-mocha` (the default), `tokyo-night`, or `dracula`.

Set `KSHIFT_CONFIG` to use a different file. Relative configuration paths resolve from your working directory.

```sh
KSHIFT_CONFIG="$HOME/configs/work.yaml" kshift list
```

### Context groups

Groups are optional and appear in declaration order. Empty groups are hidden, and unmatched contexts appear under **Other**. A context can belong to several groups. With an empty query, press Space to fold or expand the selected group or the selected context's group. Enter also works on group headings. While searching, Space adds to the query. Search temporarily expands matching groups and clearing the query restores their previous state.

If any matching group sets `confirm: true`, press `y` to confirm in an interactive terminal. Press `n`, Esc, or Ctrl+C to cancel. This also applies when switching directly with `kshift ctx <name>`.

### How sessions work

kshift sets `KUBECONFIG` in the child shell, pointing it at a private temporary file with the selected context and its referenced cluster and user. Bash, Zsh, Fish, Nushell, sh and dash restore that value after startup and before accepting commands. For sh and dash, use a literal path in `ENV`. Relative certificate, key, and token paths are resolved from the source file. Discovery uses only the configured include and exclude entries or the built-in defaults.

Every directory in the resolved temporary path must be owned by the current user or root. A directory writable by group or others must have the sticky bit set. kshift removes the session directory when the shell exits or when kshift receives `SIGHUP` or `SIGTERM`. A forced stop with `SIGKILL` can leave the directory behind.

The certificate panel checks expiry dates locally for file-based and embedded certificates. Files larger than 1 MiB show an unknown status. OIDC CA checks support the kubeconfig auth provider and the CA flags of `kubectl oidc-login get-token`. Relative kubelogin arguments resolve from the working directory. The panel warns at 30 days remaining. Trust chains and revocation are outside its scope.

## Shell completion

Add the line for your shell to its startup file to complete kshift commands and flags. Type `kshift ctx` followed by a space, then press Tab to complete a context name. After `kshift ctx --source` and a space, Tab completes a file path. Regenerate any previously saved completion script to pick up these bindings.

| Shell | Startup file | Command |
| --- | --- | --- |
| Bash | `~/.bashrc` | `source <(kshift completion bash)` |
| Zsh | `~/.zshrc`, after `compinit` | `source <(kshift completion zsh)` |
| Fish | `~/.config/fish/config.fish` | `kshift completion fish \| source` |

For Nushell, run this once and start a new shell:

```nu
let autoload = ($nu.user-autoload-dirs | first)
mkdir $autoload
kshift completion nushell | save --force ($autoload | path join "kshift.nu")
```

## Acknowledgements

kshift was inspired by [kubie](https://github.com/kubie-org/kubie), especially its approach to keeping Kubernetes contexts independent across shell sessions.

## License

Licensed under either the [MIT License](LICENSE) or the [Apache License, Version 2.0](LICENSE-APACHE), at your option.
