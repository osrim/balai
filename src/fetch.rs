use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::detached::{self, NoAnswer};
use crate::display;
use crate::git;
use crate::progress::{self, Phase, Progress};

/// How many fetches run at once after the first, which runs alone.
const POOL_SIZE: usize = 8;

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
    first_alone_then_pooled(&items, |&(item, fetch)| {
        progress.started(item);
        let result = run(fetch, deadline, &silent_hosts);
        progress.finished(item);
        result
    })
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

fn first_alone_then_pooled<T: Sync, R: Send + Sync>(
    items: &[T],
    work: impl Fn(&T) -> R + Sync,
) -> Vec<Option<R>> {
    let (first, rest) = items.split_at(items.len().min(1));
    let mut results = on_workers(first, 1, &work);
    results.extend(on_workers(rest, POOL_SIZE, &work));
    results
}

fn on_workers<T: Sync, R: Send + Sync>(
    items: &[T],
    workers: usize,
    work: impl Fn(&T) -> R + Sync,
) -> Vec<Option<R>> {
    let next = AtomicUsize::new(0);
    let results: Vec<OnceLock<R>> = items.iter().map(|_| OnceLock::new()).collect();
    let worker = || {
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                break;
            };
            let _ = results[index].set(work(item));
        }
    };
    thread::scope(|scope| {
        let handles: Vec<_> = (0..workers.min(items.len()))
            .filter_map(|_| thread::Builder::new().spawn_scoped(scope, worker).ok())
            .collect();
        for handle in handles {
            // A worker that panicked leaves its item without a result, which callers treat as failed.
            let _ = handle.join();
        }
    });
    results.into_iter().map(OnceLock::into_inner).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use super::*;

    /// Records when each item starts and ends, and holds it until the pool is full or a second passes.
    #[derive(Default)]
    struct Recorder {
        events: Mutex<Vec<(&'static str, usize)>>,
        running: AtomicUsize,
        peak: AtomicUsize,
    }

    impl Recorder {
        fn work(&self, item: usize) -> usize {
            self.events.lock().unwrap().push(("start", item));
            let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(running, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(1);
            while self.peak.load(Ordering::SeqCst) < POOL_SIZE && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            self.running.fetch_sub(1, Ordering::SeqCst);
            self.events.lock().unwrap().push(("end", item));
            item * 10
        }
    }

    #[test]
    fn runs_the_first_item_alone_then_the_pool_size_at_once() {
        let recorder = Recorder::default();
        let items: Vec<usize> = (0..20).collect();

        let results = first_alone_then_pooled(&items, |item| recorder.work(*item));

        let expected: Vec<Option<usize>> = items.iter().map(|item| Some(item * 10)).collect();
        assert_eq!(results, expected);
        let events = recorder.events.into_inner().unwrap();
        assert_eq!(events[..2], [("start", 0), ("end", 0)]);
        assert_eq!(recorder.peak.into_inner(), POOL_SIZE);
    }

    #[test]
    fn starts_no_more_workers_than_items() {
        let recorder = Recorder::default();

        let results = first_alone_then_pooled(&[1, 2, 3], |item| recorder.work(*item));

        assert_eq!(results, [Some(10), Some(20), Some(30)]);
        assert_eq!(recorder.peak.into_inner(), 2);
    }

    #[test]
    fn an_item_whose_worker_panics_has_no_result_and_the_others_still_run() {
        let items: Vec<usize> = (0..12).collect();

        let results = first_alone_then_pooled(&items, |item| {
            assert!(![0, 5].contains(item), "worker failed on {item}");
            *item
        });

        let expected: Vec<Option<usize>> = items
            .iter()
            .map(|item| (![0, 5].contains(item)).then_some(*item))
            .collect();
        assert_eq!(results, expected);
    }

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

    #[test]
    fn runs_nothing_without_items() {
        let results = first_alone_then_pooled(&[] as &[usize], |item| *item);

        assert!(results.is_empty());
    }
}
