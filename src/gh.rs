use std::fmt;
use std::io::ErrorKind;
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};

pub const HOST: &str = "github.com";
const PULL_REQUEST_LIMIT: &str = "1000";
const PULL_REQUEST_FIELDS: &str = ".[] | [.state, .headRefOid, .url] | @tsv";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Closed,
    Open,
    Merged,
}

#[derive(Debug, PartialEq)]
pub struct PullRequest {
    pub state: State,
    pub head: String,
    pub url: String,
}

impl PullRequest {
    /// The number at the end of the pull request's URL.
    pub fn number(&self) -> Option<&str> {
        let (_, number) = self.url.rsplit_once("/pull/")?;
        (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())).then_some(number)
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            State::Closed => "closed",
            State::Open => "open",
            State::Merged => "merged",
        })
    }
}

/// Why gh can't look up pull requests in this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unavailable {
    NotFound,
    CantRun,
    TooOld,
    LoginUnconfirmed,
}

pub fn unavailable_reason() -> Option<Unavailable> {
    match Command::new("gh")
        .args(["auth", "status", "--active", "--hostname", HOST])
        .output()
    {
        Err(error) if error.kind() == ErrorKind::NotFound => Some(Unavailable::NotFound),
        Err(_) => Some(Unavailable::CantRun),
        Ok(output)
            if String::from_utf8_lossy(&output.stderr).contains("unknown flag: --active") =>
        {
            Some(Unavailable::TooOld)
        }
        Ok(output) if !output.status.success() => Some(Unavailable::LoginUnconfirmed),
        Ok(_) => None,
    }
}

pub fn pull_requests(repository: &str, branch: &str) -> Result<Vec<PullRequest>> {
    let output = Command::new("gh")
        .args(["pr", "list", "--repo", &format!("{HOST}/{repository}")])
        .args(["--head", branch, "--state", "all"])
        .args(["--limit", PULL_REQUEST_LIMIT])
        .args(["--json", "state,headRefOid,url"])
        .args(["--jq", PULL_REQUEST_FIELDS])
        .output()
        .context("can't run gh")?;
    if !output.status.success() {
        bail!(
            "gh failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(parse_pull_request)
        .collect()
}

fn parse_pull_request(line: &str) -> Result<PullRequest> {
    let unexpected = || anyhow!("unexpected pull request from gh: {line}");
    let mut fields = line.split('\t');
    let (Some(state), Some(head), Some(url), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(unexpected());
    };
    let state = match state {
        "OPEN" => State::Open,
        "CLOSED" => State::Closed,
        "MERGED" => State::Merged,
        _ => return Err(unexpected()),
    };
    Ok(PullRequest {
        state,
        head: head.to_owned(),
        url: url.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pull_request_reads_state_head_and_url() {
        assert_eq!(
            parse_pull_request("MERGED\tabc123\thttps://github.com/acme/app/pull/7").unwrap(),
            PullRequest {
                state: State::Merged,
                head: "abc123".to_owned(),
                url: "https://github.com/acme/app/pull/7".to_owned(),
            }
        );
    }

    #[test]
    fn parse_pull_request_rejects_an_unknown_state_or_shape() {
        assert!(parse_pull_request("DRAFT\tabc\thttps://x").is_err());
        assert!(parse_pull_request("OPEN\tabc").is_err());
    }
}
