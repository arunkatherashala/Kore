//! Start-up configuration for the `kore-server` binary. Fails closed.

use std::net::SocketAddr;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const DEFAULT_ADDR: &str = "127.0.0.1:5433";

const HELP: &str = "set KORE_SERVER_PASSWORD (and optionally KORE_SERVER_USER), \
or pass --insecure-no-auth to serve loopback clients without a password";

/// How clients are authenticated.
#[derive(Clone)]
pub enum Auth {
    /// Nothing configured: the server refuses to serve.
    Unconfigured,
    /// No password check. Only allowed on a loopback listener.
    Disabled,
    /// PostgreSQL cleartext-password exchange. Only a digest is kept.
    Password { user: Option<String>, digest: [u8; 32] },
}

impl Auth {
    pub fn password(user: Option<&str>, password: &str) -> Self {
        Auth::Password {
            user: user.map(str::to_string),
            digest: Sha256::digest(password.as_bytes()).into(),
        }
    }

    /// Constant-time check of the password (and user, when one is configured).
    pub(crate) fn verify(&self, user: &str, password: &[u8]) -> bool {
        let Auth::Password { user: want_user, digest } = self else { return false };
        let got: [u8; 32] = Sha256::digest(password).into();
        let mut ok = got.ct_eq(digest);
        if let Some(want) = want_user {
            let a: [u8; 32] = Sha256::digest(user.as_bytes()).into();
            let b: [u8; 32] = Sha256::digest(want.as_bytes()).into();
            ok &= a.ct_eq(&b);
        }
        ok.into()
    }
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Auth::Unconfigured => "Unconfigured",
            Auth::Disabled => "Disabled",
            Auth::Password { .. } => "Password(<redacted>)",
        })
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub addr: SocketAddr,
    pub auth: Auth,
}

impl ServerConfig {
    /// `args` excludes the program name; `env` looks up an environment variable.
    pub fn from_sources(
        args: &[String],
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let mut bind = env("KORE_SERVER_ADDR").filter(|v| !v.is_empty());
        let mut no_auth = false;
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--bind" => bind = Some(it.next().ok_or("--bind needs <ip:port>")?.clone()),
                "--insecure-no-auth" => no_auth = true,
                other => return Err(format!("unknown argument: {other}")),
            }
        }
        let text = bind.unwrap_or_else(|| DEFAULT_ADDR.to_string());
        let addr: SocketAddr = text
            .replacen("localhost:", "127.0.0.1:", 1)
            .parse()
            .map_err(|_| format!("bad bind address {text:?}: expected <ip:port>"))?;

        let password = env("KORE_SERVER_PASSWORD").filter(|v| !v.is_empty());
        let user = env("KORE_SERVER_USER").filter(|v| !v.is_empty());
        let auth = match (password, no_auth) {
            (Some(_), true) => {
                return Err("--insecure-no-auth conflicts with KORE_SERVER_PASSWORD".into())
            }
            (Some(p), false) => Auth::password(user.as_deref(), &p),
            (None, true) if !addr.ip().is_loopback() => {
                return Err(format!(
                    "--insecure-no-auth is loopback only, refusing {addr}; {HELP}"
                ))
            }
            (None, true) => Auth::Disabled,
            (None, false) => {
                return Err(format!("no authentication configured for {addr}; {HELP}"))
            }
        };
        Ok(Self { addr, auth })
    }
}
