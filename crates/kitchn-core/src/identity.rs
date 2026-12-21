//! Who a project's commits are by: a name, an email and how they are
//! signed, set per project next to its GitHub account (`ghUser`). Together
//! they are the project's identity.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// The author and committer of a project's commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CommitIdentity {
    /// `user.name`.
    pub name: String,
    /// `user.email`.
    pub email: String,
    /// How its commits are signed; none: as git's own settings say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing: Option<Signing>,
}

/// git's signature formats (`gpg.format`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SignFormat {
    /// A gpg key.
    Openpgp,
    /// An SSH key.
    Ssh,
    /// An X.509 certificate.
    X509,
}

impl SignFormat {
    /// The value of git's `gpg.format`.
    #[must_use]
    pub const fn as_git(self) -> &'static str {
        match self {
            Self::Openpgp => "openpgp",
            Self::Ssh => "ssh",
            Self::X509 => "x509",
        }
    }
}

impl FromStr for SignFormat {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "openpgp" | "gpg" => Ok(Self::Openpgp),
            "ssh" => Ok(Self::Ssh),
            "x509" => Ok(Self::X509),
            other => Err(Error::Invalid(format!(
                "{other:?} is not a signature format (openpgp, ssh or x509)"
            ))),
        }
    }
}

/// Whether and how a project's commits are signed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "sign")]
pub enum Signing {
    /// Not signed.
    Off,
    /// Signed with `key` (git's `user.signingkey`: a gpg key id, or for
    /// SSH a public key file or `key::<public key>`).
    Key {
        /// Its format.
        format: SignFormat,
        /// The key.
        key: String,
    },
}

impl Signing {
    /// Refuses a key git could not take as one value.
    ///
    /// # Errors
    /// [`Error::Invalid`] naming the bad key.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Off => Ok(()),
            Self::Key { key, .. } => {
                if key.trim().is_empty() || key.len() > 4096 || key.chars().any(char::is_control) {
                    return Err(Error::Invalid(format!("{key:?} is not a signing key")));
                }
                Ok(())
            }
        }
    }
}

/// `off`, or `<format>:<key>`, as `kitchn identity set --sign` takes it.
impl fmt::Display for Signing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => f.write_str("off"),
            Self::Key { format, key } => write!(f, "{}:{key}", format.as_git()),
        }
    }
}

impl FromStr for Signing {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        if s == "off" {
            return Ok(Self::Off);
        }
        let (format, key) = s.split_once(':').ok_or_else(|| {
            Error::Invalid(format!("{s:?}: give off, or <openpgp|ssh|x509>:<key>"))
        })?;
        let signing = Self::Key {
            format: format.parse()?,
            key: key.trim().to_owned(),
        };
        signing.validate()?;
        Ok(signing)
    }
}

impl CommitIdentity {
    /// A checked identity.
    ///
    /// # Errors
    /// [`Error::Invalid`] when the name or the email is unusable.
    pub fn new(name: &str, email: &str) -> Result<Self> {
        let id = Self {
            name: name.trim().to_owned(),
            email: email.trim().to_owned(),
            signing: None,
        };
        id.validate()?;
        Ok(id)
    }

    /// Refuses a name or email git would mangle, or that could not be an
    /// address.
    ///
    /// # Errors
    /// [`Error::Invalid`] naming the bad value.
    pub fn validate(&self) -> Result<()> {
        if !valid_name(&self.name) {
            return Err(Error::Invalid(format!(
                "{:?} is not a commit name (1 to 100 characters, no <, > or control characters)",
                self.name
            )));
        }
        if !valid_email(&self.email) {
            return Err(Error::Invalid(format!(
                "{:?} is not an email address",
                self.email
            )));
        }
        self.signing.as_ref().map_or(Ok(()), Signing::validate)
    }

    /// `self`, signing as `signing`.
    #[must_use]
    pub fn signed(self, signing: Option<Signing>) -> Self {
        Self { signing, ..self }
    }

    /// `Name <email>`, as git shows it.
    #[must_use]
    pub fn display(&self) -> String {
        format!("{} <{}>", self.name, self.email)
    }
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= 100
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>'))
}

fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && email.len() <= 254
        && !email
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_and_an_address_make_an_identity() {
        let id = CommitIdentity::new(" Acme Bot ", "12+acme-bot@users.noreply.github.com")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(id.name, "Acme Bot");
        assert_eq!(
            id.display(),
            "Acme Bot <12+acme-bot@users.noreply.github.com>"
        );
    }

    #[test]
    fn bad_names_are_refused() {
        for name in ["", "  ", "a<b", "line\nbreak", &"x".repeat(101)] {
            assert!(
                CommitIdentity::new(name, "dev@acme.test").is_err(),
                "{name:?}"
            );
        }
        assert!(CommitIdentity::new(&"x".repeat(100), "dev@acme.test").is_ok());
    }

    #[test]
    fn signing_reads_as_the_command_line_gives_it_and_stores_tagged() {
        let s: Signing = "ssh:key::ssh-ed25519 AAAAC3Nz acme"
            .parse()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            s,
            Signing::Key {
                format: SignFormat::Ssh,
                key: "key::ssh-ed25519 AAAAC3Nz acme".into()
            }
        );
        assert_eq!(s.to_string(), "ssh:key::ssh-ed25519 AAAAC3Nz acme");
        assert_eq!(
            serde_json::to_string(&Signing::Off).unwrap_or_default(),
            r#"{"sign":"off"}"#
        );
        assert_eq!(
            serde_json::to_string(&s).unwrap_or_default(),
            r#"{"sign":"key","format":"ssh","key":"key::ssh-ed25519 AAAAC3Nz acme"}"#
        );
        assert_eq!("off".parse::<Signing>().ok(), Some(Signing::Off));
    }

    #[test]
    fn bad_signing_is_refused() {
        for bad in ["", "on", "pgp:ABCD", "ssh:", "openpgp:a\nb"] {
            assert!(bad.parse::<Signing>().is_err(), "{bad:?}");
        }
        let id = CommitIdentity::new("Dev", "dev@acme.test")
            .unwrap_or_else(|e| unreachable!("{e}"))
            .signed(Some(Signing::Key {
                format: SignFormat::Openpgp,
                key: " ".into(),
            }));
        assert!(id.validate().is_err());
    }

    #[test]
    fn bad_emails_are_refused() {
        for email in [
            "",
            "acme",
            "@acme.test",
            "dev@",
            "dev@a@b",
            "d ev@acme.test",
            "<dev@acme.test>",
        ] {
            assert!(CommitIdentity::new("Dev", email).is_err(), "{email:?}");
        }
    }
}
