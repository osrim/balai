use std::ffi::OsStr;
use std::fmt;
use std::io::{self, ErrorKind};
use std::process::{Command, Output};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};

use crate::detached::{self, NoAnswer};
use crate::landed::{Lookup, PullRequests};

pub const HOST: &str = "github.com";
const BRANCHES_PER_CALL: usize = 50;
const PULL_REQUESTS_PER_PAGE: usize = 100;
const PAGES_PER_BRANCH: usize = 10;
/// One line per pull request, `<alias> <state> <head> <url>`, then `<alias> PAGE <more> <cursor>`.
const ANSWER_FILTER: &str = r#".data.repository | to_entries[] | (.key as $k | (.value.nodes[] | [$k, .state, .headRefOid, .url] | @tsv), ([$k, "PAGE", .value.pageInfo.hasNextPage, .value.pageInfo.endCursor] | @tsv))"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Closed,
    Open,
    Merged,
}

#[derive(Debug, Clone, PartialEq)]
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
    /// `gh auth status` gave no answer within this deadline.
    NoAnswer(Duration),
}

/// Looks up pull requests by running the `gh` found on PATH, each call within `deadline`.
pub struct Cli {
    pub deadline: Duration,
}

impl PullRequests for Cli {
    fn unavailable_reason(&mut self) -> Option<Unavailable> {
        match self.run(["auth", "status", "--active", "--hostname", HOST]) {
            Err(error) if error.kind() == ErrorKind::NotFound => Some(Unavailable::NotFound),
            Err(_) => Some(Unavailable::CantRun),
            Ok(None) => Some(Unavailable::NoAnswer(self.deadline)),
            Ok(Some(output))
                if String::from_utf8_lossy(&output.stderr).contains("unknown flag: --active") =>
            {
                Some(Unavailable::TooOld)
            }
            Ok(Some(output)) if !output.status.success() => Some(Unavailable::LoginUnconfirmed),
            Ok(Some(_)) => None,
        }
    }

    fn pull_requests(
        &mut self,
        repository: &str,
        lookups: &[Lookup],
    ) -> Vec<Result<Vec<PullRequest>>> {
        look_up(lookups, |requests| {
            let output = self
                .run(graphql_arguments(repository, requests)?)
                .context("can't run gh")?
                .ok_or_else(|| NoAnswer {
                    host: Some(HOST.to_owned()),
                    deadline: self.deadline,
                })?;
            if !output.status.success() {
                return Err(Failed {
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
                }
                .into());
            }
            String::from_utf8(output.stdout).context("gh's answer isn't UTF-8")
        })
    }
}

impl Cli {
    /// Every `gh` process balai starts: `None` when it gave no answer within the deadline.
    fn run(
        &self,
        arguments: impl IntoIterator<Item = impl AsRef<OsStr>>,
    ) -> io::Result<Option<Output>> {
        let mut command = Command::new("gh");
        command.args(arguments).env("GH_PROMPT_DISABLED", "1");
        detached::run(&mut command, self.deadline, || false)
    }
}

/// A gh command that exited with an error, with what gh wrote to stderr.
#[derive(Debug, Clone)]
pub struct Failed {
    pub stderr: String,
}

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "gh failed: {}", self.stderr)
    }
}

impl std::error::Error for Failed {}

/// One branch of a call, with the cursor of the page to start after.
#[derive(Debug, PartialEq)]
struct Request<'a> {
    branch: &'a str,
    after: Option<&'a str>,
}

/// One branch's pull requests in a call's answer, and the cursor of its next page.
#[derive(Debug, PartialEq)]
struct Page {
    pull_requests: Vec<PullRequest>,
    next: Option<String>,
}

#[derive(Clone)]
enum Progress {
    /// Needs a page, after this cursor when there is one.
    Pending(Option<String>),
    Done,
    GhFailed(Failed),
    Failed(String),
    /// gh gave no answer, so no further call starts.
    Unanswered(NoAnswer),
}

struct Branch<'a> {
    lookup: &'a Lookup<'a>,
    pull_requests: Vec<PullRequest>,
    pages: usize,
    progress: Progress,
}

impl Branch<'_> {
    fn add(&mut self, page: Page) {
        self.pages += 1;
        let found = page.pull_requests.iter().any(|pull_request| {
            pull_request.state == State::Merged && pull_request.head == self.lookup.head
        });
        self.pull_requests.extend(page.pull_requests);
        self.progress = match page.next {
            Some(cursor) if !found && self.pages < PAGES_PER_BRANCH => {
                Progress::Pending(Some(cursor))
            }
            _ => Progress::Done,
        };
    }
}

/// Sends `call` one request per pending branch, at most 50 per call, one call at a time, until
/// each branch has every page, a merged pull request for its head, or ten pages.
fn look_up(
    lookups: &[Lookup],
    mut call: impl FnMut(&[Request]) -> Result<String>,
) -> Vec<Result<Vec<PullRequest>>> {
    let mut branches: Vec<Branch> = lookups
        .iter()
        .map(|lookup| Branch {
            lookup,
            pull_requests: Vec::new(),
            pages: 0,
            progress: Progress::Pending(None),
        })
        .collect();
    loop {
        let batch: Vec<usize> = branches
            .iter()
            .enumerate()
            .filter(|(_, branch)| matches!(branch.progress, Progress::Pending(_)))
            .map(|(index, _)| index)
            .take(BRANCHES_PER_CALL)
            .collect();
        if batch.is_empty() {
            break;
        }
        let answer = {
            let requests: Vec<Request> = batch
                .iter()
                .map(|&index| {
                    let branch = &branches[index];
                    Request {
                        branch: branch.lookup.branch,
                        after: match &branch.progress {
                            Progress::Pending(after) => after.as_deref(),
                            Progress::Done
                            | Progress::GhFailed(_)
                            | Progress::Failed(_)
                            | Progress::Unanswered(_) => None,
                        },
                    }
                })
                .collect();
            call(&requests).and_then(|answer| parse_answer(&answer, requests.len()))
        };
        match answer {
            Ok(pages) => {
                for (index, page) in batch.into_iter().zip(pages) {
                    branches[index].add(page);
                }
            }
            Err(error) => match error.downcast::<NoAnswer>() {
                Ok(no_answer) => {
                    for branch in &mut branches {
                        if let Progress::Pending(_) = branch.progress {
                            branch.progress = Progress::Unanswered(no_answer.clone());
                        }
                    }
                    break;
                }
                Err(error) => {
                    let progress = match error.downcast::<Failed>() {
                        Ok(failed) => Progress::GhFailed(failed),
                        Err(error) => Progress::Failed(format!("{error:#}")),
                    };
                    for index in batch {
                        branches[index].progress = progress.clone();
                    }
                }
            },
        }
    }
    branches
        .into_iter()
        .map(|branch| match branch.progress {
            Progress::GhFailed(failed) => Err(failed.into()),
            Progress::Failed(message) => Err(anyhow!(message)),
            Progress::Unanswered(no_answer) => Err(no_answer.into()),
            Progress::Pending(_) | Progress::Done => Ok(branch.pull_requests),
        })
        .collect()
}

/// `gh api graphql` with every name and cursor as its own string field, never in the query.
fn graphql_arguments(repository: &str, requests: &[Request]) -> Result<Vec<String>> {
    let (owner, name) = repository
        .split_once('/')
        .with_context(|| format!("unexpected GitHub repository: {repository}"))?;
    let mut fields = vec![format!("owner={owner}"), format!("name={name}")];
    for (index, request) in requests.iter().enumerate() {
        fields.push(format!("b{index}={}", request.branch));
        if let Some(after) = request.after {
            fields.push(format!("c{index}={after}"));
        }
    }
    fields.push(format!("query={}", query(requests.len())));
    let mut arguments: Vec<String> = ["api", "graphql", "--hostname", HOST]
        .map(str::to_owned)
        .into();
    for field in fields {
        arguments.push("-f".to_owned());
        arguments.push(field);
    }
    arguments.extend(["--jq".to_owned(), ANSWER_FILTER.to_owned()]);
    Ok(arguments)
}

/// A query with one aliased `pullRequests` field per branch, `b0` to `b<aliases - 1>`.
fn query(aliases: usize) -> String {
    let variables: String = (0..aliases)
        .map(|index| format!(",$b{index}:String!,$c{index}:String"))
        .collect();
    let fields: String = (0..aliases)
        .map(|index| {
            format!(
                " b{index}:pullRequests(headRefName:$b{index},states:[OPEN,CLOSED,MERGED],\
first:{PULL_REQUESTS_PER_PAGE},after:$c{index},orderBy:{{field:CREATED_AT,direction:DESC}})\
{{nodes{{state headRefOid url}} pageInfo{{hasNextPage endCursor}}}}"
            )
        })
        .collect();
    format!(
        "query($owner:String!,$name:String!{variables})\
{{repository(owner:$owner,name:$name){{{fields}}}}}"
    )
}

/// One page per alias `b0` to `b<aliases - 1>`, from the lines `ANSWER_FILTER` prints.
fn parse_answer(answer: &str, aliases: usize) -> Result<Vec<Page>> {
    let mut pages: Vec<(Vec<PullRequest>, Option<Option<String>>)> =
        (0..aliases).map(|_| (Vec::new(), None)).collect();
    for line in answer.lines() {
        let unexpected = || anyhow!("unexpected answer from gh: {line}");
        let fields: Vec<&str> = line.split('\t').collect();
        let [alias, kind, first, second] = fields[..] else {
            return Err(unexpected());
        };
        let (pull_requests, next) = alias
            .strip_prefix('b')
            .and_then(|index| index.parse::<usize>().ok())
            .filter(|index| format!("b{index}") == alias)
            .and_then(|index| pages.get_mut(index))
            .ok_or_else(unexpected)?;
        if next.is_some() {
            return Err(unexpected());
        }
        if kind == "PAGE" {
            *next = Some(match (first, second) {
                ("false", _) => None,
                ("true", cursor) if !cursor.is_empty() => Some(cursor.to_owned()),
                _ => return Err(unexpected()),
            });
            continue;
        }
        let state = match kind {
            "OPEN" => State::Open,
            "CLOSED" => State::Closed,
            "MERGED" => State::Merged,
            _ => return Err(unexpected()),
        };
        pull_requests.push(PullRequest {
            state,
            head: first.to_owned(),
            url: second.to_owned(),
        });
    }
    pages
        .into_iter()
        .enumerate()
        .map(|(index, (pull_requests, next))| {
            let next =
                next.ok_or_else(|| anyhow!("incomplete answer from gh: nothing for b{index}"))?;
            Ok(Page {
                pull_requests,
                next,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use anyhow::bail;

    use super::*;

    const HEAD: &str = "1111111111111111111111111111111111111111";
    const OTHER: &str = "2222222222222222222222222222222222222222";

    fn lookups<'a>(branches: &'a [String]) -> Vec<Lookup<'a>> {
        branches
            .iter()
            .map(|branch| Lookup { branch, head: HEAD })
            .collect()
    }

    fn names(count: usize) -> Vec<String> {
        (0..count).map(|index| format!("branch-{index}")).collect()
    }

    fn row(alias: usize, state: &str, head: &str, number: usize) -> String {
        format!("b{alias}\t{state}\t{head}\thttps://github.com/acme/app/pull/{number}\n")
    }

    fn last_page(alias: usize) -> String {
        format!("b{alias}\tPAGE\tfalse\t\n")
    }

    fn more_after(alias: usize, cursor: &str) -> String {
        format!("b{alias}\tPAGE\ttrue\t{cursor}\n")
    }

    fn pull_request(state: State, head: &str, number: usize) -> PullRequest {
        PullRequest {
            state,
            head: head.to_owned(),
            url: format!("https://github.com/acme/app/pull/{number}"),
        }
    }

    /// The branches and cursors of each call, as `branch` or `branch@cursor`.
    type Sent = Vec<Vec<String>>;

    fn sent(requests: &[Request]) -> Vec<String> {
        requests
            .iter()
            .map(|request| match request.after {
                Some(after) => format!("{}@{after}", request.branch),
                None => request.branch.to_owned(),
            })
            .collect()
    }

    #[test]
    fn passes_names_cursors_and_the_repository_as_separate_string_fields() {
        let requests = [
            Request {
                branch: "@file",
                after: None,
            },
            Request {
                branch: "123",
                after: Some("Y3Vyc29yOjEwMA=="),
            },
            Request {
                branch: "true",
                after: None,
            },
            Request {
                branch: "a=b",
                after: None,
            },
        ];

        let arguments = graphql_arguments("acme/app", &requests).unwrap();

        assert_eq!(
            arguments[..12],
            [
                "api",
                "graphql",
                "--hostname",
                "github.com",
                "-f",
                "owner=acme",
                "-f",
                "name=app",
                "-f",
                "b0=@file",
                "-f",
                "b1=123",
            ]
        );
        assert_eq!(
            arguments[12..20],
            [
                "-f",
                "c1=Y3Vyc29yOjEwMA==",
                "-f",
                "b2=true",
                "-f",
                "b3=a=b",
                "-f",
                &format!("query={}", query(4)),
            ]
        );
        assert_eq!(arguments[20..], ["--jq", ANSWER_FILTER]);
    }

    #[test]
    fn builds_the_query_from_the_number_of_branches_alone() {
        assert_eq!(
            query(1),
            "query($owner:String!,$name:String!,$b0:String!,$c0:String)\
{repository(owner:$owner,name:$name){ b0:pullRequests(headRefName:$b0,\
states:[OPEN,CLOSED,MERGED],first:100,after:$c0,orderBy:{field:CREATED_AT,direction:DESC})\
{nodes{state headRefOid url} pageInfo{hasNextPage endCursor}}}}"
        );
        assert!(query(3).contains(" b2:pullRequests(headRefName:$b2,"));
        assert!(!query(3).contains("$b3"));
    }

    #[test]
    fn reads_each_alias_s_pull_requests_and_next_page_in_any_order() {
        let mut answer = String::new();
        for alias in [0, 1, 10, 2] {
            answer.push_str(&row(alias, "MERGED", HEAD, alias));
            answer.push_str(&if alias == 2 {
                more_after(alias, "Y3Vy")
            } else {
                last_page(alias)
            });
        }
        answer.push_str(&row(3, "OPEN", OTHER, 30));
        answer.push_str(&row(3, "CLOSED", HEAD, 31));
        answer.push_str(&last_page(3));
        for alias in 4..10 {
            answer.push_str(&last_page(alias));
        }

        let pages = parse_answer(&answer, 11).unwrap();

        assert_eq!(
            pages[2],
            Page {
                pull_requests: vec![pull_request(State::Merged, HEAD, 2)],
                next: Some("Y3Vy".to_owned()),
            }
        );
        assert_eq!(
            pages[3],
            Page {
                pull_requests: vec![
                    pull_request(State::Open, OTHER, 30),
                    pull_request(State::Closed, HEAD, 31)
                ],
                next: None,
            }
        );
        assert_eq!(
            pages[10].pull_requests,
            [pull_request(State::Merged, HEAD, 10)]
        );
        assert_eq!(pages[4].pull_requests, []);
    }

    #[test]
    fn rejects_an_answer_that_is_malformed_or_partial() {
        let valid = format!("{}{}", row(0, "MERGED", HEAD, 1), last_page(0));
        assert!(parse_answer(&valid, 1).is_ok());
        for answer in [
            String::new(),
            row(0, "MERGED", HEAD, 1),
            format!("{valid}{}", last_page(0)),
            format!("{valid}{}", row(0, "OPEN", HEAD, 2)),
            format!("{valid}{}", last_page(1)),
            format!("{valid}{}", last_page(1).replace("b1", "b01")),
            format!("{}{}", row(0, "DRAFT", HEAD, 1), last_page(0)),
            format!("b0\tMERGED\t{HEAD}\n{}", last_page(0)),
            "b0\tPAGE\ttrue\t\n".to_owned(),
            "b0\tPAGE\tyes\tY3Vy\n".to_owned(),
            format!("{valid}\n"),
            "{\"errors\":[{\"message\":\"Could not resolve\"}]}\n".to_owned(),
        ] {
            assert!(parse_answer(&answer, 1).is_err(), "{answer:?}");
        }
    }

    #[test]
    fn sends_51_branches_in_a_call_of_50_then_a_call_of_1() {
        let branches = names(51);
        let mut calls: Sent = Vec::new();

        let found = look_up(&lookups(&branches), |requests| {
            calls.push(sent(requests));
            Ok((0..requests.len()).map(last_page).collect())
        });

        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], branches[..50]);
        assert_eq!(calls[1], branches[50..]);
        assert_eq!(found.len(), 51);
        assert!(found.iter().all(|found| found.as_ref().unwrap().is_empty()));
    }

    #[test]
    fn asks_again_only_for_branches_with_more_pages_and_no_merged_pull_request_for_the_head() {
        let branches = names(4);
        let mut calls: Sent = Vec::new();

        let found = look_up(&lookups(&branches), |requests| {
            calls.push(sent(requests));
            Ok(if calls.len() == 1 {
                [
                    row(0, "MERGED", OTHER, 1),
                    more_after(0, "zero"),
                    row(1, "OPEN", HEAD, 2),
                    more_after(1, "one"),
                    row(2, "MERGED", HEAD, 3),
                    more_after(2, "two"),
                    last_page(3),
                ]
                .concat()
            } else {
                [row(0, "MERGED", HEAD, 4), last_page(0), last_page(1)].concat()
            })
        });

        assert_eq!(
            calls,
            [
                vec!["branch-0", "branch-1", "branch-2", "branch-3"],
                vec!["branch-0@zero", "branch-1@one"],
            ]
        );
        assert_eq!(
            found[0].as_ref().unwrap(),
            &[
                pull_request(State::Merged, OTHER, 1),
                pull_request(State::Merged, HEAD, 4)
            ]
        );
        assert_eq!(
            found[1].as_ref().unwrap(),
            &[pull_request(State::Open, HEAD, 2)]
        );
        assert_eq!(
            found[2].as_ref().unwrap(),
            &[pull_request(State::Merged, HEAD, 3)]
        );
    }

    #[test]
    fn finds_a_reused_branch_s_merged_pull_request_on_a_later_page() {
        let branches = names(1);
        let mut calls = 0;

        let found = look_up(&lookups(&branches), |_| {
            calls += 1;
            let number = calls * 100;
            Ok(match calls {
                1 => [
                    row(0, "OPEN", OTHER, number),
                    row(0, "MERGED", OTHER, number + 1),
                    more_after(0, "page-2"),
                ]
                .concat(),
                2 => [row(0, "CLOSED", HEAD, number), more_after(0, "page-3")].concat(),
                _ => [
                    row(0, "MERGED", HEAD, number),
                    row(0, "OPEN", OTHER, number + 1),
                    more_after(0, "page-4"),
                ]
                .concat(),
            })
        });

        assert_eq!(calls, 3);
        let found = found[0].as_ref().unwrap();
        assert_eq!(found.len(), 5);
        assert!(found.contains(&pull_request(State::Merged, HEAD, 300)));
    }

    #[test]
    fn reads_at_most_ten_pages_of_a_branch() {
        let branches = names(1);
        let mut calls = 0;

        let found = look_up(&lookups(&branches), |_| {
            calls += 1;
            Ok([row(0, "CLOSED", OTHER, calls), more_after(0, "more")].concat())
        });

        assert_eq!(calls, 10);
        assert_eq!(found[0].as_ref().unwrap().len(), 10);
    }

    #[test]
    fn a_failed_call_fails_its_branches_and_drops_their_earlier_pages() {
        let branches = names(52);
        let mut calls: Sent = Vec::new();

        let found = look_up(&lookups(&branches), |requests| {
            calls.push(sent(requests));
            match calls.len() {
                1 => {
                    let mut answer = [row(0, "OPEN", HEAD, 1), more_after(0, "zero")].concat();
                    answer.extend((1..50).map(last_page));
                    Ok(answer)
                }
                _ => bail!("gh failed: HTTP 502"),
            }
        });

        assert_eq!(calls[1], ["branch-0@zero", "branch-50", "branch-51"]);
        for index in [0, 50, 51] {
            let error = found[index].as_ref().unwrap_err();
            assert_eq!(format!("{error:#}"), "gh failed: HTTP 502");
        }
        assert!(found[1..50].iter().all(Result::is_ok));
    }

    #[test]
    fn a_call_without_an_answer_starts_no_further_call() {
        let branches = names(120);
        let mut calls = 0;
        let silent = NoAnswer {
            host: Some(HOST.to_owned()),
            deadline: Duration::from_secs(30),
        };

        let found = look_up(&lookups(&branches), |_| {
            calls += 1;
            match calls {
                1 => Ok((0..50).map(last_page).collect()),
                _ => Err(silent.clone().into()),
            }
        });

        assert_eq!(calls, 2);
        assert!(found[..50].iter().all(Result::is_ok));
        for result in &found[50..] {
            let error = result.as_ref().unwrap_err();
            assert_eq!(error.downcast_ref::<NoAnswer>(), Some(&silent));
        }
    }

    #[test]
    fn a_malformed_answer_fails_every_branch_of_its_call() {
        let branches = names(2);

        let found = look_up(&lookups(&branches), |_| {
            Ok([
                row(0, "MERGED", HEAD, 1),
                last_page(0),
                row(1, "MERGED", HEAD, 2),
            ]
            .concat())
        });

        assert!(found.iter().all(Result::is_err));
    }
}
