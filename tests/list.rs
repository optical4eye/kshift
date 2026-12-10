use std::fs;
use std::path::Path;
use std::process::Command;

fn home() -> tempfile::TempDir {
    let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/.runtime");
    fs::create_dir_all(&runtime).unwrap();
    let home = tempfile::tempdir_in(runtime).unwrap();
    fs::create_dir_all(home.path().join(".config/kshift")).unwrap();
    home
}

fn write_context(path: &Path, name: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        format!("contexts: [{{name: {name}, context: {{cluster: {name}}}}}]\n"),
    )
    .unwrap();
}

fn list(home: &Path) -> Command {
    let mut cli = Command::new(env!("CARGO_BIN_EXE_kshift"));
    cli.arg("list")
        .env("HOME", home)
        .env_remove("KSHIFT_CONFIG")
        .env_remove("KSHIFT_SESSION")
        .env_remove("KUBECONFIG");
    cli
}

#[test]
fn configured_settings_path_overrides_the_default() {
    let home = home();
    let custom = home.path().join("custom");
    write_context(&custom.join("source.yaml"), "from-custom");
    write_context(&custom.join("ignored.yaml"), "excluded");
    fs::write(
        custom.join("settings.yaml"),
        "kubeconfig: {include: ['*.yaml'], exclude: [settings.yaml, ignored.yaml]}\n",
    )
    .unwrap();
    fs::write(
        home.path().join(".config/kshift/kshift.yaml"),
        "kubeconfig: {include: []}\n",
    )
    .unwrap();

    for path in [
        custom.join("settings.yaml"),
        "~/custom/settings.yaml".into(),
        "custom/settings.yaml".into(),
    ] {
        let output = list(home.path())
            .current_dir(home.path())
            .env("KSHIFT_CONFIG", path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("from-custom"));
        assert!(!stdout.contains("excluded"));
    }

    let output = list(home.path())
        .current_dir(home.path())
        .env("KSHIFT_CONFIG", "missing.yaml")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing.yaml"));

    let output = list(home.path()).env("KSHIFT_CONFIG", "").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("KSHIFT_CONFIG is empty"));
}

#[test]
fn completions_work_without_a_configuration() {
    let home = home();
    for (shell, check) in [
        (
            "bash",
            r#"source "$SCRIPT" &&
               COMP_WORDS=(kshift ctx development --so) &&
               COMP_CWORD=3 &&
               _kshift kshift --so development &&
               [[ "${COMPREPLY[*]}" == --source ]]"#,
        ),
        (
            "zsh",
            r#"autoload -Uz compinit && compinit -D && source "$SCRIPT" && [[ ${_comps[kshift]} == _kshift ]]"#,
        ),
        (
            "fish",
            r#"source "$SCRIPT"; and string match -q 'ctx*' (complete -C 'kshift c');
               and string match -q -- '--source*' (complete -C 'kshift ctx development --so')"#,
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_kshift"))
            .args(["completion", shell])
            .env("HOME", home.path())
            .env("KSHIFT_CONFIG", home.path().join("missing.yaml"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{shell}: {:?}", output);
        let script = String::from_utf8(output.stdout).unwrap();
        for word in ["kshift", "ctx", "list", "current", "completion", "source"] {
            assert!(script.contains(word), "{shell}: missing {word}");
        }
        let script_path = home.path().join("completion");
        fs::write(&script_path, script).unwrap();
        let checked = Command::new(shell)
            .args(["-c", check])
            .env("SCRIPT", script_path)
            .env("HOME", home.path())
            .env("ZDOTDIR", home.path())
            .env("XDG_CONFIG_HOME", home.path())
            .env_remove("BASH_ENV")
            .output()
            .unwrap();
        assert!(checked.status.success(), "{shell}: {:?}", checked);
    }
}

#[test]
fn nushell_completion_declares_commands_and_path_flags() {
    let home = home();
    let output = Command::new(env!("CARGO_BIN_EXE_kshift"))
        .args(["completion", "nushell"])
        .env("HOME", home.path())
        .env("KSHIFT_CONFIG", home.path().join("missing.yaml"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let script = String::from_utf8(output.stdout).unwrap();
    assert!(script.contains(r#"export extern "kshift ctx" ["#));
    assert!(script.contains(r#"name?: string@"nu-complete kshift contexts""#));
    assert!(script.contains("--source: path"));
    assert!(script.contains("export use completions *"));
}

#[cfg(target_os = "linux")]
#[test]
fn completions_offer_context_names_and_paths_in_their_respective_positions() {
    let home = home();
    let settings = home.path().join(".config/kshift/kshift.yaml");
    let source = home.path().join("candidate.yaml");
    write_context(&source, "staging-blue");
    write_context(&home.path().join("duplicate.yaml"), "staging-blue");
    write_context(&home.path().join("development.yaml"), "development");
    write_context(&home.path().join("foreign.yaml"), "foreign");
    fs::write(&settings, "kubeconfig: {include: [../../candidate.yaml, ../../duplicate.yaml, ../../development.yaml]}\n").unwrap();
    let bin = Path::new(env!("CARGO_BIN_EXE_kshift")).parent().unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin.to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    for (generator, shell, check) in [
        (
            "bash",
            "bash",
            r#"source completion.nu
               COMP_CWORD=2
               COMP_WORDS=(kshift ctx '')
               _kshift kshift '' ctx
               [[ "${COMPREPLY[*]}" == 'development staging-blue' ]] || exit 1
               COMP_WORDS=(kshift ctx stag)
               _kshift kshift stag ctx
               [[ "${COMPREPLY[*]}" == staging-blue ]] || exit 2
               COMP_WORDS=(kshift ctx cand)
               _kshift kshift cand ctx
               [[ ${#COMPREPLY[@]} == 0 ]] || exit 3
               COMP_CWORD=3
               COMP_WORDS=(kshift ctx --source cand)
               _kshift kshift cand --source
               [[ "${COMPREPLY[*]}" == candidate.yaml ]] || exit 4
               COMP_CWORD=4
               COMP_WORDS=(kshift ctx --source candidate.yaml stag)
               _kshift kshift stag candidate.yaml
               [[ ${#COMPREPLY[@]} == 0 ]]"#,
        ),
        (
            "fish",
            "fish",
            r#"source completion.nu
               test (count (complete -C 'kshift ctx stag')) -eq 1; or exit 1
               string match -q staging-blue (complete -C 'kshift ctx stag'); or exit 2
               test (count (complete -C 'kshift ctx cand')) -eq 0; or exit 3
               string match -q candidate.yaml (complete -C 'kshift ctx --source cand'); or exit 4
               test (count (complete -C 'kshift ctx --source candidate.yaml stag')) -eq 0"#,
        ),
        (
            "nushell",
            "nu",
            r#"use completion.nu *
               if ("kshift ctx stag" | commandline complete) != [staging-blue] { exit 1 }
               if ("kshift ctx cand" | commandline complete) != [] { exit 2 }
               if ("kshift ctx --source cand" | commandline complete) != [candidate.yaml] { exit 3 }
               if ("kshift ctx --source candidate.yaml stag" | commandline complete) != [] { exit 4 }"#,
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_kshift"))
            .args(["completion", generator])
            .output()
            .unwrap();
        assert!(output.status.success());
        fs::write(home.path().join("completion.nu"), output.stdout).unwrap();
        let mut command = Command::new(shell);
        if shell == "nu" {
            command.arg("--no-config-file");
        }
        let output = command
            .args(["-c", check])
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("PATH", &path)
            .env("KSHIFT_CONFIG", &settings)
            .env("KUBECONFIG", home.path().join("foreign.yaml"))
            .env_remove("KSHIFT_SESSION")
            .env_remove("BASH_ENV")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{shell}: {:?}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn zsh_tab_completes_the_command_in_a_terminal() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let home = home();
    let script_path = home.path().join("_kshift");
    write_context(&home.path().join("candidate.yaml"), "staging-blue");
    let settings = home.path().join("settings.yaml");
    fs::write(&settings, "kubeconfig: {include: [candidate.yaml]}\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_kshift"))
        .args(["completion", "zsh"])
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::write(&script_path, output.stdout).unwrap();

    let mut child = Command::new("timeout")
        .args(["15", "script", "-qefc", "exec zsh -fi", "/dev/null"])
        .env("HOME", home.path())
        .env("ZDOTDIR", home.path())
        .env("SHELL", "/bin/sh")
        .env("TERM", "xterm-256color")
        .env("NO_COLOR", "1")
        .env_remove("CLICOLOR_FORCE")
        .env("KSHIFT_BIN", env!("CARGO_BIN_EXE_kshift"))
        .env("KSHIFT_CONFIG", settings)
        .env_remove("KSHIFT_SESSION")
        .env("SCRIPT", script_path)
        .current_dir(home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    input
        .write_all(
            b"autoload -Uz compinit; compinit -D; source \"$SCRIPT\"; \
              export PATH=\"${KSHIFT_BIN:h}:$PATH\"; \
              kshift() { if [[ $1 == ctx ]]; then printf '%s:%s:%s:%s\\n' CHOICE \"${2-}\" \"${3-}\" \"${4-}\"; else \"$KSHIFT_BIN\" \"$@\"; fi; }; \
              bindkey -e; printf '%s%s\\n' COMPLETION _READY\r",
        )
        .unwrap();
    let mut transcript = String::new();
    while !transcript.contains("COMPLETION_READY") {
        assert_ne!(
            output.read_line(&mut transcript).unwrap(),
            0,
            "{transcript}"
        );
    }
    input.write_all(b"kshift compl\t--help\r").unwrap();
    while !transcript.contains("Usage: kshift completion <SHELL>") {
        assert_ne!(
            output.read_line(&mut transcript).unwrap(),
            0,
            "{transcript}"
        );
    }
    for (keys, marker) in [
        (b"kshift ctx stag\t\r".as_slice(), "CHOICE:staging-blue:"),
        (b"kshift ctx cand\t\r", "CHOICE:cand:"),
        (
            b"kshift ctx --source cand\t\r",
            "CHOICE:--source:candidate.yaml",
        ),
        (
            b"kshift ctx --source candidate.yaml stag\t\r",
            "CHOICE:--source:candidate.yaml:stag",
        ),
    ] {
        input.write_all(keys).unwrap();
        let start = transcript.len();
        while !transcript[start..].contains(marker) {
            assert_ne!(
                output.read_line(&mut transcript).unwrap(),
                0,
                "{transcript}"
            );
        }
    }
    input.write_all(b"exit\r").unwrap();
    drop(input);
    assert!(child.wait().unwrap().success(), "{transcript}");
}

#[test]
fn list_rejects_duplicate_definitions_and_multiple_documents_in_one_file() {
    let home = home();
    let config_dir = home.path().join(".config/kshift");
    let source = config_dir.join("source.yaml");
    fs::write(
        config_dir.join("kshift.yaml"),
        "kubeconfig: {include: [source.yaml]}\n",
    )
    .unwrap();

    for (yaml, expected) in [
        (
            "contexts: [{name: dup}, {name: dup}]\n",
            "duplicate context",
        ),
        (
            "clusters: [{name: dup}, {name: dup}]\n",
            "duplicate cluster",
        ),
        ("users: [{name: dup}, {name: dup}]\n", "duplicate user"),
        (
            "contexts: []\n---\nclusters: []\n",
            "expected one YAML document",
        ),
    ] {
        fs::write(&source, yaml).unwrap();
        let output = list(home.path()).output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(
            error.contains(expected) && error.contains("source.yaml"),
            "{error}"
        );
        assert_eq!(fs::read_to_string(&source).unwrap(), yaml);
    }
}

#[test]
fn malformed_yaml_diagnostics_omit_input_values() {
    let home = home();
    let config_dir = home.path().join(".config/kshift");
    let settings = config_dir.join("kshift.yaml");
    let source = config_dir.join("source.yaml");
    const MARKER: &str = "synthetic-credential-marker";
    fs::write(&settings, format!("groups: [{MARKER},\n")).unwrap();
    let output = list(home.path()).output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        error.contains("invalid YAML or settings") && !error.contains(MARKER),
        "{error}"
    );

    fs::write(&settings, "kubeconfig: {include: [source.yaml]}\n").unwrap();
    fs::write(&source, format!("users: [{{token: {MARKER}}},\n")).unwrap();
    let output = list(home.path()).output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        error.contains("invalid kubeconfig") && !error.contains(MARKER),
        "{error}"
    );
}

#[test]
fn settings_must_be_a_regular_file() {
    let home = home();
    fs::create_dir(home.path().join(".config/kshift/kshift.yaml")).unwrap();
    let output = list(home.path()).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("expected a regular file"));
}

#[test]
fn discovery_preserves_pattern_order_and_ignores_external_kubeconfig() {
    let home = home();
    let base = home.path().join(".config/kshift");
    let sources = home.path().join("sources");
    let foreign = home.path().join("foreign.yaml");
    for (path, name) in [
        ("priority.yaml", "shared"),
        ("b.yaml", "b"),
        ("a.yaml", "a"),
        ("nested/deep/c.yml", "c"),
        ("nested/deep/skip.yml", "skip"),
        ("nested/ignored.yaml", "ignored"),
    ] {
        write_context(&sources.join(path), name);
    }
    write_context(&foreign, "outside");
    write_context(&sources.join("duplicate.yaml"), "shared");
    fs::write(sources.join("broken.yaml"), "[").unwrap();
    std::os::unix::fs::symlink(&sources, sources.join("nested/cycle")).unwrap();
    std::os::unix::fs::symlink(sources.join("nested"), sources.join("alias")).unwrap();

    let conf = base.join("kshift.yaml");
    fs::write(
        &conf,
        r#"
kubeconfig:
  include:
    - ~/sources/priority.yaml
    - ../../sources/[a-b].yaml
    - ~/sources/?*.yaml
    - ~/sources/**/*.yml
    - ~/sources/a.yaml
  exclude:
    - ~/sources/broken.yaml
    - ~/sources/**/skip.yml
"#,
    )
    .unwrap();
    let mut cli = list(home.path());
    for override_path in [
        None,
        Some(foreign.as_path()),
        Some(sources.join("broken.yaml").as_path()),
    ] {
        if let Some(path) = override_path {
            cli.env("KUBECONFIG", path);
        }
        let output = cli.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let want = [
            ("shared", "priority.yaml"),
            ("a", "a.yaml"),
            ("b", "b.yaml"),
            ("shared", "duplicate.yaml"),
            ("c", "nested/deep/c.yml"),
        ]
        .map(|(name, file)| format!("{name}\t{}\n", sources.join(file).display()))
        .concat();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), want);
    }

    fs::write(
        &conf,
        "kubeconfig: {include: ['~/sources'], exclude: ['~/sources/broken.yaml']}",
    )
    .unwrap();
    let output = cli.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let contexts = String::from_utf8(output.stdout).unwrap();
    assert!(contexts.contains("shared\t"));
    assert!(!contexts.contains("ignored\t"));
    assert!(!contexts.contains("c\t"));
}

#[test]
fn yaml_defaults_empty_includes_and_errors_are_distinct() {
    let home = home();
    let base = home.path().join(".config/kshift");
    let conf = base.join("kshift.yaml");
    let fallback = home.path().join(".kube/config");
    write_context(&fallback, "default");
    write_context(&home.path().join(".kube/configs/staging.yml"), "staging");
    let mut cli = list(home.path());

    for settings in [None, Some("kubeconfig: {exclude: []}"), Some("groups: {}")] {
        if let Some(settings) = settings {
            fs::write(&conf, settings).unwrap();
        }
        let output = cli.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!(
                "default\t{}\nstaging\t{}\n",
                fallback.display(),
                home.path().join(".kube/configs/staging.yml").display()
            )
        );
    }
    for settings in [
        "kubeconfig: {include: []}",
        "kubeconfig: {include: ['missing/*.yaml']}",
    ] {
        fs::write(&conf, settings).unwrap();
        let output = cli.env("KUBECONFIG", &fallback).output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("no kubeconfig files found"));
    }
    for settings in [
        "[broken",
        "kubeconfig: {include: string}",
        "kubeconfig: {paths: []}",
        "other: []",
        "kubeconfig: {include: ['[broken.yaml']}",
        "groups: {production: {confirm: true}}",
        "groups: {production: {contexts: ['prod-*'], confirm: 'true'}}",
        "groups: {production: {contexts: ['[broken']}}",
    ] {
        fs::write(&conf, settings).unwrap();
        let output = cli.output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("invalid"));
    }
    fs::write(&conf, "kubeconfig: {include: ['broken.yaml']}").unwrap();
    fs::write(base.join("broken.yaml"), "[").unwrap();
    let output = cli.output().unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("invalid kubeconfig") && error.contains("broken.yaml"));
}
