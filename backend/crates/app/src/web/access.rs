use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

use axum::{
    extract::Request,
    http::{HeaderMap, HeaderName, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::de::{self, MapAccess, Visitor};

use super::{MockUser, WebError, mini_app::MiniApp};
use crate::telegram::{configured_token, env_text, init_data::positive_decimal};

#[derive(Clone)]
pub(super) struct PublicOrigin(String);

impl PublicOrigin {
    pub(super) fn parse(raw: String) -> crate::Result<Self> {
        let canonical = reqwest::Url::parse(&raw).ok().is_some_and(|url| {
            url.scheme() == "https" && url.origin().ascii_serialization() == raw
        });
        if !canonical {
            return Err(
                "CYNOSURE_PUBLIC_ORIGIN must be a canonical HTTPS origin (no trailing slash)"
                    .into(),
            );
        }
        Ok(Self(raw))
    }

    pub(super) fn permits(&self, request: &Request) -> bool {
        let host = &self.0.as_bytes()["https://".len()..];
        let actual = request.uri().authority();
        let headers_match = exact_header(request.headers(), header::HOST, host, actual.is_none());
        headers_match
            && actual.is_none_or(|authority| authority.as_str().as_bytes() == host)
            && exact_header(
                request.headers(),
                header::ORIGIN,
                self.0.as_bytes(),
                !read(request.method()),
            )
    }
}

fn exact_header(headers: &HeaderMap, name: HeaderName, expected: &[u8], required: bool) -> bool {
    let values = headers.get_all(name);
    let mut values = values.iter();
    match values.next() {
        None => !required,
        Some(value) => value.as_bytes() == expected && values.next().is_none(),
    }
}

fn read(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD)
}

pub(super) async fn public_request(origin: PublicOrigin, request: Request, next: Next) -> Response {
    if !origin.permits(&request) {
        return WebError(StatusCode::FORBIDDEN, "same HTTPS origin required").into_response();
    }
    next.run(request).await
}

pub struct WebConfig {
    listen: SocketAddr,
    pub(super) origin: Option<PublicOrigin>,
    pub(super) telegram: Option<MiniApp>,
}

impl WebConfig {
    /// Production is only for an unpublished listener on the private Caddy network.
    pub fn from_env(port: Option<u16>) -> crate::Result<Self> {
        let origin = env_text("CYNOSURE_PUBLIC_ORIGIN")?
            .map(PublicOrigin::parse)
            .transpose()?;
        let listen = env_text("CYNOSURE_LISTEN_ADDR")?;
        let listen =
            match (origin.is_some(), listen) {
                (false, None) => SocketAddr::from((Ipv4Addr::LOCALHOST, port.unwrap_or(0))),
                (true, Some(value)) if port.is_none() => private_addr(&value)?,
                _ => return Err(
                    "set CYNOSURE_PUBLIC_ORIGIN and CYNOSURE_LISTEN_ADDR together, without --port"
                        .into(),
                ),
            };
        let users = env_text("CYNOSURE_TELEGRAM_USER_MAP")?
            .map(|raw| parse_user_map(&raw))
            .transpose()?;
        let token = configured_token()?;
        let telegram = match (users, token, origin.as_ref()) {
            (None, None, _) => None,
            (Some(users), Some(token), Some(origin)) => Some(MiniApp::new(origin.clone(), &token, users)),
            _ => return Err("Telegram Mini App requires a token source, CYNOSURE_TELEGRAM_USER_MAP and CYNOSURE_PUBLIC_ORIGIN".into()),
        };
        Ok(Self {
            listen,
            origin,
            telegram,
        })
    }

    pub fn with_jury(mut self, jury: &crate::jury::Jury) -> crate::Result<Self> {
        let app = self
            .telegram
            .as_mut()
            .ok_or("jury requires Telegram Mini App configuration")?;
        app.enable_jury(jury.state())?;
        Ok(self)
    }

    pub fn listen_addr(&self) -> SocketAddr {
        self.listen
    }

    pub fn check_provisioned(&self, user_id: &str) -> crate::Result<()> {
        if self
            .telegram
            .as_ref()
            .is_some_and(|tg| !tg.all_mapped_users(|id| id == user_id))
        {
            return Err("CYNOSURE_TELEGRAM_USER_MAP refers to an unprovisioned user".into());
        }
        Ok(())
    }

    pub fn router(
        self,
        browser: MockUser,
        assets: std::path::PathBuf,
    ) -> crate::Result<axum::Router> {
        self.check_provisioned(&browser.id)?;
        let users = [(browser.id.clone(), browser.clone())]
            .into_iter()
            .collect();
        Ok(super::build_router(
            browser,
            assets,
            self.origin,
            self.telegram,
            users,
            None,
        ))
    }
}

fn private_addr(value: &str) -> crate::Result<SocketAddr> {
    let addr = value
        .parse::<SocketAddr>()
        .map_err(|_| "invalid CYNOSURE_LISTEN_ADDR")?;
    let permitted = match addr.ip() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_unspecified(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback() || ip.is_unspecified(),
    };
    if !permitted || (addr.port() == 0 && !addr.ip().is_loopback()) {
        return Err(
            "CYNOSURE_LISTEN_ADDR requires a private bind address; port zero requires loopback"
                .into(),
        );
    }
    Ok(addr)
}

fn parse_user_map(raw: &str) -> crate::Result<HashMap<u64, String>> {
    struct UserMap;
    impl<'de> Visitor<'de> for UserMap {
        type Value = HashMap<u64, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a Telegram ID to provisioned user map")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut users = HashMap::new();
            while let Some((key, id)) = map.next_entry::<String, String>()? {
                let telegram = positive_decimal(&key)
                    .filter(|id| *id <= i64::MAX as u64)
                    .ok_or_else(|| de::Error::custom("invalid Telegram ID"))?;
                if id.is_empty()
                    || id.trim() != id
                    || id.chars().any(char::is_control)
                    || users.insert(telegram, id).is_some()
                {
                    return Err(de::Error::custom("invalid or duplicate user mapping"));
                }
            }
            if users.is_empty() {
                return Err(de::Error::custom("empty user mapping"));
            }
            Ok(users)
        }
    }
    use serde::Deserializer;
    let invalid = "CYNOSURE_TELEGRAM_USER_MAP must be a nonempty JSON object mapping positive Telegram IDs to provisioned user IDs";
    if raw.len() > 16384 {
        return Err(invalid.into());
    }
    let mut deserializer = serde_json::Deserializer::from_str(raw);
    let users = deserializer.deserialize_map(UserMap).map_err(|_| invalid)?;
    deserializer.end().map_err(|_| invalid)?;
    Ok(users)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_config_rejects_ambiguous_and_invalid_values() {
        for bad in [
            "http://example.test",
            "https://example.test/",
            "https://example.test:443",
            "https://example.test/path",
            "https://example.test?query",
            "https://user@example.test",
            "https://example.test#fragment",
        ] {
            assert!(PublicOrigin::parse(bad.into()).is_err());
        }
        assert!(PublicOrigin::parse("https://example.test:8443".into()).is_ok());
        assert!(private_addr("8.8.8.8:8080").is_err());
        assert!(private_addr("0.0.0.0:0").is_err());
        assert!(private_addr("127.0.0.1:0").is_ok());
        assert!(private_addr("[::1]:0").is_ok());
        assert!(private_addr("0.0.0.0:8080").is_ok());
        for bad in [
            "{}",
            r#"{"0":"alice"}"#,
            r#"{"-1":"alice"}"#,
            r#"{"01":"alice"}"#,
            r#"{"1":"alice","\u0031":"bob"}"#,
            r#"{"1":3}"#,
            r#"{"1":" "}"#,
        ] {
            assert!(parse_user_map(bad).is_err());
        }
        assert_eq!(
            parse_user_map(r#"{"1":"alice"}"#)
                .unwrap()
                .get(&1)
                .map(String::as_str),
            Some("alice")
        );
    }
}
