//! What the Install tab installs, as iLoader X has it
//! (`SideStoreDownloader.swift`): iLoader X itself, SideStore,
//! LiveContainer + SideStore, Madeira and AltStore, each from where
//! iLoader X gets it, and an IPA of the user's (Custom).
//!
//! * iLoader X, SideStore and LiveContainer + SideStore: their GitHub
//!   releases' direct download links, the stable one read off the redirect
//!   GitHub answers `releases/latest/download/…` with (no API, which is
//!   rate-limited), the nightly from the fixed `nightly` tag. LiveContainer's
//!   repository was gone from GitHub for a while (October 2026): while it is,
//!   its last nightly comes from a copy, taken only by its SHA-256.
//! * Madeira: its releases from 0.2.0 on (the first with the self-refresh
//!   iLoader X hands its sign-in to) are its stable channel; its nightly
//!   is the newest CI build of `main`, fetched through nightly.link and taken
//!   only when it is the zip GitHub recorded the SHA-256 of.
//! * AltStore: AltStore Classic from its own source (apps.altstore.io), the
//!   newest version from 2.3 on that runs on this iPhone's iOS, checked
//!   against the SHA-256 the source lists.
//!
//! Every download is kept in ~/.sibootx/downloads with what it is in a JSON
//! beside it: a later run asks only where the newest build is, and downloads
//! nothing while the kept file is it. Settings › Downloaded IPAs lists them.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::rootshell::files;
use crate::{http, logf, state};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Build {
    ILoaderX,
    SideStore,
    LiveContainer,
    Madeira,
    AltStore,
    Custom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Stable,
    Nightly,
}

impl Channel {
    pub fn from_key(key: &str) -> Channel {
        if key == "nightly" { Channel::Nightly } else { Channel::Stable }
    }

    fn suffix(self) -> &'static str {
        match self {
            Channel::Stable => "",
            Channel::Nightly => "-nightly",
        }
    }
}

/// LiveContainer's last nightly before its repository went (18 September
/// 2026, 4dbe0f9), on someone else's repository: only this one file is
/// taken from there, by the hash Atticus2077/lc-sidestore-nightly-source's
/// CI recorded for the official asset before the takedown (iLoader X's
/// `InstallSource.mirror`).
const LC_MIRROR: &str = "https://github.com/LiveContainerMirror/LiveContainer/releases/download/nightly/LiveContainer+SideStore.ipa";
const LC_MIRROR_SHA256: &str = "bec41bc21d75a0f2e85a0aa589ce5772e24e410deb017486758a3bc0503c8de7";

/// iLoader X: its repository, whose latest release carries `iLoaderX.ipa`,
/// and the bundle identifier it is published under.
pub const ILOADERX_REPO: &str = "iamgasgass/iLoaderX";
pub const ILOADERX_ID: &str = "com.iamgasgass.iloaderx";

/// Madeira's nightly: what its CI uploads for every push to `main`.
const MADEIRA_REPO: &str = "willfaust/Madeira";
const MADEIRA_ARTIFACT: &str = "Madeira-ipa";
/// Madeira's releases before this predate the self-refresh.
const MADEIRA_FIRST_STABLE: [u64; 3] = [0, 2, 0];

/// AltStore Classic's source, and the oldest version offered: 2.3 is the
/// first with a Remote AltServer, which refreshes apps without a computer.
const ALTSTORE_SOURCE: &str = "https://apps.altstore.io";
const ALTSTORE_OLDEST: [u64; 3] = [2, 3, 0];

impl Build {
    pub const ALL: [Build; 6] = [Build::ILoaderX, Build::SideStore, Build::LiveContainer, Build::Madeira,
                                 Build::AltStore, Build::Custom];

    pub fn key(self) -> &'static str {
        match self {
            Build::ILoaderX => "iloaderx",
            Build::SideStore => "sidestore",
            Build::LiveContainer => "livecontainer",
            Build::Madeira => "madeira",
            Build::AltStore => "altstore",
            Build::Custom => "custom",
        }
    }

    pub fn from_key(key: &str) -> Option<Build> {
        Build::ALL.into_iter().find(|b| b.key() == key)
    }

    /// Its full name.
    pub fn name(self) -> &'static str {
        match self {
            Build::ILoaderX => "iLoader X",
            Build::SideStore => "SideStore",
            Build::LiveContainer => "LiveContainer + SideStore",
            Build::Madeira => "Madeira",
            Build::AltStore => "AltStore",
            Build::Custom => "Custom .ipa",
        }
    }

    /// What the Install button and the steps call it.
    pub fn short(self) -> &'static str {
        match self {
            Build::LiveContainer => "SS + LiveContainer",
            other => other.name(),
        }
    }

    /// GitHub "owner/repo" it comes from.
    fn repo(self) -> Option<&'static str> {
        match self {
            Build::ILoaderX => Some(ILOADERX_REPO),
            Build::SideStore => Some("SideStore/SideStore"),
            Build::LiveContainer => Some("LiveContainer/LiveContainer"),
            Build::Madeira => Some(MADEIRA_REPO),
            Build::AltStore | Build::Custom => None,
        }
    }

    /// The release asset, for the builds that name it the same every time.
    fn asset(self) -> Option<&'static str> {
        match self {
            Build::ILoaderX => Some("iLoaderX.ipa"),
            Build::SideStore => Some("SideStore.ipa"),
            Build::LiveContainer => Some("LiveContainer+SideStore.ipa"),
            Build::Madeira | Build::AltStore | Build::Custom => None,
        }
    }

    /// The channels the picker offers. Madeira's stable once a release from
    /// 0.2.0 on is out (`stable_released`).
    pub fn channels(self, stable_released: bool) -> Vec<Channel> {
        match self {
            Build::SideStore | Build::LiveContainer => vec![Channel::Stable, Channel::Nightly],
            Build::Madeira if stable_released => vec![Channel::Stable, Channel::Nightly],
            Build::Madeira => vec![Channel::Nightly],
            Build::ILoaderX | Build::AltStore | Build::Custom => vec![Channel::Stable],
        }
    }

    /// The bundle identifier it is published under, before signing appends
    /// the team.
    pub fn bundle_id(self) -> Option<&'static str> {
        match self {
            Build::ILoaderX => Some(ILOADERX_ID),
            Build::SideStore => Some("com.SideStore.SideStore"),
            Build::LiveContainer => Some("com.kdt.livecontainer"),
            Build::Madeira => Some("com.willfaust.madeora"),
            Build::AltStore => Some("com.rileytestut.AltStore"),
            Build::Custom => None,
        }
    }

    /// The URL scheme that opens it, for the finished install's button.
    pub fn url_scheme(self) -> Option<&'static str> {
        match self {
            Build::ILoaderX => Some("iloaderx://"),
            Build::SideStore => Some("sidestore://"),
            Build::LiveContainer => Some("livecontainer://"),
            Build::AltStore => Some("altstore-classic://"),
            Build::Madeira | Build::Custom => None,
        }
    }

    /// The oldest iOS it runs on, when newer than siboot X needs: Madeira's
    /// JIT helper needs iOS 26.
    pub fn minimum_ios(self) -> Option<u64> {
        match self {
            Build::Madeira => Some(26),
            _ => None,
        }
    }

    /// Which of siboot X's builds an IPA is, by its main app's bundle
    /// identifier and whether SideStore is built in: one brought as a
    /// custom IPA is set up just like the download.
    pub fn recognize(bundle_id: &str, sidestore_inside: bool) -> Option<Build> {
        let base = |b: Build| b.bundle_id().is_some_and(|id| bundle_id == id || bundle_id.starts_with(&format!("{id}.")));
        if bundle_id.starts_with("com.rileytestut.AltStore.Beta") {
            None
        } else if base(Build::AltStore) {
            Some(Build::AltStore)
        } else if base(Build::SideStore) {
            Some(Build::SideStore)
        } else if base(Build::LiveContainer) && sidestore_inside {
            Some(Build::LiveContainer)
        } else if base(Build::Madeira) {
            Some(Build::Madeira)
        } else if base(Build::ILoaderX) {
            Some(Build::ILoaderX)
        } else {
            None
        }
    }

    /// The start of every file this build is kept under.
    fn stem(self) -> &'static str {
        match self {
            Build::ILoaderX => "iLoaderX",
            Build::SideStore => "SideStore",
            Build::LiveContainer => "LiveContainer+SideStore",
            Build::Madeira => "Madeira",
            Build::AltStore => "AltStore",
            Build::Custom => "Custom",
        }
    }
}

/// One build to install: where it downloads from, and what it is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Release {
    /// What the picker and the log call it: a tag ("2.2.0"), "nightly" with
    /// its date, a commit for a CI build.
    pub version: String,
    pub url: String,
    /// What the kept file is compared with: a tag, an upload's id, a SHA-256.
    pub key: String,
    /// The SHA-256 the file must have, when one is known beforehand.
    pub sha256: Option<String>,
    /// A CI build: a zip holding the IPA.
    pub zipped: bool,
    /// A date to show with it.
    pub date: String,
}

/// What `kept` describes beside each download.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Kept {
    pub build: Build,
    pub channel: Channel,
    pub version: String,
    pub key: String,
    pub size: u64,
    pub sha256: String,
}

pub fn downloads_dir() -> PathBuf {
    state::path("downloads")
}

/// Where `build` on `channel` is kept, `picked` naming a version picked
/// under Advanced (kept apart from the newest).
pub fn kept_path(build: Build, channel: Channel, picked: Option<&str>) -> PathBuf {
    let name = match picked {
        Some(v) => format!("{}{} ({}).ipa", build.stem(), channel.suffix(), v.replace(['/', ' '], "-")),
        None => format!("{}{}.ipa", build.stem(), channel.suffix()),
    };
    downloads_dir().join(name)
}

fn info_path(ipa: &Path) -> PathBuf {
    ipa.with_extension("json")
}

/// What is kept at `ipa`, while the file is still whole.
pub fn kept(ipa: &Path) -> Option<Kept> {
    let k: Kept = serde_json::from_slice(&std::fs::read(info_path(ipa)).ok()?).ok()?;
    (std::fs::metadata(ipa).ok()?.len() == k.size).then_some(k)
}

/// Every kept download, for Settings › Downloaded IPAs.
pub fn all_kept() -> Vec<(PathBuf, Kept)> {
    let mut list: Vec<(PathBuf, Kept)> = std::fs::read_dir(downloads_dir()).into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "ipa"))
        .filter_map(|p| kept(&p).map(|k| (p, k))).collect();
    list.sort_by(|a, b| a.0.cmp(&b.0));
    list
}

/// A custom IPA once installed, kept under a name of its own, as siboot's
/// a-Shell build keeps it (`App.keep_custom`): the next one picked would take
/// downloads/Custom.ipa's place, and a refresh that signs the app again needs
/// this one. Listed with the other downloads. Where it is now (where it was,
/// when it can't be moved).
pub fn keep_custom(src: &Path, original_id: &str, version: &str) -> PathBuf {
    keep_custom_in(&downloads_dir(), src, original_id, version)
}

fn keep_custom_in(dir: &Path, src: &Path, original_id: &str, version: &str) -> PathBuf {
    let dest = dir.join(format!("Custom ({}).ipa", original_id.replace('/', "-")));
    if !src.is_file() {
        return src.to_path_buf();
    }
    if src != dest {
        if let Err(e) = files::replace(src, &dest) {
            logf!("install: the custom IPA stays at {} ({e})", src.display());
            return src.to_path_buf();
        }
    }
    let size = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    let kept = Kept { build: Build::Custom, channel: Channel::Stable, version: version.to_string(), key: String::new(), size,
                      sha256: String::new() };
    let _ = state::write_private(&info_path(&dest), &serde_json::to_vec_pretty(&kept).unwrap_or_default());
    dest
}

/// Deletes a kept download by its file name.
pub fn delete_kept(name: &str) -> Result<(), String> {
    if name.contains('/') || !name.ends_with(".ipa") {
        return Err("Not a download siboot X keeps.".into());
    }
    let path = downloads_dir().join(name);
    std::fs::remove_file(&path).map_err(|e| format!("Couldn't delete {name}: {e}"))?;
    let _ = std::fs::remove_file(info_path(&path));
    Ok(())
}

fn client(limit: Duration) -> http::Client {
    http::Client::builder().user_agent(concat!("sibootx/", env!("CARGO_PKG_VERSION"))).timeout(limit).build()
}

/// Where a request for `url` is redirected to, without following it.
async fn redirect_of(url: &str) -> Result<String, String> {
    let r = client(Duration::from_secs(20)).head(url).no_redirects().send().await.map_err(|e| {
        if e.is_timeout() { format!("GitHub didn't answer within 20 s, as where it's blocked ({e})") } else { e.to_string() }
    })?;
    match (r.status().as_u16(), r.headers().get("Location")) {
        (301 | 302 | 303 | 307 | 308, Some(location)) if location.starts_with('/') => Ok(format!("https://github.com{location}")),
        (301 | 302 | 303 | 307 | 308, Some(location)) => Ok(location.to_string()),
        (404, _) => Err(format!("{url} isn't there (HTTP 404)")),
        (status, _) => Err(format!("{url} answered HTTP {status}, not a redirect")),
    }
}

/// "v2.2.0" in ".../releases/download/v2.2.0/X.ipa" or ".../releases/tag/v2.2.0".
pub fn tag_of(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?;
    let parts: Vec<&str> = path.split('/').collect();
    let at = parts.iter().rposition(|p| *p == "download" || *p == "tag")?;
    (parts.get(at.checked_sub(1)?) == Some(&"releases")).then(|| parts.get(at + 1).map(|t| t.to_string())).flatten()
        .filter(|t| !t.is_empty())
}

/// The id of an upload in GitHub's release storage, which a fixed tag's
/// newest asset is told apart by.
fn upload_id(location: &str) -> String {
    location.split('?').next().unwrap_or(location).rsplit('/').next().unwrap_or(location).to_string()
}

/// "1.2.3" as numbers; the leading numbers of a version that says more.
pub fn version_numbers(text: &str) -> Vec<u64> {
    let text = text.trim().trim_start_matches('v');
    let core = text.split(['-', '+', ' ']).next().unwrap_or("");
    core.split('.').map_while(|p| p.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()).collect()
}

fn at_least(version: &[u64], minimum: &[u64]) -> bool {
    for i in 0..version.len().max(minimum.len()) {
        let (have, need) = (version.get(i).copied().unwrap_or(0), minimum.get(i).copied().unwrap_or(0));
        if have != need {
            return have > need;
        }
    }
    true
}

/// Whether Madeira's release tagged `tag` is one its stable channel takes:
/// 0.2.0 or later, and not a pre-release of it.
pub fn madeira_stable(tag: &str) -> bool {
    let version = tag.trim_start_matches('v');
    !version.contains('-') && at_least(&version_numbers(version), &MADEIRA_FIRST_STABLE)
}

/// Whether Madeira has a stable release yet; None when GitHub couldn't be
/// asked.
pub async fn madeira_stable_released() -> Option<bool> {
    match redirect_of(&format!("https://github.com/{MADEIRA_REPO}/releases/latest")).await {
        Ok(location) => Some(tag_of(&location).is_some_and(|t| madeira_stable(&t))),
        Err(e) if e.contains("404") => Some(false),
        Err(_) => None,
    }
}

/// Whether `repo` is gone from GitHub (taken down, private): its page is
/// refused, not rate-limited.
async fn repo_gone(repo: &str) -> bool {
    match client(Duration::from_secs(15)).head(format!("https://github.com/{repo}")).send().await {
        Ok(r) => !r.status().is_success() && r.status().as_u16() != 429,
        Err(_) => false,
    }
}

/// The newest `build` on `channel` that runs on iOS `ios` ("27.2"), without
/// downloading it.
pub async fn latest(build: Build, channel: Channel, ios: &str) -> Result<Release, String> {
    match build {
        Build::AltStore => altstore_versions(ios).await?.into_iter().next()
            .ok_or_else(|| format!("{ALTSTORE_SOURCE} lists no AltStore from 2.3 on for iOS {ios}.")),
        Build::Madeira if channel == Channel::Nightly => madeira_builds(1).await?.into_iter().next()
            .ok_or_else(|| "Madeira's CI has no build of main to install right now. Try again later.".into()),
        Build::Madeira => {
            let location = redirect_of(&format!("https://github.com/{MADEIRA_REPO}/releases/latest")).await?;
            let tag = tag_of(&location).ok_or_else(|| format!("no release tag in {location}"))?;
            if !madeira_stable(&tag) {
                return Err("Madeira has no stable release from 0.2.0 on yet: pick Nightly.".into());
            }
            let version = tag.trim_start_matches('v').to_string();
            Ok(Release { url: format!("https://github.com/{MADEIRA_REPO}/releases/download/{tag}/Madeira-{version}.ipa"),
                         key: tag.clone(), version, sha256: None, zipped: false, date: String::new() })
        }
        Build::Custom => Err("A custom IPA isn't downloaded.".into()),
        _ => {
            let (repo, asset) = (build.repo().unwrap_or_default(), build.asset().unwrap_or_default());
            let url = match channel {
                Channel::Stable => format!("https://github.com/{repo}/releases/latest/download/{asset}"),
                Channel::Nightly => format!("https://github.com/{repo}/releases/download/nightly/{asset}"),
            };
            match redirect_of(&url).await {
                Ok(location) => Ok(match channel {
                    Channel::Stable => {
                        let tag = tag_of(&location).ok_or_else(|| format!("no release tag in {location}"))?;
                        Release { version: tag.trim_start_matches('v').to_string(), url: location, key: tag,
                                  sha256: None, zipped: false, date: String::new() }
                    }
                    Channel::Nightly => Release { version: "nightly".into(), key: upload_id(&location), url: location,
                                                  sha256: None, zipped: false, date: String::new() },
                }),
                Err(e) if build == Build::LiveContainer && repo_gone(repo).await => {
                    logf!("catalog: {repo} isn't on GitHub ({e}); taking its last nightly from the copy");
                    Ok(Release { version: "nightly (18 September 2026)".into(), url: LC_MIRROR.into(),
                                 key: LC_MIRROR_SHA256.into(), sha256: Some(LC_MIRROR_SHA256.into()), zipped: false,
                                 date: "2026-09-18".into() })
                }
                Err(e) => Err(e),
            }
        }
    }
}

/// The versions the Advanced picker offers for `build` on `channel`, newest
/// first.
pub async fn versions(build: Build, channel: Channel, ios: &str) -> Result<Vec<Release>, String> {
    match (build, channel) {
        (Build::AltStore, _) => altstore_versions(ios).await,
        (Build::Madeira, Channel::Nightly) => madeira_builds(10).await,
        (Build::Custom, _) | (_, Channel::Nightly) => Ok(Vec::new()),
        _ => {
            let repo = build.repo().unwrap_or_default();
            let list: Vec<serde_json::Value> = api(&format!("repos/{repo}/releases?per_page=20")).await?;
            Ok(list.iter().filter(|r| r["draft"] != true && r["tag_name"] != "nightly")
                .filter(|r| build != Build::Madeira || r["tag_name"].as_str().is_some_and(madeira_stable))
                .filter_map(|r| {
                    let tag = r["tag_name"].as_str()?;
                    let asset = r["assets"].as_array()?.iter().find(|a| {
                        let n = a["name"].as_str().unwrap_or("");
                        match build.asset() {
                            Some(name) => n == name,
                            None => n.to_lowercase().starts_with("madeira") && n.ends_with(".ipa"),
                        }
                    })?;
                    let sha256 = asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_string);
                    Some(Release { version: tag.trim_start_matches('v').to_string(), key: tag.to_string(),
                                   url: asset["browser_download_url"].as_str()?.to_string(), sha256, zipped: false,
                                   date: r["published_at"].as_str().unwrap_or("").get(..10).unwrap_or("").to_string() })
                }).collect())
        }
    }
}

/// GitHub's API, which allows 60 requests an hour without signing in.
async fn api<T: serde::de::DeserializeOwned>(path: &str) -> Result<T, String> {
    let r = client(Duration::from_secs(20)).get(format!("https://api.github.com/{path}"))
        .header("Accept", "application/vnd.github+json").send().await.map_err(|e| e.to_string())?;
    let status = r.status().as_u16();
    if status == 403 || status == 429 {
        return Err("GitHub's API is limiting requests from this network for now. Try again in a while.".into());
    }
    if !r.status().is_success() {
        return Err(format!("GitHub's API answered HTTP {status}"));
    }
    r.json().await.map_err(|e| format!("GitHub's API: {e}"))
}

/// Madeira's newest CI builds of `main`, one per commit, newest first: only
/// uploads by a run of the branch in the repository itself (a fork's pull
/// request uploads the artifact too), and only those GitHub records a
/// SHA-256 for, since nothing else vouches for what nightly.link hands over.
async fn madeira_builds(count: usize) -> Result<Vec<Release>, String> {
    let list: serde_json::Value = api(&format!("repos/{MADEIRA_REPO}/actions/artifacts?name={MADEIRA_ARTIFACT}&per_page=100")).await?;
    let mut seen = Vec::new();
    let mut out = Vec::new();
    let mut artifacts: Vec<&serde_json::Value> = list["artifacts"].as_array().into_iter().flatten().collect();
    artifacts.sort_by(|a, b| b["created_at"].as_str().unwrap_or("").cmp(a["created_at"].as_str().unwrap_or("")));
    for a in artifacts {
        let run = &a["workflow_run"];
        let own = run["head_branch"] == "main" && run["head_repository_id"] == run["repository_id"];
        let sha = a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_lowercase);
        let commit = run["head_sha"].as_str().unwrap_or("");
        let (Some(id), Some(sha)) = (a["id"].as_u64(), sha) else { continue };
        if !own || a["expired"] == true || a["name"] != MADEIRA_ARTIFACT || commit.len() < 7 || sha.len() != 64
            || seen.contains(&commit.to_string()) {
            continue;
        }
        seen.push(commit.to_string());
        out.push(Release { version: commit[..7].to_string(), key: sha.clone(), sha256: Some(sha), zipped: true,
                           url: format!("https://nightly.link/{MADEIRA_REPO}/actions/artifacts/{id}.zip"),
                           date: a["created_at"].as_str().unwrap_or("").get(..10).unwrap_or("").to_string() });
        if out.len() >= count {
            break;
        }
    }
    Ok(out)
}

/// AltStore Classic's versions in its source that run on iOS `ios`, newest
/// first: from 2.3 on, over HTTPS, inside the source's min/max iOS.
async fn altstore_versions(ios: &str) -> Result<Vec<Release>, String> {
    let r = client(Duration::from_secs(20)).get(ALTSTORE_SOURCE).send().await
        .map_err(|e| format!("Couldn't reach AltStore's source ({e})."))?;
    if !r.status().is_success() {
        return Err(format!("AltStore's source answered HTTP {}.", r.status()));
    }
    let doc: serde_json::Value = r.json().await.map_err(|e| format!("AltStore's source isn't readable: {e}"))?;
    let app = doc["apps"].as_array().into_iter().flatten()
        .find(|a| a["bundleIdentifier"] == "com.rileytestut.AltStore")
        .ok_or("AltStore's source doesn't list AltStore.")?;
    let os = version_numbers(ios);
    Ok(app["versions"].as_array().into_iter().flatten().filter_map(|v| {
        let version = v["version"].as_str()?;
        let url = v["downloadURL"].as_str().filter(|u| u.starts_with("https://"))?;
        let fits = |bound: &str, low: bool| {
            let b = version_numbers(bound);
            b.is_empty() || os.is_empty() || if low { at_least(&os, &b) } else { at_least(&b, &os) }
        };
        if !at_least(&version_numbers(version), &ALTSTORE_OLDEST) || !fits(v["minOSVersion"].as_str().unwrap_or(""), true)
            || !fits(v["maxOSVersion"].as_str().unwrap_or(""), false) {
            return None;
        }
        let sha256 = v["sha256"].as_str().map(str::to_lowercase).filter(|s| s.len() == 64);
        Some(Release { version: version.to_string(), url: url.to_string(),
                       key: sha256.clone().unwrap_or_else(|| url.to_string()), sha256, zipped: false,
                       date: v["date"].as_str().unwrap_or("").get(..10).unwrap_or("").to_string() })
    }).collect())
}

/// `release` as `dest`, unless the file kept there is it already; checked
/// against its SHA-256 when one is known, and to be an IPA. `progress` gets
/// bytes done and the total.
pub async fn download(build: Build, channel: Channel, release: &Release, dest: &Path,
                      progress: &dyn Fn(u64, u64)) -> Result<PathBuf, String> {
    if let Some(k) = kept(dest).filter(|k| k.key == release.key) {
        logf!("catalog: {} is {} {} already: not downloaded again", dest.display(), build.name(), k.version);
        return Ok(dest.to_path_buf());
    }
    files::make_dirs(&downloads_dir()).map_err(|e| format!("Couldn't make siboot X's downloads folder: {e}"))?;
    let part = dest.with_extension("part");
    let (size, sha256) = fetch(&release.url, &part, progress).await?;
    if let Some(want) = release.sha256.as_deref().filter(|w| *w != sha256) {
        let _ = std::fs::remove_file(&part);
        return Err(format!("The download isn't the file expected (SHA-256 {sha256}, not {want}), so it isn't installed."));
    }
    let (size, sha256) = if release.zipped {
        let ipa = dest.with_extension("unzipping");
        let unpacked = crate::rt::block_in_place(|| unzip_ipa(&part, &ipa));
        let _ = std::fs::remove_file(&part);
        let size = unpacked?;
        files::replace(&ipa, &part).map_err(|e| e.to_string())?;
        (size, hash_file(&part)?)
    } else {
        (size, sha256)
    };
    if !is_zip(&part) {
        let _ = std::fs::remove_file(&part);
        return Err(format!("What came from {} isn't an IPA (an error page, say).", host_of(&release.url)));
    }
    files::replace(&part, dest).map_err(|e| format!("Couldn't keep the download: {e}"))?;
    let kept = Kept { build, channel, version: release.version.clone(), key: release.key.clone(), size, sha256 };
    let _ = state::write_private(&info_path(dest), &serde_json::to_vec_pretty(&kept).unwrap_or_default());
    Ok(dest.to_path_buf())
}

pub fn host_of(url: &str) -> String {
    url.split("://").nth(1).and_then(|rest| rest.split(['/', ':', '?']).next()).unwrap_or(url).to_string()
}

/// How far a download is, in MB: how much has arrived when the server
/// doesn't say how much there is (`total` 0).
pub fn amount(done: u64, total: u64) -> String {
    let mb = done / 1_000_000;
    if total > 0 { format!("{mb} of {} MB", (total / 1_000_000).max(mb)) } else { format!("{mb} MB") }
}

/// How long a download waits for its server's answer, and then for more of
/// the file.
const ANSWER: Duration = Duration::from_secs(60);
const STALLED: Duration = Duration::from_secs(30);
/// The pauses before one that broke off is asked for again, while nothing
/// new comes: before the file has started to arrive, and after. In tests, ms.
const FIRST_PAUSES: [u64; 2] = [1, 3];
const PAUSES: [u64; 4] = [2, 4, 8, 15];
const SECOND: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 1000 });

/// What has arrived of a download, in `dest`, which goes with it unless the
/// download ends well (`keep`).
struct Part {
    dest: PathBuf,
    file: std::fs::File,
    digest: Sha256,
    size: u64,
    /// The file's, 0 when the server doesn't say.
    total: u64,
    etag: String,
    changed: String,
    pending: Vec<u8>,
    keep: bool,
}

impl Drop for Part {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.dest);
        }
    }
}

impl Part {
    fn new(dest: &Path) -> std::io::Result<Part> {
        Ok(Part { dest: dest.into(), file: std::fs::File::create(dest)?, digest: Sha256::new(), size: 0, total: 0,
                  etag: String::new(), changed: String::new(), pending: Vec::with_capacity(4 << 20), keep: false })
    }

    fn start_over(&mut self) -> std::io::Result<()> {
        self.file.set_len(0)?;
        std::io::Seek::rewind(&mut self.file)?;
        self.pending.clear();
        (self.digest, self.size, self.total) = (Sha256::new(), 0, 0);
        Ok(())
    }

    fn add(&mut self, piece: &[u8]) -> std::io::Result<()> {
        self.digest.update(piece);
        self.size += piece.len() as u64;
        self.pending.extend_from_slice(piece);
        if self.pending.len() >= 4 << 20 { self.flush() } else { Ok(()) }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.write_all(&self.pending)?;
        self.pending.clear();
        Ok(())
    }

    /// The headers that ask for what's missing, of the same file.
    fn request(&self) -> Vec<(&'static str, String)> {
        // Its bytes as they are, so the rest can be asked for.
        let mut h = vec![("Accept-Encoding", "identity".to_string())];
        if self.size > 0 {
            h.push(("Range", format!("bytes={}-", self.size)));
            // A weak ETag can't be used here.
            let same = if self.etag.is_empty() || self.etag.starts_with("W/") { &self.changed } else { &self.etag };
            if !same.is_empty() {
                h.push(("If-Range", same.clone()));
            }
        }
        h
    }

    /// Whether an answer's body goes on from here, or starts the file.
    fn takes(&mut self, r: &http::Response) -> std::io::Result<bool> {
        let said = |name: &str| r.headers().get(name).unwrap_or("").to_string();
        let etag = said("ETag");
        if r.status().as_u16() == 200 {
            self.start_over()?;
            (self.total, self.etag, self.changed) = (r.content_length().unwrap_or(0), etag, said("Last-Modified"));
            return Ok(true);
        }
        // "bytes <first>-<last>/<size>". GitHub's storage takes no notice of If-Range: the ETag tells another file.
        let range = said("Content-Range");
        let first = range.strip_prefix("bytes ").and_then(|t| t.split('-').next()).and_then(|n| n.parse::<u64>().ok());
        Ok(first == Some(self.size) && (self.etag.is_empty() || etag.is_empty() || etag == self.etag))
    }
}

/// `url` into `dest`, written a few MB at a time (each write is a call to
/// rootshell); its size and SHA-256. `progress` gets the bytes done and the
/// total, 0 when the server doesn't say it. A download that drops or stalls
/// goes on from where it stopped, as iLoader X's does (ResumingDownload): the
/// rest is asked of the storage link `url` redirects to, and of `url` again
/// once that has expired. What ends it early, a cancel included, leaves no
/// part of a file behind.
pub async fn fetch(url: &str, dest: &Path, progress: &dyn Fn(u64, u64)) -> Result<(u64, String), String> {
    let write = |e: std::io::Error| format!("Couldn't write the download: {e}");
    let mut part = Part::new(dest).map_err(write)?;
    fetch_part(url, &mut part, progress).await?;
    part.flush().map_err(write)?;
    part.keep = true;
    Ok((part.size, hex::encode(part.digest.clone().finalize())))
}

async fn fetch_part(url: &str, part: &mut Part, progress: &dyn Fn(u64, u64)) -> Result<(), String> {
    let write = |e: std::io::Error| format!("Couldn't write the download: {e}");
    let client = client(ANSWER);
    let (mut begun, mut tries, mut storage) = (false, 0usize, None::<String>);
    loop {
        let (before, link) = (part.size, storage.clone().unwrap_or_else(|| url.to_string()));
        let mut ask = client.get(&link).timeout(if begun { STALLED } else { ANSWER });
        for (k, v) in part.request() {
            ask = ask.header(k, v);
        }
        let broke = |e: http::Error, begun: bool| {
            // Waiting longer where nothing answers, or for a certificate that isn't trusted, only takes longer.
            let over = e.kind == http::ErrorKind::Url || (e.is_timeout() && !begun) || e.to_string().to_lowercase().contains("certificate");
            let why = if begun { format!("The download broke off: {e}") } else { format!("Couldn't download from {}: {e}", host_of(&link)) };
            if over { Err(why) } else { Ok(why) }
        };
        let why = match ask.send().await {
            Err(e) => broke(e, begun)?,
            Ok(mut r) => match r.status().as_u16() {
                416 if part.total > 0 && part.size == part.total => return Ok(()),
                200 | 206 => if part.takes(&r).map_err(write)? {
                    begun = true;
                    storage = Some(r.url().to_string());
                    r.patience(STALLED);
                    progress(part.size, part.total);
                    let ended = loop {
                        match r.chunk().await {
                            Ok(Some(piece)) => {
                                part.add(&piece).map_err(write)?;
                                progress(part.size, part.total);
                            }
                            Ok(None) => break None,
                            Err(e) => break Some(e),
                        }
                    };
                    match ended {
                        Some(e) => broke(e, begun)?,
                        None if part.size >= part.total => return Ok(()),
                        None => format!("The download stopped at {} of {} bytes.", part.size, part.total),
                    }
                } else {
                    part.start_over().map_err(write)?;
                    storage = None;
                    format!("{} sent another part, or another file, than the one asked for.", host_of(&link))
                },
                status => {
                    let (refusal, later) = (format!("{} answered HTTP {}", host_of(&link), r.status()), r.headers().get("Retry-After").is_some());
                    if storage.is_some() && !later {
                        storage = None;     // expired, most likely: `url` leads to a new one, or gives the answer
                        continue;
                    }
                    if later || !(500..600).contains(&status) {
                        return Err(refusal);
                    }
                    refusal
                }
            },
        };
        tries = if part.size > before { 0 } else { tries + 1 };
        let pauses: &[u64] = if begun { &PAUSES } else { &FIRST_PAUSES };
        if tries > pauses.len() {
            return Err(why);
        }
        let pause = if tries > 0 { pauses[tries - 1] } else { 1 };
        logf!("catalog: {why} Asking for {} in {pause} s", if part.size > 0 { "the rest" } else { "it again" });
        crate::rt::time::sleep(SECOND * pause as u32).await;
    }
}

fn hash_file(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        crate::rt::check_in();
    }
    Ok(hex::encode(hasher.finalize()))
}

/// The IPA inside a CI build's zip, written to `dest`; its size.
fn unzip_ipa(zip_path: &Path, dest: &Path) -> Result<u64, String> {
    let file = std::fs::File::open(zip_path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::with_capacity(1 << 20, file))
        .map_err(|_| "The CI build isn't a zip.".to_string())?;
    let name = zip.file_names().find(|n| n.to_lowercase().ends_with(".ipa")).map(str::to_string)
        .ok_or("The CI build holds no IPA.")?;
    let mut entry = zip.by_name(&name).map_err(|e| e.to_string())?;
    let mut out = std::fs::File::create(dest).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 4 << 20];
    let mut size = 0u64;
    loop {
        let n = entry.read(&mut buf).map_err(|e| format!("Couldn't unpack {name}: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        size += n as u64;
        crate::rt::check_in();
    }
    Ok(size)
}

/// An IPA is a zip: an error page or a cut-off download isn't.
pub fn is_zip(path: &Path) -> bool {
    let mut magic = [0u8; 4];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && &magic == b"PK\x03\x04"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testweb::{read_request, Asked, Web};
    use std::sync::{Arc, Mutex};

    /// How a file is sent: whole, without saying its size, cut halfway, and
    /// in the parts asked for, a third of it at most each time.
    #[derive(Clone, Copy, PartialEq)]
    enum How { Sized, Unsized, Cut, Ranges }

    /// "/start" leads to "/storage" when `redirect`. `refuse`: (path, status
    /// line and headers) for the next asks.
    struct Files {
        data: Vec<u8>,
        tag: &'static str,
        how: How,
        redirect: bool,
        refuse: Vec<(&'static str, &'static str)>,
        asked: Vec<String>,
        ranges: Vec<usize>,
        /// Another file is there once this many were asked.
        swap: Option<(usize, Vec<u8>)>,
        /// The storage link expires once this many were asked.
        expires: usize,
    }

    fn bytes(seed: u32) -> Vec<u8> {
        (0..400_000u32).flat_map(|n| (n.wrapping_mul(2_654_435_761) ^ seed).to_le_bytes()).collect()
    }

    fn server(how: How, redirect: bool) -> (Web, Arc<Mutex<Files>>) {
        let files = Arc::new(Mutex::new(Files { data: bytes(1), tag: "\"one\"", how, redirect, refuse: vec![], asked: vec![], ranges: vec![],
                                                swap: None, expires: usize::MAX }));
        let its = files.clone();
        let web = Web::raw(move |mut c| {
            let Some(a) = read_request(&mut c) else { return };
            let Asked { path, .. } = &a;
            let (head, body) = {
                let mut f = its.lock().unwrap();
                f.asked.push(path.clone());
                if f.asked.len() == f.expires {
                    f.refuse.push(("/storage", "403 Expired"));
                }
                let so_far = f.asked.len();
                if let Some((_, new)) = f.swap.take_if(|(n, _)| *n == so_far) {
                    (f.data, f.tag) = (new, "\"new\"");
                }
                if let Some(i) = f.refuse.iter().position(|(p, _)| p == path) {
                    (format!("HTTP/1.1 {}\r\nContent-Length: 0", f.refuse.remove(i).1), vec![])
                } else if path == "/start" && f.redirect {
                    ("HTTP/1.1 302 Found\r\nLocation: /storage\r\nContent-Length: 0".into(), vec![])
                } else {
                    let n = f.data.len();
                    match f.how {
                        How::Sized => (format!("HTTP/1.1 200 OK\r\nContent-Length: {n}"), f.data.clone()),
                        How::Unsized => ("HTTP/1.1 200 OK".into(), f.data.clone()),
                        How::Cut => (format!("HTTP/1.1 200 OK\r\nContent-Length: {n}"), f.data[..n / 2].to_vec()),
                        How::Ranges => {
                            let asked = a.header("range").strip_prefix("bytes=").and_then(|r| r.trim_end_matches('-').parse::<usize>().ok());
                            let at = asked.unwrap_or(0);
                            f.ranges.push(at);
                            let first = if asked.is_some() { format!("206 Part\r\nContent-Range: bytes {at}-{}/{n}", n - 1) } else { "200 OK".into() };
                            (format!("HTTP/1.1 {first}\r\nETag: {}\r\nContent-Length: {}", f.tag, n - at), f.data[at..n.min(at + n / 3 + 1)].to_vec())
                        }
                    }
                }
            };
            let _ = c.write_all(format!("{head}\r\nConnection: close\r\n\r\n").as_bytes()).and_then(|_| c.write_all(&body));
        });
        (web, files)
    }

    /// (size and SHA-256, or why not; the file; what was shown).
    fn got(web: &Web) -> (Result<(u64, String), String>, Option<Vec<u8>>, Vec<(u64, u64)>) {
        let dir = state::scratch("fetch");
        std::fs::create_dir_all(&dir).unwrap();
        let (dest, seen) = (dir.join("x.part"), std::cell::RefCell::new(vec![]));
        let out = crate::rt::block_on(fetch(&format!("{}start", web.url), &dest, &|d, t| seen.borrow_mut().push((d, t))));
        let file = std::fs::read(&dest).ok();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), usize::from(file.is_some()));
        let _ = std::fs::remove_dir_all(&dir);
        (out, file, seen.into_inner())
    }

    fn sha(data: &[u8]) -> String {
        hex::encode(Sha256::digest(data))
    }

    #[test]
    fn how_far_in_words() {
        assert_eq!(amount(3_000_000, 48_000_000), "3 of 48 MB");
        assert_eq!(amount(3_000_000, 0), "3 MB");
        assert_eq!(amount(49_000_000, 48_000_000), "49 of 49 MB", "a server that said too little");
    }

    #[test]
    fn a_size_the_server_says_or_not() {
        for how in [How::Sized, How::Unsized] {
            let (web, _) = server(how, false);
            let (out, file, seen) = got(&web);
            let data = bytes(1);
            let (n, total) = (data.len() as u64, if how == How::Sized { data.len() as u64 } else { 0 });
            assert_eq!(out.unwrap(), (n, sha(&data)));
            assert!(file.unwrap() == data);
            assert_eq!((seen[0], *seen.last().unwrap()), ((0, total), (n, total)));
        }
    }

    #[test]
    fn a_download_goes_on_from_where_it_stopped() {
        let (web, files) = server(How::Ranges, true);
        let (out, file, seen) = got(&web);
        let (data, f) = (bytes(1), files.lock().unwrap());
        let third = data.len() / 3 + 1;
        assert_eq!(out.unwrap(), (data.len() as u64, sha(&data)));
        assert!(file.unwrap() == data);
        assert_eq!(f.ranges, [0, third, 2 * third]);
        assert_eq!(f.asked, ["/start", "/storage", "/storage", "/storage"]);
        assert!(seen.is_sorted(), "what's shown never goes back");
    }

    #[test]
    fn an_expired_storage_link_is_asked_for_again() {
        let (web, files) = server(How::Ranges, true);
        files.lock().unwrap().expires = 3;
        assert!(got(&web).1.unwrap() == bytes(1));
        assert_eq!(files.lock().unwrap().asked, ["/start", "/storage", "/storage", "/start", "/storage", "/storage"]);
    }

    #[test]
    fn another_file_there_since_starts_over() {
        let (web, files) = server(How::Ranges, true);
        files.lock().unwrap().swap = Some((3, bytes(2)));
        let (out, file, _) = got(&web);
        assert!(file.unwrap() == bytes(2) && out.unwrap().1 == sha(&bytes(2)));
        assert_eq!(files.lock().unwrap().ranges[2], 0);
    }

    #[test]
    fn which_refusals_are_asked_again() {
        let (web, files) = server(How::Sized, false);
        files.lock().unwrap().refuse = vec![("/start", "503 Busy"), ("/start", "502 Busy")];
        assert!(got(&web).0.is_ok());
        assert_eq!(files.lock().unwrap().asked.len(), 3);
        for (refusal, times) in [("404 No", 1), ("503 Busy\r\nRetry-After: 60", 1), ("500 Broken", 3)] {
            {
                let mut f = files.lock().unwrap();
                f.asked.clear();
                f.refuse = vec![("/start", refusal); 9];
            }
            let (out, file, _) = got(&web);
            assert!(out.unwrap_err().contains(&format!("answered HTTP {}", &refusal[..3])));
            assert_eq!((files.lock().unwrap().asked.len(), file), (times, None), "{refusal}");
        }
    }

    /// This server only knows how to start over, which never gets any further.
    #[test]
    fn a_download_cut_short_leaves_nothing() {
        let (web, files) = server(How::Cut, false);
        let (out, file, _) = got(&web);
        assert!(out.unwrap_err().starts_with("The download"));
        assert_eq!((file, files.lock().unwrap().asked.len()), (None, 2 + PAUSES.len()));
    }

    #[test]
    fn a_cancel_leaves_nothing() {
        let web = Web::raw(|mut c| {
            read_request(&mut c);
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\nPK\x03\x04 and no more");
            std::thread::sleep(Duration::from_secs(2));
        });
        let dir = state::scratch("cancel");
        std::fs::create_dir_all(&dir).unwrap();
        let (url, dest) = (web.url.clone(), dir.join("x.part"));
        crate::rt::block_on(async {
            let part = dest.clone();
            let task = crate::rt::spawn(async move { fetch(&url, &part, &|_, _| {}).await });
            crate::rt::time::sleep(Duration::from_millis(200)).await;
            assert!(dest.exists());
            task.abort();
            crate::rt::time::sleep(Duration::from_millis(20)).await;
        });
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A custom IPA, once installed, moves to a name of its own, with what it
    /// is beside it, so the next custom one can't take its place.
    #[test]
    fn an_installed_custom_ipa_is_kept_under_its_own_name() {
        let dir = state::scratch("keep-custom");
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("Custom.ipa");
        std::fs::write(&first, b"PK\x03\x04first").unwrap();
        let kept = keep_custom_in(&dir, &first, "com.example.one", "1.0");
        assert_eq!(kept, dir.join("Custom (com.example.one).ipa"));
        assert!(!first.exists());
        let info: Kept = serde_json::from_slice(&std::fs::read(info_path(&kept)).unwrap()).unwrap();
        assert_eq!((info.build, info.version.as_str(), info.size), (Build::Custom, "1.0", 9));
        // The next custom IPA lands at Custom.ipa again and leaves the first alone.
        std::fs::write(&first, b"PK\x03\x04second").unwrap();
        let second = keep_custom_in(&dir, &first, "com.example.two", "2.0");
        assert_eq!(std::fs::read(&kept).unwrap(), b"PK\x03\x04first");
        assert_eq!(std::fs::read(&second).unwrap(), b"PK\x03\x04second");
        // Kept already (a refresh signing it again): it stays where it is.
        assert_eq!(keep_custom_in(&dir, &kept, "com.example.one", "1.0"), kept);
        // Gone: where it was is all there is to say.
        let gone = dir.join("nothing.ipa");
        assert_eq!(keep_custom_in(&dir, &gone, "com.example.three", "3"), gone);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tags_and_versions() {
        assert_eq!(tag_of("https://github.com/x/y/releases/download/v1.4.0/iLoaderX.ipa").as_deref(), Some("v1.4.0"));
        assert_eq!(tag_of("https://github.com/x/y/releases/tag/0.7.0-alpha").as_deref(), Some("0.7.0-alpha"));
        assert_eq!(tag_of("https://github.com/x/y/releases/latest"), None);
        assert_eq!(upload_id("https://release-assets.githubusercontent.com/github-production-release-asset/1/abc-def?sp=r"),
                   "abc-def");
        assert_eq!(version_numbers("v0.2.0"), [0, 2, 0]);
        assert_eq!(version_numbers("2.3rc"), [2, 3]);
        assert!(madeira_stable("v0.2.0") && madeira_stable("0.10.1"));
        assert!(!madeira_stable("v0.1.3") && !madeira_stable("v0.2.0-beta") && !madeira_stable("nightly"));
        assert!(at_least(&[27, 2], &[17, 4]) && !at_least(&[2, 2, 9], &[2, 3]));
    }

    #[test]
    fn builds_are_recognized_by_their_bundle_id() {
        assert_eq!(Build::recognize("com.SideStore.SideStore", false), Some(Build::SideStore));
        assert_eq!(Build::recognize("com.SideStore.SideStore.ABCDE12345", false), Some(Build::SideStore));
        assert_eq!(Build::recognize("com.kdt.livecontainer", true), Some(Build::LiveContainer));
        assert_eq!(Build::recognize("com.kdt.livecontainer", false), None);
        assert_eq!(Build::recognize("com.willfaust.madeora", false), Some(Build::Madeira));
        assert_eq!(Build::recognize("com.rileytestut.AltStore", false), Some(Build::AltStore));
        assert_eq!(Build::recognize("com.rileytestut.AltStore.Beta", false), None);
        assert_eq!(Build::recognize("com.iamgasgass.iloaderx", false), Some(Build::ILoaderX));
        assert_eq!(Build::recognize("com.example.app", false), None);
        assert_eq!(Build::Madeira.channels(false), [Channel::Nightly]);
        assert_eq!(kept_path(Build::SideStore, Channel::Nightly, None).file_name().unwrap(), "SideStore-nightly.ipa");
        assert_eq!(kept_path(Build::AltStore, Channel::Stable, Some("2.3.3")).file_name().unwrap(), "AltStore (2.3.3).ipa");
    }
}
