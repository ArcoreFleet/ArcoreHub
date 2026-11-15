//! The authority this Hub is enrolled with (TRUST-02, SRV-08, SRV-11 first part).
//!
//! - **Import** verifies an `.arcoreprofile` against the roots embedded in this build
//!   and stores it in the encrypted runtime database. A different authority replaces
//!   the stored one only with an explicit `replace` (the Hub asks the user).
//! - **Check** reaches the control plane over pinned TLS (`pinned`), trying the
//!   endpoints in order.
//! - **Refresh** fetches the latest signed configuration from the control plane and
//!   stores it only if it verifies, belongs to the same authority, and is not older
//!   (rollback protection). Endpoint and pin changes arrive this way and nowhere else:
//!   there is no unsigned local override.
//!
//! Sign-in and device enrollment build on this next (SRV-11 remainder, AUTH-02).

use crate::pinned;
use arcore_trust::{Environment, Profile, Root, TrustError, Verified, roots, verify_profile};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Development builds only: an extra root (Root JSON) for integration tests, so they
/// can sign profiles without the real development root's private key. Compiled out
/// of production builds.
pub const DEV_TEST_ROOT_ENV: &str = "ARCORE_DEV_TEST_ROOT";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn i(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

pub struct Authority {
    db: Mutex<Connection>,
    environment: Environment,
}

struct Stored {
    profile: Profile,
    authority_id: String,
    version: u64,
    imported_at: i64,
    refreshed_at: Option<i64>,
}

impl Authority {
    pub fn new(conn: Connection) -> rusqlite::Result<Self> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS authority(
                id INTEGER PRIMARY KEY CHECK (id = 1),
                profile TEXT NOT NULL, authority_id TEXT NOT NULL, version INTEGER NOT NULL,
                imported_at INTEGER NOT NULL, refreshed_at INTEGER);",
        )?;
        Ok(Self {
            db: Mutex::new(conn),
            environment: roots::build_environment(),
        })
    }

    fn roots(&self) -> Vec<Root> {
        let mut roots = roots::embedded(self.environment);
        if cfg!(debug_assertions)
            && let Some(extra) = std::env::var(DEV_TEST_ROOT_ENV)
                .ok()
                .and_then(|j| serde_json::from_str::<Root>(&j).ok())
                .filter(|r| r.environment == Environment::Dev)
        {
            roots.push(extra);
        }
        roots
    }

    fn stored(&self) -> Result<Option<Stored>, String> {
        let db = self.db.lock().map_err(|_| "authority store unavailable")?;
        let row: Option<(String, String, i64, i64, Option<i64>)> = db
            .query_row(
                "SELECT profile, authority_id, version, imported_at, refreshed_at FROM authority WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((text, authority_id, version, imported_at, refreshed_at)) = row else {
            return Ok(None);
        };
        let profile = Profile::from_json(text.as_bytes()).map_err(|e| e.to_string())?;
        Ok(Some(Stored {
            profile,
            authority_id,
            version: u64::try_from(version).unwrap_or(0),
            imported_at,
            refreshed_at,
        }))
    }

    fn save(&self, profile: &Profile, v: &Verified, refreshed: bool) -> Result<(), String> {
        let text = serde_json::to_string(profile).map_err(|e| e.to_string())?;
        let db = self.db.lock().map_err(|_| "authority store unavailable")?;
        let t = i(now());
        db.execute(
            "INSERT INTO authority(id, profile, authority_id, version, imported_at, refreshed_at)
             VALUES(1, ?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET profile = ?1, authority_id = ?2, version = ?3,
               imported_at = CASE WHEN authority.authority_id = ?2 THEN authority.imported_at ELSE ?4 END,
               refreshed_at = ?5",
            params![text, v.authority_id, i(v.version), t, refreshed.then_some(t)],
        )
        .map(drop)
        .map_err(|e| e.to_string())
    }

    fn summary(v: &Verified) -> Value {
        json!({
            "authority_id": v.authority_id,
            "environment": v.environment,
            "tenant": v.tenant,
            "version": v.version,
            "expires": v.expires,
            "endpoints": v.endpoints.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "pins": v.tls_pins.iter().map(|p| format!("sha256/{}", STANDARD.encode(p))).collect::<Vec<_>>(),
            "root_key_id": v.root_key_id,
            "config_key_id": v.config_key_id,
        })
    }

    fn parse(bytes: &[u8]) -> Result<Profile, String> {
        Profile::from_json(bytes).map_err(|e| e.to_string())
    }

    /// Verify a profile without storing it, and say whether importing it would
    /// replace a different authority.
    pub fn preview(&self, bytes: &[u8]) -> Result<Value, String> {
        let profile = Self::parse(bytes)?;
        let v = verify_profile(&profile, &self.roots(), self.environment, now(), None)
            .map_err(|e| e.to_string())?;
        let current = self.stored()?;
        let replaces = current
            .as_ref()
            .filter(|c| c.authority_id != v.authority_id)
            .map(|c| c.authority_id.clone());
        if let Some(c) = current
            .as_ref()
            .filter(|c| c.authority_id == v.authority_id)
            && v.version < c.version
        {
            return Err(TrustError::Rollback {
                stored: c.version,
                found: v.version,
            }
            .to_string());
        }
        let mut s = Self::summary(&v);
        s["replaces"] = json!(replaces);
        Ok(s)
    }

    pub fn import(&self, bytes: &[u8], replace: bool) -> Result<Value, String> {
        let profile = Self::parse(bytes)?;
        let current = self.stored()?;
        let same = current.as_ref().filter(|c| {
            serde_json::from_slice::<Value>(
                &STANDARD.decode(&profile.config.payload).unwrap_or_default(),
            )
            .ok()
            .and_then(|v| v["authority_id"].as_str().map(|s| s == c.authority_id))
            .unwrap_or(false)
        });
        let stored = same.map(|c| (c.authority_id.as_str(), c.version));
        let v = verify_profile(&profile, &self.roots(), self.environment, now(), stored)
            .map_err(|e| e.to_string())?;
        if let Some(c) = &current
            && c.authority_id != v.authority_id
            && !replace
        {
            return Err(format!(
                "ArcoreHub is enrolled with {}. Importing this profile replaces it with {}; confirm to continue.",
                c.authority_id, v.authority_id
            ));
        }
        self.save(&profile, &v, false)?;
        Ok(Self::summary(&v))
    }

    pub fn remove(&self) -> Result<(), String> {
        let db = self.db.lock().map_err(|_| "authority store unavailable")?;
        db.execute("DELETE FROM authority", [])
            .map(drop)
            .map_err(|e| e.to_string())
    }

    /// The stored authority, re-verified now (expiry may have passed since import).
    pub fn status(&self) -> Result<Value, String> {
        let Some(s) = self.stored()? else {
            return Ok(json!({ "enrolled": false, "environment": self.environment }));
        };
        let verdict = verify_profile(&s.profile, &self.roots(), self.environment, now(), None);
        let mut out = match &verdict {
            Ok(v) => Self::summary(v),
            Err(_) => json!({ "authority_id": s.authority_id, "version": s.version }),
        };
        out["enrolled"] = json!(true);
        out["valid"] = json!(verdict.is_ok());
        out["problem"] = json!(verdict.err().map(|e| e.to_string()));
        out["imported_at"] = json!(s.imported_at);
        out["refreshed_at"] = json!(s.refreshed_at);
        out["environment"] = json!(self.environment);
        Ok(out)
    }

    fn current_verified(&self) -> Result<(Stored, Verified), String> {
        let s = self
            .stored()?
            .ok_or("ArcoreHub is not enrolled with a server yet")?;
        let v = verify_profile(&s.profile, &self.roots(), self.environment, now(), None)
            .map_err(|e| format!("the stored configuration is no longer valid: {e}"))?;
        Ok((s, v))
    }

    /// Try each endpoint in order; return the first answer or every endpoint's error.
    async fn fetch(v: &Verified, path: &str) -> Result<(String, Vec<u8>), Vec<(String, String)>> {
        let mut errors = Vec::new();
        for e in &v.endpoints {
            match pinned::get(&e.host, e.port, path, &v.tls_pins).await {
                Ok(r) => return Ok((e.to_string(), r.body)),
                Err(err) => errors.push((e.to_string(), err.to_string())),
            }
        }
        Err(errors)
    }

    /// Reach the control plane over pinned TLS.
    pub async fn check(&self) -> Result<Value, String> {
        let (_, v) = self.current_verified()?;
        let started = std::time::Instant::now();
        match Self::fetch(&v, "/healthz").await {
            Ok((endpoint, _)) => Ok(json!({
                "reachable": true,
                "endpoint": endpoint,
                "millis": started.elapsed().as_millis(),
            })),
            Err(errors) => Ok(json!({
                "reachable": false,
                "errors": errors.iter().map(|(e, m)| json!({ "endpoint": e, "error": m })).collect::<Vec<_>>(),
            })),
        }
    }

    /// Fetch and store a newer signed configuration, if there is one.
    pub async fn refresh(&self) -> Result<Value, String> {
        let (stored, v) = self.current_verified()?;
        let (endpoint, body) = Self::fetch(&v, "/v1/config").await.map_err(|errors| {
            errors
                .iter()
                .map(|(e, m)| format!("{e}: {m}"))
                .collect::<Vec<_>>()
                .join("; ")
        })?;
        let fresh = Self::parse(&body)?;
        let nv = verify_profile(
            &fresh,
            &self.roots(),
            self.environment,
            now(),
            Some((&stored.authority_id, stored.version)),
        )
        .map_err(|e| format!("the server's configuration was refused: {e}"))?;
        let updated = nv.version > stored.version;
        // Store even an equal version: it records the refresh time and may carry a
        // re-signed configuration with a later expiry.
        self.save(&fresh, &nv, true)?;
        let mut s = Self::summary(&nv);
        s["updated"] = json!(updated);
        s["from"] = json!(endpoint);
        Ok(s)
    }
}
