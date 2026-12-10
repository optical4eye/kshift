use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{File, Permissions};
use std::io::{self, ErrorKind, IsTerminal, Read};
use std::mem::DropGuard;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use kube::config::Kubeconfig;
use rustix::fs::{AtFlags, Mode, OFlags, open, openat, renameat, unlinkat};
use rustix::process::{Pid, Signal, geteuid, kill_process};
use serde::{Deserialize, Serialize};
use signal_hook::{flag, low_level};

use crate::config::{Discovery, Settings, discover, protected_group};
use crate::kubeconfig::{self, ContextId, Sources, current_selection};
use std::io::Write;

const CONFIG: &str = "kubeconfig.yaml";
const LOCK: &str = "session.lock";
const GUARD: &str = "session.guard";
const PREFIX: &str = "kshift-";
const PRIVATE_FILE: Mode = Mode::from_bits_truncate(0o600);
const SAFE_OPEN: OFlags = OFlags::NOFOLLOW
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);

struct Session {
    directory: File,
    guard: File,
}

fn invalid_session() -> io::Error {
    io::Error::new(ErrorKind::PermissionDenied, "invalid kshift session")
}

fn open_directory(path: &Path) -> io::Result<File> {
    let path: PathBuf = path.components().collect();
    Ok(open(
        &path,
        OFlags::RDONLY | OFlags::DIRECTORY | SAFE_OPEN,
        Mode::empty(),
    )?
    .into())
}

fn session_temp_dir() -> io::Result<PathBuf> {
    let temporary = env::temp_dir().canonicalize()?;
    let uid = geteuid().as_raw();
    let mut path = PathBuf::new();
    // Validate from the root so a writable ancestor cannot swap a checked entry.
    for component in temporary.components() {
        path.push(component);
        let metadata = std::fs::symlink_metadata(&path)?;
        let mode = metadata.mode();
        if !metadata.is_dir()
            || (metadata.uid() != 0 && metadata.uid() != uid)
            || (mode & 0o022 != 0 && mode & 0o1000 == 0)
        {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!("unsafe session temporary directory component: {path:?}"),
            ));
        }
    }
    Ok(temporary)
}

impl Session {
    fn open(path: &Path, lock_access: OFlags) -> io::Result<Self> {
        let temporary = env::temp_dir()
            .canonicalize()
            .map_err(|_| invalid_session())?;
        if !path.is_absolute()
            || !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(PREFIX))
            || path
                .parent()
                .and_then(|path| path.canonicalize().ok())
                .as_ref()
                != Some(&temporary)
        {
            return Err(invalid_session());
        }

        let directory = open_directory(path).map_err(|_| invalid_session())?;
        let metadata = directory.metadata()?;
        if metadata.uid() != geteuid().as_raw() || metadata.mode() & 0o777 != 0o700 {
            return Err(invalid_session());
        }

        Ok(Self {
            guard: Self::file(&directory, GUARD, lock_access)?,
            directory,
        })
    }

    fn file(directory: &File, name: &str, flags: OFlags) -> io::Result<File> {
        let file: File = openat(directory, name, flags | SAFE_OPEN, Mode::empty())
            .map_err(|_| invalid_session())?
            .into();
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.uid() != geteuid().as_raw()
            || metadata.mode() & 0o777 != 0o600
        {
            return Err(invalid_session());
        }
        Ok(file)
    }

    fn state(&self) -> io::Result<SessionState> {
        let mut contents = String::new();
        Self::file(&self.directory, LOCK, OFlags::RDONLY)?.read_to_string(&mut contents)?;
        serde_saphyr::from_str(&contents).map_err(|_| invalid_session())
    }

    fn active(&self) -> io::Result<(ContextId, String, OsString)> {
        self.guard.lock_shared()?;
        let state = self.state()?;
        let mut file = Self::file(&self.directory, CONFIG, OFlags::RDONLY)?;
        let identity = state.identity(&file)?;
        let mut contents = String::new();
        file.read_to_string(&mut contents)?;
        let config = serde_saphyr::from_str(&contents).map_err(|_| invalid_session())?;
        let (name, namespace) = current_selection(&config)?;
        if name != identity.name {
            return Err(invalid_session());
        }
        Ok((identity.context(), namespace.to_owned(), state.sources))
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Identity {
    device: u64,
    inode: u64,
    source: OsString,
    name: String,
}

impl Identity {
    fn context(&self) -> ContextId {
        ContextId {
            source: PathBuf::from(&self.source),
            name: self.name.clone(),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SessionState {
    sources: OsString,
    previous: Option<Identity>,
    selected: Identity,
}

impl SessionState {
    fn identity(&self, file: &File) -> io::Result<&Identity> {
        let metadata = file.metadata()?;
        std::iter::once(&self.selected)
            .chain(self.previous.as_ref())
            .find(|id| id.device == metadata.dev() && id.inode == metadata.ino())
            .ok_or_else(invalid_session)
    }
}

pub(crate) fn original_sources(
    discover: impl FnOnce() -> io::Result<Discovery>,
) -> io::Result<OsString> {
    match env::var_os("KSHIFT_SESSION") {
        Some(path) => {
            let session = Session::open(Path::new(&path), OFlags::RDONLY)?;
            session.guard.lock_shared()?;
            Ok(session.state()?.sources)
        }
        None => Ok(discover()?.sources),
    }
}

pub fn list_contexts(output: &mut impl Write) -> io::Result<()> {
    kubeconfig::list_contexts(&original_sources(discover)?, output)
}

pub fn complete_context_names(output: &mut impl Write) -> io::Result<()> {
    let Ok(sources) = original_sources(discover).and_then(|paths| Sources::load(&paths)) else {
        return Ok(());
    };
    let mut names = std::collections::BTreeSet::new();
    for context in sources.contexts() {
        let name = context.id.name;
        if !name.is_empty() && !name.chars().any(char::is_control) {
            names.insert(name);
        }
    }
    for name in names {
        writeln!(output, "{name}")?;
    }
    Ok(())
}

pub fn current_context(output: &mut impl Write) -> io::Result<()> {
    match active_selection()? {
        Some((id, namespace, _)) => writeln!(
            output,
            "{}\t{}",
            id.name.escape_debug(),
            namespace.escape_debug()
        ),
        None => Err(io::Error::other("no active kshift session")),
    }
}

pub fn current_config_path(output: &mut impl Write) -> io::Result<()> {
    let (path, session) =
        active_session()?.ok_or_else(|| io::Error::other("no active kshift session"))?;
    session.active()?;
    output.write_all(path.join(CONFIG).as_os_str().as_encoded_bytes())?;
    output.write_all(b"\n")
}

fn active_session() -> io::Result<Option<(PathBuf, Session)>> {
    env::var_os("KSHIFT_SESSION")
        .map(|path| {
            let path = PathBuf::from(path);
            let session = Session::open(&path, OFlags::RDONLY)?;
            Ok((path, session))
        })
        .transpose()
}

pub(crate) fn active_selection() -> io::Result<Option<(ContextId, String, OsString)>> {
    active_session()?
        .map(|(_, session)| session.active())
        .transpose()
}

pub fn switch_context(name: &str) -> io::Result<Option<ExitStatus>> {
    switch_context_from(name, None)
}

pub fn switch_context_from(name: &str, source: Option<&Path>) -> io::Result<Option<ExitStatus>> {
    switch_named_or_current(Some(name), source)
}

pub fn switch_source(source: &Path) -> io::Result<Option<ExitStatus>> {
    switch_named_or_current(None, Some(source))
}

fn switch_named_or_current(
    name: Option<&str>,
    source: Option<&Path>,
) -> io::Result<Option<ExitStatus>> {
    let settings = Settings::load()?;
    activate_context(
        &settings,
        |paths| {
            let sources = Sources::for_source(paths, source)?;
            let id = match name {
                Some(name) => sources.identify(name)?,
                None => sources.identify_current()?,
            };
            let config = sources.select(&id)?;
            Ok((id, config))
        },
        |id| match protected_group(&settings.groups, &id.name) {
            Some(_) => crate::tui::confirm_switch(settings.theme, &id.name),
            None => Ok(true),
        },
    )
}

pub fn pick_and_switch_context() -> io::Result<Option<ExitStatus>> {
    let settings = Settings::load()?;
    let Some((id, config)) = crate::tui::pick_with_settings(&settings)? else {
        return Ok(None);
    };
    activate_context(
        &settings,
        |paths| {
            if !env::split_paths(paths).any(|path| path == id.source) {
                return Err(io::Error::new(
                    ErrorKind::NotFound,
                    "selected kubeconfig source is no longer available",
                ));
            }
            Ok((id, config))
        },
        |_| Ok(true),
    )
}

fn activate_context(
    settings: &Settings,
    prepare: impl FnOnce(&OsStr) -> io::Result<(ContextId, Kubeconfig)>,
    confirm: impl FnOnce(&ContextId) -> io::Result<bool>,
) -> io::Result<Option<ExitStatus>> {
    if let Some(path) = env::var_os("KSHIFT_SESSION") {
        let session = Session::open(Path::new(&path), OFlags::RDWR)?;
        let sources = session.state()?.sources;
        let (id, config) = prepare(&sources)?;
        if !confirm(&id)? {
            return Ok(None);
        }
        session.guard.lock()?;
        let state = session.state()?;
        let current = Session::file(&session.directory, CONFIG, OFlags::RDONLY)?;
        write_selection(
            &session.directory,
            state.sources.clone(),
            &id,
            &config,
            Some(state.identity(&current)?.clone()),
        )?;
        return Ok(None);
    }
    start_session(settings, prepare, confirm)
}

fn create_file(directory: &File, name: &str) -> io::Result<File> {
    Ok(openat(
        directory,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | SAFE_OPEN,
        PRIVATE_FILE,
    )?
    .into())
}

fn write_selection(
    directory: &File,
    sources: OsString,
    id: &ContextId,
    config: &Kubeconfig,
    previous: Option<Identity>,
) -> io::Result<()> {
    let suffix =
        getrandom::u64().map_err(|_| io::Error::other("cannot name the session update files"))?;
    let pending_config = format!(".kubeconfig-{suffix:016x}");
    let pending_state = format!(".session-{suffix:016x}");
    let cleanup = |name| {
        let _ = unlinkat(directory, name, AtFlags::empty());
    };
    let mut file = create_file(directory, &pending_config)?;
    let pending_config = DropGuard::new(pending_config, cleanup);
    serde_saphyr::to_io_writer(&mut file, config)
        .map_err(|_| io::Error::other("cannot write the session kubeconfig"))?;
    file.sync_all()?;
    let metadata = file.metadata()?;
    let state = SessionState {
        sources,
        previous,
        selected: Identity {
            device: metadata.dev(),
            inode: metadata.ino(),
            source: id.source.as_os_str().to_owned(),
            name: id.name.clone(),
        },
    };
    let mut lock = create_file(directory, &pending_state)?;
    let pending_state = DropGuard::new(pending_state, cleanup);
    serde_saphyr::to_io_writer(&mut lock, &state)
        .map_err(|_| io::Error::other("cannot write session.lock"))?;
    lock.sync_all()?;
    // Until the kubeconfig rename commits, the previous inode still has a matching identity.
    renameat(directory, pending_state.as_str(), directory, LOCK)?;
    DropGuard::dismiss(pending_state);
    renameat(directory, pending_config.as_str(), directory, CONFIG)?;
    DropGuard::dismiss(pending_config);
    Ok(())
}

const RESTORE_KUBECONFIG: &str = r#"
export KUBECONFIG="${KSHIFT_KUBECONFIG:?}" || exit 1
unset KSHIFT_KUBECONFIG
"#;

fn interactive_shell(
    shell: &OsStr,
    directory: &Path,
    fd: &File,
    kubeconfig: &OsStr,
) -> io::Result<Command> {
    let mut command = Command::new(shell);
    command
        .env("KUBECONFIG", kubeconfig)
        .env("KSHIFT_KUBECONFIG", kubeconfig)
        .env("KSHIFT_SESSION", directory);
    match Path::new(shell).file_name().and_then(OsStr::to_str) {
        Some("bash") => {
            let mut rc = create_file(fd, "bashrc")?;
            rc.write_all(b"if [ -r ~/.bashrc ]; then . ~/.bashrc; fi\n")?;
            rc.write_all(RESTORE_KUBECONFIG.as_bytes())?;
            command.arg("--rcfile").arg(directory.join("bashrc"));
        }
        Some("zsh") => {
            create_file(fd, ".zshenv")?.write_all(
                br#"if [[ -v KSHIFT_ZDOTDIR ]]; then
    export ZDOTDIR="$KSHIFT_ZDOTDIR"
else
    unset ZDOTDIR
fi
unset KSHIFT_ZDOTDIR
if [[ -r "${ZDOTDIR-$HOME}/.zshenv" ]]; then source "${ZDOTDIR-$HOME}/.zshenv"; fi
if [[ -o rcs ]]; then
    if [[ -v ZDOTDIR ]]; then export KSHIFT_ZDOTDIR="$ZDOTDIR"; fi
    export ZDOTDIR="$KSHIFT_SESSION"
else
    export KUBECONFIG="${KSHIFT_KUBECONFIG:?}" || exit 1
    unset KSHIFT_KUBECONFIG
fi
"#,
            )?;
            let mut rc = create_file(fd, ".zshrc")?;
            rc.write_all(
                br#"if [[ -v KSHIFT_ZDOTDIR ]]; then
    export ZDOTDIR="$KSHIFT_ZDOTDIR"
else
    unset ZDOTDIR
fi
unset KSHIFT_ZDOTDIR
# macOS /etc/zshrc derives its history path from the temporary ZDOTDIR.
if [[ ${HISTFILE-} == "$KSHIFT_SESSION/.zsh_history" ]]; then
    HISTFILE="${ZDOTDIR:-$HOME}/.zsh_history"
fi
if [[ -r "${ZDOTDIR-$HOME}/.zshrc" ]]; then source "${ZDOTDIR-$HOME}/.zshrc"; fi
# Apple Terminal captures the shared history path before the user .zshrc runs.
if [[ ${SHELL_SESSION_HISTFILE_SHARED-} == "$KSHIFT_SESSION/.zsh_history" && -n ${HISTFILE-} ]]; then
    SHELL_SESSION_HISTFILE_SHARED="$HISTFILE"
fi
"#,
            )?;
            rc.write_all(RESTORE_KUBECONFIG.as_bytes())?;
            command.env("ZDOTDIR", directory);
            match env::var_os("ZDOTDIR") {
                Some(original) => command.env("KSHIFT_ZDOTDIR", original),
                None => command.env_remove("KSHIFT_ZDOTDIR"),
            };
        }
        Some("fish") => {
            command.args([
                "--init-command",
                "test -n \"$KSHIFT_KUBECONFIG\"; and set -gx KUBECONFIG \"$KSHIFT_KUBECONFIG\"; or exit 1; set -e KSHIFT_KUBECONFIG",
            ]);
        }
        Some("nu") => {
            command.args([
                "--execute",
                "if ($env.KSHIFT_KUBECONFIG? | is-empty) { exit 1 }; $env.KUBECONFIG = $env.KSHIFT_KUBECONFIG; hide-env KSHIFT_KUBECONFIG",
            ]);
        }
        Some("sh" | "dash") => {
            let mut rc = create_file(fd, "shrc")?;
            rc.write_all(
                br#"if [ "${KSHIFT_SHELL_ENV+x}" ]; then
    export ENV="$KSHIFT_SHELL_ENV"
else
    unset ENV
fi
unset KSHIFT_SHELL_ENV
if [ -n "${ENV-}" ] && [ -r "$ENV" ]; then . "$ENV"; fi
"#,
            )?;
            rc.write_all(RESTORE_KUBECONFIG.as_bytes())?;
            command.env("ENV", "${KSHIFT_SESSION}/shrc");
            match env::var_os("ENV") {
                Some(original) => command.env("KSHIFT_SHELL_ENV", original),
                None => command.env_remove("KSHIFT_SHELL_ENV"),
            };
        }
        _ => {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "unsupported session shell (use bash, zsh, fish, nu, sh, or dash)",
            ));
        }
    }
    command.arg("-i");
    Ok(command)
}

fn wait_for_shell(mut command: Command, interrupted: &AtomicUsize) -> io::Result<ExitStatus> {
    if let Some(signal) = Signal::from_named_raw(interrupted.load(Ordering::Relaxed) as i32) {
        return Ok(ExitStatus::from_raw(signal.as_raw()));
    }
    let mut child = command.spawn()?;
    let mut deadline = None;
    loop {
        if let Some(status) = child.try_wait()? {
            let signal = interrupted.load(Ordering::Relaxed) as i32;
            return Ok(if signal == 0 {
                status
            } else {
                ExitStatus::from_raw(signal)
            });
        }
        if let Some(signal) = Signal::from_named_raw(interrupted.load(Ordering::Relaxed) as i32) {
            let now = Instant::now();
            match deadline {
                None => {
                    let _ = kill_process(Pid::from_child(&child), signal);
                    deadline = Some(now + Duration::from_secs(1));
                }
                Some(deadline) if now >= deadline => {
                    let _ = child.kill();
                    child.wait()?;
                    return Ok(ExitStatus::from_raw(signal.as_raw()));
                }
                Some(_) => {}
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn start_session(
    settings: &Settings,
    prepare: impl FnOnce(&OsStr) -> io::Result<(ContextId, Kubeconfig)>,
    confirm: impl FnOnce(&ContextId) -> io::Result<bool>,
) -> io::Result<Option<ExitStatus>> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other("ctx requires an interactive terminal"));
    }

    let discovery = settings.discover()?;
    let sources = discovery.sources;
    let temporary = session_temp_dir()?;
    if discovery
        .roots
        .iter()
        .any(|root| temporary.starts_with(root))
    {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "session temporary directory overlaps a kubeconfig source location",
        ));
    }
    let (id, config) = prepare(&sources)?;
    if !confirm(&id)? {
        return Ok(None);
    }
    let interrupted = Arc::new(AtomicUsize::new(0));
    let register = |signal: Signal| {
        let raw = signal.as_raw();
        let id = flag::register_usize(raw, Arc::clone(&interrupted), raw as usize)?;
        Ok::<_, io::Error>(DropGuard::new(id, |id| {
            low_level::unregister(id);
        }))
    };
    let _hangup = register(Signal::HUP)?;
    let _terminate = register(Signal::TERM)?;
    let directory = tempfile::Builder::new()
        .prefix(PREFIX)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(temporary)?;
    let path = directory.path().join(CONFIG);
    let kubeconfig = env::join_paths([&path]).map_err(|_| {
        io::Error::new(
            ErrorKind::InvalidInput,
            "temporary directory cannot be used in KUBECONFIG",
        )
    })?;
    let fd = open_directory(directory.path())?;
    let shell = env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/sh".into());
    let shell = interactive_shell(&shell, directory.path(), &fd, &kubeconfig)?;
    let guard = create_file(&fd, GUARD)?;
    write_selection(&fd, sources, &id, &config, None)?;

    let status = wait_for_shell(shell, &interrupted);
    let cleanup = guard.lock().and_then(|()| directory.close());
    let status = status?;
    cleanup?;
    Ok(Some(status))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn nushell_restores_kubeconfig_with_an_interactive_startup_command() {
        let directory = tempfile::tempdir().unwrap();
        let fd = open_directory(directory.path()).unwrap();
        let kubeconfig = directory.path().join(CONFIG);
        let command = interactive_shell(
            OsStr::new("nu"),
            directory.path(),
            &fd,
            kubeconfig.as_os_str(),
        )
        .unwrap();
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args[0], "--execute");
        assert!(
            args[1]
                .to_string_lossy()
                .contains("$env.KUBECONFIG = $env.KSHIFT_KUBECONFIG")
        );
        assert_eq!(args[2], "-i");
        assert!(fs::read_dir(directory.path()).unwrap().next().is_none());
    }

    fn fixture_session() -> (tempfile::TempDir, Session) {
        let temporary = tempfile::tempdir().unwrap();
        let directory = open_directory(temporary.path()).unwrap();
        let guard = create_file(&directory, GUARD).unwrap();
        let sources = env::join_paths(["tests/fixtures/a.yaml", "tests/fixtures/b.yaml"]).unwrap();
        let config =
            Sources::for_source(&sources, Some(Path::new("tests/fixtures/a.yaml"))).unwrap();
        let id = config.identify("dev").unwrap();
        write_selection(&directory, sources, &id, &config.select(&id).unwrap(), None).unwrap();
        (temporary, Session { directory, guard })
    }

    #[test]
    fn failed_switch_removes_pending_files() {
        let (temporary, session) = fixture_session();
        let state = session.state().unwrap();
        let sources = Sources::load(&state.sources).unwrap();
        let next = sources.identify("staging").unwrap();
        let config_path = temporary.path().join(CONFIG);
        let original = fs::read(&config_path).unwrap();
        let lock_path = temporary.path().join(LOCK);
        fs::remove_file(&lock_path).unwrap();
        fs::create_dir(&lock_path).unwrap();

        assert!(
            write_selection(
                &session.directory,
                state.sources,
                &next,
                &sources.select(&next).unwrap(),
                Some(state.selected),
            )
            .is_err()
        );
        assert_eq!(fs::read(config_path).unwrap(), original);
        assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 3);
    }

    #[test]
    fn interrupted_switch_uses_the_previous_identity_until_the_config_is_replaced() {
        let (temporary, session) = fixture_session();
        let (previous, previous_namespace, sources) = session.active().unwrap();
        let old_identity = session.state().unwrap().selected;
        let config = Sources::load(&sources).unwrap();
        let next = config.identify("staging").unwrap();
        let current_path = temporary.path().join(CONFIG);
        let previous_path = temporary.path().join("previous.yaml");
        let pending_path = temporary.path().join("pending.yaml");

        fs::rename(&current_path, &previous_path).unwrap();
        write_selection(
            &session.directory,
            sources.clone(),
            &next,
            &config.select(&next).unwrap(),
            Some(old_identity),
        )
        .unwrap();
        fs::rename(&current_path, &pending_path).unwrap();
        fs::rename(&previous_path, &current_path).unwrap();

        assert_eq!(session.state().unwrap().selected.context(), next);
        assert_eq!(
            session.active().unwrap(),
            (previous, previous_namespace, sources.clone())
        );

        fs::rename(pending_path, current_path).unwrap();
        assert_eq!(
            session.active().unwrap(),
            (next, "monitoring".into(), sources)
        );
    }

    #[test]
    fn active_rejects_a_config_with_matching_inode_but_different_context() {
        let (temporary, session) = fixture_session();
        let config_path = temporary.path().join(CONFIG);
        let (_, _, sources) = session.active().unwrap();
        let config = Sources::load(&sources).unwrap();
        let next = config.identify("staging").unwrap();
        let next_config = config.select(&next).unwrap();
        let mut existing = File::create(&config_path).unwrap();
        serde_saphyr::to_io_writer(&mut existing, &next_config).unwrap();

        assert_eq!(
            session.active().unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn active_rejects_stale_inodes_and_corrupt_session_locks() {
        let (temporary, session) = fixture_session();
        let config_path = temporary.path().join(CONFIG);
        let old_path = temporary.path().join("original.yaml");
        fs::rename(&config_path, &old_path).unwrap();
        fs::copy(&old_path, &config_path).unwrap();
        assert_eq!(
            session.active().unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
        fs::rename(old_path, config_path).unwrap();
        assert_eq!(session.active().unwrap().0.name, "dev");

        fs::write(temporary.path().join(LOCK), b"[invalid").unwrap();
        assert_eq!(
            session.active().unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
    }
}
