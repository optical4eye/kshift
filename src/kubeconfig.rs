use std::collections::HashSet;
use std::env;
use std::ffi::OsStr;
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf, absolute};

use kube::config::{Kubeconfig, NamedAuthInfo, NamedCluster, NamedContext};
use rustix::fs::{Mode, OFlags, open};
use serde::Deserialize;
use serde::de::{Deserializer, Visitor};

use crate::certificates::{Certificates, Status, inspect, inspect_oidc_exec};
use crate::config::read_regular_file;

struct Source {
    path: PathBuf,
    config: Kubeconfig,
    empty_keys: HashSet<String>,
}

#[derive(Deserialize)]
struct KeyPresence {
    #[serde(default)]
    users: Vec<KeyUser>,
}

#[derive(Deserialize)]
struct KeyUser {
    name: String,
    user: Option<UserKey>,
}

#[derive(Deserialize)]
struct UserKey {
    #[serde(default, rename = "client-key-data", deserialize_with = "has_key_data")]
    embedded: bool,
}

fn has_key_data<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    struct KeyData;
    impl<'de> Visitor<'de> for KeyData {
        type Value = bool;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("client key data")
        }

        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<bool, E> {
            Ok(!value.is_empty())
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<bool, E> {
            Ok(false)
        }

        fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<bool, D::Error> {
            deserializer.deserialize_str(self)
        }
    }
    deserializer.deserialize_option(KeyData)
}

fn load_sources(sources: &OsStr) -> io::Result<Vec<Source>> {
    let mut configs = Vec::new();

    for path in env::split_paths(sources).filter(|path| !path.as_os_str().is_empty()) {
        let contents = match read_regular_file(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("cannot read kubeconfig {path:?}"),
                ));
            }
        };
        let mut documents = serde_saphyr::from_multiple::<Kubeconfig>(&contents).map_err(|_| {
            io::Error::new(
                ErrorKind::InvalidData,
                format!("invalid kubeconfig {path:?}"),
            )
        })?;
        if documents.len() > 1 {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("expected one YAML document in kubeconfig {path:?}"),
            ));
        }
        let config = documents.pop().unwrap_or_default();
        let mut empty_keys = HashSet::new();
        if config.auth_infos.iter().any(|entry| {
            entry
                .auth_info
                .as_ref()
                .is_some_and(|user| user.client_key.is_some() && user.client_key_data.is_some())
        }) {
            // Inspect presence without exposing or duplicating the parsed secret.
            let presence: KeyPresence = serde_saphyr::from_str(&contents).map_err(|_| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    format!("invalid client key data in {path:?}"),
                )
            })?;
            empty_keys.extend(
                presence.users.into_iter().filter_map(|entry| {
                    entry.user.filter(|user| !user.embedded).map(|_| entry.name)
                }),
            );
        }
        configs.push(Source {
            path,
            config,
            empty_keys,
        });
    }

    if configs.is_empty() {
        return Err(io::Error::new(
            ErrorKind::NotFound,
            "no kubeconfig files found. Check kubeconfig.include in kshift.yaml",
        ));
    }
    Ok(configs)
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ContextId {
    pub source: PathBuf,
    pub name: String,
}

pub(crate) struct ContextSummary {
    pub(crate) id: ContextId,
}

pub(crate) struct Sources(Vec<Source>);

pub(crate) struct ResolvedContext<'a> {
    pub(crate) context: &'a NamedContext,
    pub(crate) cluster: &'a NamedCluster,
    pub(crate) user: Option<&'a NamedAuthInfo>,
    empty_client_key: bool,
}

impl Sources {
    pub(crate) fn for_source(sources: &OsStr, source: Option<&Path>) -> io::Result<Self> {
        let Some(source) = source else {
            return Self::load(sources);
        };
        let actual = source.canonicalize()?;
        let path = env::split_paths(sources)
            .find(|path| path == source || path.canonicalize().is_ok_and(|path| path == actual))
            .ok_or_else(|| {
                io::Error::new(
                    ErrorKind::NotFound,
                    format!("kubeconfig {source:?} is not a discovered source"),
                )
            })?;
        let declared = env::join_paths([path]).map_err(io::Error::other)?;
        Self::load(&declared)
    }

    pub(crate) fn load(sources: &OsStr) -> io::Result<Self> {
        let sources = load_sources(sources)?;
        for Source { path, config, .. } in &sources {
            check_names(
                path,
                "context",
                config.contexts.iter().map(|entry| entry.name.as_str()),
            )?;
            check_names(
                path,
                "cluster",
                config.clusters.iter().map(|entry| entry.name.as_str()),
            )?;
            check_names(
                path,
                "user",
                config.auth_infos.iter().map(|entry| entry.name.as_str()),
            )?;
        }
        Ok(Self(sources))
    }

    pub(crate) fn contexts(&self) -> Vec<ContextSummary> {
        self.0
            .iter()
            .flat_map(|Source { path, config, .. }| {
                config.contexts.iter().map(|entry| ContextSummary {
                    id: ContextId {
                        source: path.clone(),
                        name: entry.name.clone(),
                    },
                })
            })
            .collect()
    }

    pub(crate) fn identify(&self, name: &str) -> io::Result<ContextId> {
        let mut matches = self
            .0
            .iter()
            .filter(|Source { config, .. }| config.contexts.iter().any(|entry| entry.name == name));
        let first = matches.next().ok_or_else(|| {
            io::Error::new(
                ErrorKind::NotFound,
                format!("context {name:?} not found in the selected sources"),
            )
        })?;
        let others: Vec<_> = matches.map(|source| format!("{:?}", source.path)).collect();
        if !others.is_empty() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                format!(
                    "context {name:?} is ambiguous; use --source. Matches: {:?}, {}",
                    first.path,
                    others.join(", ")
                ),
            ));
        }
        Ok(ContextId {
            source: first.path.clone(),
            name: name.into(),
        })
    }

    pub(crate) fn identify_current(&self) -> io::Result<ContextId> {
        let [source] = self.0.as_slice() else {
            return Err(io::Error::other("expected exactly one kubeconfig source"));
        };
        let (name, _) = current_selection(&source.config).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("invalid current-context in {:?}: {error}", source.path),
            )
        })?;
        Ok(ContextId {
            source: source.path.clone(),
            name: name.into(),
        })
    }

    pub(crate) fn resolve(&self, id: &ContextId) -> io::Result<ResolvedContext<'_>> {
        let source = self
            .0
            .iter()
            .find(|source| source.path == id.source)
            .ok_or_else(|| {
                io::Error::new(
                    ErrorKind::NotFound,
                    format!("kubeconfig source {:?} is unavailable", id.source),
                )
            })?;
        let error = |kind, name: &str| {
            io::Error::new(
                ErrorKind::InvalidData,
                format!(
                    "context {:?} in {:?} has no usable {kind} {name:?} in that source",
                    id.name, id.source
                ),
            )
        };
        let context = source
            .config
            .contexts
            .iter()
            .find(|entry| entry.name == id.name && entry.context.is_some())
            .ok_or_else(|| error("context", &id.name))?;
        let definition = context.context.as_ref().unwrap();
        let cluster = source
            .config
            .clusters
            .iter()
            .find(|entry| {
                !definition.cluster.is_empty()
                    && entry.name == definition.cluster
                    && entry
                        .cluster
                        .as_ref()
                        .and_then(|cluster| cluster.server.as_deref())
                        .is_some_and(|server| !server.is_empty())
            })
            .ok_or_else(|| error("cluster", &definition.cluster))?;
        let user = definition
            .user
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(|name| {
                source
                    .config
                    .auth_infos
                    .iter()
                    .find(|entry| entry.name == name && entry.auth_info.is_some())
                    .ok_or_else(|| error("user", name))
            })
            .transpose()?;
        Ok(ResolvedContext {
            context,
            cluster,
            user,
            empty_client_key: user.is_some_and(|user| source.empty_keys.contains(&user.name)),
        })
    }

    pub(crate) fn select(&self, id: &ContextId) -> io::Result<Kubeconfig> {
        self.resolve(id)?.isolated_config(id)
    }
}

impl ResolvedContext<'_> {
    pub(crate) fn isolated_config(&self, id: &ContextId) -> io::Result<Kubeconfig> {
        let mut config = Kubeconfig {
            api_version: Some("v1".into()),
            kind: Some("Config".into()),
            current_context: Some(id.name.clone()),
            contexts: vec![self.context.clone()],
            clusters: vec![self.cluster.clone()],
            auth_infos: self.user.into_iter().cloned().collect(),
            ..Kubeconfig::default()
        };
        resolve_paths(&mut config, &absolute(&id.source)?, self.empty_client_key)?;
        Ok(config)
    }
}

fn check_names<'a>(
    path: &Path,
    kind: &str,
    names: impl Iterator<Item = &'a str>,
) -> io::Result<()> {
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(name) {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("duplicate {kind} {name:?} in {path:?}"),
            ));
        }
    }
    Ok(())
}

impl ResolvedContext<'_> {
    pub(crate) fn certificates(&self, source: &Path, now: i64) -> [Status; 3] {
        let cluster = self.cluster.cluster.as_ref();
        let user = self.user.and_then(|entry| entry.auth_info.as_ref());
        let cluster_source = Some(source);
        let user_source = Some(source);
        let cluster_ca = cluster.map_or(Status::NotConfigured, |cluster| {
            inspect(
                cluster.certificate_authority_data.as_deref(),
                cluster.certificate_authority.as_deref(),
                cluster_source,
                now,
                Certificates::Bundle,
            )
        });
        let (oidc_ca, client) =
            user.map_or((Status::NotConfigured, Status::NotConfigured), |user| {
                let oidc_ca = match user
                    .auth_provider
                    .as_ref()
                    .filter(|provider| provider.name == "oidc")
                {
                    Some(provider) => inspect(
                        provider
                            .config
                            .get("idp-certificate-authority-data")
                            .map(String::as_str),
                        provider
                            .config
                            .get("idp-certificate-authority")
                            .map(String::as_str),
                        user_source,
                        now,
                        Certificates::Bundle,
                    ),
                    None => user.exec.as_ref().map_or(Status::NotConfigured, |exec| {
                        inspect_oidc_exec(
                            exec.command.as_deref(),
                            exec.args.as_deref().unwrap_or_default(),
                            now,
                        )
                    }),
                };
                let client = inspect(
                    user.client_certificate_data.as_deref(),
                    user.client_certificate.as_deref(),
                    user_source,
                    now,
                    Certificates::Leaf,
                );
                (oidc_ca, client)
            });
        [cluster_ca, oidc_ca, client]
    }
}

pub(crate) fn list_contexts(sources: &OsStr, output: &mut impl Write) -> io::Result<()> {
    for context in Sources::load(sources)?.contexts() {
        writeln!(
            output,
            "{}\t{}",
            context.id.name.escape_debug(),
            context.id.source.to_string_lossy().escape_debug()
        )?;
    }
    Ok(())
}

fn resolve_paths(config: &mut Kubeconfig, source: &Path, empty_client_key: bool) -> io::Result<()> {
    let base = source.parent().unwrap_or_else(|| Path::new("/"));
    let resolve = |value: &mut String| -> io::Result<()> {
        if !value.is_empty() && Path::new(value).is_relative() {
            let mut path = PathBuf::new();
            for component in base.join(value.as_str()).components() {
                if component == Component::ParentDir {
                    path.pop();
                } else {
                    path.push(component.as_os_str());
                }
            }
            *value = path.into_os_string().into_string().map_err(|_| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    format!("cannot relocate a path from {source:?} as UTF-8"),
                )
            })?;
        }
        Ok(())
    };
    let file = |path: &mut String, required: bool| -> io::Result<()> {
        resolve(path)?;
        if required && !path.is_empty() {
            let handle = open(
                path.as_str(),
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .map_err(|error| {
                io::Error::new(
                    io::Error::from(error).kind(),
                    format!(
                        "cannot access kubeconfig file reference {path:?} in {source:?}: {error}"
                    ),
                )
            })?;
            if !std::fs::File::from(handle).metadata()?.is_file() {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    format!(
                        "kubeconfig file reference {path:?} in {source:?} is not a regular file"
                    ),
                ));
            }
        }
        Ok(())
    };

    for cluster in config
        .clusters
        .iter_mut()
        .filter_map(|entry| entry.cluster.as_mut())
    {
        if let Some(path) = cluster.certificate_authority.as_mut() {
            file(
                path,
                cluster
                    .certificate_authority_data
                    .as_deref()
                    .is_none_or(str::is_empty),
            )?;
        }
    }
    for user in config
        .auth_infos
        .iter_mut()
        .filter_map(|entry| entry.auth_info.as_mut())
    {
        for (path, required) in [
            (
                &mut user.client_certificate,
                user.client_certificate_data
                    .as_deref()
                    .is_none_or(str::is_empty),
            ),
            (
                &mut user.client_key,
                user.client_key_data.is_none() || empty_client_key,
            ),
            (&mut user.token_file, true),
        ] {
            if let Some(path) = path {
                file(path, required)?;
            }
        }
        if let Some(path) = user
            .auth_provider
            .as_mut()
            .filter(|provider| provider.name == "oidc")
        {
            let required = path
                .config
                .get("idp-certificate-authority-data")
                .is_none_or(String::is_empty);
            if let Some(path) = path.config.get_mut("idp-certificate-authority") {
                file(path, required)?;
            }
        }
        if let Some(command) = user.exec.as_mut().and_then(|exec| exec.command.as_mut())
            && command.contains('/')
        {
            resolve(command)?;
        }
    }
    Ok(())
}

fn missing_context(name: &str) -> io::Error {
    io::Error::new(ErrorKind::NotFound, format!("context {name:?} not found"))
}

pub(crate) fn current_selection(config: &Kubeconfig) -> io::Result<(&str, &str)> {
    let name = config
        .current_context
        .as_deref()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "no current context is set"))?;
    let context = config
        .contexts
        .iter()
        .find(|entry| entry.name == name)
        .and_then(|entry| entry.context.as_ref())
        .ok_or_else(|| missing_context(name))?;
    let namespace = context
        .namespace
        .as_deref()
        .filter(|namespace| !namespace.is_empty())
        .unwrap_or("default");
    Ok((name, namespace))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use base64::{Engine, engine::general_purpose::STANDARD};

    use super::*;

    #[test]
    fn current_context_is_taken_from_the_selected_source() {
        let a = Path::new("tests/fixtures/a.yaml");
        let b = Path::new("tests/fixtures/b.yaml");
        let paths = env::join_paths([a, b]).unwrap();
        let mut selected = Sources::for_source(&paths, Some(b)).unwrap();
        assert_eq!(
            selected.identify_current().unwrap(),
            ContextId {
                source: b.into(),
                name: "staging".into()
            }
        );
        selected.0[0].config.current_context = Some("missing-context".into());
        assert!(
            selected
                .identify_current()
                .unwrap_err()
                .to_string()
                .contains("missing-context")
        );
        let empty = Sources::for_source(&paths, Some(a)).unwrap();
        assert!(
            empty
                .identify_current()
                .unwrap_err()
                .to_string()
                .contains("no current context is set")
        );
    }

    #[test]
    fn empty_embedded_client_key_validates_relative_file() {
        let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/.runtime");
        fs::create_dir_all(&runtime).unwrap();
        let directory = tempfile::tempdir_in(runtime).unwrap();
        let source = directory.path().join("source.yaml");
        let paths = env::join_paths([&source]).unwrap();
        let id = ContextId {
            source: source.clone(),
            name: "test".into(),
        };
        fs::write(directory.path().join("key.pem"), "fixture").unwrap();
        for (file, data, missing) in [
            ("missing.pem", "", true),
            ("missing.pem", "client-key-data: \"\"", true),
            ("key.pem", "client-key-data: \"\"", false),
            ("missing.pem", "client-key-data: Zml4dHVyZQ==", false),
        ] {
            fs::write(&source, format!(
                "contexts: [{{name: test, context: {{cluster: c, user: u}}}}]\nclusters: [{{name: c, cluster: {{server: 'https://fixture'}}}}]\nusers:\n- name: u\n  user:\n    client-key: {file}\n    {data}\n"
            )).unwrap();
            let result = Sources::load(&paths).unwrap().select(&id);
            if missing {
                assert_eq!(result.unwrap_err().kind(), ErrorKind::NotFound);
            } else {
                let config = result.unwrap();
                let user = config.auth_infos[0].auth_info.as_ref().unwrap();
                assert!(user.client_key_data.is_some());
                assert_eq!(
                    Path::new(user.client_key.as_deref().unwrap()),
                    directory.path().join(file)
                );
            }
        }
    }

    #[test]
    fn independently_resolves_names_and_rejects_missing_local_dependencies() {
        let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let runtime = tests.join(".runtime");
        fs::create_dir_all(&runtime).unwrap();
        let home = tempfile::tempdir_in(runtime).unwrap();
        let fixture = tests.join("fixtures/certificates/ca.pem");
        let oidc_ca = home.path().join("oidc.pem");
        fs::copy(&fixture, &oidc_ca).unwrap();
        let data = STANDARD.encode(fs::read(fixture).unwrap());
        let first = home.path().join("first.yaml");
        let second = home.path().join("second.yaml");
        let broken = home.path().join("broken.yaml");
        fs::write(
            &broken,
            "contexts: [{name: missing, context: {cluster: shared, user: shared}}]",
        )
        .unwrap();
        let sources = env::join_paths([&first, &second, &broken]).unwrap();
        let now = 1_820_000_000;
        for (oidc, expected_ca) in [
            (
                "idp-certificate-authority: oidc.pem".into(),
                Some(oidc_ca.as_path()),
            ),
            (format!("idp-certificate-authority-data: {data}"), None),
        ] {
            fs::write(&first, format!(
                "contexts: [{{name: same, context: {{cluster: shared, user: shared}}}}]\nclusters: [{{name: shared, cluster: {{server: 'https://first', certificate-authority: oidc.pem}}}}]\nusers:\n- name: shared\n  user:\n    client-certificate-data: {data}\n    auth-provider:\n      name: oidc\n      config:\n        {oidc}\n"
            )).unwrap();
            fs::write(&second, "contexts: [{name: same, context: {cluster: shared, user: shared}}]\nclusters: [{name: shared, cluster: {server: 'https://second'}}]\nusers: [{name: shared, user: {token: synthetic}}]\n").unwrap();
            let config = Sources::load(&sources).unwrap();
            let contexts = config.contexts();
            assert_eq!(
                contexts
                    .iter()
                    .map(|context| context.id.name.as_str())
                    .collect::<Vec<_>>(),
                ["same", "same", "missing"]
            );
            assert!(
                config
                    .identify("same")
                    .unwrap_err()
                    .to_string()
                    .contains("ambiguous")
            );
            assert_eq!(
                Sources::for_source(&sources, Some(&second))
                    .unwrap()
                    .identify("same")
                    .unwrap(),
                contexts[1].id
            );
            for (context, host, certs) in [
                (
                    &contexts[0],
                    "https://first",
                    [Status::Valid(1_828_022_169 - now as u64); 3],
                ),
                (&contexts[1], "https://second", [Status::NotConfigured; 3]),
            ] {
                let resolved = config.resolve(&context.id).unwrap();
                assert_eq!(
                    resolved.cluster.cluster.as_ref().unwrap().server.as_deref(),
                    Some(host)
                );
                assert_eq!(resolved.certificates(&context.id.source, now), certs);
            }
            let session = config.select(&contexts[0].id).unwrap();
            let provider = session.auth_infos[0]
                .auth_info
                .as_ref()
                .unwrap()
                .auth_provider
                .as_ref()
                .unwrap();
            assert_eq!(provider.name, "oidc");
            assert_eq!(
                provider
                    .config
                    .get("idp-certificate-authority")
                    .map(Path::new),
                expected_ca
            );
            assert_eq!(
                provider.config.get("idp-certificate-authority-data"),
                expected_ca.is_none().then_some(&data)
            );
            assert!(
                config
                    .select(&contexts[2].id)
                    .unwrap_err()
                    .to_string()
                    .contains("no usable cluster")
            );
            fs::write(&broken, "contexts: [{name: missing, context: {cluster: shared, user: shared}}]\nclusters: [{name: shared, cluster: {server: 'https://local'}}]").unwrap();
            assert!(
                Sources::load(&sources)
                    .unwrap()
                    .select(&contexts[2].id)
                    .unwrap_err()
                    .to_string()
                    .contains("no usable user")
            );
            fs::write(
                &broken,
                "contexts: [{name: missing, context: {cluster: shared, user: shared}}]",
            )
            .unwrap();
        }
        fs::write(&broken, "contexts: [{name: dup}, {name: dup}]").unwrap();
        assert!(
            Sources::load(&sources)
                .err()
                .unwrap()
                .to_string()
                .contains("duplicate context")
        );
    }

    #[test]
    fn picker_inspects_kubelogin_exec_ca_without_running_the_plugin() {
        let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let runtime = tests.join(".runtime");
        fs::create_dir_all(&runtime).unwrap();
        let temp = tempfile::tempdir_in(runtime).unwrap();
        let fixture = tests.join("fixtures/certificates/ca.pem");
        let data = STANDARD.encode(fs::read(&fixture).unwrap());
        let path = fixture.to_str().unwrap();
        let user = temp.path().join("user.yaml");
        let sources = env::join_paths([&user]).unwrap();
        let now = 1_820_000_000;
        let valid = Status::Valid(1_828_022_169 - now as u64);

        for (command, version, flags, expected) in [
            (
                "kubectl",
                "v1beta1",
                vec![format!("--certificate-authority={path}")],
                valid,
            ),
            (
                "kubectl",
                "v1",
                vec![format!("--certificate-authority-data={data}")],
                valid,
            ),
            (
                "kubectl",
                "v1",
                vec![
                    "--certificate-authority".into(),
                    "tests/fixtures/certificates/ca.pem".into(),
                    "--certificate-authority-data".into(),
                    data.clone(),
                ],
                valid,
            ),
            (
                "kubectl",
                "v1",
                vec!["--certificate-authority-data".into()],
                Status::Unknown,
            ),
            (
                "kubectl",
                "v1",
                vec!["--certificate-authority-data=!".into()],
                Status::Unknown,
            ),
            (
                "kubectl",
                "v1",
                vec!["--certificate-authority=tests/fixtures/missing.pem".into()],
                Status::Unknown,
            ),
            ("kubectl", "v1", Vec::new(), Status::NotConfigured),
            (
                "kubectl",
                "v1",
                vec!["--".into(), "--certificate-authority-data=!".into()],
                Status::NotConfigured,
            ),
            (
                "other-plugin",
                "v1",
                vec![format!("--certificate-authority-data={data}")],
                Status::UnsupportedExec,
            ),
        ] {
            let mut args = vec!["oidc-login".to_owned(), "get-token".to_owned()];
            args.extend(flags);
            fs::write(&user, format!(
                "contexts: [{{name: dev, context: {{cluster: local-a, user: local-a}}}}]\nclusters: [{{name: local-a, cluster: {{server: 'https://fixture'}}}}]\nusers:\n- name: local-a\n  user:\n    exec:\n      apiVersion: client.authentication.k8s.io/{version}\n      command: {command}\n      args: {args:?}\n"
            ))
            .unwrap();
            let config = Sources::load(&sources).unwrap();
            let contexts = config.contexts();
            assert_eq!(
                config
                    .resolve(&contexts[0].id)
                    .unwrap()
                    .certificates(&user, now)[1],
                expected
            );
        }
    }
}
