//! What is said on an issue or a pull request, read through the project's
//! account.

use anyhow::{Context, Result};
use serde_json::Value;

use super::api::Api;
use super::post::list;

/// The most comments that are read: the newest ones.
pub(super) const NEWEST: usize = 100;

/// The newest comments on `number`, oldest of them first, and how many older
/// ones there are.
pub(super) fn newest_comments(api: &Api, slug: &str, number: u64) -> Result<(Vec<Value>, usize)> {
    let at = format!("repos/{slug}/issues/{number}");
    let total = api
        .get(&at, &[])?
        .get("comments")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .context("GitHub does not say how many comments there are")?;
    let last = total.div_ceil(NEWEST).max(1);
    let mut found = Vec::new();
    // The last page may hold a few alone, and one may have come since.
    for page in last.saturating_sub(1).max(1)..=last.saturating_add(1) {
        found.extend(list(api, &format!("{at}/comments"), page, &[])?);
    }
    let newest = found.split_off(found.len().saturating_sub(NEWEST));
    let older = total.saturating_sub(newest.len());
    Ok((newest, older))
}
