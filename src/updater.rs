//! Self-update from the rolling GitHub release that CI publishes for every
//! commit on the main branch.
//!
//! Only binaries CI built for that release know their commit, so development
//! and pull-request builds never replace themselves. The replacement is
//! checksummed and test-run before it takes the place of the executable.

use std::collections::HashMap;
use std::env::consts::EXE_SUFFIX;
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
const STAGED_LABEL: &str = "update";
const RETIRED_LABEL: &str = "old";
const MACOS_EXECUTABLE_DIR: &str = "Contents/MacOS";
/// macOS runs downloaded apps from a read-only copy below such a folder.
const MACOS_TRANSLOCATION_DIR: &str = "AppTranslocation";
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
    /// `None` for builds that CI didn't publish: they must not replace themselves.
    pub fn for_this_build() -> Option<Self> {
        let commit = BUILD_COMMIT.filter(|c| !c.is_empty())?;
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
        ensure!(
            !self.executable.components().any(|c| c.as_os_str() == MACOS_TRANSLOCATION_DIR),
            "macOS runs the app from a read-only copy; move it to the Applications folder first"
        );
        let binary = self.download(&update.asset.file, MAX_BINARY_BYTES)?;
        ensure!(sha256_hex(&binary) == update.asset.sha256, "checksum mismatch in {}", update.asset.file);

        // In the same folder, so that the final rename is atomic.
        let staged = sibling(&self.executable, STAGED_LABEL, std::process::id());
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
        let replace = if cfg!(windows) { replace_running } else { replace };
        replace(staged, &self.executable).with_context(|| format!("replacing {}", self.executable.display()))?;
        if let Some(bundle) = macos_bundle(&self.executable) {
            seal_bundle(bundle);
        }
        Ok(())
    }

    /// Deletes binaries that earlier updates had to leave behind because they
    /// were still running (only Windows does that).
    pub fn remove_retired(&self) {
        let Some(entries) = self.executable.parent().and_then(|dir| fs::read_dir(dir).ok()) else { return };
        for path in entries.flatten().map(|entry| entry.path()) {
            if is_retired(&path, &self.executable) {
                // Fails while that version is still running; the next start retries.
                let _ = fs::remove_file(path);
            }
        }
    }

    fn download(&self, file: &str, max_bytes: u64) -> anyhow::Result<Vec<u8>> {
        let url = format!("{}/{file}", self.release_url);
        let mut response = self.agent.get(&url).call().with_context(|| format!("downloading {url}"))?;
        response.body_mut().with_config().limit(max_bytes).read_to_vec().with_context(|| format!("downloading {url}"))
    }
}

fn replace(staged: &Path, executable: &Path) -> std::io::Result<()> {
    fs::rename(staged, executable)
}

/// Windows can't overwrite a running executable, but can move it out of the way.
fn replace_running(staged: &Path, executable: &Path) -> std::io::Result<()> {
    let retired = sibling(executable, RETIRED_LABEL, std::process::id());
    fs::rename(executable, &retired)?;
    fs::rename(staged, executable).inspect_err(|_| {
        // Put the working version back; the caller reports the first error.
        let _ = fs::rename(&retired, executable);
    })
}

/// A file next to the executable, e.g. `homokuzel.update-123.exe`.
fn sibling(executable: &Path, label: &str, process_id: u32) -> PathBuf {
    let stem = executable.file_stem().unwrap_or_default().to_string_lossy();
    executable.with_file_name(format!("{stem}.{label}-{process_id}{EXE_SUFFIX}"))
}

fn is_retired(path: &Path, executable: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.trim_end_matches(EXE_SUFFIX)
        .rsplit_once('-')
        .and_then(|(_, process_id)| process_id.parse().ok())
        .is_some_and(|process_id| path == sibling(executable, RETIRED_LABEL, process_id))
}

/// The `.app` whose main executable this is.
fn macos_bundle(executable: &Path) -> Option<&Path> {
    let contents = executable.parent().filter(|p| p.ends_with(MACOS_EXECUTABLE_DIR))?.ancestors().nth(1)?;
    contents.parent().filter(|bundle| bundle.extension().is_some_and(|e| e == "app"))
}

/// Renews the bundle's ad-hoc signature, which covered the old executable.
/// Best effort: the new executable carries a signature of its own.
fn seal_bundle(bundle: &Path) {
    match Command::new("codesign").args(["--force", "--deep", "--sign", "-"]).arg(bundle).status() {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("Re-signing {} failed ({status})", bundle.display()),
        Err(e) => eprintln!("Re-signing {} failed: {e}", bundle.display()),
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

/// Uses a local server as the release and tiny compiled programs as binaries.
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader};
    use std::net::TcpListener;

    const OLD_COMMIT: &str = "1111111aaaa";
    const NEW_COMMIT: &str = "2222222bbbb";
    const ASSET_FILE: &str = "homokuzel-test";
    const BROKEN_BINARY: &[u8] = b"not a program";
    const STAND_IN_WAIT_ARG: &str = "wait";
    /// Accepts `TEST_RUN_FLAG`, and stands in for the running app when told to wait.
    const STAND_IN_SOURCE: &str = r#"fn main() {
        println!("VERSION");
        if std::env::args().any(|a| a == "WAIT_ARG") {
            std::thread::sleep(std::time::Duration::from_secs(20));
        }
    }"#;

    /// Compiles a program that differs from that of any other `version`.
    fn stand_in(dir: &TestDir, version: &str) -> Vec<u8> {
        let source = dir.0.join(format!("{version}.rs"));
        let program = dir.0.join(format!("{version}{EXE_SUFFIX}"));
        fs::write(&source, STAND_IN_SOURCE.replace("VERSION", version).replace("WAIT_ARG", STAND_IN_WAIT_ARG)).unwrap();
        let compiled = Command::new("rustc").arg(&source).arg("-o").arg(&program).status().unwrap();
        assert!(compiled.success());
        fs::read(program).unwrap()
    }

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

    /// An empty folder for one test, deleted afterwards.
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("homokuzel_updater_{}_{name}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn executable(&self) -> PathBuf {
            self.0.join(format!("homokuzel{EXE_SUFFIX}"))
        }

        fn file_count(&self) -> usize {
            fs::read_dir(&self.0).unwrap().count()
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn updater(executable: PathBuf, files: Vec<(&'static str, Vec<u8>)>) -> Updater {
        Updater::new(serve(files), OLD_COMMIT, executable)
    }

    fn checker(files: Vec<(&'static str, Vec<u8>)>) -> Updater {
        updater(PathBuf::from("unused"), files)
    }

    /// The versions under test.
    struct Binaries {
        old: Vec<u8>,
        new: Vec<u8>,
    }

    impl Binaries {
        fn compile() -> Self {
            let dir = TestDir::new("stand_ins");
            Self { old: stand_in(&dir, "old"), new: stand_in(&dir, "new") }
        }

        fn install_old(&self, executable: &Path) {
            write_executable(&self.old, executable, &std::env::current_exe().unwrap()).unwrap();
        }
    }

    fn published(executable: PathBuf, announced: &[u8], served: &[u8]) -> Updater {
        let files = vec![(MANIFEST_FILE, manifest(NEW_COMMIT, BUILD_TARGET, announced)), (ASSET_FILE, served.to_vec())];
        updater(executable, files)
    }

    /// Tries to update an installed binary; returns its folder with the result.
    fn try_update(binaries: &Binaries, name: &str, announced: &[u8], served: &[u8]) -> (TestDir, anyhow::Result<()>) {
        let dir = TestDir::new(name);
        let executable = dir.executable();
        binaries.install_old(&executable);
        let updater = published(executable, announced, served);
        let update = updater.check().unwrap().expect("another commit is published");
        (dir, updater.install(&update))
    }

    fn assert_untouched(dir: &TestDir, binaries: &Binaries) {
        assert!(fs::read(dir.executable()).unwrap() == binaries.old);
        assert_eq!(dir.file_count(), 1, "no staged file left behind");
    }

    #[test]
    fn the_published_commit_itself_is_up_to_date() {
        let updater = checker(vec![(MANIFEST_FILE, manifest(OLD_COMMIT, BUILD_TARGET, BROKEN_BINARY))]);
        assert!(updater.check().unwrap().is_none());
    }

    #[test]
    fn a_missing_release_or_target_is_an_error() {
        assert!(checker(vec![]).check().is_err());
        let other = manifest(NEW_COMMIT, "some-other-target", BROKEN_BINARY);
        assert!(checker(vec![(MANIFEST_FILE, other)]).check().is_err());
    }

    #[test]
    fn only_the_main_executable_of_an_app_has_a_bundle() {
        let app = Path::new("/Applications/HomoKuZel.app");
        assert_eq!(macos_bundle(&app.join("Contents/MacOS/HomoKuZel")), Some(app));
        assert_eq!(macos_bundle(Path::new("/usr/local/bin/homokuzel")), None);
        assert_eq!(macos_bundle(Path::new("homokuzel")), None);
    }

    #[test]
    fn a_translocated_app_asks_to_be_moved() {
        let executable = Path::new("/private/var/AppTranslocation/X/d/HomoKuZel.app/Contents/MacOS/HomoKuZel");
        let updater = published(executable.to_path_buf(), BROKEN_BINARY, BROKEN_BINARY);
        let update = updater.check().unwrap().unwrap();
        assert!(updater.install(&update).unwrap_err().to_string().contains("Applications"));
    }

    #[test]
    fn only_retired_versions_of_this_executable_are_removed() {
        let dir = TestDir::new("retired");
        let executable = dir.executable();
        let retired = sibling(&executable, RETIRED_LABEL, 12);
        let kept = [
            executable.clone(),
            dir.0.join("homokuzel.old-notes"),
            sibling(&dir.0.join(format!("other{EXE_SUFFIX}")), RETIRED_LABEL, 12),
        ];
        for path in kept.iter().chain([&retired]) {
            fs::write(path, "").unwrap();
        }
        updater(executable, vec![]).remove_retired();
        assert!(!retired.exists());
        assert!(kept.iter().all(|path| path.exists()));
    }

    /// One test for all installs: another thread starting a process while a
    /// staged binary is still open for writing would make it "busy".
    #[test]
    fn only_a_verified_working_binary_replaces_the_executable() {
        let binaries = Binaries::compile();

        let (dir, result) = try_update(&binaries, "corrupted", &binaries.new, BROKEN_BINARY);
        assert!(result.unwrap_err().to_string().contains("checksum"));
        assert_untouched(&dir, &binaries);

        let (dir, result) = try_update(&binaries, "broken", BROKEN_BINARY, BROKEN_BINARY);
        assert!(result.is_err());
        assert_untouched(&dir, &binaries);

        let (dir, result) = try_update(&binaries, "good", &binaries.new, &binaries.new);
        result.unwrap();
        assert!(fs::read(dir.executable()).unwrap() == binaries.new);
        test_run(&dir.executable()).unwrap();

        replaces_a_running_executable(&binaries, replace_running, "running_moved");
        #[cfg(not(windows))]
        replaces_a_running_executable(&binaries, replace, "running_overwritten");
        #[cfg(target_os = "macos")]
        updates_an_app_bundle(&binaries);
    }

    fn replaces_a_running_executable(
        binaries: &Binaries,
        replace: fn(&Path, &Path) -> std::io::Result<()>,
        name: &str,
    ) {
        let dir = TestDir::new(name);
        let executable = dir.executable();
        binaries.install_old(&executable);
        let mut running = Command::new(&executable).arg(STAND_IN_WAIT_ARG).stdout(Stdio::null()).spawn().unwrap();
        let staged = sibling(&executable, STAGED_LABEL, 1);
        fs::write(&staged, "new").unwrap();

        let replaced = replace(&staged, &executable);
        let still_running = running.try_wait().unwrap().is_none();
        running.kill().unwrap();
        running.wait().unwrap();
        replaced.unwrap();
        assert!(still_running, "the old version keeps running");
        assert_eq!(fs::read(&executable).unwrap(), b"new");

        updater(executable, vec![]).remove_retired();
        assert_eq!(dir.file_count(), 1);
    }

    #[cfg(target_os = "macos")]
    fn updates_an_app_bundle(binaries: &Binaries) {
        const INFO_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>
            <key>CFBundleExecutable</key><string>HomoKuZel</string>
            <key>CFBundleIdentifier</key><string>com.homokuzel.test</string></dict></plist>"#;
        let dir = TestDir::new("bundle");
        let bundle = dir.0.join("HomoKuZel.app");
        let executable = bundle.join(MACOS_EXECUTABLE_DIR).join("HomoKuZel");
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(bundle.join("Contents/Info.plist"), INFO_PLIST).unwrap();
        binaries.install_old(&executable);
        seal_bundle(&bundle);

        let updater = published(executable.clone(), &binaries.new, &binaries.new);
        updater.install(&updater.check().unwrap().unwrap()).unwrap();
        let verified = Command::new("codesign").args(["--verify", "--deep", "--strict"]).arg(&bundle).status().unwrap();
        assert!(verified.success(), "the updated bundle is validly signed");
        test_run(&executable).unwrap();
    }
}
