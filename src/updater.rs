//! Self-update from the rolling GitHub release that CI publishes for every
//! commit on the main branch.
//!
//! Only binaries CI built for that release know their commit, so development
//! and pull-request builds never replace themselves. The replacement is
//! checksummed and test-run before it takes the place of the executable.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{ensure, Context as _};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

/// Commit this binary was built from; set by CI for release builds only.
const BUILD_COMMIT: Option<&str> = option_env!("HOMOKUZEL_COMMIT");
const BUILD_TARGET: &str = env!("BUILD_TARGET");
const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY");
/// Tag and manifest name must match .github/workflows/build.yml.
const RELEASE_TAG: &str = "continuous";
const MANIFEST_FILE: &str = "update.json";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_BINARY_BYTES: u64 = 256 * 1024 * 1024;
const SHORT_COMMIT_CHARS: usize = 7;
/// Makes the new binary start, print something and exit.
const TEST_RUN_FLAG: &str = "--help";

/// What CI published: a commit and one binary per supported target.
#[derive(Debug, Deserialize)]
struct Manifest {
    commit: String,
    assets: HashMap<String, Asset>,
}

#[derive(Debug, Clone, Deserialize)]
struct Asset {
    file: String,
    sha256: String,
}

/// A published build that differs from the running one.
#[derive(Debug)]
pub struct Update {
    commit: String,
    asset: Asset,
}

impl Update {
    pub fn short_commit(&self) -> &str {
        self.commit.get(..SHORT_COMMIT_CHARS).unwrap_or(&self.commit)
    }
}

pub struct Updater {
    release_url: String,
    current_commit: String,
    executable: PathBuf,
    agent: ureq::Agent,
}

impl Updater {
    /// `None` for builds that must not replace themselves: those CI didn't
    /// publish, and platforms where swapping a running binary isn't supported.
    pub fn for_this_build() -> Option<Self> {
        let commit = BUILD_COMMIT.filter(|c| !c.is_empty() && cfg!(target_os = "linux"))?;
        let release_url = format!("{REPOSITORY_URL}/releases/download/{RELEASE_TAG}");
        Some(Self::new(release_url, commit, std::env::current_exe().ok()?))
    }

    fn new(release_url: String, current_commit: &str, executable: PathBuf) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(DOWNLOAD_TIMEOUT))
            .build()
            .into();
        Self { release_url, current_commit: current_commit.to_string(), executable, agent }
    }

    /// The published build, if it is of another commit than this binary.
    pub fn check(&self) -> anyhow::Result<Option<Update>> {
        let manifest: Manifest = serde_json::from_slice(&self.download(MANIFEST_FILE, MAX_MANIFEST_BYTES)?)
            .with_context(|| format!("reading {MANIFEST_FILE}"))?;
        if manifest.commit == self.current_commit {
            return Ok(None);
        }
        let asset = manifest.assets.get(BUILD_TARGET).with_context(|| format!("no build for {BUILD_TARGET}"))?.clone();
        Ok(Some(Update { commit: manifest.commit, asset }))
    }

    /// Downloads the update and replaces the executable with it. The running
    /// process keeps the old code until it is restarted.
    pub fn install(&self, update: &Update) -> anyhow::Result<()> {
        let binary = self.download(&update.asset.file, MAX_BINARY_BYTES)?;
        ensure!(sha256_hex(&binary) == update.asset.sha256, "checksum mismatch in {}", update.asset.file);

        // In the same folder, so that the final rename is atomic.
        let staged = self.executable.with_extension(format!("update-{}", std::process::id()));
        let result = self.swap_in(&binary, &staged);
        if result.is_err() {
            // Best effort: it may not exist, and the first error matters more.
            let _ = fs::remove_file(&staged);
        }
        result
    }

    fn swap_in(&self, binary: &[u8], staged: &Path) -> anyhow::Result<()> {
        write_executable(binary, staged, &self.executable).with_context(|| format!("writing {}", staged.display()))?;
        test_run(staged)?;
        fs::rename(staged, &self.executable).with_context(|| format!("replacing {}", self.executable.display()))
    }

    fn download(&self, file: &str, max_bytes: u64) -> anyhow::Result<Vec<u8>> {
        let url = format!("{}/{file}", self.release_url);
        let mut response = self.agent.get(&url).call().with_context(|| format!("downloading {url}"))?;
        response.body_mut().with_config().limit(max_bytes).read_to_vec().with_context(|| format!("downloading {url}"))
    }
}

/// Writes `binary` to `path` with the permissions of `permissions_of`.
fn write_executable(binary: &[u8], path: &Path, permissions_of: &Path) -> std::io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(binary)?;
    file.set_permissions(fs::metadata(permissions_of)?.permissions())?;
    file.sync_all()
}

/// Checks that a binary starts at all here (e.g. the system libraries fit).
fn test_run(binary: &Path) -> anyhow::Result<()> {
    let status = Command::new(binary)
        .arg(TEST_RUN_FLAG)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("the new version does not start")?;
    ensure!(status.success(), "the new version does not start ({status})");
    Ok(())
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Uses shell scripts as stand-in binaries and a local server as the release.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt as _;

    const OLD_COMMIT: &str = "1111111aaaa";
    const NEW_COMMIT: &str = "2222222bbbb";
    const ASSET_FILE: &str = "homokuzel-test";
    const OLD_BINARY: &[u8] = b"#!/bin/sh\n# old\n";
    const NEW_BINARY: &[u8] = b"#!/bin/sh\nexit 0\n";
    const BROKEN_BINARY: &[u8] = b"#!/bin/sh\nexit 1\n";

    /// Serves `files` over HTTP until the test process ends; returns the URL.
    fn serve(files: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let request: Vec<String> =
                    BufReader::new(&stream).lines().map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
                let path = request[0].split(' ').nth(1).unwrap().trim_start_matches('/').to_string();
                let (status, body) = match files.iter().find(|(name, _)| *name == path) {
                    Some((_, body)) => ("200 OK", body.as_slice()),
                    None => ("404 Not Found", [].as_slice()),
                };
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(body)).unwrap();
            }
        });
        url
    }

    fn manifest(commit: &str, target: &str, binary: &[u8]) -> Vec<u8> {
        let asset = serde_json::json!({ "file": ASSET_FILE, "sha256": sha256_hex(binary) });
        serde_json::json!({ "commit": commit, "assets": { target: asset } }).to_string().into_bytes()
    }

    /// An installed old binary in a folder of its own, updating from `files`.
    fn updater(name: &str, files: Vec<(&'static str, Vec<u8>)>) -> Updater {
        let dir = std::env::temp_dir().join(format!("homokuzel_updater_{}_{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let executable = dir.join("homokuzel");
        fs::write(&executable, OLD_BINARY).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        Updater::new(serve(files), OLD_COMMIT, executable)
    }

    fn published(name: &str, announced: &[u8], served: &[u8]) -> Updater {
        let files = vec![(MANIFEST_FILE, manifest(NEW_COMMIT, BUILD_TARGET, announced)), (ASSET_FILE, served.to_vec())];
        updater(name, files)
    }

    fn assert_untouched(updater: &Updater) {
        assert_eq!(fs::read(&updater.executable).unwrap(), OLD_BINARY);
        let dir = updater.executable.parent().unwrap();
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1, "no staged file left behind");
    }

    #[test]
    fn the_published_commit_itself_is_up_to_date() {
        let updater = updater("current", vec![(MANIFEST_FILE, manifest(OLD_COMMIT, BUILD_TARGET, NEW_BINARY))]);
        assert!(updater.check().unwrap().is_none());
    }

    #[test]
    fn a_missing_release_or_target_is_an_error() {
        assert!(updater("none", vec![]).check().is_err());
        let other = manifest(NEW_COMMIT, "some-other-target", NEW_BINARY);
        assert!(updater("target", vec![(MANIFEST_FILE, other)]).check().is_err());
    }

    /// One test for all installs: another thread starting a process while a
    /// staged binary is still open for writing would make it "busy".
    #[test]
    fn only_a_verified_working_binary_replaces_the_executable() {
        let corrupted = published("corrupted", NEW_BINARY, b"#!/bin/sh\n# tampered\n");
        let update = corrupted.check().unwrap().expect("another commit is published");
        assert!(corrupted.install(&update).unwrap_err().to_string().contains("checksum"));
        assert_untouched(&corrupted);

        let broken = published("broken", BROKEN_BINARY, BROKEN_BINARY);
        let update = broken.check().unwrap().unwrap();
        assert!(broken.install(&update).is_err());
        assert_untouched(&broken);

        let good = published("good", NEW_BINARY, NEW_BINARY);
        let update = good.check().unwrap().unwrap();
        assert_eq!(update.short_commit(), "2222222");
        good.install(&update).unwrap();
        assert_eq!(fs::read(&good.executable).unwrap(), NEW_BINARY);
        assert_eq!(fs::metadata(&good.executable).unwrap().permissions().mode() & 0o777, 0o755);
    }
}
