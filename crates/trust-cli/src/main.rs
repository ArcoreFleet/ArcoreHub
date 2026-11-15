//! `arcore-trust`: keys, delegations, TLS certificates and profiles for the
//! ArcoreHub authority.
//!
//! ```text
//! arcore-trust keygen --out <file.key>                     new Ed25519 key; prints its public part
//! arcore-trust root-entry --key root.key --env dev          the Root JSON a Hub build embeds
//! arcore-trust delegate --root root.key --config-public <b64> --authority <id> --env dev --days 90
//!                                                           root signs a configuration-key delegation
//! arcore-trust tls-cert --host <dns|ip> [--host ...] --days 397 --cert c.pem --key k.pem
//!                                                           self-signed control-plane certificate; prints its pin
//! arcore-trust pin --cert c.pem                             sha256/<base64> SPKI pin of a certificate
//! arcore-trust sign-config --key config.key --delegation d.json --config cfg.json
//!                                                           reference signer: prints an .arcoreprofile
//! arcore-trust verify --profile p.arcoreprofile --env dev [--root root.json]
//! ```
//!
//! Private key files hold a base64 seed and are written only where you point them.
//! Keep the root key offline: it never belongs in a repository or the cluster.

use arcore_trust::{
    AuthorityConfig, Delegation, Environment, KeyPair, Profile, PublicKey, Root, roots, sign,
    verify_profile,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

struct Args(Vec<String>);

impl Args {
    fn get(&self, flag: &str) -> Option<&str> {
        self.0
            .iter()
            .position(|a| a == flag)
            .and_then(|i| self.0.get(i + 1))
            .map(String::as_str)
    }

    fn all(&self, flag: &str) -> Vec<&str> {
        self.0
            .windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].as_str())
            .collect()
    }

    fn need(&self, flag: &str) -> Result<&str, String> {
        self.get(flag).ok_or_else(|| format!("{flag} is required"))
    }
}

fn env_arg(a: &Args) -> Result<Environment, String> {
    match a.need("--env")? {
        "dev" => Ok(Environment::Dev),
        "prod" => Ok(Environment::Prod),
        other => Err(format!("--env must be dev or prod, not {other}")),
    }
}

fn read(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))
}

fn key_file(path: &str) -> Result<KeyPair, String> {
    KeyPair::from_seed_base64(&read(path)?).ok_or_else(|| format!("{path} is not a key file"))
}

fn write_new(path: &str, contents: &str) -> Result<(), String> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("{path}: {e} (refusing to overwrite)"))?;
    f.write_all(contents.as_bytes()).map_err(|e| e.to_string())
}

fn pin_of(cert_der: &[u8]) -> Result<String, String> {
    let (_, cert) = x509_parser::parse_x509_certificate(cert_der).map_err(|e| e.to_string())?;
    let spki = cert.tbs_certificate.subject_pki.raw;
    Ok(format!("sha256/{}", STANDARD.encode(Sha256::digest(spki))))
}

fn pem_to_der(pem_text: &str) -> Result<Vec<u8>, String> {
    let b64: String = pem_text
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect();
    STANDARD.decode(b64.trim()).map_err(|e| e.to_string())
}

fn run(cmd: &str, a: &Args) -> Result<String, String> {
    match cmd {
        "keygen" => {
            let key = KeyPair::generate().map_err(|e| e.to_string())?;
            write_new(a.need("--out")?, &key.seed_base64())?;
            let p = key.public();
            Ok(
                serde_json::json!({ "key_id": p.key_id(), "public_key": p.to_base64() })
                    .to_string(),
            )
        }
        "root-entry" => {
            let key = key_file(a.need("--key")?)?;
            let root = Root {
                key_id: key.public().key_id(),
                public_key: key.public().to_base64(),
                environment: env_arg(a)?,
            };
            serde_json::to_string_pretty(&root).map_err(|e| e.to_string())
        }
        "delegate" => {
            let root = key_file(a.need("--root")?)?;
            let config_public = PublicKey::from_base64(a.need("--config-public")?)
                .ok_or("--config-public is not a public key")?;
            let days: u64 = a
                .get("--days")
                .unwrap_or("90")
                .parse()
                .map_err(|_| "--days")?;
            let d = Delegation::new(
                env_arg(a)?,
                a.need("--authority")?,
                &config_public,
                now() - 60,
                now() + days * 86_400,
            );
            serde_json::to_string_pretty(&sign(&d, &root).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())
        }
        "tls-cert" => {
            let hosts: Vec<String> = a.all("--host").into_iter().map(str::to_owned).collect();
            if hosts.is_empty() {
                return Err("--host is required (repeat for several names or addresses)".into());
            }
            let days: i64 = a
                .get("--days")
                .unwrap_or("397")
                .parse()
                .map_err(|_| "--days")?;
            let mut params =
                rcgen::CertificateParams::new(hosts.clone()).map_err(|e| e.to_string())?;
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, hosts[0].clone());
            params.not_before = rcgen::date_time_ymd(2026, 1, 1);
            let (y, m, d) = civil_from_days((now() as i64) / 86_400 + days);
            params.not_after = rcgen::date_time_ymd(y, m, d);
            let key = rcgen::KeyPair::generate().map_err(|e| e.to_string())?;
            let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
            write_new(a.need("--key")?, &key.serialize_pem())?;
            write_new(a.need("--cert")?, &cert.pem())?;
            pin_of(cert.der())
        }
        "pin" => pin_of(&pem_to_der(&read(a.need("--cert")?)?)?),
        "sign-config" => {
            let key = key_file(a.need("--key")?)?;
            let delegation = serde_json::from_str(&read(a.need("--delegation")?)?)
                .map_err(|e| format!("delegation: {e}"))?;
            let config: AuthorityConfig = serde_json::from_str(&read(a.need("--config")?)?)
                .map_err(|e| format!("config: {e}"))?;
            let profile = Profile::new(delegation, sign(&config, &key).map_err(|e| e.to_string())?);
            serde_json::to_string_pretty(&profile).map_err(|e| e.to_string())
        }
        "verify" => {
            let env = env_arg(a)?;
            let profile = Profile::from_json(read(a.need("--profile")?)?.as_bytes())
                .map_err(|e| e.to_string())?;
            let roots = match a.get("--root") {
                Some(path) => {
                    vec![serde_json::from_str(&read(path)?).map_err(|e| format!("root: {e}"))?]
                }
                None => roots::embedded(env),
            };
            let v =
                verify_profile(&profile, &roots, env, now(), None).map_err(|e| e.to_string())?;
            serde_json::to_string_pretty(&serde_json::json!({
                "authority_id": v.authority_id,
                "environment": v.environment,
                "tenant": v.tenant,
                "version": v.version,
                "expires": v.expires,
                "endpoints": v.endpoints,
                "pins": v.tls_pins.iter().map(|p| format!("sha256/{}", STANDARD.encode(p))).collect::<Vec<_>>(),
                "root_key_id": v.root_key_id,
                "config_key_id": v.config_key_id,
            }))
            .map_err(|e| e.to_string())
        }
        _ => {
            Err("commands: keygen, root-entry, delegate, tls-cert, pin, sign-config, verify".into())
        }
    }
}

/// Days since 1970-01-01 to a (year, month, day) date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        i32::try_from(y).unwrap_or(9999),
        u8::try_from(m).unwrap_or(1),
        u8::try_from(d).unwrap_or(1),
    )
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = raw.first().cloned() else {
        eprintln!("usage: arcore-trust <command> [options]; see the source header");
        return ExitCode::FAILURE;
    };
    match run(&cmd, &Args(raw)) {
        Ok(out) => {
            println!("{out}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("arcore-trust {cmd}: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn civil_dates() {
        assert_eq!(super::civil_from_days(0), (1970, 1, 1));
        assert_eq!(super::civil_from_days(20_000), (2024, 10, 4));
        assert_eq!(super::civil_from_days(11_016), (2000, 2, 29));
    }
}
