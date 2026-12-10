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
    /// Print the context and namespace of the active kshift session.
    Current,
    /// Select a context by name or open the picker.
    Ctx {
        name: Option<String>,
        /// Select the context from this discovered kubeconfig file.
        #[arg(long, requires = "name", value_hint = ValueHint::FilePath)]
        source: Option<PathBuf>,
    },
    /// Print a shell completion script.
    Completion { shell: CompletionShell },
}

#[derive(Clone, ValueEnum)]
enum CompletionShell {
    Bash,
    Zsh,
    Fish,
    Nushell,
}

fn print_completion(shell: CompletionShell) -> io::Result<ExitCode> {
    let generator: &dyn Generator = match shell {
        CompletionShell::Bash => &Shell::Bash,
        CompletionShell::Zsh => &Shell::Zsh,
        CompletionShell::Fish => &Shell::Fish,
        CompletionShell::Nushell => &Nushell,
    };
    let mut command = Cli::command().bin_name("kshift");
    command.build();
    generator.try_generate(&command, &mut io::stdout().lock())?;
    Ok(ExitCode::SUCCESS)
}

fn run_ctx(name: Option<String>, source: Option<PathBuf>) -> io::Result<ExitCode> {
    let status = match name {
        Some(name) => kshift::switch_context_from(&name, source.as_deref())?,
        None => kshift::pick_and_switch_context()?,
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
        Command::List => {
            kshift::list_contexts(&mut io::stdout().lock()).map(|()| ExitCode::SUCCESS)
        }
        Command::Current => {
            kshift::current_context(&mut io::stdout().lock()).map(|()| ExitCode::SUCCESS)
        }
        Command::Ctx { name, source } => run_ctx(name, source),
        Command::Completion { shell } => print_completion(shell),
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
