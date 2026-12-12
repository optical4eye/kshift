use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand, ValueEnum, ValueHint};
use clap_complete::{Generator, Shell};
use clap_complete_nushell::Nushell;

#[derive(Parser)]
#[command(version, about = "Manage local Kubernetes contexts")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// List contexts from the original kubeconfig files.
    List,
    /// Check settings, context dependencies and certificates offline.
    Doctor,
    /// Print the context and namespace of the active kshift session.
    Current {
        /// Print the path to the active session's temporary kubeconfig.
        #[arg(long)]
        show_path: bool,
    },
    /// Select a context by name or source, or open the picker.
    Ctx {
        name: Option<String>,
        /// Select a context from this discovered kubeconfig file (defaults to its current-context).
        #[arg(long, value_hint = ValueHint::FilePath)]
        source: Option<PathBuf>,
    },
    /// Print a shell completion script.
    Completion { shell: CompletionShell },
    #[command(name = "__complete-contexts", hide = true)]
    CompleteContexts,
}

#[derive(Clone, ValueEnum)]
enum CompletionShell {
    Bash,
    Zsh,
    Fish,
    Nushell,
}

fn print_completion(shell: CompletionShell) -> io::Result<ExitCode> {
    let generator: &dyn Generator = match &shell {
        CompletionShell::Bash => &Shell::Bash,
        CompletionShell::Zsh => &Shell::Zsh,
        CompletionShell::Fish => &Shell::Fish,
        CompletionShell::Nushell => &Nushell,
    };
    let mut command = Cli::command().bin_name("kshift");
    command.build();
    let mut script = Vec::new();
    generator.try_generate(&command, &mut script)?;
    let script = String::from_utf8(script).map_err(io::Error::other)?;
    let script = match shell {
        CompletionShell::Bash => script
            .replace(
                "    prev=\"$3\"",
                r#"    prev="$3"
    if [[ ${COMP_WORDS[1]} == ctx && $COMP_CWORD -eq 2 && $cur != -* ]]; then
        local name
        while IFS= read -r name; do
            if [[ $name == "$cur"* ]]; then
                printf -v name '%q' "$name"
                COMPREPLY+=("$name")
            fi
        done < <(command "$1" __complete-contexts)
        return 0
    fi"#,
            )
            .replace(" -o bashdefault -o default kshift", " kshift"),
        CompletionShell::Zsh => script
            .replacen(
                "_kshift() {",
                r#"_kshift_contexts() {
    if (( ${words[(I)--source]} || ${words[(I)--source=*]} )); then
        return 0
    fi
    local -a names
    names=("${(@f)$(command kshift __complete-contexts)}")
    compadd -- "${names[@]}"
}

_kshift() {"#,
                1,
            )
            .replace("'::name:_default'", "'::name:_kshift_contexts'"),
        CompletionShell::Fish => {
            script
                + r#"complete -c kshift -n '__fish_kshift_using_subcommand ctx' -f
complete -c kshift -n '__fish_kshift_using_subcommand ctx; and test (count (commandline -opc)) -eq 2' -a '(command kshift __complete-contexts)'
"#
        }
        CompletionShell::Nushell => script
            .replace(
                "module completions {",
                r#"module completions {
  def "nu-complete kshift contexts" [buffer: string] {
    if ($buffer =~ '\s--source([=\s]|$)') { [] } else { ^kshift __complete-contexts | lines }
  }"#,
            )
            .replace(
                "name?: string",
                "name?: string@\"nu-complete kshift contexts\"",
            ),
    };
    io::stdout().lock().write_all(script.as_bytes())?;
    Ok(ExitCode::SUCCESS)
}

fn run_ctx(name: Option<String>, source: Option<PathBuf>) -> io::Result<ExitCode> {
    let status = match (name, source) {
        (Some(name), source) => kshift::switch_context_from(&name, source.as_deref())?,
        (None, Some(source)) => kshift::switch_source(&source)?,
        (None, None) => kshift::pick_and_switch_context()?,
    };
    let Some(status) = status else {
        return Ok(ExitCode::SUCCESS);
    };
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

fn main() -> ExitCode {
    let command = Cli::parse().command.unwrap_or(Command::Ctx {
        name: None,
        source: None,
    });
    let result = match command {
        Command::Doctor => kshift::doctor(&mut io::stdout().lock()),
        Command::List => {
            kshift::list_contexts(&mut io::stdout().lock()).map(|()| ExitCode::SUCCESS)
        }
        Command::Current { show_path: false } => {
            kshift::current_context(&mut io::stdout().lock()).map(|()| ExitCode::SUCCESS)
        }
        Command::Current { show_path: true } => {
            kshift::current_config_path(&mut io::stdout().lock()).map(|()| ExitCode::SUCCESS)
        }
        Command::Ctx { name, source } => run_ctx(name, source),
        Command::Completion { shell } => print_completion(shell),
        Command::CompleteContexts => {
            kshift::complete_context_names(&mut io::stdout().lock()).map(|()| ExitCode::SUCCESS)
        }
    };

    match result {
        Ok(code) => code,
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "kshift: {error}");
            ExitCode::FAILURE
        }
    }
}
