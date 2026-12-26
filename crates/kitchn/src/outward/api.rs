//! GitHub's REST API through `gh`, as one account: every call is bounded and
//! counts against the account's budget, and a write says whether it was
//! taken, refused, or may have been either.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::Sent;
use crate::account::Gh;
use crate::code_host::GITHUB_HOST;
use crate::github_budget::Paused;

/// How long GitHub may take to answer one call.
const LIMIT: Duration = Duration::from_secs(60);

/// GitHub as one account.
#[derive(Debug)]
pub(super) struct Api {
    gh: Gh,
    limit: Duration,
}

impl Api {
    pub(super) const fn new(gh: Gh) -> Self {
        Self { gh, limit: LIMIT }
    }

    /// What `gh api args` prints.
    fn call(&self, args: &[&str]) -> Result<String> {
        crate::github_budget::guarded(&self.gh, || {
            let mut cmd = self.gh.command()?;
            cmd.args(["api", "--hostname", GITHUB_HOST]).args(args);
            let out = kitchn_core::child::output(&mut cmd, self.limit).context("running gh")?;
            if !out.status.success() {
                bail!("{}", String::from_utf8_lossy(&out.stderr).trim().to_owned());
            }
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        })
    }

    /// GitHub's answer to a read of `endpoint` with these query `fields`.
    ///
    /// # Errors
    /// When GitHub does not answer, refuses, or its answer does not read.
    pub(super) fn get(&self, endpoint: &str, fields: &[(&str, &str)]) -> Result<Value> {
        let fields: Vec<String> = fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let mut args = vec!["--method", "GET", endpoint];
        for f in &fields {
            args.extend(["--raw-field", f.as_str()]);
        }
        let out = self.call(&args)?;
        serde_json::from_str(&out).with_context(|| format!("reading GitHub's answer to {endpoint}"))
    }

    /// Posts `body` to `endpoint`: done with the page of what it made.
    pub(super) fn post(&self, endpoint: &str, body: &Value) -> Sent {
        let file = tempfile::NamedTempFile::new()
            .and_then(|mut f| {
                std::io::Write::write_all(&mut f, body.to_string().as_bytes()).map(|()| f)
            })
            .context("writing what is sent to a file");
        let file = match file {
            Ok(file) => file,
            Err(e) => return Sent::Refused(format!("{e:#}")),
        };
        let input = file.path().display().to_string();
        let out = match self.call(&["--method", "POST", endpoint, "--input", &input]) {
            Ok(out) => out,
            Err(e) if refused(&e) => return Sent::Refused(format!("{e:#}")),
            Err(e) => return Sent::Unknown(format!("{e:#}")),
        };
        serde_json::from_str::<Value>(&out)
            .ok()
            .and_then(|v| page(&v))
            .map_or_else(
                || Sent::Unknown("GitHub's answer names no page".to_owned()),
                Sent::Done,
            )
    }
}

/// The page GitHub's answer `v` names.
pub(super) fn page(v: &Value) -> Option<String> {
    v.get("html_url")?.as_str().map(str::to_owned)
}

/// Whether `e` says that nothing was written: the call was held back, or
/// GitHub answered that it refuses it. Anything else, a server's error or no
/// answer, leaves it open.
fn refused(e: &anyhow::Error) -> bool {
    let said = format!("{e:#}");
    e.is::<Paused>() || (said.contains("(HTTP 4") && !said.contains("(HTTP 408)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `gh` that runs `script`, given `limit` to answer.
    fn api(dir: &std::path::Path, script: &str, limit: Duration) -> Api {
        let gh = dir.join("gh");
        crate::test_exe::write(&gh, &format!("#!/bin/sh\n{script}\n"));
        Api {
            gh: gh.into(),
            limit,
        }
    }

    fn sent(script: &str) -> Sent {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        api(tmp.path(), script, LIMIT).post("repos/acme/shop/pulls", &serde_json::json!({}))
    }

    #[test]
    fn a_post_is_done_only_with_the_page_of_what_it_made() {
        assert_eq!(
            sent("echo '{\"html_url\": \"https://github.com/acme/shop/pull/7\"}'"),
            Sent::Done("https://github.com/acme/shop/pull/7".into())
        );
        for unclear in ["echo '{}'", "echo 'not json'", "true"] {
            assert!(matches!(sent(unclear), Sent::Unknown(_)), "{unclear}");
        }
    }

    #[test]
    fn only_githubs_own_no_is_a_refusal() {
        let fails = |said: &str| sent(&format!("echo '{said}' >&2; exit 1"));
        for no in [
            "gh: Validation Failed (HTTP 422)",
            "gh: Not Found (HTTP 404)",
        ] {
            assert_eq!(fails(no), Sent::Refused(no.into()));
        }
        for unclear in [
            "gh: Server Error (HTTP 502)",
            "gh: Request Timeout (HTTP 408)",
            "error connecting to api.github.com",
        ] {
            assert_eq!(fails(unclear), Sent::Unknown(unclear.into()));
        }
    }

    #[test]
    fn a_post_github_does_not_answer_in_time_is_unknown() {
        let tmp = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let never = tmp.path().join("never");
        // It waits for a line nobody writes.
        let script = format!("mkfifo '{0}'; read -r _ < '{0}'", never.display());
        let api = api(tmp.path(), &script, Duration::from_secs(1));
        let sent = api.post("repos/acme/shop/pulls", &serde_json::json!({}));
        assert!(matches!(sent, Sent::Unknown(_)), "{sent:?}");
    }
}
