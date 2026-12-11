use std::collections::HashSet;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::detached::{self, NoAnswer};
use crate::display;
use crate::git;
use crate::pool;
use crate::progress::{self, End, Phase, Progress};

pub struct Fetch<'a> {
    pub repo: &'a Path,
    pub remote: &'a str,
    /// The remote's URL, when known: fetches to one host share its deadline.
    pub url: Option<&'a str>,
    pub refspec: String,
}

/// Runs the first fetch alone, then the rest on the pool: one result per fetch, in order,
/// and `None` for a fetch whose worker ended without a result. The first fetch to a host that
/// gets no answer within `deadline` ends the other fetches to that host with `NoAnswer`.
pub fn run_all(
    fetches: &[Fetch],
    deadline: Duration,
    progress: &dyn Progress,
) -> Vec<Option<Result<()>>> {
    if !fetches.is_empty() {
        progress.phase(Phase::Counted {
            activity: progress::FETCHING,
            items: fetches
                .iter()
                .map(|fetch| display::folder_name(fetch.repo))
                .collect(),
        });
    }
    let silent_hosts = Mutex::new(HashSet::new());
    let items: Vec<(usize, &Fetch)> = fetches.iter().enumerate().collect();
    let results = pool::first_alone_then_pooled(items, |(item, fetch)| {
        progress.started(item);
        let result = run(fetch, deadline, &silent_hosts);
        progress.finished(item);
        result
    });
    if !fetches.is_empty() {
        progress.end(row(&results));
    }
    results
}

fn row(results: &[Option<Result<()>>]) -> End {
    let fetched = results
        .iter()
        .filter(|result| matches!(result, Some(Ok(()))))
        .count();
    let repositories = |n| display::plural(n, "repository", "repositories");
    match (fetched, results.len() - fetched) {
        (fetched, 0) => End::Done(format!("Fetched {}", repositories(fetched))),
        (0, failed) => End::Failed(format!("Couldn't fetch {}", repositories(failed))),
        (fetched, failed) => End::Failed(format!(
            "Fetched {} · {failed} failed",
            repositories(fetched)
        )),
    }
}

fn run(fetch: &Fetch, deadline: Duration, silent_hosts: &Mutex<HashSet<Host>>) -> Result<()> {
    let host = fetch.url.and_then(Host::of);
    let is_silent = || {
        host.as_ref().is_some_and(|host| {
            silent_hosts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(host)
        })
    };
    let no_answer = || NoAnswer {
        host: host.as_ref().map(|host| host.name.clone()),
        deadline,
    };
    if is_silent() {
        return Err(no_answer().into());
    }
    let mut command = git::at(fetch.repo);
    command.env("GIT_TERMINAL_PROMPT", "0").args([
        "fetch",
        "--no-auto-maintenance",
        "--no-write-fetch-head",
        "--no-recurse-submodules",
        fetch.remote,
        &fetch.refspec,
    ]);
    match detached::run(&mut command, deadline, is_silent).context(git::NOT_RUNNING)? {
        Some(output) => git::succeeded(output).map(drop),
        None => {
            if let Some(host) = &host {
                silent_hosts
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(host.clone());
            }
            Err(no_answer().into())
        }
    }
}

/// Two remotes reach the same server when transport, host and port match.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Host {
    transport: String,
    name: String,
    port: Option<String>,
}

impl Host {
    /// Reads `scheme://[user@]host[:port]/path` and scp-like `[user@]host:path`.
    fn of(url: &str) -> Option<Self> {
        let (transport, authority) = match url.split_once("://") {
            Some((scheme, rest)) => {
                let scheme = scheme.to_ascii_lowercase();
                let transport = match scheme.as_str() {
                    "ssh" | "git+ssh" | "ssh+git" => "ssh",
                    "git" | "http" | "https" | "ftp" | "ftps" => scheme.as_str(),
                    _ => return None,
                };
                (transport.to_owned(), rest.split('/').next()?)
            }
            None => {
                let (authority, _) = scp_like(url)?;
                let authority = authority
                    .strip_prefix('[')
                    .and_then(|inner| inner.strip_suffix(']'))
                    .unwrap_or(authority);
                ("ssh".to_owned(), authority)
            }
        };
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let (name, port) = match host.strip_prefix('[') {
            Some(bracketed) => {
                let (name, rest) = bracketed.split_once(']')?;
                (name, rest.strip_prefix(':'))
            }
            None => match host.split_once(':') {
                Some((name, port)) => (name, Some(port)),
                None => (host, None),
            },
        };
        if name.is_empty() {
            return None;
        }
        let port = port
            .filter(|port| !port.is_empty() && *port != default_port(&transport))
            .map(str::to_owned);
        Some(Self {
            name: name.to_ascii_lowercase(),
            transport,
            port,
        })
    }
}

/// git reads `host:path` as ssh when the colon comes before any slash.
fn scp_like(url: &str) -> Option<(&str, &str)> {
    let colon = if url.starts_with('[') {
        url.find("]:")? + 1
    } else {
        url.find(':')?
    };
    if url[..colon].contains('/') || url[colon + 1..].starts_with(':') {
        return None;
    }
    Some((&url[..colon], &url[colon + 1..]))
}

fn default_port(transport: &str) -> &'static str {
    match transport {
        "ssh" => "22",
        "git" => "9418",
        "http" => "80",
        "https" => "443",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(url: &str) -> Option<(String, String, Option<String>)> {
        Host::of(url).map(|host| (host.transport, host.name, host.port))
    }

    fn host(
        transport: &str,
        name: &str,
        port: Option<&str>,
    ) -> Option<(String, String, Option<String>)> {
        Some((
            transport.to_owned(),
            name.to_owned(),
            port.map(str::to_owned),
        ))
    }

    #[test]
    fn the_row_fails_when_any_fetch_fails_or_ends_without_a_result() {
        let ok = || Some(Ok(()));
        let failed = || Some(Err(anyhow::anyhow!("no answer")));

        assert_eq!(
            format!("{:?}", row(&[ok(), ok()])),
            r#"Done("Fetched 2 repositories")"#
        );
        assert_eq!(
            format!("{:?}", row(&[ok(), failed(), None])),
            r#"Failed("Fetched 1 repository · 2 failed")"#
        );
        assert_eq!(
            format!("{:?}", row(&[failed()])),
            r#"Failed("Couldn't fetch 1 repository")"#
        );
    }

    #[test]
    fn reads_the_host_of_each_remote_url_form() {
        let github_ssh = host("ssh", "github.com", None);
        assert_eq!(key("git@github.com:acme/app.git"), github_ssh);
        assert_eq!(key("ssh://git@GitHub.com/acme/app"), github_ssh);
        assert_eq!(key("ssh://git@github.com:22/acme/app"), github_ssh);
        assert_eq!(key("git+ssh://github.com/acme/app"), github_ssh);
        assert_eq!(key("github.com:acme/app"), github_ssh);
        assert_eq!(
            key("[git@github.com:2222]:acme/app"),
            host("ssh", "github.com", Some("2222"))
        );
        assert_eq!(
            key("ssh://git@ssh.github.com:443/acme/app"),
            host("ssh", "ssh.github.com", Some("443"))
        );
        assert_eq!(
            key("https://github.com/acme/app"),
            host("https", "github.com", None)
        );
        assert_eq!(
            key("https://user:token@github.com:443/acme/app"),
            host("https", "github.com", None)
        );
        assert_eq!(
            key("http://[::1]:8080/app.git"),
            host("http", "::1", Some("8080"))
        );
        assert_eq!(
            key("git://example.org/app.git"),
            host("git", "example.org", None)
        );
    }

    #[test]
    fn gives_no_host_to_local_and_helper_remotes() {
        for url in [
            "/srv/git/app.git",
            "./app.git",
            "../remotes/app:v2",
            "file:///srv/git/app.git",
            "ext::ssh -i key example.org %S app",
            "persistent-https::https://example.org/app",
            "ssh:///app",
        ] {
            assert_eq!(key(url), None, "{url}");
        }
    }
}
