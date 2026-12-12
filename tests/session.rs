use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;

const FIXTURES: [&str; 3] = [
    "tests/fixtures/a.yaml",
    "tests/fixtures/b.yaml",
    "tests/fixtures/auth/user.yaml",
];

fn settings(home: &Path) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let conf = home.join(".config/kshift");
    fs::create_dir_all(&conf).unwrap();
    let mut contents = String::from("kubeconfig:\n  include:\n");
    for path in FIXTURES {
        contents.push_str(&format!("    - {:?}\n", root.join(path)));
    }
    fs::write(conf.join("kshift.yaml"), contents).unwrap();
}

fn test_home() -> tempfile::TempDir {
    let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/.runtime");
    fs::create_dir_all(&runtime).unwrap();
    tempfile::tempdir_in(runtime).unwrap()
}

#[cfg(target_os = "linux")]
fn source_snapshot(root: &Path) -> Vec<u8> {
    let output = Command::new("bash")
        .args(["-ec", "find \"$1\" -exec stat -c '%n %F %a %u %g %y' {} + | sort; find \"$1\" -type f -exec sha256sum {} + | sort", "snapshot"])
        .arg(root.join("tests/fixtures"))
        .output()
        .unwrap();
    assert!(output.status.success());
    output.stdout
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_checks_sources_independently_without_side_effects() {
    let home = test_home();
    let root = home.path();
    let sources = root.join("tests/fixtures");
    let settings = root.join("settings.yaml");
    let temporary = root.join("tmp");
    fs::create_dir_all(&sources).unwrap();
    fs::create_dir(&temporary).unwrap();
    fs::write(
        &settings,
        "kubeconfig: {include: ['tests/fixtures/*.yaml']}",
    )
    .unwrap();
    let mut doctor = Command::new(env!("CARGO_BIN_EXE_kshift"));
    doctor
        .arg("doctor")
        .current_dir(&sources)
        .env("HOME", root)
        .env("TMPDIR", &temporary)
        .env("KSHIFT_CONFIG", &settings)
        .env_remove("KSHIFT_SESSION")
        .env("KUBECONFIG", root.join("foreign.yaml"));
    fs::write(root.join("foreign.yaml"), "invalid: [").unwrap();
    let mut run = |code| {
        let before = source_snapshot(root);
        let output = doctor.output().unwrap();
        assert_eq!(output.status.code(), Some(code), "{output:?}");
        assert_eq!(source_snapshot(root), before);
        assert!(fs::read_dir(&temporary).unwrap().next().is_none());
        assert!(output.stderr.is_empty());
        let report = String::from_utf8(output.stdout).unwrap();
        assert!(!report.contains("secret-marker"));
        report
    };
    let healthy = r#"
contexts: [{name: dev, context: {cluster: shared, user: shared}}]
clusters: [{name: shared, cluster: {server: 'https://fixture'}}]
users:
- name: shared
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1
      command: /usr/bin/touch
      args: [secret-marker]
"#;
    for path in ["one.yaml", "two.yaml"] {
        fs::write(sources.join(path), healthy).unwrap();
    }
    assert!(run(0).contains("Sources: 2  Contexts: 2  Errors: 0  Warnings: 0"));
    fs::write(sources.join("ca.pem"), "secret-marker").unwrap();
    fs::write(
        sources.join("one.yaml"),
        healthy.replace("server:", "certificate-authority: ca.pem, server:"),
    )
    .unwrap();
    assert!(run(2).contains("Cluster CA could not be inspected"));

    fs::write(sources.join("bad.yaml"), "token: [secret-marker").unwrap();
    fs::write(
        sources.join("missing.yaml"),
        "contexts:
- {name: dev, context: {cluster: shared}}
- {name: other, context: {cluster: local, user: shared}}
- {name: key, context: {cluster: local, user: local}}
clusters: [{name: local, cluster: {server: 'https://fixture'}}]
users: [{name: local, user: {client-key: missing.key}}]",
    )
    .unwrap();
    let report = run(1);
    for expected in [
        "invalid kubeconfig",
        "no usable cluster",
        "no usable user",
        "missing.key",
        "✓ \"dev\"",
        "Sources: 4  Contexts: 5  Errors: 4  Warnings: 1",
    ] {
        assert!(report.contains(expected), "{report}");
    }
}

#[test]
fn current_requires_an_active_session() {
    let home = test_home();
    settings(home.path());
    for args in [&["current"][..], &["current", "--show-path"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_kshift"))
            .args(args)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .env("HOME", home.path())
            .env("KUBECONFIG", FIXTURES[0])
            .env_remove("KSHIFT_CONFIG")
            .env_remove("KSHIFT_SESSION")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(output.stderr, b"kshift: no active kshift session\n");
    }
}

#[test]
fn ctx_requires_a_terminal() {
    let home = test_home();
    settings(home.path());
    for args in [
        &["ctx", "dev"][..],
        &["ctx", "--source", FIXTURES[0]],
        &["ctx"],
        &[],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_kshift"))
            .args(args)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .env("HOME", home.path())
            .env("KUBECONFIG", env::join_paths(FIXTURES).unwrap())
            .env_remove("KSHIFT_CONFIG")
            .env_remove("KSHIFT_SESSION")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("requires an interactive terminal")
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn picker_restores_the_terminal_after_cancel_and_before_launch() {
    use std::fs;
    use std::io::{BufReader, Read, Write};
    use std::path::Path;
    use std::process::Stdio;

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let originals = source_snapshot(root);
    let runtime = root.join("tests/.runtime");
    fs::create_dir_all(&runtime).unwrap();
    let home = tempfile::tempdir_in(runtime).unwrap();
    settings(home.path());
    let sessions = home.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    let foreign = home.path().join("foreign.yaml");
    fs::write(
        &foreign,
        "current-context: foreign\ncontexts: [{name: foreign, context: {cluster: foreign}}]\n",
    )
    .unwrap();
    fs::write(
        home.path().join(".bashrc"),
        concat!(
            "test \"$(stty -g)\" = \"$BEFORE\" || exit 42\n",
            "\"$KSHIFT_BIN\" current > \"$HOME/selected\" || exit 43\n",
            "printf 'kubeconfig: {include: []}\\n' > \"$HOME/.config/kshift/kshift.yaml\" || exit 46\n",
            "test \"$(\"$KSHIFT_BIN\" __complete-contexts)\" = $'dev\\nstaging' || exit 49\n",
            "\"$KSHIFT_BIN\" doctor > \"$HOME/report\"; test $? = 2 || exit 50\n",
            "grep -q 'Sources: 3  Contexts: 3  Errors: 0' \"$HOME/report\" || exit 51\n",
            "\"$KSHIFT_BIN\" ctx || exit 47\n",
            "\"$KSHIFT_BIN\" current > \"$HOME/after-cancel\" || exit 48\n",
            "\"$KSHIFT_BIN\" ctx || exit 44\n",
            "test \"$(stty -g)\" = \"$BEFORE\" || exit 45\n",
            "\"$KSHIFT_BIN\" current > \"$HOME/switched\"\n",
            "exit $?\n",
        ),
    )
    .unwrap();

    let mut child = Command::new("timeout")
        .args([
            "15",
            "script",
            "-qefc",
            concat!(
                "set -e; stty cols 80 rows 24; export BEFORE=$(stty -g); ",
                "\"$KSHIFT_BIN\" ctx; test \"$(stty -g)\" = \"$BEFORE\"; ",
                "test ! -e \"$HOME/selected\"; exec \"$KSHIFT_BIN\"",
            ),
            "/dev/null",
        ])
        .current_dir(root)
        .env("KUBECONFIG", foreign)
        .env("KSHIFT_BIN", env!("CARGO_BIN_EXE_kshift"))
        .env("HOME", home.path())
        .env("TMPDIR", &sessions)
        .env("SHELL", "/bin/bash")
        .env("TERM", "xterm-256color")
        .env_remove("KSHIFT_CONFIG")
        .env_remove("KSHIFT_SESSION")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut transcript = Vec::new();
    for (marker, keys) in [
        (" Quit", b"\x1b".as_slice()),
        (" Quit", b"DEV\r"),
        (" Quit", b"q"),
        ("No matching contexts", b"\x15"),
        ("Quit", b"/"),
        ("No matching contexts", b"\x1b"),
        ("Quit", b"\x1b"),
        (" Quit", b"\x1b[6~\x1b[5~\x1b[6~\r"),
    ] {
        let mut frame = Vec::new();
        while !frame.ends_with(marker.as_bytes()) {
            let mut byte = [0];
            stdout.read_exact(&mut byte).unwrap_or_else(|error| {
                panic!(
                    "picker did not render {marker:?}: {error}: {}",
                    String::from_utf8_lossy(&frame[frame.len().saturating_sub(2000)..])
                )
            });
            frame.push(byte[0]);
        }
        transcript.extend(frame);
        if marker == " Quit" {
            let screen = String::from_utf8_lossy(&transcript);
            assert!(!screen.contains("staging / monitoring"));
            assert!(!screen.contains("foreign"));
        }
        if !home.path().join("selected").exists() {
            assert!(fs::read_dir(&sessions).unwrap().next().is_none());
            assert_eq!(source_snapshot(root), originals);
        }
        child.stdin.as_mut().unwrap().write_all(keys).unwrap();
    }
    stdout.read_to_end(&mut transcript).unwrap();
    assert!(
        child.wait().unwrap().success(),
        "{}",
        String::from_utf8_lossy(&transcript)
    );
    assert_eq!(
        fs::read(home.path().join("selected")).unwrap(),
        b"dev\tdefault\n"
    );
    assert_eq!(
        fs::read(home.path().join("after-cancel")).unwrap(),
        b"dev\tdefault\n"
    );
    assert_eq!(
        fs::read(home.path().join("switched")).unwrap(),
        b"staging\tmonitoring\n"
    );
    assert!(fs::read_dir(&sessions).unwrap().next().is_none());
    assert_eq!(source_snapshot(root), originals);
}

#[cfg(target_os = "linux")]
fn start_shell(
    shell: &str,
    context: &str,
    home: &std::path::Path,
    temporary: &std::path::Path,
) -> std::process::Child {
    use std::process::Stdio;

    if !home.join(".config/kshift/kshift.yaml").exists() {
        settings(home);
    }
    Command::new("timeout")
        .args([
            "15",
            "script",
            "-qefc",
            concat!(
                "before=$(stty -g) || exit 98; ",
                "export SHELL=\"$TEST_SHELL\"; ",
                "if [ \"$TEST_CONTEXT\" = dev ]; then set -- --source \"$TEST_SOURCE_DIR/a.yaml\"; else set --; fi; ",
                "\"$KSHIFT_BIN\" ctx \"$TEST_CONTEXT\" \"$@\"; status=$?; ",
                "test \"$(stty -g)\" = \"$before\" || exit 99; exit \"$status\"",
            ),
            "/dev/null",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("KUBECONFIG", env::join_paths(FIXTURES).unwrap())
        .env("KSHIFT_BIN", env!("CARGO_BIN_EXE_kshift"))
        .env("TEST_CONTEXT", context)
        .env("TEST_SHELL", shell)
        .env(
            "TEST_SOURCE_DIR",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"),
        )
        .env("HOME", home)
        .env("TMPDIR", temporary)
        .env("HISTFILE", "/dev/null")
        .env("SHELL", "/bin/bash")
        .env("TERM", "dumb")
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("ZDOTDIR", home)
        .env("ENV", home.join(".shrc"))
        .env_remove("BASH_ENV")
        .env_remove("KSHIFT_CONFIG")
        .env_remove("KSHIFT_SESSION")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn groups_require_confirmation_from_the_picker_and_direct_cli() {
    use std::io::{BufReader, Read, Write};

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let originals = source_snapshot(root);
    let home = test_home();
    settings(home.path());
    let mut settings_file = fs::OpenOptions::new()
        .append(true)
        .open(home.path().join(".config/kshift/kshift.yaml"))
        .unwrap();
    writeln!(
        settings_file,
        r#"groups:
  z-open:
    description: private configuration notes
    contexts: ["staging", "stag*"]
  a-protected:
    confirm: true
    contexts: ["stag*", "stag?ng"]
  empty:
    contexts: ["missing-*"]"#
    )
    .unwrap();
    fs::write(
        home.path().join(".bashrc"),
        r#"set -e
stty cols 100 rows 24
cp "$KUBECONFIG" "$HOME/before"
cp "$KSHIFT_SESSION/session.lock" "$HOME/lock-before"
if "$KSHIFT_BIN" ctx staging </dev/null; then exit 31; fi
cmp "$HOME/before" "$KUBECONFIG"
cmp "$HOME/lock-before" "$KSHIFT_SESSION/session.lock"
"$KSHIFT_BIN" ctx
cmp "$HOME/before" "$KUBECONFIG"
cmp "$HOME/lock-before" "$KSHIFT_SESSION/session.lock"
printf 'PICKER_CANCELLED\n'
"$KSHIFT_BIN" ctx --source "$TEST_SOURCE_DIR/b.yaml"
cmp "$HOME/before" "$KUBECONFIG"
cmp "$HOME/lock-before" "$KSHIFT_SESSION/session.lock"
printf 'CLI_CANCELLED\n'
"$KSHIFT_BIN" ctx --source="$TEST_SOURCE_DIR/b.yaml"
test "$("$KSHIFT_BIN" current)" = $'staging\tmonitoring'
if "$KSHIFT_BIN" ctx --source "$TEST_SOURCE_DIR/a.yaml" 2>"$HOME/current-error"; then exit 32; fi
grep -q 'no current context is set' "$HOME/current-error"
test "$("$KSHIFT_BIN" current)" = $'staging\tmonitoring'
"$KSHIFT_BIN" ctx dev --source "$TEST_SOURCE_DIR/a.yaml"
"$KSHIFT_BIN" ctx
test "$("$KSHIFT_BIN" current)" = $'staging\tmonitoring'
printf 'SWITCH_CONFIRMED\n'
exit
"#,
    )
    .unwrap();

    let mut child = start_shell("/bin/bash", "dev", home.path(), home.path());
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut stdin = child.stdin.take().unwrap();
    let mut read_until = |marker: &str| {
        let mut frame = Vec::new();
        while !frame.ends_with(marker.as_bytes()) {
            let mut byte = [0];
            stdout.read_exact(&mut byte).unwrap_or_else(|error| {
                panic!(
                    "picker did not render {marker:?}: {error}: {}",
                    String::from_utf8_lossy(&frame)
                )
            });
            frame.push(byte[0]);
        }
        String::from_utf8_lossy(&frame).into_owned()
    };

    let initial = read_until(" Quit");
    assert!(initial.find("z-open").unwrap() < initial.find("a-protected").unwrap());
    assert!(initial.find("a-protected").unwrap() < initial.find("Other").unwrap());
    assert_eq!(initial.matches("staging").count(), 2);
    assert!(initial.contains("3/3"));
    assert!(initial.contains(" Fold"));
    assert!(!initial.contains("API Server"));
    assert!(!initial.contains("private configuration notes"));
    assert!(!initial.contains("empty"));

    // Fold from a child row, then type a multi-word query into the collapsed group.
    stdin.write_all(b"\x1b[5~\x1b[B ").unwrap();
    read_until("(1)");
    stdin.write_all(b"STG x").unwrap();
    read_until("No matching contexts");
    stdin.write_all(b"\x15").unwrap();
    read_until("▸ z-open");
    stdin.write_all(b"\x1b[5~\r\x1b[BSTG\t").unwrap();
    read_until("API Server");
    stdin.write_all(b"\t").unwrap();
    read_until("Details");
    stdin.write_all(b"\r").unwrap();
    let prompt = read_until("Cancel");
    assert!(prompt.contains("Confirm switch"));
    assert!(prompt.contains("staging"));
    stdin.write_all(b"\r\rq \t\x1b[BN\r").unwrap();
    read_until("Cancel");
    stdin.write_all(b"n\x15\x1b").unwrap();
    read_until("PICKER_CANCELLED");
    assert_eq!(source_snapshot(root), originals);
    read_until("Cancel");
    stdin.write_all(b"\x1b").unwrap();
    read_until("CLI_CANCELLED");
    assert_eq!(source_snapshot(root), originals);
    read_until("Cancel");
    stdin.write_all(b"y").unwrap();
    read_until(" Quit");
    stdin.write_all(b"ZOPEN\r").unwrap();
    read_until("Cancel");
    stdin.write_all(b"y").unwrap();
    read_until("SWITCH_CONFIRMED");

    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert_eq!(source_snapshot(root), originals);
    assert!(!fs::read_dir(home.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("kshift-")
    }));
}

#[cfg(target_os = "linux")]
#[test]
fn interactive_shells_load_the_session_and_allow_switching() {
    use std::fs;
    use std::io::Write;
    use std::path::Path;

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let originals = FIXTURES.map(|path| fs::read(root.join(path)).unwrap());
    let runtime = root.join("tests/.runtime");
    fs::create_dir_all(&runtime).unwrap();
    for (shell, startup_file) in [
        ("/bin/bash", ".bashrc"),
        ("/bin/zsh", "zsh config/.zshrc"),
        ("/bin/fish", ".config/fish/config.fish"),
        ("/bin/sh", ".shrc"),
    ] {
        let home = tempfile::tempdir_in(&runtime).unwrap();
        let startup = home.path().join(startup_file);
        fs::create_dir_all(startup.parent().unwrap()).unwrap();
        if shell == "/bin/zsh" {
            fs::write(
                home.path().join(".zshenv"),
                concat!(
                    "ZDOTDIR=\"$HOME/zsh config\"\n",
                    // Simulate the history paths from the macOS startup scripts.
                    "HISTFILE=\"$KSHIFT_SESSION/.zsh_history\"\n",
                    "SHELL_SESSION_HISTFILE_SHARED=\"$HISTFILE\"\n",
                ),
            )
            .unwrap();
        }
        let override_config = if shell == "/bin/fish" {
            "set -gx KUBECONFIG \"$HOME/foreign.yaml\""
        } else {
            "export KUBECONFIG=\"$HOME/foreign.yaml\""
        };
        fs::write(
            startup,
            format!(
                "printf '%s\\n' \"$KSHIFT_SESSION\" > \"$HOME/session\"\n{override_config}\n{}",
                if shell == "/bin/zsh" {
                    concat!(
                        "print -r -- \"$HISTFILE\" > \"$HOME/history-before-override\"\n",
                        "HISTFILE=\"$HOME/custom-history\"\n",
                        "SAVEHIST=10\n",
                    )
                } else {
                    ""
                }
            ),
        )
        .unwrap();
        fs::write(
            home.path().join("check-session"),
            r#"test -f "$KUBECONFIG" || exit 41
test "$KUBECONFIG" = "$KSHIFT_SESSION/kubeconfig.yaml" || exit 42
test -s "$HOME/session" || exit 43
"$KSHIFT_BIN" current > "$HOME/before" || exit 44
"$KSHIFT_BIN" ctx staging || exit 45
"$KSHIFT_BIN" current > "$HOME/switched" || exit 46
exit 0
"#,
        )
        .unwrap();

        let mut child = start_shell(shell, "dev", home.path(), home.path());
        let mut stdin = child.stdin.take().unwrap();
        if shell == "/bin/zsh" {
            stdin
                .write_all(b"test \"$SHELL_SESSION_HISTFILE_SHARED\" = \"$HISTFILE\" || exit 47\n")
                .unwrap();
        }
        let source = if shell == "/bin/sh" { "." } else { "source" };
        stdin
            .write_all(format!("{source} \"$HOME/check-session\"; exit\n").as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{shell}: {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let read = |file| fs::read(home.path().join(file)).unwrap();
        if shell == "/bin/zsh" {
            assert_eq!(
                read("history-before-override"),
                format!(
                    "{}\n",
                    home.path().join("zsh config/.zsh_history").display()
                )
                .as_bytes()
            );
            assert!(String::from_utf8_lossy(&read("custom-history")).contains("check-session"));
        }
        assert_eq!(read("before"), b"dev\tdefault\n", "{shell}");
        assert_eq!(read("switched"), b"staging\tmonitoring\n", "{shell}");
        let session = String::from_utf8(read("session")).unwrap();
        let session = Path::new(session.trim());
        assert!(session.starts_with(home.path()), "{shell}");
        assert!(!session.exists(), "{shell}");
        assert_eq!(
            originals,
            FIXTURES.map(|path| fs::read(root.join(path)).unwrap()),
            "{shell}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn nushell_loads_its_profile_and_keeps_the_session_isolated() {
    use std::io::Write;

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let originals = source_snapshot(root);
    let home = test_home();
    let config = home.path().join(".config/nushell");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.nu"),
        r#"$env.KUBECONFIG = 'foreign.yaml'
$env.KSHIFT_TEST_PROFILE = 'loaded'
"#,
    )
    .unwrap();
    let check = home.path().join("check-session.nu");
    fs::write(
        &check,
        r#"if ($env.KSHIFT_TEST_PROFILE? != 'loaded') { exit 41 }
if ($env.KUBECONFIG != ($env.KSHIFT_SESSION | path join 'kubeconfig.yaml')) { exit 42 }
if ('KSHIFT_KUBECONFIG' in $env) { exit 43 }
if ((^$env.KSHIFT_BIN current | str trim) != ('dev' + (char tab) + 'default')) { exit 44 }
^$env.KSHIFT_BIN ctx staging
if ((^$env.KSHIFT_BIN current | str trim) != ('staging' + (char tab) + 'monitoring')) { exit 45 }
$env.KSHIFT_SESSION | save --force ($env.HOME | path join 'session')
exit 0
"#,
    )
    .unwrap();
    let mut child = start_shell("nu", "dev", home.path(), home.path());
    writeln!(child.stdin.take().unwrap(), "source {check:?}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let session = fs::read_to_string(home.path().join("session")).unwrap();
    let session = Path::new(session.trim());
    assert!(session.starts_with(home.path()));
    assert!(!session.exists());
    assert_eq!(source_snapshot(root), originals);
}

#[cfg(target_os = "linux")]
#[test]
fn terminating_the_session_process_removes_its_private_kubeconfig() {
    use std::io::{BufRead, BufReader};

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let originals = source_snapshot(root);
    for (signal, code) in [("-HUP", 129), ("-TERM", 143)] {
        let home = test_home();
        fs::write(
            home.path().join(".bashrc"),
            r#"test -f "$KUBECONFIG" || exit 41
printf '%s\n' "$KSHIFT_SESSION" > "$HOME/session"
printf '\nKSHIFT_READY %s\n' "$PPID"
"#,
        )
        .unwrap();
        let mut child = start_shell("/bin/bash", "dev", home.path(), home.path());
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let pid = (&mut stdout)
            .lines()
            .map_while(Result::ok)
            .find_map(|line| line.strip_prefix("KSHIFT_READY ")?.parse::<u32>().ok())
            .expect("kshift shell did not start");
        let session = fs::read_to_string(home.path().join("session")).unwrap();
        let session = Path::new(session.trim());
        assert!(session.starts_with(home.path()));
        assert!(session.join("kubeconfig.yaml").is_file());
        assert!(
            Command::new("kill")
                .args([signal, &pid.to_string()])
                .status()
                .unwrap()
                .success()
        );
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(code));
        assert!(!session.exists());
        assert_eq!(source_snapshot(root), originals);
    }
}

#[test]
fn namespace_overrides_are_rejected() {
    let home = test_home();
    for (args, expected) in [
        (&["ns", "monitoring"][..], "unrecognized subcommand 'ns'"),
        (
            &["ctx", "dev", "-n", "monitoring"][..],
            "unexpected argument '-n'",
        ),
        (
            &["ctx", "--namespace", "monitoring"][..],
            "unexpected argument '--namespace'",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_kshift"))
            .args(args)
            .env("HOME", home.path())
            .env_remove("KSHIFT_CONFIG")
            .env_remove("KSHIFT_SESSION")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn session_refuses_temporary_writes_inside_source_directories() {
    use std::io::Write;
    use std::os::unix::fs::symlink;

    let home = test_home();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    settings(home.path());
    let alias = home.path().join("alias.yaml");
    symlink(fixtures.join("a.yaml"), &alias).unwrap();
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(home.path().join(".config/kshift/kshift.yaml"))
            .unwrap(),
        "    - {alias:?}"
    )
    .unwrap();
    for temporary in [fixtures.as_path(), home.path()] {
        let output = start_shell("/bin/bash", "dev", home.path(), temporary)
            .wait_with_output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains("overlaps a kubeconfig source location")
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn session_requires_protection_against_renaming_its_temporary_path() {
    use std::os::unix::fs::PermissionsExt;

    let home = test_home();
    let shared = home.path().join("shared");
    let private = shared.join("private");
    fs::create_dir_all(&private).unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        home.path().join(".bashrc"),
        "touch \"$HOME/started\"\nexit\n",
    )
    .unwrap();

    for mode in [0o770, 0o777] {
        fs::set_permissions(&shared, fs::Permissions::from_mode(mode)).unwrap();
        for temporary in [&shared, &private] {
            let output = start_shell("/bin/bash", "dev", home.path(), temporary)
                .wait_with_output()
                .unwrap();
            assert!(!output.status.success());
            assert!(
                String::from_utf8_lossy(&output.stdout)
                    .contains("unsafe session temporary directory component")
            );
            assert!(!home.path().join("started").exists());
            assert_eq!(fs::read_dir(&shared).unwrap().count(), 1);
            assert!(fs::read_dir(&private).unwrap().next().is_none());
        }
    }

    fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
    let output = start_shell("/bin/bash", "dev", home.path(), &shared)
        .wait_with_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(home.path().join("started").exists());
    assert_eq!(fs::read_dir(&shared).unwrap().count(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn bash_session_preserves_source_auth_and_paths() {
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use kube::config::Kubeconfig;

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let originals = FIXTURES.map(|path| fs::read(root.join(path)).unwrap());
    let runtime = root.join("tests/.runtime");
    fs::create_dir_all(&runtime).unwrap();
    let home = tempfile::tempdir_in(runtime).unwrap();
    let plugin = root.join("tests/fixtures/auth/plugins/fixture-login");
    assert_ne!(
        fs::metadata(&plugin).unwrap().permissions().mode() & 0o111,
        0
    );
    let reference = Kubeconfig::from_yaml(std::str::from_utf8(&originals[0]).unwrap()).unwrap();

    let mut child = start_shell("/bin/bash", "dev", home.path(), home.path());
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"set -e
"$KSHIFT_BIN" current > "$HOME/current"
printf '%s\n' "$KUBECONFIG" > "$HOME/path"
stat -c '%a' "$KSHIFT_SESSION" "$KUBECONFIG" "$KSHIFT_SESSION/session.lock" > "$HOME/modes"
cp "$KUBECONFIG" "$HOME/snapshot"
exit 23
"#,
        )
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(23),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );

    assert_eq!(
        fs::read(home.path().join("current")).unwrap(),
        b"dev\tdefault\n"
    );
    assert_eq!(
        fs::read(home.path().join("modes")).unwrap(),
        b"700\n600\n600\n"
    );
    let path = fs::read_to_string(home.path().join("path")).unwrap();
    let session = Path::new(path.trim());
    assert!(session.starts_with(home.path()));
    assert!(!session.parent().unwrap().exists());
    assert_eq!(
        originals,
        FIXTURES.map(|path| fs::read(root.join(path)).unwrap())
    );

    let snapshot = fs::read_to_string(home.path().join("snapshot")).unwrap();
    let config = Kubeconfig::from_yaml(&snapshot).unwrap();
    assert_eq!(config.contexts.len(), 1);
    assert_eq!(config.clusters.len(), 1);
    assert_eq!(config.auth_infos.len(), 1);
    assert_eq!(config.current_context.as_deref(), Some("dev"));
    let context = config.contexts[0].context.as_ref().unwrap();
    let reference_context = reference.contexts[0].context.as_ref().unwrap();
    assert_eq!(context.cluster, reference_context.cluster);
    assert_eq!(context.user, reference_context.user);
    assert_eq!(context.namespace, reference_context.namespace);
    let cluster = config.clusters[0].cluster.as_ref().unwrap();
    let reference_cluster = reference.clusters[0].cluster.as_ref().unwrap();
    assert_eq!(cluster.server, reference_cluster.server);
    let cluster_source = root.join(FIXTURES[0]);
    let reference_ca = cluster_source
        .parent()
        .unwrap()
        .join(reference_cluster.certificate_authority.as_deref().unwrap());
    assert_eq!(
        Path::new(cluster.certificate_authority.as_deref().unwrap()),
        reference_ca
    );
    let user = config.auth_infos[0].auth_info.as_ref().unwrap();
    assert_eq!(
        Path::new(user.client_key.as_deref().unwrap()),
        root.join("tests/fixtures/auth/keys/fixture.key")
    );
    assert_eq!(
        Path::new(user.token_file.as_deref().unwrap()),
        root.join("tests/fixtures/auth/token.txt")
    );
    assert!(user.other.contains_key("x-fixture-field"));
    let exec = user.exec.as_ref().unwrap();
    assert_eq!(Path::new(exec.command.as_deref().unwrap()), plugin);
    assert_eq!(exec.args.as_deref().unwrap(), ["--fixture"]);
    assert!(!home.path().join("fixture-login-invoked").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn context_switches_stay_in_the_active_session() {
    use std::fs;
    use std::io::Write;
    use std::path::Path;

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let runtime = root.join("tests/.runtime");
    fs::create_dir_all(&runtime).unwrap();
    let home = tempfile::tempdir_in(runtime).unwrap();
    let outside = home.path().join("outside.yaml");
    let original = fs::read(root.join(FIXTURES[1])).unwrap();
    fs::write(&outside, &original).unwrap();

    let mut first = start_shell("/bin/bash", "dev", home.path(), home.path());
    let mut second = start_shell("/bin/bash", "dev", home.path(), home.path());
    second
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"set -e
printf '%s\n' "$KUBECONFIG" > "$HOME/second-path"
"$KSHIFT_BIN" current > "$HOME/second-before"
touch "$HOME/second-ready"
until [ -f "$HOME/first-updated" ]; do sleep 0.02; done
"$KSHIFT_BIN" current > "$HOME/second-after"
exit
"#,
        )
        .unwrap();
    first
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"set -e
cd "$HOME"
source_dir="$TEST_SOURCE_DIR"
snapshot_sources() {
    find "$source_dir" -exec stat -c '%n %F %a %u %g %y' {} + | sort
    find "$source_dir" -type f -exec sha256sum {} + | sort
}
snapshot_sources > source-baseline
printf '%s\n' "$KUBECONFIG" > first-path
"$KSHIFT_BIN" list > contexts
snapshot_sources > source-after
cmp source-baseline source-after
if "$KSHIFT_BIN" ctx missing; then exit 90; fi
if "$KSHIFT_BIN" ctx dev </dev/null; then exit 95; fi
if "$KSHIFT_BIN" ctx --source "$HOME/outside.yaml" 2> outside-error; then exit 97; fi
grep -Fq 'is not a discovered source' outside-error
test "$("$KSHIFT_BIN" current)" = $'dev\tdefault'
snapshot_sources > source-after
cmp source-baseline source-after
"$KSHIFT_BIN" ctx dev --source "$TEST_SOURCE_DIR/b.yaml" </dev/null
grep -Fq '127.0.0.1:26443' "$KUBECONFIG"
if grep -Fq '127.0.0.1:16443' "$KUBECONFIG"; then
    echo 'previous cluster address remains in the session kubeconfig' >&2
    exit 1
fi
until [ -f second-ready ]; do sleep 0.02; done
inode=$(stat -c '%i' "$KUBECONFIG")
"$KSHIFT_BIN" ctx staging </dev/null
snapshot_sources > source-after
cmp source-baseline source-after
test "$inode" != "$(stat -c '%i' "$KUBECONFIG")"
test "$(cat first-path)" = "$KUBECONFIG"
"$KSHIFT_BIN" current > first-switched
test "$(KUBECONFIG="$HOME/outside.yaml" "$KSHIFT_BIN" current)" = $'staging\tmonitoring'
KUBECONFIG="$HOME/outside.yaml" "$KSHIFT_BIN" current --show-path > reported-path
cmp first-path reported-path
ln -s "$KSHIFT_SESSION" "$HOME/kshift-link"
if KSHIFT_SESSION="$HOME/kshift-link/." KUBECONFIG="$HOME/kshift-link/./kubeconfig.yaml" "$KSHIFT_BIN" ctx dev --source "$TEST_SOURCE_DIR/a.yaml"; then exit 93; fi
mv "$KUBECONFIG" "$KUBECONFIG.backup"
ln -s "$HOME/outside.yaml" "$KUBECONFIG"
if "$KSHIFT_BIN" ctx dev --source "$TEST_SOURCE_DIR/a.yaml"; then exit 92; fi
if "$KSHIFT_BIN" current; then exit 94; fi
if "$KSHIFT_BIN" current --show-path > rejected-path; then exit 96; fi
test ! -s rejected-path
test -L "$KUBECONFIG"
touch first-updated
exit
"#,
        )
        .unwrap();

    for shell in [first, second] {
        let output = shell.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let read = |name| fs::read(home.path().join(name)).unwrap();
    assert_ne!(read("first-path"), read("second-path"));
    assert_eq!(read("first-switched"), b"staging\tmonitoring\n");
    assert_eq!(read("second-before"), b"dev\tdefault\n");
    assert_eq!(read("second-after"), read("second-before"));
    assert_eq!(read("outside.yaml"), original);
    assert_eq!(source_snapshot(root), read("source-baseline"));
    assert_eq!(
        String::from_utf8(read("contexts")).unwrap(),
        format!(
            "dev\t{}\ndev\t{}\nstaging\t{}\n",
            root.join(FIXTURES[0]).display(),
            root.join(FIXTURES[1]).display(),
            root.join(FIXTURES[1]).display()
        )
    );
}

#[cfg(target_os = "linux")]
#[test]
fn concurrent_switches_keep_one_session_consistent() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let originals = source_snapshot(root);
    let home = test_home();
    let sessions = home.path().join("sessions");
    fs::create_dir(&sessions).unwrap();
    fs::write(
        home.path().join(".bashrc"),
        r#"set -e
original_path=$KUBECONFIG
(
    for ((attempt=0; attempt<12; attempt++)); do
        "$KSHIFT_BIN" ctx staging </dev/null
    done
) &
staging_writer=$!
(
    for ((attempt=0; attempt<12; attempt++)); do
        "$KSHIFT_BIN" ctx dev --source "$TEST_SOURCE_DIR/a.yaml" </dev/null
    done
) &
dev_writer=$!
for ((attempt=0; attempt<32; attempt++)); do
    current=$("$KSHIFT_BIN" current)
    case "$current" in
        $'dev\tdefault'|$'staging\tmonitoring') ;;
        *) printf 'Unexpected active context: %s\n' "$current"; exit 91 ;;
    esac
done
wait "$staging_writer"
wait "$dev_writer"
test "$KUBECONFIG" = "$original_path"
test "$(ls -A "$KSHIFT_SESSION")" = $'bashrc\nkubeconfig.yaml\nsession.guard\nsession.lock'
"$KSHIFT_BIN" ctx staging </dev/null
test "$("$KSHIFT_BIN" current)" = $'staging\tmonitoring'
exit
"#,
    )
    .unwrap();

    let output = start_shell("/bin/bash", "dev", home.path(), &sessions)
        .wait_with_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(fs::read_dir(sessions).unwrap().next().is_none());
    assert_eq!(source_snapshot(root), originals);
}
