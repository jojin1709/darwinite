use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const WSM_LATEST_RELEASE_URL: &str = "https://api.github.com/repos/mxhm11cr/WSM/releases/latest";
const DARWINITE_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/jojin1709/darwinite/releases/latest";
const USER_AGENT: &str = "darwinite-cli";

/// Information about a newer `darwinite` release on GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DarwiniteRelease {
    pub tag_name: String,
    pub setup_url: String,
    pub setup_name: String,
    pub release_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsmRelease {
    pub tag_name: String,
    pub body: String,
    pub asset_name: String,
    pub download_url: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

/// Run `darwinite update-wsm [--install]`.
pub fn run_update_wsm(install: bool) -> Result<()> {
    println!("Checking for latest WSM release...");
    let release = fetch_latest_release(Duration::from_secs(10))?;
    let installed = read_installed_version()?;

    println!(
        "Installed WSM: {}",
        installed.as_deref().unwrap_or("(unknown)")
    );
    println!("Latest WSM:    {}", release.tag_name);

    let newer = is_newer_version(&release.tag_name, installed.as_deref());
    if newer {
        println!("Status:        Update available!");
    } else {
        println!("Status:        Up to date.");
    }

    println!("Installer:     {} ({})", release.asset_name, release.download_url);

    let summary = summarize_notes(&release.body, 8);
    if !summary.is_empty() {
        println!();
        println!("Release Notes:");
        for line in summary {
            println!("  {line}");
        }
    }

    if install {
        let downloads_dir = downloads_dir()?;
        fs::create_dir_all(&downloads_dir).with_context(|| {
            format!(
                "failed to create Downloads directory: {}",
                downloads_dir.display()
            )
        })?;
        let dest = downloads_dir.join(&release.asset_name);

        println!();
        println!("Downloading {} -> {} ...", release.asset_name, dest.display());
        download_with_progress(&release.download_url, &dest, None, |_, _, _| {})?;

        write_installed_version(&release.tag_name)?;
        println!("Recorded installed WSM version ({}) in {}", release.tag_name, version_file_path()?.display());

        println!("Launching installer: {}", dest.display());
        Command::new(&dest)
            .spawn()
            .with_context(|| format!("failed to launch installer: {}", dest.display()))?;
    }

    Ok(())
}

/// Stream the latest `WSM-Setup-*.exe` release from GitHub in 16 KB chunks with
/// cancellation support and live `(downloaded_bytes, total_bytes, percent)` callbacks.
pub fn download_latest_wsm_with_progress<F>(
    cancel_flag: &Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>, f32),
{
    let release = fetch_latest_release(Duration::from_secs(10))?;
    let downloads_dir = downloads_dir()?;
    fs::create_dir_all(&downloads_dir).with_context(|| {
        format!(
            "failed to create Downloads directory: {}",
            downloads_dir.display()
        )
    })?;

    let clean_tag = release.tag_name.trim_start_matches(['v', 'V']);
    let file_name = if clean_tag.is_empty() {
        release.asset_name.clone()
    } else {
        format!("WSM-Setup-{clean_tag}.exe")
    };
    let dest = downloads_dir.join(file_name);

    download_with_progress(
        &release.download_url,
        &dest,
        Some(cancel_flag),
        &mut on_progress,
    )?;
    write_installed_version(&release.tag_name)?;
    Ok(dest)
}

/// Check `https://api.github.com/repos/jojin1709/darwinite/releases/latest` for a newer
/// `darwinite` release than the compiled `CARGO_PKG_VERSION`. Fails silently (`None`) if offline.
pub fn check_darwinite_update() -> Option<DarwiniteRelease> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_millis(1500))
        .timeout_read(Duration::from_millis(2000))
        .build();

    let resp = agent
        .get(DARWINITE_LATEST_RELEASE_URL)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .call()
        .ok()?;

    let gh: GithubRelease = resp.into_json().ok()?;
    let current = env!("CARGO_PKG_VERSION");
    if !is_newer_version(&gh.tag_name, Some(current)) {
        return None;
    }

    let asset = gh
        .assets
        .into_iter()
        .find(|a| a.name.eq_ignore_ascii_case("darwinite-Setup.exe"))
        .or_else(|| None)?;

    Some(DarwiniteRelease {
        tag_name: gh.tag_name.clone(),
        setup_url: asset.browser_download_url,
        setup_name: asset.name,
        release_url: format!(
            "https://github.com/jojin1709/darwinite/releases/tag/{}",
            gh.tag_name
        ),
    })
}

/// Download `darwinite-Setup.exe` for `rel` into `%USERPROFILE%\Downloads\` with progress.
pub fn download_darwinite_setup_with_progress<F>(
    rel: &DarwiniteRelease,
    cancel_flag: &Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(u64, Option<u64>, f32),
{
    let downloads_dir = downloads_dir()?;
    fs::create_dir_all(&downloads_dir).with_context(|| {
        format!(
            "failed to create Downloads directory: {}",
            downloads_dir.display()
        )
    })?;
    let dest = downloads_dir.join(&rel.setup_name);
    download_with_progress(&rel.setup_url, &dest, Some(cancel_flag), &mut on_progress)?;
    Ok(dest)
}

/// Non-blocking / fast check for `darwinite status`. Returns `Some(latest_tag)` if
/// a newer WSM release is available, or `None` on offline/error/up-to-date.
pub fn check_for_update_notice() -> Option<String> {
    let release = fetch_latest_release(Duration::from_millis(900)).ok()?;
    let installed = read_installed_version().ok().flatten();
    if is_newer_version(&release.tag_name, installed.as_deref()) {
        Some(release.tag_name)
    } else {
        None
    }
}

fn fetch_latest_release(timeout: Duration) -> Result<WsmRelease> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(timeout)
        .timeout_read(timeout)
        .build();

    let resp = agent
        .get(WSM_LATEST_RELEASE_URL)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .call()
        .context("failed to query GitHub releases API for mxhm11cr/WSM")?;

    let gh: GithubRelease = resp
        .into_json()
        .context("failed to parse GitHub release JSON")?;
    parse_github_release(gh)
}

fn parse_github_release(gh: GithubRelease) -> Result<WsmRelease> {
    let asset = gh
        .assets
        .into_iter()
        .find(|a| a.name.starts_with("WSM-Setup-") && a.name.ends_with(".exe"))
        .context("no WSM-Setup-*.exe installer asset found in latest release")?;

    Ok(WsmRelease {
        tag_name: gh.tag_name,
        body: gh.body,
        asset_name: asset.name,
        download_url: asset.browser_download_url,
    })
}

fn download_with_progress<F>(
    url: &str,
    dest: &Path,
    cancel_flag: Option<&Arc<AtomicBool>>,
    mut on_progress: F,
) -> Result<()>
where
    F: FnMut(u64, Option<u64>, f32),
{
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .build();

    let resp = agent
        .get(url)
        .set("User-Agent", USER_AGENT)
        .call()
        .with_context(|| format!("failed to download installer from {url}"))?;

    let total_bytes: Option<u64> = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok());

    let mut reader = resp.into_reader();
    let mut file = File::create(dest)
        .with_context(|| format!("failed to create installer file: {}", dest.display()))?;

    let mut buf = [0u8; 16 * 1024];
    let mut downloaded: u64 = 0;
    let mut last_percent: u64 = u64::MAX;

    loop {
        if let Some(flag) = cancel_flag {
            if flag.load(Ordering::Relaxed) {
                drop(file);
                let _ = fs::remove_file(dest);
                bail!("download cancelled by user");
            }
        }

        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        downloaded += n as u64;

        let pct_f32 = match total_bytes {
            Some(total) if total > 0 => ((downloaded as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32,
            _ => 0.0,
        };
        on_progress(downloaded, total_bytes, pct_f32);

        if cancel_flag.is_none() {
            if let Some(total) = total_bytes.filter(|&t| t > 0) {
                let pct = (downloaded.saturating_mul(100)) / total;
                if pct != last_percent {
                    last_percent = pct;
                    let mb_done = downloaded as f64 / (1024.0 * 1024.0);
                    let mb_total = total as f64 / (1024.0 * 1024.0);
                    print!("\r  Progress: {pct:3}% ({mb_done:.1} / {mb_total:.1} MB)");
                    let _ = io::stdout().flush();
                }
            } else {
                let mb_done = downloaded as f64 / (1024.0 * 1024.0);
                print!("\r  Downloaded: {mb_done:.1} MB");
                let _ = io::stdout().flush();
            }
        }
    }
    file.flush()?;
    if cancel_flag.is_none() {
        println!();
    }

    if downloaded == 0 {
        bail!("downloaded installer file is empty");
    }

    Ok(())
}

fn user_home() -> Result<PathBuf> {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
        .context("neither USERPROFILE nor HOME is set")
}

fn downloads_dir() -> Result<PathBuf> {
    Ok(user_home()?.join("Downloads"))
}

fn version_file_path() -> Result<PathBuf> {
    Ok(user_home()?.join(".darwinite").join("wsm_version.txt"))
}

fn read_installed_version() -> Result<Option<String>> {
    let path = version_file_path()?;
    match fs::read_to_string(&path) {
        Ok(content) => {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn write_installed_version(tag: &str) -> Result<()> {
    let path = version_file_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, format!("{tag}\n"))
        .with_context(|| format!("failed to write {}", path.display()))
}

fn parse_version_tuple(tag: &str) -> Vec<u64> {
    let clean = tag.trim().trim_start_matches(['v', 'V']);
    clean
        .split(['.', '-', '+'])
        .filter_map(|part| part.parse::<u64>().ok())
        .collect()
}

pub fn is_newer_version(latest: &str, installed: Option<&str>) -> bool {
    let Some(current) = installed else {
        return true;
    };
    let latest_parts = parse_version_tuple(latest);
    let current_parts = parse_version_tuple(current);
    if !latest_parts.is_empty() && !current_parts.is_empty() {
        latest_parts > current_parts
    } else {
        latest.trim() != current.trim()
    }
}

fn summarize_notes(body: &str, max_lines: usize) -> Vec<String> {
    let mut lines: Vec<String> = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(max_lines)
        .map(ToString::to_string)
        .collect();
    if body.lines().filter(|l| !l.trim().is_empty()).count() > max_lines {
        lines.push("...".to_string());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_with_and_without_v_prefix() {
        assert!(is_newer_version("0.2.5", Some("0.2.4")));
        assert!(is_newer_version("v0.2.5", Some("0.2.4")));
        assert!(!is_newer_version("0.2.4", Some("v0.2.4")));
        assert!(!is_newer_version("0.2.3", Some("0.2.4")));
        assert!(is_newer_version("0.2.4", None));
    }

    #[test]
    fn parses_github_release_and_finds_wsm_setup_exe() {
        let json = r####"{
            "tag_name": "0.2.4",
            "body": "### Highlights\n- Improved Finder integration\n- System Apps folder",
            "assets": [
                {
                    "name": "WSM-Setup-0.2.4.exe.sha256",
                    "browser_download_url": "https://example.com/WSM-Setup-0.2.4.exe.sha256"
                },
                {
                    "name": "WSM-Setup-0.2.4.exe",
                    "browser_download_url": "https://github.com/mxhm11cr/WSM/releases/download/0.2.4/WSM-Setup-0.2.4.exe"
                }
            ]
        }"####;

        let gh: GithubRelease = serde_json::from_str(json).unwrap();
        let rel = parse_github_release(gh).unwrap();
        assert_eq!(rel.tag_name, "0.2.4");
        assert_eq!(rel.asset_name, "WSM-Setup-0.2.4.exe");
        assert!(rel.download_url.ends_with("WSM-Setup-0.2.4.exe"));
    }
}
