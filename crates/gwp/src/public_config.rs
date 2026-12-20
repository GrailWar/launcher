//! Public client settings only. Validate every value during the same stream
//! that is hashed for the package, including duplicate or escaped JSON keys.
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use std::fmt;
struct Public;
struct Check;
fn restricted_key(key: &str) -> bool {
    let name = key.to_ascii_lowercase().replace(['.', '_', '-', ' '], "");
    matches!(
        name.as_str(),
        "dsn" | "db" | "pem" | "auth" | "oauth" | "cookie" | "dbuser" | "dbhost"
    ) || [
        "token",
        "password",
        "passwd",
        "webhook",
        "credential",
        "apikey",
        "secret",
        "privatekey",
        "database",
        "signingkey",
        "contentkeys",
        "encryptionkey",
        "accesstoken",
        "authorization",
        "rcon",
        "mysql",
        "bridgekey",
        "builderkey",
        "sessionkey",
        "adminkey",
    ]
    .iter()
    .any(|k| name.contains(k))
}
fn restricted_text(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    [
        "-----begin ",
        "discord.com/api/webhooks/",
        "discordapp.com/api/webhooks/",
        "postgres://",
        "postgresql://",
        "mysql://",
        "://root:",
        "bearer ",
        "github_pat_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "xoxb-",
    ]
    .iter()
    .any(|k| lower.contains(k))
}
impl<'de> Deserialize<'de> for Public {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Check)
    }
}
impl<'de> Visitor<'de> for Check {
    type Value = Public;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("public client settings")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Public, A::Error> {
        while let Some(k) = map.next_key::<String>()? {
            if restricted_key(&k) || restricted_text(&k) {
                return Err(A::Error::custom("private setting"));
            }
            map.next_value::<Public>()?;
        }
        Ok(Public)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Public, A::Error> {
        while seq.next_element::<Public>()?.is_some() {}
        Ok(Public)
    }
    fn visit_str<E: Error>(self, s: &str) -> Result<Public, E> {
        if restricted_text(s) {
            return Err(E::custom("private value"));
        }
        Ok(Public)
    }
    fn visit_i64<E: Error>(self, _: i64) -> Result<Public, E> {
        Ok(Public)
    }
    fn visit_u64<E: Error>(self, _: u64) -> Result<Public, E> {
        Ok(Public)
    }
    fn visit_f64<E: Error>(self, _: f64) -> Result<Public, E> {
        Ok(Public)
    }
    fn visit_unit<E: Error>(self) -> Result<Public, E> {
        Ok(Public)
    }
    fn visit_bool<E: Error>(self, _: bool) -> Result<Public, E> {
        Ok(Public)
    }
}

pub(crate) fn validate(data: &[u8]) -> bool {
    serde_json::from_slice::<Public>(data).is_ok()
}
