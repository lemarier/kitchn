//! How a project's commits are signed, as part of its identity
//! ([`crate::identity`]).
//!
//! GitHub marks a signed commit Verified only when the key belongs to the
//! account and, for gpg, one of its user IDs carries the commit's email.
//! So the owner's global signing setup is kept only when it would verify for
//! the project's email: a gpg key with a matching user ID, or an SSH key
//! that is one of the account's signing keys. Otherwise the owner chooses on
//! the board between the account's SSH signing keys, other gpg keys with
//! the email, and not signing. kitchn reads only public data (`gpg
//! --list-keys`, `.pub` files, the account's public keys); it never makes a
//! key, never changes a keyring and never reads private key material.

use std::path::{Path, PathBuf};

use kitchn_core::{SignFormat, Signing};
use serde::Deserialize;

use crate::identity::Sources;

/// What signing inference decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// This setup, and why.
    Decided(Signing, String),
    /// The owner chooses: why the current setup does not do, and the choices.
    Choose(String, Vec<Choice>),
}

/// One choice offered to the owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// A short label for the board.
    pub label: String,
    /// What picking it sets.
    pub signing: Signing,
}

/// Whether a git boolean setting is on.
fn on(value: Option<&str>) -> bool {
    matches!(
        value.map(str::to_ascii_lowercase).as_deref(),
        Some("true" | "yes" | "on" | "1")
    )
}

/// A gpg key from `gpg --list-keys --with-colons`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GpgKey {
    fingerprint: String,
    emails: Vec<String>,
}

/// The email in a user ID: between `<` and `>`, else the whole ID when it
/// is an address.
fn uid_email(uid: &str) -> Option<String> {
    match (uid.rfind('<'), uid.rfind('>')) {
        (Some(a), Some(b)) if a < b => uid.get(a + 1..b).map(str::to_lowercase),
        _ => uid.contains('@').then(|| uid.trim().to_lowercase()),
    }
}

/// The usable (not revoked, expired or invalid) keys in colon output.
fn parse_gpg(text: &str) -> Vec<GpgKey> {
    let mut keys: Vec<(bool, GpgKey)> = Vec::new();
    let mut in_primary = false;
    for line in text.lines() {
        let f: Vec<&str> = line.split(':').collect();
        match f.first().copied() {
            Some("pub") => {
                let usable = !matches!(f.get(1).copied(), Some("r" | "e" | "i" | "d"));
                keys.push((
                    usable,
                    GpgKey {
                        fingerprint: String::new(),
                        emails: Vec::new(),
                    },
                ));
                in_primary = true;
            }
            Some("sub") => in_primary = false,
            Some("fpr") if in_primary => {
                if let (Some((_, k)), Some(fpr)) = (keys.last_mut(), f.get(9))
                    && k.fingerprint.is_empty()
                {
                    (*fpr).clone_into(&mut k.fingerprint);
                }
            }
            Some("uid") => {
                let revoked = matches!(f.get(1).copied(), Some("r" | "e" | "i"));
                if let (Some((_, k)), Some(email)) =
                    (keys.last_mut(), f.get(9).and_then(|u| uid_email(u)))
                    && !revoked
                {
                    k.emails.push(email);
                }
            }
            _ => {}
        }
    }
    keys.into_iter()
        .filter(|(usable, k)| *usable && !k.fingerprint.is_empty())
        .map(|(_, k)| k)
        .collect()
}

/// The keys `query` names that have a user ID with `email`.
fn gpg_keys_with(src: &impl Sources, query: &str, email: &str) -> Vec<GpgKey> {
    let email = email.to_lowercase();
    src.gpg_list(query)
        .map(|t| parse_gpg(&t))
        .unwrap_or_default()
        .into_iter()
        .filter(|k| k.emails.contains(&email))
        .collect()
}

/// An SSH public key's type and body, which identify it.
fn ssh_id(key: &str) -> Option<(String, String)> {
    let mut parts = key.split_whitespace();
    let (kind, body) = (parts.next()?, parts.next()?);
    (kind.starts_with("ssh-") || kind.starts_with("ecdsa-") || kind.starts_with("sk-"))
        .then(|| (kind.to_owned(), body.to_owned()))
}

/// The public key git's `user.signingkey` names for SSH: a `key::` literal,
/// else the `.pub` file of the path (never the private key file itself).
pub fn ssh_public_key(read: impl Fn(&Path) -> Option<String>, key: &str) -> Option<String> {
    if let Some(literal) = key.strip_prefix("key::") {
        return Some(literal.trim().to_owned());
    }
    let path = match key.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => PathBuf::from(key),
    };
    let public = if path.extension().is_some_and(|e| e == "pub") {
        path
    } else {
        let mut p = path.into_os_string();
        p.push(".pub");
        PathBuf::from(p)
    };
    read(&public).and_then(|t| t.lines().next().map(str::trim).map(str::to_owned))
}

#[derive(Deserialize)]
struct AccountKey {
    key: String,
    #[serde(default)]
    title: String,
}

/// The account's SSH signing keys (`user/ssh_signing_keys`).
fn account_ssh_keys(src: &impl Sources, login: &str) -> Vec<AccountKey> {
    src.api(login, "user/ssh_signing_keys")
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default()
}

/// The last 16 hex digits of a fingerprint, as gpg shows a long key id.
fn short(fpr: &str) -> &str {
    fpr.get(fpr.len().saturating_sub(16)..).unwrap_or(fpr)
}

/// The end of an SSH key's body, which tells keys apart on screen.
fn tail(body: &str) -> &str {
    body.get(body.len().saturating_sub(6)..).unwrap_or(body)
}

/// What the owner may pick instead: the account's SSH signing keys, gpg
/// keys with `email`, or not signing.
fn choices(src: &impl Sources, login: &str, email: &str) -> Vec<Choice> {
    let ssh = account_ssh_keys(src, login).into_iter().filter_map(|k| {
        let (kind, body) = ssh_id(&k.key)?;
        let tail = tail(&body);
        let title = if k.title.is_empty() {
            kind.clone()
        } else {
            k.title
        };
        Some(Choice {
            label: format!("SSH key {title} (…{tail})"),
            signing: Signing::Key {
                format: SignFormat::Ssh,
                key: format!("key::{kind} {body}"),
            },
        })
    });
    let gpg = gpg_keys_with(src, email, email)
        .into_iter()
        .map(|k| Choice {
            label: format!("GPG key {}", short(&k.fingerprint)),
            signing: Signing::Key {
                format: SignFormat::Openpgp,
                key: k.fingerprint,
            },
        });
    ssh.chain(gpg)
        .chain(std::iter::once(Choice {
            label: "don't sign".into(),
            signing: Signing::Off,
        }))
        .collect()
}

/// The addresses git's signing key is known by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEmails {
    /// The key, as a message names it: `GPG key AAAABBBBCCCCDDDD`.
    pub key: String,
    /// Its addresses, lowercase; never empty.
    pub emails: Vec<String>,
}

impl KeyEmails {
    /// Whether the key is known by `email`.
    #[must_use]
    pub fn has(&self, email: &str) -> bool {
        self.emails.iter().any(|e| e.eq_ignore_ascii_case(email))
    }
}

/// The addresses `allowed` (an allowed-signers file) gives the SSH key `id`:
/// its principals that are plain addresses, lowercase. A pattern
/// (`*@acme.test`) names none.
fn allowed_emails(allowed: &str, id: &(String, String)) -> Vec<String> {
    allowed
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|line| {
            let (principals, rest) = line.trim().split_once(char::is_whitespace)?;
            // Options may stand between the principals and the key.
            let words: Vec<&str> = rest.split_whitespace().collect();
            let ours = words
                .windows(2)
                .any(|w| ssh_id(&w.join(" ")).as_ref() == Some(id));
            ours.then_some(principals)
        })
        .flat_map(|principals| principals.trim_matches('"').split(','))
        .filter(|p| p.contains('@') && !p.contains(['*', '?', '!']))
        .map(str::to_lowercase)
        .collect()
}

/// What the key git signs with here says of whose it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyOwner {
    /// Nothing to go by: git does not sign or names no key, or it is an SSH
    /// or x509 key kitchn finds no address for. Any address may do.
    Unsaid,
    /// It is known by these addresses only.
    Known(KeyEmails),
    /// Its identities cannot be listed, or none is usable; why.
    Unreadable(String),
}

/// Whose the key git signs with here is: a gpg key's user IDs, or what
/// git's allowed-signers file gives an SSH key. An SSH key's comment is no
/// address; it often is a login and a machine.
pub fn key_owner(src: &impl Sources) -> KeyOwner {
    if !on(src.git_config("commit.gpgsign").as_deref()) {
        return KeyOwner::Unsaid;
    }
    let format = src
        .git_config("gpg.format")
        .map_or(Ok(SignFormat::Openpgp), |f| f.parse())
        .unwrap_or(SignFormat::Openpgp);
    let Some(key) = src.git_config("user.signingkey") else {
        return KeyOwner::Unsaid;
    };
    match format {
        SignFormat::Openpgp => {
            let keys = src
                .gpg_list(&key)
                .map(|l| parse_gpg(&l))
                .unwrap_or_default();
            let Some(first) = keys.first() else {
                return KeyOwner::Unreadable(format!(
                    "gpg lists no usable key for {key}, which git signs with"
                ));
            };
            let name = format!("GPG key {}", short(&first.fingerprint));
            let emails: Vec<String> = keys.into_iter().flat_map(|k| k.emails).collect();
            if emails.is_empty() {
                return KeyOwner::Unreadable(format!(
                    "the {name} git signs with has no usable user ID with an address"
                ));
            }
            KeyOwner::Known(KeyEmails { key: name, emails })
        }
        SignFormat::Ssh => {
            let public = ssh_public_key(|p| src.read_public_key(p), &key).and_then(|k| ssh_id(&k));
            let Some(id) = public else {
                return KeyOwner::Unreadable(format!(
                    "kitchn cannot read the public half of the SSH key git signs with ({key})"
                ));
            };
            let emails = src
                .allowed_signers()
                .map(|a| allowed_emails(&a, &id))
                .unwrap_or_default();
            if emails.is_empty() {
                return KeyOwner::Unsaid;
            }
            KeyOwner::Known(KeyEmails {
                key: format!("SSH key …{}", tail(&id.1)),
                emails,
            })
        }
        SignFormat::X509 => KeyOwner::Unsaid,
    }
}

/// The signing setup for `login`'s commits as `email`, from git's settings
/// for the repository (the owner's global ones, unless it sets its own).
pub fn infer(src: &impl Sources, login: &str, email: &str) -> Plan {
    if !on(src.git_config("commit.gpgsign").as_deref()) {
        return Plan::Decided(Signing::Off, "git does not sign commits here".into());
    }
    let format = src
        .git_config("gpg.format")
        .map_or(Ok(SignFormat::Openpgp), |f| f.parse())
        .unwrap_or(SignFormat::Openpgp);
    let key = src.git_config("user.signingkey");
    let why = match (format, key) {
        (SignFormat::Openpgp, key) => {
            let query = key.clone().unwrap_or_else(|| email.to_owned());
            match gpg_keys_with(src, &query, email).first() {
                Some(k) => {
                    let key = key.unwrap_or_else(|| k.fingerprint.clone());
                    return Plan::Decided(
                        Signing::Key { format, key },
                        format!("GPG key {} has {email}", short(&k.fingerprint)),
                    );
                }
                None => format!(
                    "the GPG key git signs with ({query}) has no user ID with {email}: GitHub would show these commits Unverified"
                ),
            }
        }
        (SignFormat::Ssh, Some(key)) => {
            let public = ssh_public_key(|p| src.read_public_key(p), &key).and_then(|k| ssh_id(&k));
            let theirs = account_ssh_keys(src, login);
            let found = public
                .as_ref()
                .and_then(|p| theirs.iter().find(|k| ssh_id(&k.key).as_ref() == Some(p)));
            match (found, public) {
                (Some(k), _) => {
                    return Plan::Decided(
                        Signing::Key { format, key },
                        format!("its SSH key {} is one of {login}'s signing keys", k.title),
                    );
                }
                (None, Some(_)) => format!(
                    "the SSH key git signs with is not one of {login}'s signing keys on GitHub: these commits would show Unverified"
                ),
                (None, None) => format!(
                    "kitchn cannot read the public half of the SSH key git signs with ({key})"
                ),
            }
        }
        (SignFormat::Ssh, None) => "git signs with SSH but names no key".to_owned(),
        (SignFormat::X509, Some(key)) => {
            return Plan::Decided(
                Signing::Key { format, key },
                "x509, kept as git has it (kitchn cannot check it)".into(),
            );
        }
        (SignFormat::X509, None) => "git signs with x509 but names no key".to_owned(),
    };
    Plan::Choose(why, choices(src, login, email))
}

/// The line `allowed_signers` needs for git to check SSH signatures by
/// `key` as `email`; `None` when its public half cannot be read.
pub fn allowed_signer(
    read: impl Fn(&Path) -> Option<String>,
    key: &str,
    email: &str,
) -> Option<String> {
    let (kind, body) = ssh_id(&ssh_public_key(read, key)?)?;
    Some(format!("{email} {kind} {body}\n"))
}

/// A gpg key as hex digits (a key id or fingerprint), uppercase; `None`
/// when `key` names it otherwise (a user ID or an email).
fn hex_key(key: &str) -> Option<String> {
    let k = key.trim().trim_start_matches("0x").trim_end_matches('!');
    (k.len() >= 8 && k.chars().all(|c| c.is_ascii_hexdigit())).then(|| k.to_ascii_uppercase())
}

/// What is wrong with a commit's signature under `signing`, from git's
/// `%G?`, `%GS` and the signing key's and its primary key's fingerprints
/// (`%GF`, `%GP`); `None` when it matches. Only good signatures (`G`, or
/// `U` of unknown trust) count: expired or revoked ones do not. A gpg
/// signature must be by the configured key when it is named by id or
/// fingerprint. For SSH, git checks against an allowed-signers file naming
/// only the project's key and email, so another key reads `U` with no
/// signer.
#[must_use]
pub fn problem(
    signing: &Signing,
    status: &str,
    signer: &str,
    fingerprints: &[&str],
    email: &str,
) -> Option<String> {
    let Signing::Key { format, key } = signing else {
        return None;
    };
    let mismatch = "signed with a key that doesn't match the email";
    match status {
        "N" => Some("not signed".into()),
        "B" => Some("its signature is bad".into()),
        "E" => Some("its signature cannot be checked here (the key is not in your keyring)".into()),
        "X" => Some("its signature has expired".into()),
        "Y" => Some("it is signed by an expired key".into()),
        "R" => Some("it is signed by a revoked key".into()),
        "G" | "U" => {
            let by_email = match format {
                SignFormat::Ssh => signer.eq_ignore_ascii_case(email),
                SignFormat::Openpgp | SignFormat::X509 => {
                    uid_email(signer).is_some_and(|e| e.eq_ignore_ascii_case(email))
                }
            };
            let by_key = match (format, hex_key(key)) {
                (SignFormat::Openpgp, Some(k)) => fingerprints
                    .iter()
                    .any(|f| f.to_ascii_uppercase().ends_with(&k)),
                (SignFormat::Openpgp | SignFormat::Ssh | SignFormat::X509, _) => true,
            };
            if !by_key {
                Some("signed with a key other than the project's".into())
            } else if by_email {
                None
            } else {
                Some(mismatch.into())
            }
        }
        other => Some(format!("unknown signature status {other:?}")),
    }
}

/// git settings that make commits sign as `signing`, as (key, value).
#[must_use]
pub fn git_settings(signing: &Signing) -> Vec<(&'static str, String)> {
    match signing {
        Signing::Off => vec![("commit.gpgsign", "false".into())],
        Signing::Key { format, key } => vec![
            ("commit.gpgsign", "true".into()),
            ("gpg.format", format.as_git().into()),
            ("user.signingkey", key.clone()),
        ],
    }
}

/// A file kitchn reads keys from, for [`Sources::read_public_key`]: only a
/// `.pub` file.
pub fn read_pub(path: &Path) -> Option<String> {
    if path.extension().is_none_or(|e| e != "pub") {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// gpg's colon output for a key with two user IDs, a revoked key, and a
    /// subkey (whose fingerprint is not the key's).
    const GPG: &str = "\
tru::1:1700000000:0:3:1:5
pub:u:4096:1:AAAABBBBCCCCDDDD:1700000000:::u:::scESC::::::23::0:
fpr:::::::::0123456789ABCDEF0123AAAABBBBCCCCDDDD:
uid:u::::1700000000::HASH1::Acme Dev <dev@acme.test>::::::::::0:
uid:r::::1700000000::HASH2::Acme Old <old@acme.test>::::::::::0:
sub:u:4096:1:EEEEFFFF00001111:1700000000::::::e::::::23:
fpr:::::::::99999999999999999999EEEEFFFF00001111:
pub:r:4096:1:1111222233334444:1600000000:::-:::sc::::::23::0:
fpr:::::::::FEDCBA98765432100000111122223333444F:
uid:r::::1600000000::HASH3::Acme Dev <dev@acme.test>::::::::::0:
";

    #[test]
    fn gpg_keys_and_their_emails_come_from_colon_output() {
        let keys = parse_gpg(GPG);
        assert_eq!(
            keys,
            [GpgKey {
                fingerprint: "0123456789ABCDEF0123AAAABBBBCCCCDDDD".into(),
                emails: vec!["dev@acme.test".into()],
            }]
        );
        assert!(parse_gpg("").is_empty());
        assert_eq!(uid_email("bot@acme.test"), Some("bot@acme.test".into()));
        assert_eq!(uid_email("No Email"), None);
    }

    #[test]
    fn ssh_keys_match_on_type_and_body_not_comment() {
        assert_eq!(
            ssh_id("ssh-ed25519 AAAAC3 laptop"),
            ssh_id("ssh-ed25519 AAAAC3 other-comment")
        );
        assert_ne!(ssh_id("ssh-ed25519 AAAAC3"), ssh_id("ssh-ed25519 AAAAC4"));
        assert_eq!(ssh_id("not a key"), None);
    }

    #[test]
    fn signature_status_is_judged_against_the_setup() {
        let ssh = Signing::Key {
            format: SignFormat::Ssh,
            key: "key::ssh-ed25519 AAAA".into(),
        };
        let pgp = Signing::Key {
            format: SignFormat::Openpgp,
            key: "0xAAAABBBBCCCCDDDD".into(),
        };
        let e = "dev@acme.test";
        let ours = ["0123456789ABCDEF0123AAAABBBBCCCCDDDD", ""];
        let theirs = ["99999999999999999999EEEEFFFF00001111", ""];
        assert_eq!(problem(&ssh, "G", "DEV@acme.test", &[], e), None);
        assert_eq!(
            problem(&ssh, "U", "", &[], e).as_deref(),
            Some("signed with a key that doesn't match the email")
        );
        assert_eq!(
            problem(&ssh, "N", "", &[], e).as_deref(),
            Some("not signed")
        );
        assert_eq!(
            problem(&pgp, "U", "Acme Dev <dev@acme.test>", &ours, e),
            None
        );
        assert_eq!(
            problem(&pgp, "G", "Acme Home <home@acme.test>", &ours, e).as_deref(),
            Some("signed with a key that doesn't match the email")
        );
        // Another key whose user ID also carries the email.
        assert_eq!(
            problem(&pgp, "G", "Acme Dev <dev@acme.test>", &theirs, e).as_deref(),
            Some("signed with a key other than the project's")
        );
        // Expired or revoked: never good, even by the right key and email.
        for (status, said) in [
            ("X", "its signature has expired"),
            ("Y", "it is signed by an expired key"),
            ("R", "it is signed by a revoked key"),
        ] {
            assert_eq!(
                problem(&pgp, status, "Acme Dev <dev@acme.test>", &ours, e).as_deref(),
                Some(said)
            );
        }
        assert!(problem(&pgp, "E", "", &[], e).is_some_and(|p| p.contains("cannot be checked")));
        assert!(problem(&pgp, "B", "Acme Dev <dev@acme.test>", &ours, e).is_some());
        // Not signing: whatever git says is fine.
        assert_eq!(problem(&Signing::Off, "N", "", &[], e), None);
    }

    use crate::identity::fake::Fake;

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIACME laptop";
    const OTHER: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOTHER other";

    fn signs(format: &str, key: &str) -> Fake {
        Fake::default()
            .git("commit.gpgsign", "true")
            .git("gpg.format", format)
            .git("user.signingkey", key)
    }

    fn account_keys(src: Fake, keys: &[(&str, &str)]) -> Fake {
        let json: Vec<String> = keys
            .iter()
            .map(|(title, key)| format!(r#"{{"id":1,"title":"{title}","key":"{key}"}}"#))
            .collect();
        src.answers(
            "acme-work",
            "user/ssh_signing_keys",
            &format!("[{}]", json.join(",")),
        )
    }

    #[test]
    fn a_gpg_key_with_the_email_is_kept() {
        let src = signs("openpgp", "AAAABBBBCCCCDDDD").gpg("AAAABBBBCCCCDDDD", GPG);
        assert_eq!(
            infer(&src, "acme-work", "Dev@acme.test"),
            Plan::Decided(
                Signing::Key {
                    format: SignFormat::Openpgp,
                    key: "AAAABBBBCCCCDDDD".into()
                },
                "GPG key AAAABBBBCCCCDDDD has Dev@acme.test".into()
            )
        );
    }

    #[test]
    fn a_gpg_key_without_the_email_offers_the_accounts_keys_and_not_signing() {
        let src = signs("openpgp", "AAAABBBBCCCCDDDD").gpg("AAAABBBBCCCCDDDD", GPG);
        let src = account_keys(src, &[("laptop", KEY)]).gpg(
            "work@acme.test",
            "pub:u:255:22:5555666677778888:1700000000:::u:::scESC:\n\
             fpr:::::::::ABCDEF00000000005555666677778888:\n\
             uid:u::::1700000000::H::Acme Work <work@acme.test>::::\n",
        );
        let Plan::Choose(why, choices) = infer(&src, "acme-work", "work@acme.test") else {
            unreachable!("expected a choice")
        };
        assert!(why.contains("has no user ID with work@acme.test"), "{why}");
        assert_eq!(
            choices.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(),
            [
                "SSH key laptop (…AIACME)",
                "GPG key 5555666677778888",
                "don't sign"
            ]
        );
        assert_eq!(
            choices.first().map(|c| c.signing.to_string()).as_deref(),
            Some("ssh:key::ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIACME")
        );
        assert_eq!(
            choices.last().map(|c| c.signing.clone()),
            Some(Signing::Off)
        );
    }

    #[test]
    fn an_ssh_key_on_the_account_is_kept_read_from_its_pub_file() {
        let src = account_keys(signs("ssh", "/k/id_acme"), &[("laptop", KEY)]).pubkey(
            "/k/id_acme.pub",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIACME me@host\n",
        );
        assert!(matches!(
            infer(&src, "acme-work", "work@acme.test"),
            Plan::Decided(Signing::Key { format: SignFormat::Ssh, key }, why)
                if key == "/k/id_acme" && why.contains("laptop")
        ));
        // A literal key needs no file.
        let src = account_keys(signs("ssh", &format!("key::{KEY}")), &[("laptop", KEY)]);
        assert!(matches!(
            infer(&src, "acme-work", "work@acme.test"),
            Plan::Decided(..)
        ));
    }

    #[test]
    fn an_ssh_key_not_on_the_account_or_unreadable_asks() {
        let src = account_keys(signs("ssh", &format!("key::{OTHER}")), &[("laptop", KEY)]);
        assert!(matches!(
            infer(&src, "acme-work", "work@acme.test"),
            Plan::Choose(why, c) if why.contains("not one of acme-work's signing keys") && c.len() == 2
        ));
        let src = account_keys(signs("ssh", "/k/missing"), &[]);
        assert!(matches!(
            infer(&src, "acme-work", "work@acme.test"),
            Plan::Choose(why, c) if why.contains("cannot read the public half") && c.len() == 1
        ));
    }

    #[test]
    fn a_gpg_keys_addresses_are_its_live_user_ids() {
        let key = "AAAABBBBCCCCDDDD";
        let found = KeyEmails {
            key: "GPG key AAAABBBBCCCCDDDD".into(),
            emails: vec!["dev@acme.test".into()],
        };
        assert!(found.has("Dev@Acme.test") && !found.has("old@acme.test"));
        assert_eq!(
            key_owner(&signs("openpgp", key).gpg(key, GPG)),
            KeyOwner::Known(found)
        );
        // Not in the keyring, or with no address: said, never passed over.
        assert!(matches!(
            key_owner(&signs("openpgp", key)),
            KeyOwner::Unreadable(why) if why.contains("gpg lists no usable key for AAAABBBBCCCCDDDD")
        ));
        let nameless = "pub:u:255:22:AAAABBBBCCCCDDDD:1700000000:::u:::scESC:\n\
             fpr:::::::::0123456789ABCDEF0123AAAABBBBCCCCDDDD:\n\
             uid:u::::1700000000::H::Acme Dev::::\n";
        assert!(matches!(
            key_owner(&signs("openpgp", key).gpg(key, nameless)),
            KeyOwner::Unreadable(why) if why.contains("no usable user ID")
        ));
        // git does not sign: no key to go by.
        let off = Fake::default().git("user.signingkey", key).gpg(key, GPG);
        assert_eq!(key_owner(&off), KeyOwner::Unsaid);
    }

    #[test]
    fn an_ssh_keys_addresses_come_from_the_allowed_signers() {
        let src = || signs("ssh", &format!("key::{KEY}"));
        let mut file = src();
        file.allowed = Some(format!(
            "# team\n\
             other@acme.test {OTHER}\n\
             Dev@acme.test,*@acme.test,build namespaces=\"git\" {KEY}\n\
             \"home@acme.test\" {KEY}\n"
        ));
        assert_eq!(
            key_owner(&file),
            KeyOwner::Known(KeyEmails {
                key: "SSH key …AIACME".into(),
                emails: vec!["dev@acme.test".into(), "home@acme.test".into()],
            })
        );
        // No file, no line for the key, or only a pattern: any address does.
        assert_eq!(key_owner(&src()), KeyOwner::Unsaid);
        for allowed in [format!("other@acme.test {OTHER}"), format!("* {KEY}")] {
            let mut file = src();
            file.allowed = Some(allowed);
            assert_eq!(key_owner(&file), KeyOwner::Unsaid);
        }
        assert!(matches!(
            key_owner(&signs("ssh", "/k/missing")),
            KeyOwner::Unreadable(why) if why.contains("cannot read the public half")
        ));
    }

    #[test]
    fn no_signing_and_x509_are_kept_as_git_has_them() {
        assert_eq!(
            infer(&Fake::default(), "acme-work", "work@acme.test"),
            Plan::Decided(Signing::Off, "git does not sign commits here".into())
        );
        assert!(matches!(
            infer(&signs("x509", "0xCERT"), "acme-work", "work@acme.test"),
            Plan::Decided(
                Signing::Key {
                    format: SignFormat::X509,
                    ..
                },
                _
            )
        ));
    }

    #[test]
    fn only_pub_files_are_read() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let private = tmp.path().join("id_acme");
        std::fs::write(&private, "PRIVATE").unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::write(tmp.path().join("id_acme.pub"), "ssh-ed25519 AAAA acme\n")
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(read_pub(&private), None);
        assert_eq!(
            read_pub(&tmp.path().join("id_acme.pub")).as_deref(),
            Some("ssh-ed25519 AAAA acme\n")
        );
    }
}
