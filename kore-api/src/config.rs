//! Start-up configuration for `kore-api`. Fails closed; secrets are never printed.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::http::HeaderValue;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const MIN_TOKEN_LEN: usize = 16;
const MIN_SECRET_LEN: usize = 32;
const MIN_PASSWORD_LEN: usize = 8;

const HELP: &str = "set KORE_API_TOKEN (static bearer token), or KORE_API_PASSWORD plus \
KORE_JWT_SECRET (login at /auth/login), or pass --insecure-no-auth to serve loopback \
clients without authentication";

#[derive(Clone)]
struct Login {
    user: [u8; 32],
    password: [u8; 32],
    secret: String,
}

#[derive(Clone)]
pub struct Config {
    pub addr: SocketAddr,
    pub cors_origins: Vec<HeaderValue>,
    token: Option<[u8; 32]>,
    login: Option<Login>,
}

fn digest(s: &str) -> [u8; 32] {
    Sha256::digest(s.as_bytes()).into()
}

fn long_enough(name: &str, value: &str, min: usize) -> Result<(), String> {
    if value.len() < min {
        return Err(format!("{name} must be at least {min} bytes"));
    }
    Ok(())
}

impl Config {
    /// `args` excludes the program name; `env` looks up an environment variable.
    pub fn from_sources(
        args: &[String],
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let var = |k: &str| env(k).filter(|v| !v.is_empty());
        let mut bind = var("KORE_BIND");
        let mut no_auth = false;
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--bind" => bind = Some(it.next().ok_or("--bind needs an IP address")?.clone()),
                "--insecure-no-auth" => no_auth = true,
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        let ip: IpAddr = match bind.as_deref() {
            None | Some("localhost") => Ipv4Addr::LOCALHOST.into(),
            Some(b) => b.parse().map_err(|_| format!("bad bind address {b:?}: expected an IP"))?,
        };
        let port: u16 = match var("KORE_PORT") {
            None => 8080,
            Some(p) => p.parse().map_err(|_| format!("bad KORE_PORT {p:?}"))?,
        };
        let addr = SocketAddr::new(ip, port);

        if var("KORE_LDAP_URL").is_some() {
            return Err("LDAP authentication is not implemented; unset KORE_LDAP_URL".into());
        }

        let token = var("KORE_API_TOKEN");
        let password = var("KORE_API_PASSWORD");
        let secret = var("KORE_JWT_SECRET");
        let configured = token.is_some() || password.is_some() || secret.is_some();

        let token = match token {
            Some(t) => {
                long_enough("KORE_API_TOKEN", &t, MIN_TOKEN_LEN)?;
                Some(digest(&t))
            }
            None => None,
        };
        let login = match (password, secret) {
            (Some(p), Some(s)) => {
                long_enough("KORE_API_PASSWORD", &p, MIN_PASSWORD_LEN)?;
                long_enough("KORE_JWT_SECRET", &s, MIN_SECRET_LEN)?;
                let user = var("KORE_API_USER").unwrap_or_else(|| "admin".into());
                Some(Login { user: digest(&user), password: digest(&p), secret: s })
            }
            (None, None) => None,
            _ => return Err("KORE_API_PASSWORD and KORE_JWT_SECRET must be set together".into()),
        };

        match (configured, no_auth) {
            (true, true) => {
                return Err("--insecure-no-auth conflicts with configured credentials".into())
            }
            (false, false) => {
                return Err(format!("no authentication configured for {addr}; {HELP}"))
            }
            (false, true) if !ip.is_loopback() => {
                return Err(format!("--insecure-no-auth is loopback only, refusing {addr}; {HELP}"))
            }
            _ => {}
        }

        let mut cors_origins = Vec::new();
        for o in var("KORE_CORS_ORIGINS").iter().flat_map(|v| v.split(',')) {
            let o = o.trim();
            if o.is_empty() {
                continue;
            }
            if o.contains('*') || !o.contains("://") {
                return Err(format!(
                    "bad KORE_CORS_ORIGINS entry {o:?}: list exact origins, no wildcard"
                ));
            }
            cors_origins
                .push(HeaderValue::from_str(o).map_err(|_| format!("bad CORS origin {o:?}"))?);
        }

        Ok(Self { addr, cors_origins, token, login })
    }

    /// True only for `--insecure-no-auth` (which implies a loopback address).
    pub fn auth_disabled(&self) -> bool {
        self.token.is_none() && self.login.is_none()
    }

    pub(crate) fn static_token_matches(&self, candidate: &str) -> bool {
        self.token.is_some_and(|t| digest(candidate).ct_eq(&t).into())
    }

    pub(crate) fn password_matches(&self, user: &str, password: &str) -> bool {
        self.login.as_ref().is_some_and(|l| {
            (digest(user).ct_eq(&l.user) & digest(password).ct_eq(&l.password)).into()
        })
    }

    pub(crate) fn jwt_secret(&self) -> Option<&str> {
        self.login.as_ref().map(|l| l.secret.as_str())
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("addr", &self.addr)
            .field("cors_origins", &self.cors_origins)
            .field("static_token", &self.token.is_some())
            .field("password_login", &self.login.is_some())
            .finish()
    }
}
