use std::collections::HashSet;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use glob::{MatchOptions, Pattern};
use rustix::fs::{Mode, OFlags, open};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::theme::{Palette, Theme};

const MATCH: MatchOptions = MatchOptions {
    case_sensitive: true,
    require_literal_separator: true,
    require_literal_leading_dot: true,
};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    kubeconfig: KubeconfigSettings,
    theme: Theme,
    #[serde(deserialize_with = "ordered_groups")]
    groups: Vec<(String, GroupSettings)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupSettings {
    #[serde(rename = "description")]
    _description: Option<String>,
    #[serde(default)]
    confirm: bool,
    contexts: Vec<String>,
}

fn ordered_groups<'de, D>(deserializer: D) -> Result<Vec<(String, GroupSettings)>, D::Error>
where
    D: Deserializer<'de>,
{
    struct Groups;
    impl<'de> Visitor<'de> for Groups {
        type Value = Vec<(String, GroupSettings)>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a mapping of context groups")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut groups = Vec::new();
            while let Some(entry) = map.next_entry()? {
                groups.push(entry);
            }
            Ok(groups)
        }
    }

    deserializer.deserialize_map(Groups)
}

pub(crate) struct Group {
    pub(crate) name: String,
    confirm: bool,
    patterns: Vec<Pattern>,
}

impl Group {
    pub(crate) fn matches(&self, name: &str) -> bool {
        self.patterns.iter().any(|pattern| pattern.matches(name))
    }
}

pub(crate) fn protected_group<'a>(groups: &'a [Group], name: &str) -> Option<&'a str> {
    groups
        .iter()
        .find(|group| group.confirm && group.matches(name))
        .map(|group| group.name.as_str())
}

pub(crate) struct Settings {
    home: PathBuf,
    config_file: PathBuf,
    kubeconfig: KubeconfigSettings,
    pub(crate) groups: Vec<Group>,
    pub(crate) theme: &'static Palette,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct KubeconfigSettings {
    include: Vec<String>,
    exclude: Vec<String>,
}

impl Default for KubeconfigSettings {
    fn default() -> Self {
        Self {
            include: [
                "~/.kube/config",
                "~/.kube/*.yaml",
                "~/.kube/*.yml",
                "~/.kube/configs/*.yaml",
                "~/.kube/configs/*.yml",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            exclude: Vec::new(),
        }
    }
}

pub(crate) struct Discovery {
    pub(crate) sources: OsString,
    pub(crate) roots: HashSet<PathBuf>,
}

pub(crate) fn discover() -> io::Result<Discovery> {
    Settings::load()?.discover()
}

impl Settings {
    pub(crate) fn load() -> io::Result<Self> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "set HOME to locate kshift.yaml"))?;
        let override_path = env::var_os("KSHIFT_CONFIG");
        let config_file = match override_path.as_deref().map(Path::new) {
            None => home.join(".config/kshift/kshift.yaml"),
            Some(path) if path.as_os_str().is_empty() => {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "KSHIFT_CONFIG is empty",
                ));
            }
            Some(path) => match path.strip_prefix("~") {
                Ok(rest) => home.join(rest),
                Err(_) => std::path::absolute(path)?,
            },
        };
        let config = match read_regular_file(&config_file) {
            Ok(contents) => parse_settings(&contents, &config_file)?,
            Err(error) if error.kind() == ErrorKind::NotFound && override_path.is_none() => {
                Config::default()
            }
            Err(error) => return Err(path_error("cannot read settings", &config_file, error)),
        };
        let groups = config
            .groups
            .into_iter()
            .map(|(name, group)| {
                let patterns = group
                    .contexts
                    .iter()
                    .map(|value| {
                        Pattern::new(value).map_err(|error| {
                            io::Error::new(
                                ErrorKind::InvalidData,
                                format!("invalid context pattern {value:?} in group {name:?} in {config_file:?}: {error}"),
                            )
                        })
                    })
                    .collect::<io::Result<_>>()?;
                Ok(Group { name, confirm: group.confirm, patterns })
            })
            .collect::<io::Result<_>>()?;
        Ok(Self {
            home,
            config_file,
            kubeconfig: config.kubeconfig,
            groups,
            theme: config.theme.palette(),
        })
    }

    pub(crate) fn discover(&self) -> io::Result<Discovery> {
        discover_sources(&self.home, &self.config_file, &self.kubeconfig)
    }
}

fn parse_settings(contents: &str, config_file: &Path) -> io::Result<Config> {
    serde_saphyr::from_str(contents).map_err(|error| {
        let location = error.location();
        io::Error::new(
            ErrorKind::InvalidData,
            format!("invalid YAML or settings in {config_file:?} ({location:?}). Expected kubeconfig, groups, or theme (catppuccin-mocha, tokyo-night, dracula)"),
        )
    })
}

fn discover_sources(
    home: &Path,
    config_file: &Path,
    kubeconfig: &KubeconfigSettings,
) -> io::Result<Discovery> {
    let directory = config_file.parent().expect("settings path has a parent");
    let expand = |value: &str| {
        if value.is_empty() {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("empty kubeconfig pattern in {config_file:?}"),
            ));
        }
        let path = Path::new(value);
        let path = match path.strip_prefix("~") {
            Ok(rest) => home.join(rest),
            Err(_) => directory.join(path),
        };
        let mut normalized = PathBuf::new();
        for part in path.components() {
            if part == Component::ParentDir {
                if has_glob(normalized.to_str().unwrap_or_default()) {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!("parent component after a wildcard in {value:?}"),
                    ));
                }
                normalized.pop();
            } else {
                normalized.push(part.as_os_str());
            }
        }
        let expanded = normalized.to_str().ok_or_else(|| {
            io::Error::new(
                ErrorKind::InvalidData,
                "kubeconfig patterns require UTF-8 paths",
            )
        })?;
        Pattern::new(expanded).map_err(|error| {
            io::Error::new(
                ErrorKind::InvalidData,
                format!("invalid kubeconfig pattern {value:?}: {error}"),
            )
        })?;
        Ok(normalized)
    };
    let excludes = kubeconfig
        .exclude
        .iter()
        .map(|value| {
            let path = expand(value)?;
            Pattern::new(path.to_str().unwrap()).map_err(io::Error::other)
        })
        .collect::<io::Result<Vec<_>>>()?;
    let excluded = |path: &Path| {
        path.ancestors().any(|ancestor| {
            excludes
                .iter()
                .any(|pattern| pattern.matches_path_with(ancestor, MATCH))
        })
    };

    let mut paths = Vec::new();
    let mut roots = HashSet::new();
    let mut seen = HashSet::new();
    for include in &kubeconfig.include {
        let path = expand(include)?;
        let components: Vec<_> = path.iter().map(|part| part.to_str().unwrap()).collect();
        let mut candidates = Vec::new();
        if let Some(first) = components.iter().position(|part| has_glob(part)) {
            let root: PathBuf = components[..first].iter().collect();
            let mut parts = components[first..]
                .iter()
                .map(|part| {
                    Pattern::new(part).map_err(|error| {
                        io::Error::new(
                            ErrorKind::InvalidData,
                            format!("invalid kubeconfig pattern {include:?}: {error}"),
                        )
                    })
                })
                .collect::<io::Result<Vec<_>>>()?;
            parts.dedup_by(|a, b| a.as_str() == "**" && b.as_str() == "**");
            roots.insert(root.canonicalize().unwrap_or_else(|_| root.clone()));
            collect(&root, &parts, true, &excluded, &mut candidates)?;
        } else if !excluded(&path)
            && let Some(info) = metadata(&path)?
        {
            if info.is_file() {
                candidates.push(path);
            } else if info.is_dir() {
                roots.insert(
                    path.canonicalize()
                        .map_err(|error| path_error("cannot resolve directory", &path, error))?,
                );
                for entry in entries(&path)? {
                    let child = entry.path();
                    if !excluded(&child)
                        && (child.file_name().is_some_and(|name| name == "config")
                            || child
                                .extension()
                                .is_some_and(|ext| ext == "yaml" || ext == "yml"))
                        && metadata(&child)?.is_some_and(|metadata| metadata.is_file())
                    {
                        candidates.push(child);
                    }
                }
            }
        }
        candidates.sort_unstable();
        for path in candidates {
            let actual = path
                .canonicalize()
                .map_err(|error| path_error("cannot resolve kubeconfig", &path, error))?;
            if !excluded(&actual) {
                for directory in [path.parent(), actual.parent()].into_iter().flatten() {
                    roots.insert(directory.canonicalize().map_err(|error| {
                        path_error("cannot resolve source directory", directory, error)
                    })?);
                }
                if seen.insert(actual) {
                    paths.push(path);
                }
            }
        }
    }
    if paths.is_empty() {
        return Err(io::Error::new(
            ErrorKind::NotFound,
            format!("no kubeconfig files found through include in {config_file:?}"),
        ));
    }
    let sources = env::join_paths(paths).map_err(|error| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("cannot store kubeconfig source paths: {error}"),
        )
    })?;
    Ok(Discovery { sources, roots })
}

fn has_glob(part: &str) -> bool {
    part.contains(['*', '?', '['])
}

fn collect(
    path: &Path,
    parts: &[Pattern],
    explicit: bool,
    excluded: &impl Fn(&Path) -> bool,
    matches: &mut Vec<PathBuf>,
) -> io::Result<()> {
    if excluded(path) {
        return Ok(());
    }
    let Some((part, rest)) = parts.split_first() else {
        if metadata(path)?.is_some_and(|metadata| metadata.is_file()) {
            matches.push(path.to_path_buf());
        }
        return Ok(());
    };
    let directory = if explicit {
        metadata(path)?
    } else {
        optional_metadata(path, fs::symlink_metadata(path))?
    };
    if !directory.is_some_and(|metadata| metadata.is_dir()) {
        return Ok(());
    }
    if part.as_str() == "**" {
        collect(path, rest, explicit, excluded, matches)?;
        for entry in entries(path)? {
            let child = entry.path();
            let kind = entry
                .file_type()
                .map_err(|error| path_error("cannot inspect path", &child, error))?;
            if !entry.file_name().as_encoded_bytes().starts_with(b".") {
                if kind.is_dir() {
                    collect(&child, parts, false, excluded, matches)?;
                } else if rest.is_empty() {
                    collect(&child, rest, false, excluded, matches)?;
                }
            }
        }
    } else if !has_glob(part.as_str()) {
        collect(&path.join(part.as_str()), rest, false, excluded, matches)?;
    } else {
        for entry in entries(path)? {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| part.matches_with(name, MATCH))
            {
                collect(&entry.path(), rest, false, excluded, matches)?;
            }
        }
    }
    Ok(())
}

fn entries(path: &Path) -> io::Result<Vec<fs::DirEntry>> {
    fs::read_dir(path)
        .and_then(Iterator::collect)
        .map_err(|error| path_error("cannot list kubeconfig directory", path, error))
}

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    optional_metadata(path, fs::metadata(path))
}

fn optional_metadata(
    path: &Path,
    result: io::Result<fs::Metadata>,
) -> io::Result<Option<fs::Metadata>> {
    match result {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(path_error("cannot inspect kubeconfig path", path, error)),
    }
}

fn path_error(action: &str, path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{action} {path:?}: {error}"))
}

pub(crate) fn read_regular_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::from(open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::MOCHA;
    use ratatui::style::Color;

    #[test]
    fn settings_select_the_theme_or_default_to_mocha() {
        let path = Path::new("kshift.yaml");
        for (contents, background) in [
            ("kubeconfig: {}", MOCHA.background),
            ("theme: catppuccin-mocha", MOCHA.background),
            ("theme: tokyo-night", Color::Rgb(26, 27, 38)),
            ("theme: dracula", Color::Rgb(40, 42, 54)),
        ] {
            let config = parse_settings(contents, path).unwrap();
            assert_eq!(config.theme.palette().background, background);
        }
        assert!(parse_settings("theme: unknown", path).is_err());
    }
}
