//! Installed spokes and their assets.
//!
//! Until signed packages exist (M4), dev-channel runtimes load the development fixtures
//! in the repository's `spokes/` folder. Production runtimes load nothing, so no
//! unauthorized executable content can run there (see SECURITY.md gate).

use arcore_protocol::SpokeManifest;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const MAX_ASSET_BYTES: u64 = 512 * 1024;
/// Development builds only: extra folders of spokes to load (`;`-separated).
pub const DEV_SPOKE_DIRS_ENV: &str = "ARCORE_DEV_SPOKE_DIRS";
const MAX_ASSET_PATH: usize = 256;
/// Most spokes a runtime loads; any beyond it are rejected. `None` means no limit.
/// The public source snapshot is published with a limit of five.
pub const SPOKE_LIMIT: Option<usize> = Some(5);

#[derive(Debug, Clone)]
pub struct Spoke {
    pub manifest: SpokeManifest,
    root: PathBuf,
}

#[derive(Debug, Default)]
pub struct Catalog {
    spokes: BTreeMap<String, Spoke>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AssetError {
    #[error("unknown app")]
    UnknownApp,
    #[error("invalid asset path")]
    InvalidPath,
    #[error("asset not found")]
    NotFound,
    #[error("asset type not allowed")]
    TypeNotAllowed,
    #[error("asset too large")]
    TooLarge,
}

/// Content types a spoke package may serve. Anything else is refused.
fn mime_for(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    Some(match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => return None,
    })
}

/// Validate a request path such as `/index.html` and return the relative path.
///
/// Paths whose last segment has no extension (`/properties/12`, `/settings/`) are
/// client-side routes of a single-page app and resolve to `index.html`.
fn clean_path(raw: &str) -> Result<String, AssetError> {
    let p = raw.trim_start_matches('/');
    let p = p.strip_suffix('/').unwrap_or(p);
    let p = if p.is_empty() { "index.html" } else { p };
    let ok = p.len() <= MAX_ASSET_PATH
        && p.split('/').all(|seg| {
            !seg.is_empty()
                && !seg.starts_with('.')
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        });
    if !ok {
        return Err(AssetError::InvalidPath);
    }
    let last = p.rsplit('/').next().unwrap_or(p);
    if !last.contains('.') {
        return Ok("index.html".to_owned());
    }
    Ok(p.to_owned())
}

impl Spoke {
    /// Canonical package folder.
    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Catalog {
    /// Development fixtures for dev-channel builds; empty in production.
    ///
    /// Development builds also load spokes from the folders listed in
    /// [`DEV_SPOKE_DIRS_ENV`] (separated by `;`), so an app developed in another
    /// repository can be tried in the Hub before packages exist. Production builds
    /// ignore the variable.
    pub fn for_channel(dev: bool) -> Self {
        if !dev {
            return Self::default();
        }
        let mut dirs = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spokes")];
        if let Ok(extra) = std::env::var(DEV_SPOKE_DIRS_ENV) {
            dirs.extend(
                extra
                    .split(';')
                    .filter(|d| !d.trim().is_empty())
                    .map(|d| PathBuf::from(d.trim())),
            );
        }
        Self::from_dirs(&dirs, SPOKE_LIMIT)
    }

    /// Load spokes from each folder in turn. An app already loaded from an earlier
    /// folder is kept (repository fixtures win; an extra folder cannot replace them),
    /// and once `limit` spokes are loaded every further one is rejected.
    fn from_dirs(dirs: &[PathBuf], limit: Option<usize>) -> Self {
        let mut catalog = Self::default();
        for dir in dirs {
            for (id, spoke) in Self::load_dir(dir).spokes {
                if catalog.spokes.contains_key(&id) {
                    continue;
                }
                if limit.is_some_and(|max| catalog.spokes.len() >= max) {
                    eprintln!(
                        "arcore-runtime event=spoke_rejected reason=spoke_limit app={id} limit={}",
                        limit.unwrap_or_default()
                    );
                    continue;
                }
                catalog.spokes.insert(id, spoke);
            }
        }
        catalog
    }

    pub fn load_dir(dir: &Path) -> Self {
        let mut spokes = BTreeMap::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Self::default();
        };
        for entry in entries.flatten() {
            let root = entry.path();
            let Ok(bytes) = std::fs::read(root.join("manifest.json")) else {
                continue;
            };
            match SpokeManifest::from_json(&bytes) {
                Ok(manifest) => {
                    let Ok(root) = std::fs::canonicalize(&root) else {
                        continue;
                    };
                    spokes.insert(manifest.app_id.clone(), Spoke { manifest, root });
                }
                Err(e) => {
                    eprintln!("arcore-runtime event=manifest_rejected dir={root:?} error={e}")
                }
            }
        }
        Self { spokes }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Spoke> {
        self.spokes.values()
    }

    pub fn get(&self, app_id: &str) -> Option<&Spoke> {
        self.spokes.get(app_id)
    }

    pub fn list(&self) -> serde_json::Value {
        json!(
            self.spokes
                .values()
                .map(|s| json!({
                    "app_id": s.manifest.app_id,
                    "name": s.manifest.display.name,
                    "description": s.manifest.display.description,
                    "version": s.manifest.version.to_string(),
                    "service_routes": s.manifest.service.as_ref().map(|d| d.routes.clone()),
                }))
                .collect::<Vec<_>>()
        )
    }

    /// Read one asset of an installed spoke, refusing traversal, links that resolve
    /// outside the package, disallowed types, and oversized files.
    pub fn asset(
        &self,
        app_id: &str,
        raw_path: &str,
    ) -> Result<(Vec<u8>, &'static str), AssetError> {
        let spoke = self.get(app_id).ok_or(AssetError::UnknownApp)?;
        let rel = clean_path(raw_path)?;
        if rel == "manifest.json" {
            return Err(AssetError::NotFound);
        }
        let mime = mime_for(&rel).ok_or(AssetError::TypeNotAllowed)?;
        let full =
            std::fs::canonicalize(spoke.root.join(&rel)).map_err(|_| AssetError::NotFound)?;
        // Symlinks or junctions inside the package must not lead outside it.
        if !full.starts_with(&spoke.root) {
            return Err(AssetError::InvalidPath);
        }
        let meta = std::fs::metadata(&full).map_err(|_| AssetError::NotFound)?;
        if !meta.is_file() {
            return Err(AssetError::NotFound);
        }
        if meta.len() > MAX_ASSET_BYTES {
            return Err(AssetError::TooLarge);
        }
        let bytes = std::fs::read(&full).map_err(|_| AssetError::NotFound)?;
        Ok((bytes, mime))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures() -> Catalog {
        Catalog::for_channel(true)
    }

    #[test]
    fn loads_both_fixtures_and_production_loads_none() {
        let c = fixtures();
        assert!(c.get("com.arcore.sample-notes").is_some());
        assert!(c.get("com.arcore.sample-jobs").is_some());
        assert!(c.get("com.arcore.sample-api").is_some());
        assert!(
            Catalog::for_channel(false)
                .get("com.arcore.sample-notes")
                .is_none()
        );
    }

    #[test]
    fn rejects_spokes_beyond_the_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let template = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spokes/sample-notes/manifest.json"),
        )
        .expect("fixture manifest");
        for n in 1..=6 {
            let root = dir.path().join(format!("app{n}"));
            std::fs::create_dir(&root).expect("spoke folder");
            let manifest =
                template.replace("com.arcore.sample-notes", &format!("com.example.app{n}"));
            std::fs::write(root.join("manifest.json"), manifest).expect("manifest");
        }
        let dirs = [dir.path().to_path_buf()];

        let limited = Catalog::from_dirs(&dirs, Some(5));
        assert_eq!(limited.iter().count(), 5);
        assert!(limited.get("com.example.app5").is_some());
        assert!(limited.get("com.example.app6").is_none());

        assert_eq!(Catalog::from_dirs(&dirs, None).iter().count(), 6);
        // A spoke that is already loaded does not use up a second place.
        let twice = [dirs[0].clone(), dirs[0].clone()];
        assert_eq!(Catalog::from_dirs(&twice, Some(6)).iter().count(), 6);
    }

    #[test]
    fn serves_package_assets_with_types() {
        let (bytes, mime) = fixtures()
            .asset("com.arcore.sample-notes", "/")
            .expect("index");
        assert!(mime.starts_with("text/html"));
        assert!(!bytes.is_empty());
    }

    #[test]
    fn refuses_escapes_and_disallowed_assets() {
        let c = fixtures();
        let app = "com.arcore.sample-notes";
        for p in [
            "/../sample-jobs/index.html",
            "/..%2fsample-jobs/index.html",
            "/a/../../x.html",
            "/C:/Windows/win.ini",
            "/.hidden.js",
            "/a//b.js",
            "/a\\b.js",
        ] {
            assert_eq!(c.asset(app, p), Err(AssetError::InvalidPath), "{p}");
        }
        // Client-side routes of a single-page app load the app shell.
        let (index, _) = c.asset(app, "/index.html").expect("index");
        for route in ["/properties/12", "/settings/", "/a/b/c"] {
            assert_eq!(c.asset(app, route).expect(route).0, index, "{route}");
        }
        assert_eq!(c.asset(app, "/manifest.json"), Err(AssetError::NotFound));
        assert_eq!(c.asset(app, "/run.exe"), Err(AssetError::TypeNotAllowed));
        assert_eq!(c.asset(app, "/missing.js"), Err(AssetError::NotFound));
        assert_eq!(
            c.asset("com.example.nope", "/index.html"),
            Err(AssetError::UnknownApp)
        );
    }
}
