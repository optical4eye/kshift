use std::env;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use rustix::fs::{Mode, OFlags, open};
use x509_parser::{parse_x509_certificate, pem::Pem};

pub(crate) const SECONDS_PER_DAY: u64 = 86_400;
const MAX_CERTIFICATE_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Status {
    #[default]
    NotConfigured,
    UnsupportedExec,
    Unknown,
    NotYetValid,
    Valid(u64),
    ExpiresSoon(u64),
    Expired(u64),
}

impl Status {
    fn for_bundle(self, other: Self) -> Self {
        // CA bundles may contain old or future roots alongside a usable root.
        use Status::*;
        match (self, other) {
            (ExpiresSoon(a), ExpiresSoon(b)) => ExpiresSoon(a.min(b)),
            (soon @ ExpiresSoon(_), _) | (_, soon @ ExpiresSoon(_)) => soon,
            (Valid(a), Valid(b)) => Valid(a.min(b)),
            (valid @ Valid(_), _) | (_, valid @ Valid(_)) => valid,
            (NotYetValid, _) | (_, NotYetValid) => NotYetValid,
            (Expired(a), Expired(b)) => Expired(a.min(b)),
            (_, next) => next,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Certificates {
    Bundle,
    Leaf,
}

pub(crate) fn inspect(
    data: Option<&str>,
    file: Option<&str>,
    source: Option<&Path>,
    now: i64,
    certificates: Certificates,
) -> Status {
    let bytes = if let Some(data) = data.filter(|data| !data.is_empty()) {
        let cleaned = data.replace(['\n', '\r'], "");
        STANDARD.decode(cleaned).ok()
    } else if let Some(file) = file.filter(|file| !file.is_empty()) {
        read(Path::new(file), source)
    } else {
        return Status::NotConfigured;
    };
    bytes
        .and_then(|bytes| inspect_bytes(&bytes, now, certificates))
        .unwrap_or(Status::Unknown)
}

pub(crate) fn inspect_oidc_exec(command: Option<&str>, args: &[String], now: i64) -> Status {
    let [plugin, operation, flags @ ..] = args else {
        return Status::UnsupportedExec;
    };
    if command.and_then(|command| Path::new(command).file_name()) != Some("kubectl".as_ref())
        || plugin != "oidc-login"
        || operation != "get-token"
    {
        return Status::UnsupportedExec;
    }
    let mut args = flags.iter().map(String::as_str);
    let mut bundle: Option<Status> = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(key, value)| (key, Some(value)));
        let status = match flag {
            "--certificate-authority-data" => inspect(
                inline.or_else(|| args.next()),
                None,
                None,
                now,
                Certificates::Bundle,
            ),
            "--certificate-authority" => inline
                .or_else(|| args.next())
                .and_then(|value| {
                    let path = Path::new(value);
                    let path = match path.strip_prefix("~") {
                        Ok(rest) => std::path::PathBuf::from(env::var_os("HOME")?).join(rest),
                        Err(_) => std::path::absolute(path).ok()?,
                    };
                    read(&path, None)
                        .and_then(|bytes| inspect_bytes(&bytes, now, Certificates::Bundle))
                })
                .unwrap_or(Status::Unknown),
            _ => continue,
        };
        if matches!(status, Status::Unknown | Status::NotConfigured) {
            return Status::Unknown;
        }
        bundle = Some(bundle.map_or(status, |previous| previous.for_bundle(status)));
    }
    bundle.unwrap_or(Status::NotConfigured)
}

fn read(path: &Path, source: Option<&Path>) -> Option<Vec<u8>> {
    let full_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        source?.parent()?.join(path)
    };
    let file = File::from(
        open(
            full_path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .ok()?,
    );
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_CERTIFICATE_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_CERTIFICATE_FILE_BYTES).then_some(bytes)
}

fn inspect_bytes(bytes: &[u8], now: i64, certificates: Certificates) -> Option<Status> {
    let mut status: Option<Status> = None;
    for pem in Pem::iter_from_buffer(bytes) {
        let pem = pem.ok()?;
        if pem.label != "CERTIFICATE" {
            continue;
        }
        let next = inspect_der(&pem.contents, now)?;
        if matches!(certificates, Certificates::Leaf) {
            return Some(next);
        }
        status = Some(status.map_or(next, |previous| previous.for_bundle(next)));
    }
    status.or_else(|| inspect_der(bytes, now))
}

fn inspect_der(bytes: &[u8], now: i64) -> Option<Status> {
    let (remaining, certificate) = parse_x509_certificate(bytes).ok()?;
    let start = certificate.validity().not_before.timestamp();
    let end = certificate.validity().not_after.timestamp();
    if !remaining.is_empty() || start > end {
        return None;
    }
    Some(if now >= end {
        Status::Expired(now.abs_diff(end))
    } else if now < start {
        Status::NotYetValid
    } else {
        let remaining = end.abs_diff(now);
        if remaining <= 30 * SECONDS_PER_DAY {
            Status::ExpiresSoon(remaining)
        } else {
            Status::Valid(remaining)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEM: &[u8] = include_bytes!("../tests/fixtures/certificates/ca.pem");
    const EXPIRES: i64 = 1_828_022_169;
    const DAY: i64 = SECONDS_PER_DAY as i64;

    #[test]
    fn limits_certificate_file_reads() {
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(MAX_CERTIFICATE_FILE_BYTES).unwrap();
        assert_eq!(
            read(file.path(), None).unwrap().len() as u64,
            MAX_CERTIFICATE_FILE_BYTES
        );
        file.as_file()
            .set_len(MAX_CERTIFICATE_FILE_BYTES + 1)
            .unwrap();
        assert!(read(file.path(), None).is_none());
    }

    #[test]
    fn reads_relative_files_and_embedded_data_with_fixed_expiration_boundaries() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let source = fixtures.join("b.yaml");
        let data = STANDARD.encode(PEM);
        for (now, expected) in [
            (EXPIRES - 400 * DAY, Status::NotYetValid),
            (EXPIRES - 31 * DAY, Status::Valid(31 * SECONDS_PER_DAY)),
            (
                EXPIRES - 30 * DAY - 1,
                Status::Valid(30 * SECONDS_PER_DAY + 1),
            ),
            (
                EXPIRES - 30 * DAY,
                Status::ExpiresSoon(30 * SECONDS_PER_DAY),
            ),
            (EXPIRES - 1, Status::ExpiresSoon(1)),
            (EXPIRES, Status::Expired(0)),
            (EXPIRES + 4 * DAY, Status::Expired(4 * SECONDS_PER_DAY)),
        ] {
            assert_eq!(
                inspect(
                    None,
                    Some("certificates/ca.pem"),
                    Some(&source),
                    now,
                    Certificates::Bundle
                ),
                expected
            );
            assert_eq!(
                inspect(
                    Some(&data),
                    Some("missing.pem"),
                    Some(&source),
                    now,
                    Certificates::Leaf
                ),
                expected
            );
        }
        let pem = Pem::iter_from_buffer(PEM).next().unwrap().unwrap();
        let der = STANDARD.encode(pem.contents);
        assert_eq!(
            inspect(
                Some(&der),
                None,
                None,
                EXPIRES - 31 * DAY,
                Certificates::Leaf
            ),
            Status::Valid(31 * SECONDS_PER_DAY)
        );
    }

    #[test]
    fn distinguishes_missing_configuration_from_unreadable_or_invalid_certificates() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let source = fixtures.join("a.yaml");
        assert_eq!(
            inspect(None, Some(""), Some(&source), EXPIRES, Certificates::Bundle),
            Status::NotConfigured
        );
        for file in ["missing.pem", "certificates", "a.yaml"] {
            assert_eq!(
                inspect(
                    None,
                    Some(file),
                    Some(&source),
                    EXPIRES,
                    Certificates::Bundle
                ),
                Status::Unknown
            );
        }
        let invalid_pem =
            STANDARD.encode("-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----");
        assert_eq!(
            inspect(Some(&invalid_pem), None, None, EXPIRES, Certificates::Leaf),
            Status::Unknown
        );
        assert_eq!(
            inspect(
                Some("invalid!"),
                Some("certificates/ca.pem"),
                Some(&source),
                EXPIRES,
                Certificates::Bundle
            ),
            Status::Unknown
        );
    }

    #[test]
    fn ca_bundle_reports_the_earliest_usable_expiration_in_both_orders() {
        let soon = Status::ExpiresSoon(SECONDS_PER_DAY);
        let later = Status::ExpiresSoon(2 * SECONDS_PER_DAY);
        let valid = Status::Valid(40 * SECONDS_PER_DAY);
        let expired = Status::Expired(SECONDS_PER_DAY);
        for (first, second, expected) in [
            (valid, soon, soon),
            (later, soon, soon),
            (expired, valid, valid),
            (Status::NotYetValid, expired, Status::NotYetValid),
            (expired, Status::Expired(2 * SECONDS_PER_DAY), expired),
        ] {
            assert_eq!(first.for_bundle(second), expected);
            assert_eq!(second.for_bundle(first), expected);
        }
    }

    #[test]
    fn client_certificate_reads_the_leaf_while_ca_inspection_checks_the_entire_bundle() {
        let malformed = b"\n-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n";
        let bundle = [PEM, malformed].concat();
        let now = EXPIRES - DAY;
        assert_eq!(
            inspect_bytes(&bundle, now, Certificates::Leaf),
            Some(Status::ExpiresSoon(SECONDS_PER_DAY))
        );
        assert_eq!(inspect_bytes(&bundle, now, Certificates::Bundle), None);

        let mut der = Pem::iter_from_buffer(PEM).next().unwrap().unwrap().contents;
        der.extend_from_slice(b"trailing data");
        assert_eq!(inspect_bytes(&der, now, Certificates::Leaf), None);
    }
}
