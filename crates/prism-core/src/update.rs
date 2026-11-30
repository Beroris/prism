//! Reading GitHub's answer about Prism's latest release: whether it's newer, and which of its
//! files this copy installs from. The host does the asking, downloading and installing.

use serde::Deserialize;

/// Asked for the latest release, and nothing about the user.
pub const LATEST_RELEASE: &str = "https://api.github.com/repos/Beroris/prism/releases/latest";
/// The only place a release's files may come from.
pub const DOWNLOADS_FROM: &str = "https://github.com/";
/// The releases page, for a copy that can't install a new version itself.
pub const RELEASES_PAGE: &str = "https://github.com/Beroris/prism/releases/latest";

/// How this copy of Prism takes a new version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Installed by Setup: runs the new Setup.
    Installed,
    /// Named "…Portable…": swaps its own exe for the new one.
    Portable,
    /// Anything else, such as a build from source: links to the release page.
    Other,
}

impl Kind {
    pub fn installs_itself(self) -> bool {
        self != Kind::Other
    }

    /// The end of the release file's name this kind of copy installs from.
    fn asset_suffix(self) -> Option<&'static str> {
        match self {
            Kind::Installed => Some("-Setup.exe"),
            Kind::Portable => Some("-Portable.exe"),
            Kind::Other => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    /// Such as "1.1.0".
    pub version: String,
    /// The release's page, with its notes.
    pub page: String,
    /// The file to install from, when this kind of copy installs itself.
    pub download: Option<Download>,
}

/// A release file this copy can install from. It always comes with the size and SHA-256 GitHub
/// lists for it: a file listed without either isn't offered, since there would be nothing to
/// check the download against.
#[derive(Debug, Clone, PartialEq)]
pub struct Download {
    pub name: String,
    pub url: String,
    /// In bytes, never 0.
    pub size: u64,
    /// 64 lowercase hex digits.
    pub sha256: String,
}

/// The most a release file may weigh. Prism's are a few megabytes; anything near this is wrong.
pub const MAX_DOWNLOAD: u64 = 64 << 20;

#[derive(Deserialize)]
struct ReleaseJson {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<AssetJson>,
}

#[derive(Deserialize)]
struct AssetJson {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    /// Such as "sha256:0123…".
    #[serde(default)]
    digest: Option<String>,
}

/// "1.2.3" or "v1.2.3". Anything else, like "1.2.3-beta", isn't a release to offer.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let text = text.trim();
    let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
    let mut parts = text.split('.');
    let mut number = || -> Option<u64> {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let version = (number()?, number()?, number()?);
    parts.next().is_none().then_some(version)
}

/// Reads GitHub's answer for the latest release. `Ok(None)` when it isn't newer than `current`.
pub fn parse_release(json: &[u8], kind: Kind, current: &str) -> Result<Option<Release>, String> {
    let release: ReleaseJson = serde_json::from_slice(json).map_err(|_| "GitHub's answer didn't make sense.".to_string())?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let (Some(version), Some(current)) = (parse_version(&release.tag_name), parse_version(current)) else {
        return Ok(None);
    };
    if version <= current {
        return Ok(None);
    }
    let download = kind.asset_suffix().and_then(|suffix| {
        release
            .assets
            .into_iter()
            .find(|a| a.name.ends_with(suffix) && is_plain_file_name(&a.name) && a.browser_download_url.starts_with(DOWNLOADS_FROM))
            .and_then(|a| {
                let sha256 = sha256_digest(a.digest.as_deref()?)?;
                (1..=MAX_DOWNLOAD).contains(&a.size).then_some(Download { sha256, name: a.name, url: a.browser_download_url, size: a.size })
            })
    });
    let page = if release.html_url.starts_with(DOWNLOADS_FROM) { release.html_url } else { RELEASES_PAGE.to_string() };
    Ok(Some(Release { version: format!("{}.{}.{}", version.0, version.1, version.2), page, download }))
}

/// The hex of a digest written "sha256:…", lowercase. Anything else isn't one to check against.
fn sha256_digest(digest: &str) -> Option<String> {
    let hex = digest.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex.to_ascii_lowercase())
}

/// A file name with no folder in it, so it can't be saved anywhere but where it's meant to go.
pub fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', ':']) && name != "." && name != ".." && !name.starts_with('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(tag: &str, extra: &str) -> Vec<u8> {
        format!(
            r#"{{"tag_name":"{tag}","html_url":"https://github.com/Beroris/prism/releases/tag/{tag}",{extra}"assets":[
                {{"name":"Prism-1.1.0-Setup.exe","browser_download_url":"https://github.com/Beroris/prism/releases/download/v1.1.0/Prism-1.1.0-Setup.exe","size":900000,"digest":"sha256:ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789"}},
                {{"name":"Prism-1.1.0-Portable.exe","browser_download_url":"https://github.com/Beroris/prism/releases/download/v1.1.0/Prism-1.1.0-Portable.exe","size":1500000,"digest":"sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}}
            ]}}"#
        )
        .into_bytes()
    }

    /// A release with one Setup file, listed with `size` and `digest` as given.
    fn listed(size: &str, digest: &str) -> Vec<u8> {
        format!(
            r#"{{"tag_name":"v2.0.0","assets":[{{"name":"Prism-2.0.0-Setup.exe","browser_download_url":"https://github.com/Beroris/prism/releases/download/v2.0.0/Prism-2.0.0-Setup.exe"{size}{digest}}}]}}"#
        )
        .into_bytes()
    }

    #[test]
    fn a_file_without_a_size_and_sha256_is_not_offered() {
        const SHA: &str = r#","digest":"sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef""#;
        let download = |size: &str, digest: &str| parse_release(&listed(size, digest), Kind::Installed, "1.0.0").unwrap().unwrap().download;
        assert!(download(r#","size":900000"#, SHA).is_some());
        // No digest, one that isn't SHA-256, one that's cut short, and one that isn't hex.
        assert_eq!(download(r#","size":900000"#, ""), None);
        assert_eq!(download(r#","size":900000"#, r#","digest":"md5:0123456789abcdef0123456789abcdef""#), None);
        assert_eq!(download(r#","size":900000"#, r#","digest":"sha256:0123""#), None);
        assert_eq!(download(r#","size":900000"#, &SHA.replace("0123", "wxyz")), None);
        // No size, none at all, and one too large to be Prism.
        assert_eq!(download("", SHA), None);
        assert_eq!(download(r#","size":0"#, SHA), None);
        assert_eq!(download(&format!(r#","size":{}"#, MAX_DOWNLOAD + 1), SHA), None);
        // The newer version is still reported, so the release page can be offered.
        assert_eq!(parse_release(&listed("", ""), Kind::Installed, "1.0.0").unwrap().unwrap().version, "2.0.0");
    }

    #[test]
    fn versions_are_plain_semver() {
        assert_eq!(parse_version("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("v10.0.1"), Some((10, 0, 1)));
        assert_eq!(parse_version(" V1.0.0 "), Some((1, 0, 0)));
        for bad in ["1.2", "1.2.3.4", "1.2.3-beta", "1..3", "", "v", "1.2.x", "+1.2.3"] {
            assert_eq!(parse_version(bad), None, "{bad}");
        }
        assert!(parse_version("1.10.0") > parse_version("1.9.9"));
    }

    #[test]
    fn only_a_newer_release_is_offered() {
        assert_eq!(parse_release(&answer("v1.1.0", ""), Kind::Installed, "1.1.0"), Ok(None));
        assert_eq!(parse_release(&answer("v1.0.9", ""), Kind::Installed, "1.1.0"), Ok(None));
        assert_eq!(parse_release(&answer("v1.1.0", r#""prerelease":true,"#), Kind::Installed, "1.0.0"), Ok(None));
        assert_eq!(parse_release(&answer("v1.1.0", r#""draft":true,"#), Kind::Installed, "1.0.0"), Ok(None));
        assert_eq!(parse_release(&answer("v1.1.0-rc1", ""), Kind::Installed, "1.0.0"), Ok(None));
        assert!(parse_release(b"not json", Kind::Installed, "1.0.0").is_err());
    }

    #[test]
    fn each_copy_gets_its_own_file() {
        let setup = parse_release(&answer("v1.1.0", ""), Kind::Installed, "1.0.0").unwrap().unwrap();
        assert_eq!(setup.version, "1.1.0");
        let d = setup.download.unwrap();
        assert_eq!(d.name, "Prism-1.1.0-Setup.exe");
        assert_eq!(d.size, 900000);
        assert_eq!(d.sha256, "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789");
        let portable = parse_release(&answer("v1.1.0", ""), Kind::Portable, "1.0.0").unwrap().unwrap();
        assert_eq!(portable.download.unwrap().name, "Prism-1.1.0-Portable.exe");
        let other = parse_release(&answer("v1.1.0", ""), Kind::Other, "1.0.0").unwrap().unwrap();
        assert_eq!(other.download, None);
        assert_eq!(other.page, "https://github.com/Beroris/prism/releases/tag/v1.1.0");
    }

    #[test]
    fn files_from_elsewhere_are_refused() {
        let json = br#"{"tag_name":"v2.0.0","html_url":"https://evil.example/","assets":[
            {"name":"Prism-2.0.0-Setup.exe","browser_download_url":"https://evil.example/Prism-2.0.0-Setup.exe"},
            {"name":"..\\Prism-2.0.0-Portable.exe","browser_download_url":"https://github.com/x"}]}"#;
        let r = parse_release(json, Kind::Installed, "1.0.0").unwrap().unwrap();
        assert_eq!(r.download, None);
        assert_eq!(r.page, RELEASES_PAGE);
        assert_eq!(parse_release(json, Kind::Portable, "1.0.0").unwrap().unwrap().download, None);
        assert!(!is_plain_file_name("a/b.exe") && !is_plain_file_name("C:x.exe") && !is_plain_file_name(".."));
        assert!(is_plain_file_name("Prism-1.1.0-Setup.exe"));
    }
}
