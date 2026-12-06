//! yt-dlp and QuickJS-NG, pinned by version and SHA-256.
//!
//! The plugin downloads them from their GitHub releases into
//! `<work dir>/bin` the first time it needs them, checks the hash, and
//! installs each with an atomic rename, so plugin processes running at the
//! same time never see a partial file. A file already in place is used as it
//! is. Renovate bumps each `version` with its `sha256` (renovate.json).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rpodder_provider_sdk::ProviderError;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

/// A release asset, pinned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Asset {
    pub version: &'static str,
    pub file: &'static str,
    pub sha256: &'static str,
}

// shortcut: yt-dlp_linux is PyInstaller's one-file build, which unpacks about
// 87 MB into TMPDIR on every run. The onedir yt-dlp_linux.zip, unzipped once
// into bin/, would avoid that at the cost of an unzip step.
// renovate: datasource=github-release-attachments depName=yt-dlp/yt-dlp
const YT_DLP_X86_64: Asset = Asset {
    version: "2026.12.06",
    file: "yt-dlp_linux",
    sha256: "babeaad74de6d6457ea026b3934fff8de57e0d65a353d93895957af07c427046",
};
// renovate: datasource=github-release-attachments depName=yt-dlp/yt-dlp
const YT_DLP_AARCH64: Asset = Asset {
    version: "2026.12.06",
    file: "yt-dlp_linux_aarch64",
    sha256: "08f4e51c5b8ed97db1a9ee4b0a30d4865472223f8ebb8684dc343f726e2cac31",
};
// renovate: datasource=github-release-attachments depName=quickjs-ng/quickjs
const QJS_X86_64: Asset = Asset {
    version: "v0.18.0",
    file: "qjs-linux-x86_64",
    sha256: "85ded23b9fabe8c1644fc40a8d2bbdd71157affcbd807359c618cc717ee24d7d",
};
// renovate: datasource=github-release-attachments depName=quickjs-ng/quickjs
const QJS_AARCH64: Asset = Asset {
    version: "v0.18.0",
    file: "qjs-linux-aarch64",
    sha256: "2c005c7171424a598d31c53c8dc4a0ae2e4958eb6fbb37908c885a307c78187c",
};

/// The pinned yt-dlp release.
pub const YT_DLP_VERSION: &str = YT_DLP_X86_64.version;

/// Largest file accepted from a release (yt-dlp is about 35 MB).
const MAX_BYTES: u64 = 256 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// A program the plugin runs, and where its release asset lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tool {
    /// The installed file's prefix: `yt-dlp` or `qjs`.
    pub name: &'static str,
    /// GitHub `owner/repo`.
    pub repo: &'static str,
    pub asset: Asset,
}

impl Tool {
    /// `yt-dlp-2026.11.23`: a new version is a new file.
    pub fn file_name(&self) -> String {
        format!("{}-{}", self.name, self.asset.version)
    }

    pub fn url(&self, github: &str) -> String {
        format!(
            "{github}/{}/releases/download/{}/{}",
            self.repo, self.asset.version, self.asset.file
        )
    }
}

/// The installed programs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolPaths {
    pub yt_dlp: PathBuf,
    pub qjs: PathBuf,
}

/// yt-dlp and QuickJS-NG for a CPU (`std::env::consts::ARCH`).
pub fn pinned(arch: &str) -> Option<(Tool, Tool)> {
    let (yt_dlp, qjs) = match arch {
        "x86_64" => (YT_DLP_X86_64, QJS_X86_64),
        "aarch64" => (YT_DLP_AARCH64, QJS_AARCH64),
        _ => return None,
    };
    Some((
        Tool {
            name: "yt-dlp",
            repo: "yt-dlp/yt-dlp",
            asset: yt_dlp,
        },
        Tool {
            name: "qjs",
            repo: "quickjs-ng/quickjs",
            asset: qjs,
        },
    ))
}

/// The installed file of `tool` in `dir`, downloading it when missing.
pub async fn install(
    http: &reqwest::Client,
    github: &str,
    tool: &Tool,
    dir: &Path,
) -> Result<PathBuf, ProviderError> {
    let dest = dir.join(tool.file_name());
    if tokio::fs::try_exists(&dest).await.unwrap_or(false) {
        return Ok(dest);
    }
    let fail = |why: String| {
        ProviderError::Internal(format!(
            "cannot install {} {}: {why}",
            tool.name, tool.asset.version
        ))
    };
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| fail(e.kind().to_string()))?;
    let tmp = dir.join(format!(
        ".{}.{}.{}.tmp",
        tool.file_name(),
        std::process::id(),
        nanos()
    ));
    let placed = match download(http, &tool.url(github), &tmp, tool.asset.sha256).await {
        Ok(()) => place(&tmp, &dest).await,
        Err(why) => Err(why),
    };
    if let Err(why) = placed {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(fail(why));
    }
    remove_stale(dir, tool).await;
    eprintln!("ytdlp: installed {} {}", tool.name, tool.asset.version);
    Ok(dest)
}

/// Writes the asset to `tmp` and checks its hash.
async fn download(
    http: &reqwest::Client,
    url: &str,
    tmp: &Path,
    sha256: &str,
) -> Result<(), String> {
    let mut resp = http
        .get(url)
        .timeout(DOWNLOAD_TIMEOUT)
        .send()
        .await
        .map_err(|e| net_reason(&e))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let io = |e: std::io::Error| e.kind().to_string();
    let mut file = tokio::fs::File::create(tmp).await.map_err(io)?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    while let Some(chunk) = resp.chunk().await.map_err(|e| net_reason(&e))? {
        total += chunk.len() as u64;
        if total > MAX_BYTES {
            return Err("file too large".into());
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(io)?;
    }
    file.flush().await.map_err(io)?;
    file.sync_all().await.map_err(io)?;
    if hex(&hasher.finalize()) != sha256 {
        return Err("checksum mismatch".into());
    }
    Ok(())
}

/// Makes `tmp` executable and renames it to `dest`.
async fn place(tmp: &Path, dest: &Path) -> Result<(), String> {
    let io = |e: std::io::Error| e.kind().to_string();
    tokio::fs::set_permissions(tmp, std::fs::Permissions::from_mode(0o755))
        .await
        .map_err(io)?;
    tokio::fs::rename(tmp, dest).await.map_err(io)
}

/// Removes other versions of `tool`. A process still running one keeps its
/// file open, so this is safe.
async fn remove_stale(dir: &Path, tool: &Tool) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    let prefix = format!("{}-", tool.name);
    let keep = tool.file_name();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) && name != keep {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
}

/// What a killed call leaves behind, older than this, is removed.
const LEFTOVER_AGE: Duration = Duration::from_secs(24 * 3600);

/// Removes what calls killed mid-run left in `work` and `work/bin`: rpodder
/// kills the process group on a timeout, so no `Drop` runs. That leaves
/// cookies copies (`.cookies-*`), half-downloaded tools (`*.tmp`), the
/// per-run TMPDIRs (`.run-*.tmp`, where yt-dlp's one-file build unpacks its
/// 87 MB) and the `_MEI*` copies 0.1.x unpacked loose in the work dir. Only
/// entries older than a day go, so a live call keeps its own.
pub async fn sweep(work: &Path) {
    let Some(cutoff) = SystemTime::now().checked_sub(LEFTOVER_AGE) else {
        return;
    };
    for dir in [work.to_path_buf(), work.join("bin")] {
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else {
            continue;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            if !is_leftover(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = tokio::fs::symlink_metadata(&path).await else {
                continue;
            };
            if meta.modified().map_or(true, |at| at > cutoff) {
                continue;
            }
            let _ = if meta.is_dir() {
                tokio::fs::remove_dir_all(&path).await
            } else {
                tokio::fs::remove_file(&path).await
            };
        }
    }
}

fn is_leftover(name: &str) -> bool {
    name.starts_with(".cookies-") || name.ends_with(".tmp") || name.starts_with("_MEI")
}

/// reqwest's own text holds the URL; this never does.
fn net_reason(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".into()
    } else if e.is_connect() {
        "cannot connect".into()
    } else {
        "network error".into()
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn nanos() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const BODY: &[u8] = b"#!/bin/sh\necho fake\n";

    fn tool(sha256: &str) -> Tool {
        Tool {
            name: "fake",
            repo: "owner/repo",
            asset: Asset {
                version: "v1",
                file: "fake-linux",
                sha256: Box::leak(sha256.to_owned().into_boxed_str()),
            },
        }
    }

    async fn server() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/owner/repo/releases/download/v1/fake-linux"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
            .mount(&server)
            .await;
        server
    }

    #[test]
    fn both_cpus_pin_the_same_versions() {
        let (yt_x86, qjs_x86) = pinned("x86_64").unwrap();
        let (yt_arm, qjs_arm) = pinned("aarch64").unwrap();
        assert_eq!(yt_x86.asset.version, yt_arm.asset.version);
        assert_eq!(qjs_x86.asset.version, qjs_arm.asset.version);
        assert_eq!(YT_DLP_VERSION, yt_x86.asset.version);
        assert!(pinned("riscv64").is_none());
        assert_eq!(
            yt_arm.url("https://github.com"),
            "https://github.com/yt-dlp/yt-dlp/releases/download/2026.11.23/yt-dlp_linux_aarch64"
        );
    }

    #[tokio::test]
    async fn sweep_removes_old_leftovers_only() {
        let work = tempfile::tempdir().unwrap();
        let path = |name: &str| work.path().join(name);
        std::fs::create_dir_all(path("bin")).unwrap();
        std::fs::create_dir_all(path("_MEI0001")).unwrap();
        std::fs::write(path("_MEI0001/python.so"), "x").unwrap();
        for dir in [".run-1-0.tmp", ".run-1-1.tmp"] {
            std::fs::create_dir_all(path(dir).join("_MEI1")).unwrap();
            std::fs::write(path(dir).join("_MEI1/python.so"), "x").unwrap();
        }
        for name in [
            ".cookies-1-2.txt",
            "bin/.yt-dlp-2026.11.23.7.8.tmp",
            ".cookies-3-4.txt",
            "keep.txt",
        ] {
            std::fs::write(path(name), "x").unwrap();
        }
        let old = SystemTime::now() - Duration::from_secs(2 * 24 * 3600);
        for name in [
            ".cookies-1-2.txt",
            "bin/.yt-dlp-2026.11.23.7.8.tmp",
            "keep.txt",
            "_MEI0001",
            ".run-1-0.tmp",
        ] {
            std::fs::File::open(path(name))
                .unwrap()
                .set_modified(old)
                .unwrap();
        }

        sweep(work.path()).await;

        assert!(!path(".cookies-1-2.txt").exists(), "old cookies copy");
        assert!(
            !path("bin/.yt-dlp-2026.11.23.7.8.tmp").exists(),
            "old partial tool"
        );
        assert!(!path("_MEI0001").exists(), "old unpack dir");
        assert!(!path(".run-1-0.tmp").exists(), "old run directory");
        assert!(path(".run-1-1.tmp").exists(), "a live run's directory");
        assert!(path(".cookies-3-4.txt").exists(), "a live call's cookies");
        assert!(path("keep.txt").exists(), "not a leftover");
    }

    #[tokio::test]
    async fn installs_an_executable_once_and_drops_old_versions() {
        let server = server().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("fake-v0"), b"old").unwrap();
        let tool = tool(&hex(&Sha256::digest(BODY)));
        let http = reqwest::Client::new();

        let path = install(&http, &server.uri(), &tool, dir.path())
            .await
            .unwrap();
        assert_eq!(path, dir.path().join("fake-v1"));
        assert_eq!(std::fs::read(&path).unwrap(), BODY);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert!(!dir.path().join("fake-v0").exists());

        // Already in place: no second download.
        drop(server);
        let again = install(&http, "http://127.0.0.1:9", &tool, dir.path()).await;
        assert_eq!(again.unwrap(), path);
    }

    #[tokio::test]
    async fn a_wrong_checksum_installs_nothing() {
        let server = server().await;
        let dir = tempfile::tempdir().unwrap();
        let tool = tool(&"0".repeat(64));
        let err = install(&reqwest::Client::new(), &server.uri(), &tool, dir.path())
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "cannot install fake v1: checksum mismatch");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_missing_asset_says_its_status() {
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let err = install(
            &reqwest::Client::new(),
            &server.uri(),
            &tool("x"),
            dir.path(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), "cannot install fake v1: HTTP 404");
    }
}
