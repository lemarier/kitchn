//! Who a project's commits are by: a name and an email, set per project next
//! to its GitHub account (`ghUser`). Together they are the project's identity.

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
        Ok(())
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
