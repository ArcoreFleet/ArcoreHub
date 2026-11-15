// Test code: a failed unwrap is a failed test.
#![allow(clippy::unwrap_used)]

use super::*;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;

const NOW: u64 = 1_800_000_000;
const DAY: u64 = 86_400;

fn root_key() -> KeyPair {
    KeyPair::from_seed(&[1; 32])
}

fn config_key() -> KeyPair {
    KeyPair::from_seed(&[2; 32])
}

fn root(env: Environment, key: &KeyPair) -> Root {
    Root {
        key_id: key.public().key_id(),
        public_key: key.public().to_base64(),
        environment: env,
    }
}

fn pin() -> String {
    format!("sha256/{}", STANDARD.encode([7u8; 32]))
}

fn config(version: u64) -> AuthorityConfig {
    AuthorityConfig::new(
        Environment::Dev,
        "arcore-dev",
        "arecorellc",
        version,
        NOW - 60,
        NOW + 30 * DAY,
        vec![Endpoint {
            host: "authority.arecorellc.com".into(),
            port: 8443,
        }],
        vec![pin()],
    )
}

fn delegation() -> Delegation {
    Delegation::new(
        Environment::Dev,
        "arcore-dev",
        &config_key().public(),
        NOW - DAY,
        NOW + 90 * DAY,
    )
}

fn profile_with(d: &Delegation, c: &AuthorityConfig, rk: &KeyPair, ck: &KeyPair) -> Profile {
    Profile::new(sign(d, rk).unwrap(), sign(c, ck).unwrap())
}

fn good() -> Profile {
    profile_with(&delegation(), &config(3), &root_key(), &config_key())
}

fn verify(p: &Profile) -> Result<Verified, TrustError> {
    verify_profile(
        p,
        &[root(Environment::Dev, &root_key())],
        Environment::Dev,
        NOW,
        None,
    )
}

#[test]
fn valid_profile_verifies_and_round_trips_as_json() {
    let p = good();
    let text = serde_json::to_vec(&p).unwrap();
    let back = Profile::from_json(&text).unwrap();
    let v = verify(&back).unwrap();
    assert_eq!(v.authority_id, "arcore-dev");
    assert_eq!(v.version, 3);
    assert_eq!(v.tls_pins, vec![[7u8; 32]]);
    assert_eq!(v.root_key_id, root_key().public().key_id());
    assert_eq!(v.config_key_id, config_key().public().key_id());
}

#[test]
fn tampered_payloads_fail() {
    let mut p = good();
    let mut c = config(3);
    c.endpoints[0].host = "evil.example.com".into();
    p.config.payload = STANDARD.encode(serde_json::to_vec(&c).unwrap());
    assert_eq!(verify(&p), Err(TrustError::BadSignature("configuration")));

    let mut p = good();
    let mut d = delegation();
    d.expires += 1000 * DAY;
    p.delegation.payload = STANDARD.encode(serde_json::to_vec(&d).unwrap());
    assert_eq!(verify(&p), Err(TrustError::BadSignature("delegation")));
}

#[test]
fn foreign_roots_and_self_signed_profiles_are_rejected() {
    // A phishing authority signs its own delegation.
    let evil = KeyPair::from_seed(&[9; 32]);
    let p = profile_with(&delegation(), &config(1), &evil, &config_key());
    assert_eq!(verify(&p), Err(TrustError::UntrustedRoot));
    // The config key signing its own delegation is not a root either.
    let p = profile_with(&delegation(), &config(1), &config_key(), &config_key());
    assert_eq!(verify(&p), Err(TrustError::UntrustedRoot));
    // A configuration signed by a key other than the delegated one.
    let p = profile_with(&delegation(), &config(1), &root_key(), &evil);
    assert_eq!(verify(&p), Err(TrustError::BadSignature("configuration")));
}

#[test]
fn development_and_production_never_cross() {
    let p = good();
    // A production Hub holding only a production root rejects development profiles,
    // even when signed by the same key material.
    let prod_root = root(Environment::Prod, &root_key());
    assert!(matches!(
        verify_profile(
            &p,
            std::slice::from_ref(&prod_root),
            Environment::Prod,
            NOW,
            None
        ),
        Err(TrustError::WrongEnvironment { .. })
    ));
    // A development root listed for a production check is ignored entirely.
    assert_eq!(
        verify_profile(
            &p,
            &[root(Environment::Dev, &root_key())],
            Environment::Prod,
            NOW,
            None
        ),
        Err(TrustError::NoRoots("prod"))
    );
    // This build's production root list is empty until the key ceremony.
    assert!(roots::embedded(Environment::Prod).is_empty());
}

#[test]
fn validity_windows_are_enforced() {
    assert_eq!(
        verify_profile(
            &good(),
            &[root(Environment::Dev, &root_key())],
            Environment::Dev,
            NOW + 31 * DAY,
            None
        ),
        Err(TrustError::Expired("configuration"))
    );
    let mut c = config(1);
    c.expires = NOW + 200 * DAY;
    let p = profile_with(&delegation(), &c, &root_key(), &config_key());
    assert_eq!(verify(&p), Err(TrustError::OutlivesDelegation));
    let mut d = delegation();
    d.not_before = NOW + DAY;
    let p = profile_with(&d, &config(1), &root_key(), &config_key());
    assert_eq!(verify(&p), Err(TrustError::NotYetValid("delegation")));
}

#[test]
fn rollback_and_authority_switches_are_refused() {
    let roots = [root(Environment::Dev, &root_key())];
    assert_eq!(
        verify_profile(
            &good(),
            &roots,
            Environment::Dev,
            NOW,
            Some(("arcore-dev", 4))
        ),
        Err(TrustError::Rollback {
            stored: 4,
            found: 3
        })
    );
    assert!(
        verify_profile(
            &good(),
            &roots,
            Environment::Dev,
            NOW,
            Some(("arcore-dev", 3))
        )
        .is_ok()
    );
    assert_eq!(
        verify_profile(
            &good(),
            &roots,
            Environment::Dev,
            NOW,
            Some(("other-authority", 1))
        ),
        Err(TrustError::WrongAuthority("arcore-dev".into()))
    );
    // A delegation for one authority cannot sign another's configuration.
    let mut c = config(1);
    c.authority_id = "someone-else".into();
    let p = profile_with(&delegation(), &c, &root_key(), &config_key());
    assert_eq!(
        verify(&p),
        Err(TrustError::WrongAuthority("someone-else".into()))
    );
}

#[test]
fn endpoints_are_validated_and_private_addresses_need_permission() {
    let check = |host: &str, port: u16, private: bool| {
        let mut c = config(1);
        c.endpoints = vec![Endpoint {
            host: host.into(),
            port,
        }];
        c.allow_private_endpoints = private;
        verify(&profile_with(&delegation(), &c, &root_key(), &config_key()))
    };
    assert!(check("authority.arecorellc.com", 443, false).is_ok());
    assert!(check("203.0.113.10", 8443, false).is_ok());
    assert!(check("2001:db8::10", 8443, false).is_ok());
    for bad in [
        "https://x.com",
        "x.com/path",
        "user@x.com",
        "UPPER.com",
        "single",
        "-a.com",
        "1.2.3",
    ] {
        assert!(
            matches!(check(bad, 443, true), Err(TrustError::Endpoint(_))),
            "{bad}"
        );
    }
    assert!(matches!(
        check("x.com", 0, true),
        Err(TrustError::Endpoint(_))
    ));
    for private in [
        "10.0.0.5",
        "192.168.1.20",
        "127.0.0.1",
        "100.101.102.103",
        "fd00::1",
        "::1",
    ] {
        assert!(
            matches!(
                check(private, 8443, false),
                Err(TrustError::Endpoint(EndpointError::PrivateNotAllowed(_)))
            ),
            "{private}"
        );
        assert!(
            check(private, 8443, true).is_ok(),
            "{private} with permission"
        );
    }
}

#[test]
fn pins_and_downloads_are_validated() {
    let mut c = config(1);
    c.tls_pins = vec!["sha1/abc".into()];
    assert!(matches!(
        verify(&profile_with(&delegation(), &c, &root_key(), &config_key())),
        Err(TrustError::InvalidPin(_))
    ));
    let mut c = config(1);
    c.tls_pins = vec![];
    assert_eq!(
        verify(&profile_with(&delegation(), &c, &root_key(), &config_key())),
        Err(TrustError::Invalid("TLS pin list"))
    );
    let mut c = config(1);
    c.download_locations = vec!["http://insecure.example.com/".into()];
    assert_eq!(
        verify(&profile_with(&delegation(), &c, &root_key(), &config_key())),
        Err(TrustError::Invalid("download locations"))
    );
}

#[test]
fn non_profiles_and_unknown_fields_are_rejected() {
    assert_eq!(Profile::from_json(b"{}"), Err(TrustError::NotAProfile));
    assert_eq!(
        Profile::from_json(b"not json"),
        Err(TrustError::NotAProfile)
    );
    let mut v: serde_json::Value = serde_json::to_value(good()).unwrap();
    v["private_key"] = serde_json::json!("x");
    assert_eq!(
        Profile::from_json(&serde_json::to_vec(&v).unwrap()),
        Err(TrustError::NotAProfile)
    );
}

#[test]
fn embedded_dev_root_is_well_formed() {
    let roots = roots::embedded(Environment::Dev);
    assert_eq!(roots.len(), 1);
    let key = PublicKey::from_base64(&roots[0].public_key).expect("public key");
    assert_eq!(key.key_id(), roots[0].key_id);
}

/// A profile produced by the ArcoreFleet portal's Python signer (hubauthority/signing.py)
/// with the same fixed test keys. The Rust verifier must accept it byte for byte, and
/// reject it once tampered.
#[test]
fn portal_signed_profile_verifies() {
    let text = include_str!("../tests/fixtures/portal-profile.json");
    let p = Profile::from_json(text.as_bytes()).expect("portal profile parses");
    let v = verify(&p).expect("portal profile verifies");
    assert_eq!(v.version, 7);
    assert_eq!(v.tenant, "example");
    assert_eq!(
        v.endpoints[0],
        Endpoint {
            host: "authority.example.com".into(),
            port: 30443
        }
    );
    assert_eq!(
        v.endpoints[1],
        Endpoint {
            host: "2001:db8::10".into(),
            port: 8443
        }
    );
    assert_eq!(v.config_key_id, config_key().public().key_id());
    let mut tampered = p.clone();
    tampered.config.signatures[0].sig = tampered.delegation.signatures[0].sig.clone();
    assert_eq!(
        verify(&tampered),
        Err(TrustError::BadSignature("configuration"))
    );
}
