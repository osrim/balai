use std::collections::HashSet;
use std::fmt;
use std::ops::Add;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};

use super::command::{self, Deadlines};
use super::entries;
use super::{Detail, Target, View};
use crate::display::{self, join_and, plural};
use crate::plan::{self, FailedSection, Failure, Step};
use crate::progress::{End, Phase, Progress};
use crate::prompt::{Applying, Launch, Prompt};
use crate::run_record::{Held, LeftBehind};
use crate::screen::Render;
use crate::size::Size;
use crate::style;
use crate::term::Decision;

const NAME: &str = "containers";
const NO_RUNTIME: &str = "containers: Docker and Podman aren't running";
const AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const CHECKING: &str = "Checking";
const PRUNING: &str = "Pruning";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Docker,
    Podman,
}

/// A container runtime, which balai reaches through its CLI.
pub struct Runtime {
    kind: Kind,
    program: String,
    /// The CLI of Colima, which can serve Docker from a VM whose disk balai trims.
    colima: String,
}

impl Runtime {
    /// Docker, served by Docker Desktop, OrbStack or Colima, then Podman.
    pub fn all() -> Vec<Self> {
        [(Kind::Docker, "docker"), (Kind::Podman, "podman")]
            .into_iter()
            .map(|(kind, program)| Self {
                kind,
                program: program.to_owned(),
                colima: "colima".to_owned(),
            })
            .collect()
    }

    fn name(&self) -> &'static str {
        match self.kind {
            Kind::Docker => "Docker",
            Kind::Podman => "Podman",
        }
    }

    fn arguments(&self, rest: &[&str]) -> Vec<String> {
        let mut arguments = vec![self.program.clone()];
        arguments.extend(rest.iter().map(|&word| word.to_owned()));
        arguments
    }

    /// Asks the daemon or machine about itself; `None` when nothing answers.
    fn info(&self, deadline: Duration) -> Option<String> {
        let arguments = match self.kind {
            Kind::Docker => self.arguments(&["info", "--format", "{{.Name}}"]),
            Kind::Podman => self.arguments(&["info"]),
        };
        command::execute(&arguments, None, deadline)
            .ok()
            .map(|written| written.stdout)
    }

    /// What the prune would remove: stopped containers, then unused images, then unused
    /// networks, each created before `cutoff`, in Unix seconds.
    fn candidates(&self, cutoff: u64, deadline: Duration) -> Result<Vec<Candidate>> {
        let list = |rest: &[&str]| -> Result<Vec<Vec<String>>> {
            let written = command::execute(&self.arguments(rest), None, deadline)?;
            Ok(display::lines(&written.stdout)
                .map(|line| line.split('\t').map(str::to_owned).collect())
                .collect())
        };
        let running: HashSet<String> =
            list(&["container", "ls", "--no-trunc", "--format", "{{.ID}}"])?
                .into_iter()
                .map(|row| row.join("\t"))
                .collect();
        let mut candidates = Vec::new();
        let mut staying = Vec::new();
        let mut used_networks = HashSet::new();
        let container_format = match self.kind {
            Kind::Docker => "{{.ID}}\t{{.CreatedAt}}\t{{.Names}}",
            Kind::Podman => "{{.ID}}\t{{.CreatedAt}}\t{{.Pod}}\t{{.Networks}}\t{{.Names}}",
        };
        for row in list(&[
            "container",
            "ls",
            "--all",
            "--no-trunc",
            "--format",
            container_format,
        ])? {
            let (id, created, in_pod, networks, names) = match self.kind {
                Kind::Docker => {
                    let [id, created, names] = fields(&row)?;
                    (id, created, false, "", names)
                }
                Kind::Podman => {
                    let [id, created, pod, networks, names] = fields(&row)?;
                    (id, created, !pod.is_empty(), networks, names)
                }
            };
            if !in_pod && !running.contains(id) && created_at(created)? < cutoff {
                candidates.push(Candidate::new("container", names));
            } else {
                staying.push(id.to_owned());
                used_networks.extend(networks.split(',').map(str::to_owned));
            }
        }
        let mut used = HashSet::new();
        if !staying.is_empty() {
            let mut inspect = vec!["container", "inspect", "--format", "{{.Image}}"];
            inspect.extend(staying.iter().map(String::as_str));
            for row in list(&inspect)? {
                used.insert(image_id(&row[0]).to_owned());
            }
        }
        let image_ls = |filter: &[&str]| {
            let mut rest = vec!["image", "ls", "--no-trunc"];
            rest.extend(filter);
            rest.extend([
                "--format",
                "{{.ID}}\t{{.CreatedAt}}\t{{.Repository}}:{{.Tag}}",
            ]);
            list(&rest)
        };
        let old_images = match image_ls(&["--filter", &until(cutoff)]) {
            Ok(rows) => rows,
            // Docker before Engine 25 can't list images by `until`; its prune reads the creation time.
            Err(_) => {
                let mut old = Vec::new();
                for row in image_ls(&[])? {
                    let [_, created, _] = fields(&row)?;
                    if created_at(created)? < cutoff {
                        old.push(row);
                    }
                }
                old
            }
        };
        let mut images: Vec<(String, Vec<String>)> = Vec::new();
        for row in old_images {
            let [id, _, name] = fields(&row)?;
            let id = image_id(id);
            let name = if name == "<none>:<none>" {
                id.chars().take(12).collect()
            } else {
                name.to_owned()
            };
            match images.iter_mut().find(|(seen, _)| seen == id) {
                Some((_, names)) => names.push(name),
                None => images.push((id.to_owned(), vec![name])),
            }
        }
        for (id, names) in images {
            if !used.contains(&id) {
                candidates.push(Candidate::new("image", &names.join(", ")));
            }
        }
        // Docker's network prune spares only networks of running containers; Podman's, of any.
        let networks: &[&str] = match self.kind {
            Kind::Docker => &[
                "network",
                "ls",
                "--filter",
                "dangling=true",
                "--format",
                "{{.CreatedAt}}\t{{.Name}}",
            ],
            Kind::Podman => {
                used_networks.insert("podman".to_owned());
                &["network", "ls", "--format", "{{.Created}}\t{{.Name}}"]
            }
        };
        for row in list(networks)? {
            let [created, name] = fields(&row)?;
            if !used_networks.contains(name) && created_at(created)? < cutoff {
                candidates.push(Candidate::new("network", name));
            }
        }
        Ok(candidates)
    }

    /// The commands that remove what `candidates` lists, never pods, volumes or the build cache.
    fn prune(&self, cutoff: u64) -> Vec<Vec<String>> {
        let until = until(cutoff);
        [
            &["container", "prune"][..],
            &["image", "prune", "--all"],
            &["network", "prune"],
        ]
        .iter()
        .map(|prune| {
            let mut rest = prune.to_vec();
            rest.extend(["--force", "--filter", &until]);
            self.arguments(&rest)
        })
        .collect()
    }

    /// The command that hands the VM's freed blocks back to macOS, for a VM that doesn't do it
    /// itself, given what `info` said.
    fn trim(&self, info: &str) -> Option<Vec<String>> {
        const FSTRIM: [&str; 3] = ["sudo", "fstrim", "-a"];
        match self.kind {
            Kind::Docker => {
                let mut arguments = vec![self.colima.clone(), "ssh".to_owned()];
                match info.trim().strip_prefix("colima")? {
                    "" => {}
                    profile => {
                        let profile = profile.strip_prefix('-')?;
                        arguments.extend(["--profile".to_owned(), profile.to_owned()]);
                    }
                }
                arguments.push("--".to_owned());
                arguments.extend(FSTRIM.map(str::to_owned));
                Some(arguments)
            }
            Kind::Podman => {
                let mut rest = vec!["machine", "ssh"];
                rest.extend(FSTRIM);
                Some(self.arguments(&rest))
            }
        }
    }
}

/// The row's fields, when it has exactly `N`.
fn fields<const N: usize>(row: &[String]) -> Result<[&str; N]> {
    let fields: Vec<&str> = row.iter().map(String::as_str).collect();
    fields
        .try_into()
        .map_err(|_| anyhow!("can't read this line of a list: {}", row.join("\t")))
}

/// The filter that selects what was created before `cutoff`, in Unix seconds.
fn until(cutoff: u64) -> String {
    format!("until={cutoff}")
}

fn image_id(id: &str) -> &str {
    id.strip_prefix("sha256:").unwrap_or(id)
}

/// Unix seconds of a time written as `2006-01-02 15:04:05.999 -0700 MST`, as the runtimes list
/// creation times.
fn created_at(text: &str) -> Result<u64> {
    parse_time(text).with_context(|| format!("can't read the creation time {text:?}"))
}

fn parse_time(text: &str) -> Option<u64> {
    let mut words = text.split_whitespace();
    let (date, time, offset) = (words.next()?, words.next()?, words.next()?);
    let numbers = |text: &str, separator| -> Option<Vec<i64>> {
        text.split(separator)
            .map(|part| part.parse().ok())
            .collect()
    };
    let [year, month, day] = numbers(date, '-')?.try_into().ok()?;
    let [hour, minute, second] = numbers(time.split('.').next()?, ':')?.try_into().ok()?;
    let (sign, digits) = match offset.split_at_checked(1)? {
        ("+", digits) => (1, digits),
        ("-", digits) => (-1, digits),
        _ => return None,
    };
    if !(1..=12).contains(&month) || digits.len() != 4 {
        return None;
    }
    let offset_minutes: i64 =
        digits[..2].parse::<i64>().ok()? * 60 + digits[2..].parse::<i64>().ok()?;
    let seconds = days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second
        - sign * offset_minutes * 60;
    u64::try_from(seconds).ok()
}

/// Days since 1970-01-01 of a date in the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The space a prune's output says it reclaimed, a lower bound when a line can't be read, and
/// `None` when it says nothing, as Podman's prunes and `docker network prune` don't.
fn reclaimed(output: &str) -> Option<Size> {
    display::lines(output)
        .filter_map(|line| line.strip_prefix("Total reclaimed space:"))
        .map(|shown| match bytes(shown.trim()) {
            Some(bytes) => Size {
                bytes,
                is_lower_bound: false,
            },
            None => Size {
                bytes: 0,
                is_lower_bound: true,
            },
        })
        .reduce(|total, size| total + size)
}

/// Bytes of a size the runtimes print, such as `1.2GB`, in powers of 1000.
fn bytes(shown: &str) -> Option<u64> {
    const UNITS: [&str; 7] = ["B", "kB", "MB", "GB", "TB", "PB", "EB"];
    let unit_at = shown.find(|c: char| c.is_ascii_alphabetic())?;
    let (number, unit) = shown.split_at(unit_at);
    let number: f64 = number.trim().parse().ok()?;
    let power = UNITS
        .iter()
        .position(|known| known.eq_ignore_ascii_case(unit))?;
    Some((number * 1000_f64.powi(i32::try_from(power).ok()?)).round() as u64)
}

#[derive(Debug, PartialEq)]
struct Candidate {
    kind: &'static str,
    /// Escaped.
    name: String,
}

impl Candidate {
    fn new(kind: &'static str, name: &str) -> Self {
        Self {
            kind,
            name: display::escaped(name),
        }
    }
}

/// A runtime that answered, with what its prune would remove.
struct Planned {
    runtime: Runtime,
    info: String,
    candidates: Vec<Candidate>,
}

#[derive(Debug, Default)]
enum Ran {
    #[default]
    NotAsked,
    Declined,
    /// Answered yes, to prune once every target is asked.
    Approved,
    Pruned {
        /// What each runtime reported as freed, `None` when it reported nothing, but those whose
        /// every prune failed.
        freed: Vec<(&'static str, Option<Size>)>,
        failures: Vec<Failure>,
    },
}

/// Stopped containers, unused images and unused networks older than 7 days, in each container
/// runtime that runs.
pub struct Containers<'a> {
    /// The runtimes still to check.
    runtimes: Vec<Runtime>,
    home: &'a Path,
    deadlines: Deadlines,
    /// Unix seconds: what was created before it is old enough to go.
    cutoff: u64,
    planned: Vec<Planned>,
    plan_failures: Vec<Failure>,
    ran: Ran,
}

impl<'a> Containers<'a> {
    pub fn new(runtimes: Vec<Runtime>, home: &'a Path, deadlines: Deadlines) -> Self {
        let cutoff = SystemTime::now()
            .checked_sub(AGE)
            .and_then(|cutoff| cutoff.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_secs());
        Self::with_cutoff(runtimes, home, deadlines, cutoff)
    }

    fn with_cutoff(
        runtimes: Vec<Runtime>,
        home: &'a Path,
        deadlines: Deadlines,
        cutoff: u64,
    ) -> Self {
        Self {
            runtimes,
            home,
            deadlines,
            cutoff,
            planned: Vec::new(),
            plan_failures: Vec::new(),
            ran: Ran::default(),
        }
    }

    fn with_work(&self) -> impl Iterator<Item = &Planned> {
        self.planned
            .iter()
            .filter(|planned| !planned.candidates.is_empty())
    }

    fn names_with_work(&self) -> Vec<String> {
        self.with_work()
            .map(|planned| planned.runtime.name().to_owned())
            .collect()
    }

    /// The row pruning leaves: the runtimes pruned and the space they reported freeing.
    fn row(&self, freed: &[(&str, Option<Size>)], failed: usize) -> End {
        let names: Vec<String> = freed.iter().map(|(name, _)| (*name).to_owned()).collect();
        let size = freed.iter().filter_map(|(_, size)| *size).reduce(Add::add);
        let pruned = match (names.is_empty(), size) {
            (true, _) => None,
            (false, Some(size)) => Some(format!("Pruned {} · {size}", join_and(&names))),
            (false, None) => Some(format!("Pruned {}", join_and(&names))),
        };
        match (pruned, failed) {
            (Some(pruned), 0) => End::Done(pruned),
            (Some(pruned), failed) => End::Failed(format!("{pruned} · {failed} failed")),
            (None, _) => End::Failed(format!(
                "Couldn't prune {}",
                join_and(&self.names_with_work())
            )),
        }
    }

    fn question(&self) -> String {
        let count = |kind| {
            self.with_work()
                .flat_map(|planned| &planned.candidates)
                .filter(|candidate| candidate.kind == kind)
                .count()
        };
        let parts: Vec<String> = [
            (
                count("container"),
                "stopped container and its data",
                "stopped containers and their data",
            ),
            (count("image"), "image", "images"),
            (count("network"), "network", "networks"),
        ]
        .into_iter()
        .filter(|(n, _, _)| *n > 0)
        .map(|(n, one, many)| plural(n, one, many))
        .collect();
        format!(
            "Remove {} from {}?",
            join_and(&parts),
            join_and(&self.names_with_work())
        )
    }

    /// Runs the runtime's prunes and trim, and returns what they reported as freed, `None` when
    /// every prune failed.
    fn prune(&self, planned: &Planned, failures: &mut Vec<Failure>) -> Option<Option<Size>> {
        let failure = |error| Failure {
            step: Step::Command(planned.runtime.name().to_owned()),
            error,
        };
        let mut pruned = false;
        let mut freed: Option<Size> = None;
        for prune in planned.runtime.prune(self.cutoff) {
            match command::execute(&prune, None, self.deadlines.command) {
                Ok(written) => {
                    pruned = true;
                    if let Some(size) = reclaimed(&written.stdout) {
                        freed = Some(freed.unwrap_or(Size::ZERO) + size);
                    }
                }
                Err(error) => failures.push(failure(error)),
            }
        }
        if let Some(trim) = planned.runtime.trim(&planned.info)
            && let Err(error) = command::execute(&trim, None, self.deadlines.command)
        {
            failures.push(failure(error));
        }
        pruned.then_some(freed)
    }
}

impl Target for Containers<'_> {
    fn name(&self) -> &str {
        NAME
    }

    fn in_repositories(&self) -> bool {
        false
    }

    fn plan(&mut self, progress: &dyn Progress) {
        progress.phase(Phase::Counted {
            activity: CHECKING,
            items: self
                .runtimes
                .iter()
                .map(|runtime| runtime.name().to_owned())
                .collect(),
        });
        for (index, runtime) in std::mem::take(&mut self.runtimes).into_iter().enumerate() {
            if let Some(info) = runtime.info(self.deadlines.dry_run) {
                match runtime.candidates(self.cutoff, self.deadlines.dry_run) {
                    Ok(candidates) => self.planned.push(Planned {
                        runtime,
                        info,
                        candidates,
                    }),
                    Err(error) => self.plan_failures.push(Failure {
                        step: Step::Command(runtime.name().to_owned()),
                        error,
                    }),
                }
            }
            progress.finished(index);
        }
        progress.end(if !self.plan_failures.is_empty() {
            End::Failed("Containers · check failed".to_owned())
        } else if self.planned.is_empty() {
            End::Skipped("Containers · skipped, Docker and Podman aren't running".to_owned())
        } else {
            let names: Vec<String> = self
                .planned
                .iter()
                .map(|planned| planned.runtime.name().to_owned())
                .collect();
            End::Done(format!("Checked {} containers", join_and(&names)))
        });
    }

    fn listing(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Listing {
            containers: self,
            width: view.width,
            dry_run: view.dry_run,
            lists_items: view.detail != Detail::Short,
        })
    }

    fn dry_run_work(&self) -> Vec<String> {
        let names = self.names_with_work();
        if names.is_empty() {
            return Vec::new();
        }
        vec![format!("prune {}", join_and(&names))]
    }

    fn questions(&self) -> usize {
        usize::from(!self.names_with_work().is_empty())
    }

    fn ask(&mut self, prompt: &mut dyn Prompt, _: &mut dyn Launch) -> Result<()> {
        if self.names_with_work().is_empty() {
            return Ok(());
        }
        self.ran = match prompt.confirm(&self.question())? {
            true => Ran::Approved,
            false => Ran::Declined,
        };
        Ok(())
    }

    fn apply(&mut self, applying: &mut dyn Applying) {
        if !matches!(self.ran, Ran::Approved) {
            return;
        }
        applying.start_progress(Phase::Counted {
            activity: PRUNING,
            items: self.names_with_work(),
        });
        let mut freed = Vec::new();
        let mut failures = Vec::new();
        for (index, planned) in self.with_work().enumerate() {
            applying.progress().started(index);
            if let Some(size) = self.prune(planned, &mut failures) {
                freed.push((planned.runtime.name(), size));
            }
            applying.progress().finished(index);
        }
        applying.progress().end(self.row(&freed, failures.len()));
        self.ran = Ran::Pruned { freed, failures };
    }

    fn outcome(&self, view: View) -> Box<dyn Render + '_> {
        Box::new(Outcome {
            plan_failures: if view.plan_view {
                &self.plan_failures
            } else {
                &[]
            },
            containers: self,
            width: view.width,
        })
    }

    fn failures_before_removal(&self) -> Box<dyn Render + '_> {
        Box::new(FailedSection(entries::failed(
            &self.plan_failures,
            &[],
            self.home,
        )))
    }

    fn planned_size(&self) -> Option<Size> {
        self.with_work().next().map(|_| Size::UNKNOWN)
    }

    fn freed(&self) -> Option<Size> {
        let Ran::Pruned { freed, .. } = &self.ran else {
            return None;
        };
        freed
            .iter()
            .map(|(_, size)| size.unwrap_or(Size::UNKNOWN))
            .reduce(Add::add)
    }

    fn has_failed_steps(&self) -> bool {
        !self.plan_failures.is_empty()
            || matches!(&self.ran, Ran::Pruned { failures, .. } if !failures.is_empty())
    }

    fn left_behind(&self) -> LeftBehind {
        let pruning = match &self.ran {
            Ran::Pruned { failures, .. } => failures.as_slice(),
            Ran::NotAsked | Ran::Declined | Ran::Approved => &[],
        };
        let failed_steps = entries::failed(&self.plan_failures, pruning, self.home).steps();
        let skipped_checks = if self.planned.is_empty() && self.plan_failures.is_empty() {
            vec![NO_RUNTIME.to_owned()]
        } else {
            Vec::new()
        };
        let held = match self.ran {
            Ran::Declined => self
                .with_work()
                .flat_map(|planned| {
                    planned.candidates.iter().map(|candidate| {
                        let runtime = planned.runtime.name();
                        let named = format!("{runtime} {} {}", candidate.kind, candidate.name);
                        Held::answered_no(NAME, named, Size::UNKNOWN)
                    })
                })
                .collect(),
            Ran::NotAsked | Ran::Approved | Ran::Pruned { .. } => Vec::new(),
        };
        LeftBehind {
            failed_steps,
            skipped_checks,
            held,
            ..LeftBehind::default()
        }
    }
}

/// The plan's sections: what each runtime's prune would remove, the check skipped when no
/// runtime runs, and the lists that failed.
struct Listing<'a> {
    containers: &'a Containers<'a>,
    width: usize,
    dry_run: bool,
    /// Lists each item under its heading.
    lists_items: bool,
}

impl Render for Listing<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        let containers = self.containers;
        let with_work: Vec<&Planned> = containers.with_work().collect();
        if !with_work.is_empty() {
            writeln!(f)?;
            plan::write_action(
                f,
                decision,
                (self.width, self.dry_run),
                &format!("Prune {}", join_and(&containers.names_with_work())),
                "size unknown until it runs",
            )?;
        }
        if self.lists_items {
            let runtime_width = match with_work.as_slice() {
                [_, _, ..] => with_work
                    .iter()
                    .map(|planned| planned.runtime.name().len() + 2)
                    .max()
                    .unwrap_or(0),
                _ => 0,
            };
            let kind_width = with_work
                .iter()
                .flat_map(|planned| &planned.candidates)
                .map(|candidate| candidate.kind.len())
                .max()
                .unwrap_or(0);
            for planned in &with_work {
                let runtime = if runtime_width > 0 {
                    planned.runtime.name()
                } else {
                    ""
                };
                for candidate in &planned.candidates {
                    writeln!(
                        f,
                        "  {runtime:<runtime_width$}{:<kind_width$}  {}",
                        candidate.kind, candidate.name
                    )?;
                }
            }
        }
        if containers.planned.is_empty() && containers.plan_failures.is_empty() {
            writeln!(f)?;
            let heading = decision.style(style::HEADING);
            writeln!(f, "{heading}Couldn't check{heading:#}")?;
            writeln!(f, "  {NO_RUNTIME}")?;
            plan::write_hint(
                f,
                decision,
                &format!(
                    "start Docker or a Podman machine, or set enabled = false in [targets.{NAME}]"
                ),
            )?;
        }
        if !containers.plan_failures.is_empty() {
            writeln!(f)?;
            entries::failed(&containers.plan_failures, &[], containers.home).render(f, decision)?;
        }
        Ok(())
    }
}

/// What each runtime reported as freed, after the questions; empty when it asked nothing.
struct Outcome<'a> {
    plan_failures: &'a [Failure],
    containers: &'a Containers<'a>,
    width: usize,
}

impl Render for Outcome<'_> {
    fn render(&self, f: &mut fmt::Formatter<'_>, decision: Decision) -> fmt::Result {
        match &self.containers.ran {
            Ran::NotAsked => {}
            Ran::Declined | Ran::Approved => {
                writeln!(f)?;
                writeln!(
                    f,
                    "Skipped pruning {}.",
                    join_and(&self.containers.names_with_work())
                )?;
            }
            Ran::Pruned { freed, .. } => {
                if !freed.is_empty() {
                    writeln!(f)?;
                }
                let heading = decision.style(style::HEADING);
                for (name, size) in freed {
                    let result = match size {
                        Some(size) => format!("Pruned {name}. Freed {size}."),
                        None => format!("Pruned {name}."),
                    };
                    for line in display::wrap_hanging(&result, self.width, 2) {
                        writeln!(f, "{heading}{line}{heading:#}")?;
                    }
                }
            }
        }
        let removal = match &self.containers.ran {
            Ran::Pruned { failures, .. } => &failures[..],
            _ => &[],
        };
        FailedSection(entries::failed(
            self.plan_failures,
            removal,
            self.containers.home,
        ))
        .render(f, decision)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use super::*;
    use crate::progress::Silent;
    use crate::screen::Styled;
    use crate::test_support::{Recorder, Reply, Script, answer_then_apply};

    const VIEW: View = View {
        width: 80,
        dry_run: false,
        detail: Detail::Items,
        plan_view: false,
    };
    const DEADLINES: Deadlines = Deadlines {
        dry_run: Duration::from_secs(20),
        command: Duration::from_secs(20),
    };
    /// 2026-06-01 00:00:00 UTC.
    const CUTOFF: u64 = 1_780_272_000;
    const OLD: &str = "2026-01-01 10:00:00 +0100 CET";
    const NEW: &str = "2026-12-09 09:06:30.516584044 +0100 CET";

    /// Fake runtime CLIs in a folder, each logging its arguments.
    struct Fakes {
        dir: tempfile::TempDir,
    }

    impl Fakes {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        /// A program that logs its arguments and answers `case "$*"` with `cases`.
        fn program(&self, name: &str, cases: &str) -> String {
            let path = self.dir.path().join(name);
            fs::write(
                &path,
                format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\ncase \"$*\" in\n{cases}\nesac\n",
                    self.log().display()
                ),
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path.to_str().unwrap().to_owned()
        }

        fn log(&self) -> PathBuf {
            self.dir.path().join("log")
        }

        fn calls(&self) -> Vec<String> {
            fs::read_to_string(self.log())
                .unwrap_or_default()
                .lines()
                .map(|line| line.replace(&format!("{}/", self.dir.path().display()), ""))
                .collect()
        }

        fn runtime(&self, kind: Kind, cases: &str) -> Runtime {
            let program = match kind {
                Kind::Docker => "docker",
                Kind::Podman => "podman",
            };
            Runtime {
                kind,
                program: self.program(program, cases),
                colima: self.program("colima", ""),
            }
        }
    }

    /// Answers `info` with `info`, and the calls that start with each label of `rows` with its
    /// lines.
    fn lists(info: &str, rows: &[(&str, &[String])]) -> String {
        let mut cases = format!("  info*) printf '%s\\n' '{info}' ;;\n");
        for (label, lines) in rows {
            cases.push_str(&format!("  '{label}'*) printf '%s\\n'"));
            for line in *lines {
                cases.push_str(&format!(" '{line}'"));
            }
            cases.push_str(" ;;\n");
        }
        cases
    }

    fn docker_lists(info: &str) -> String {
        lists(
            info,
            &[
                ("container ls --no-trunc", &["c4".to_owned()]),
                (
                    "container ls --all",
                    &[
                        format!("c1\t{OLD}\told-web-1"),
                        format!("c2\t{OLD}\tnever-started"),
                        format!("c3\t{NEW}\tnew-web-1"),
                        format!("c4\t{OLD}\tdb-1"),
                    ],
                ),
                (
                    "container inspect",
                    &["sha256:aaa".to_owned(), "sha256:bbb".to_owned()],
                ),
                (
                    "image ls",
                    &[
                        format!("sha256:aaa\t{NEW}\tweb:latest"),
                        format!("sha256:bbb\t{NEW}\tpostgres:16"),
                        format!("sha256:ccc\t{NEW}\tredis:7.0"),
                        format!("sha256:ccc\t{NEW}\tredis:7"),
                        format!("sha256:ddd0123456789abcdef\t{NEW}\t<none>:<none>"),
                    ],
                ),
                (
                    "network ls",
                    &[format!("{OLD}\told_default"), format!("{NEW}\tnew_default")],
                ),
                (
                    "container prune",
                    &[
                        "Deleted Containers:".to_owned(),
                        "c1".to_owned(),
                        "Total reclaimed space: 1.5MB".to_owned(),
                    ],
                ),
                ("image prune", &["Total reclaimed space: 1.2GB".to_owned()]),
            ],
        )
    }

    fn planned(runtimes: Vec<Runtime>) -> Containers<'static> {
        let mut containers =
            Containers::with_cutoff(runtimes, Path::new("/Users/someone"), DEADLINES, CUTOFF);
        containers.plan(&Silent);
        containers
    }

    fn render(value: &dyn Render) -> String {
        Styled::new(value, Decision::PLAIN).to_string()
    }

    fn apply(containers: &mut Containers, replies: Vec<Reply>) -> (Script, Result<()>) {
        answer_then_apply(containers, replies)
    }

    #[test]
    fn the_plan_lists_old_stopped_containers_and_unused_images_and_networks() {
        let fakes = Fakes::new();
        let containers = planned(vec![fakes.runtime(Kind::Docker, &docker_lists("colima"))]);

        assert_eq!(
            render(&*containers.listing(VIEW)),
            "\n+ Prune Docker  size unknown until it runs\n  \
             container  old-web-1\n  \
             container  never-started\n  \
             image      redis:7.0, redis:7\n  \
             image      ddd012345678\n  \
             network    old_default\n"
        );
        assert_eq!(containers.dry_run_work(), ["prune Docker"]);
        assert_eq!(
            fakes.calls()[3..5],
            [
                "container inspect --format {{.Image}} c3 c4".to_owned(),
                format!(
                    "image ls --no-trunc --filter until={CUTOFF} --format {{{{.ID}}}}\t\
                     {{{{.CreatedAt}}}}\t{{{{.Repository}}}}:{{{{.Tag}}}}"
                ),
            ]
        );
    }

    #[test]
    fn one_section_lists_every_runtime_the_question_covers() {
        let fakes = Fakes::new();
        let podman = lists(
            "",
            &[(
                "container ls --all",
                &[format!("p1\t{OLD}\t\tpod_net\tpod-web-1")],
            )],
        );
        let containers = planned(vec![
            fakes.runtime(Kind::Docker, &docker_lists("colima")),
            fakes.runtime(Kind::Podman, &podman),
        ]);

        assert_eq!(
            render(&*containers.listing(VIEW)),
            "\n+ Prune Docker and Podman  size unknown until it runs\n  \
             Docker  container  old-web-1\n  \
             Docker  container  never-started\n  \
             Docker  image      redis:7.0, redis:7\n  \
             Docker  image      ddd012345678\n  \
             Docker  network    old_default\n  \
             Podman  container  pod-web-1\n"
        );
    }

    #[test]
    fn docker_before_engine_25_has_its_images_compared_by_creation_time() {
        let fakes = Fakes::new();
        let cases = format!(
            "  'image ls --no-trunc --filter'*) \
             echo \"Error response from daemon: invalid filter 'until'\" >&2; exit 1 ;;\n{}",
            lists(
                "colima",
                &[
                    (
                        "container ls --all",
                        &[format!("c1\t{OLD}\told-web-1"), format!("c2\t{OLD}\tdb-1")],
                    ),
                    ("container ls --no-trunc", &["c2".to_owned()]),
                    ("container inspect", &["sha256:aaa".to_owned()]),
                    (
                        "image ls --no-trunc --format",
                        &[
                            format!("sha256:aaa\t{OLD}\tpostgres:16"),
                            format!("sha256:bbb\t{OLD}\tredis:7"),
                            format!("sha256:ccc\t{NEW}\tweb:latest"),
                        ],
                    ),
                ],
            )
        );
        let containers = planned(vec![fakes.runtime(Kind::Docker, &cases)]);

        assert_eq!(
            render(&*containers.listing(VIEW)),
            "\n+ Prune Docker  size unknown until it runs\n  container  old-web-1\n  image      redis:7\n"
        );
        assert!(!containers.has_failed_steps());
    }

    #[test]
    fn yes_prunes_without_volumes_trims_colima_and_sums_the_space_reported() {
        let fakes = Fakes::new();
        let mut containers = planned(vec![
            fakes.runtime(Kind::Docker, &docker_lists("colima-work")),
        ]);

        let (script, applied) = apply(&mut containers, vec![Reply::Yes]);

        applied.unwrap();
        assert_eq!(
            script.events.events().last().map(String::as_str),
            Some(r#"Done("Pruned Docker · 1.2 GB")"#)
        );
        assert_eq!(
            script.questions,
            ["Remove 2 stopped containers and their data, 2 images and 1 network from Docker?"]
        );
        assert_eq!(
            fakes.calls()[6..],
            [
                format!("container prune --force --filter until={CUTOFF}"),
                format!("image prune --all --force --filter until={CUTOFF}"),
                format!("network prune --force --filter until={CUTOFF}"),
                "ssh --profile work -- sudo fstrim -a".to_owned(),
            ]
        );
        assert_eq!(
            render(&*containers.outcome(VIEW)),
            "\nPruned Docker. Freed 1.2 GB.\n"
        );
        assert_eq!(
            containers.freed().map(|size| size.to_string()).as_deref(),
            Some("1.2 GB")
        );
        assert!(!containers.has_failed_steps());
    }

    #[test]
    fn docker_desktop_and_orbstack_get_no_trim() {
        for info in ["docker-desktop", "orbstack"] {
            let fakes = Fakes::new();
            let mut containers = planned(vec![fakes.runtime(Kind::Docker, &docker_lists(info))]);

            let (_, applied) = apply(&mut containers, vec![Reply::Yes]);

            applied.unwrap();
            assert!(
                !fakes.calls().iter().any(|call| call.contains("fstrim")),
                "{:?}",
                fakes.calls()
            );
        }
    }

    #[test]
    fn podman_spares_pods_and_lists_the_networks_its_planned_containers_free() {
        let fakes = Fakes::new();
        let cases = lists(
            "",
            &[
                (
                    "container ls --all",
                    &[
                        format!("c1\t{OLD}\t\told_net\told-web-1"),
                        format!("c2\t{OLD}\tp1\tpod_net\told-pod-web-1"),
                        format!("c3\t{NEW}\t\tnew_net,shared\tnew-web-1"),
                    ],
                ),
                (
                    "network ls",
                    &[
                        format!("{OLD}\tpodman"),
                        format!("{OLD}\told_net"),
                        format!("{OLD}\tpod_net"),
                        format!("{OLD}\tshared"),
                        format!("{OLD}\told_default"),
                    ],
                ),
                ("container prune", &["c1".to_owned()]),
            ],
        );
        let mut containers = planned(vec![fakes.runtime(Kind::Podman, &cases)]);

        assert_eq!(containers.planned_size(), Some(Size::UNKNOWN));
        assert_eq!(
            render(&*containers.listing(VIEW)),
            "\n+ Prune Podman  size unknown until it runs\n  container  old-web-1\n  network    old_net\n  \
             network    old_default\n"
        );
        assert_eq!(
            fakes.calls()[2],
            "container ls --all --no-trunc --format \
             {{.ID}}\t{{.CreatedAt}}\t{{.Pod}}\t{{.Networks}}\t{{.Names}}"
        );

        let (script, applied) = apply(&mut containers, vec![Reply::Yes]);

        applied.unwrap();
        assert_eq!(
            script.questions,
            ["Remove 1 stopped container and its data and 2 networks from Podman?"]
        );
        assert_eq!(
            fakes.calls()[6..],
            [
                format!("container prune --force --filter until={CUTOFF}"),
                format!("image prune --all --force --filter until={CUTOFF}"),
                format!("network prune --force --filter until={CUTOFF}"),
                "machine ssh sudo fstrim -a".to_owned(),
            ]
        );
        assert_eq!(render(&*containers.outcome(VIEW)), "\nPruned Podman.\n");
        assert_eq!(containers.freed(), Some(Size::UNKNOWN));
    }

    #[test]
    fn a_runtime_with_nothing_old_plans_nothing_and_asks_nothing() {
        let fakes = Fakes::new();
        let mut containers = planned(vec![fakes.runtime(Kind::Docker, &lists("colima", &[]))]);

        let (script, applied) = apply(&mut containers, Vec::new());

        applied.unwrap();
        assert!(script.questions.is_empty());
        assert_eq!(render(&*containers.listing(VIEW)), "");
        assert_eq!(containers.planned_size(), None);
        assert!(containers.dry_run_work().is_empty());
        assert_eq!(render(&*containers.outcome(VIEW)), "");
    }

    #[test]
    fn planning_leaves_one_row_for_the_runtimes_it_checked() {
        let stopped = "  *) echo 'Cannot connect to the Docker daemon' >&2; exit 1 ;;";
        let failing = "  info*) echo colima ;;\n  \
                       'container ls'*) echo 'permission denied' >&2; exit 1 ;;";
        let cases = [
            (
                docker_lists("colima"),
                r#"Done("Checked Docker containers")"#,
            ),
            (
                stopped.to_owned(),
                r#"Skipped("Containers · skipped, Docker and Podman aren't running")"#,
            ),
            (failing.to_owned(), r#"Failed("Containers · check failed")"#),
        ];
        for (cases, row) in cases {
            let fakes = Fakes::new();
            let runtime = fakes.runtime(Kind::Docker, &cases);
            let recorder = Recorder::default();
            let mut containers = Containers::with_cutoff(
                vec![runtime],
                Path::new("/Users/someone"),
                DEADLINES,
                CUTOFF,
            );

            containers.plan(&recorder);

            let events = recorder.events();
            assert_eq!(events.last().map(String::as_str), Some(row), "{events:?}");
        }
    }

    #[test]
    fn no_runtime_running_is_a_skipped_check() {
        let fakes = Fakes::new();
        let stopped = "  *) echo 'Cannot connect to the Docker daemon' >&2; exit 1 ;;";
        let mut containers = planned(vec![
            fakes.runtime(Kind::Docker, stopped),
            Runtime {
                kind: Kind::Podman,
                program: "balai-test-not-installed".to_owned(),
                colima: "colima".to_owned(),
            },
        ]);

        let (script, applied) = apply(&mut containers, Vec::new());

        applied.unwrap();
        assert!(script.questions.is_empty());
        assert_eq!(
            render(&*containers.listing(VIEW)),
            "\nCouldn't check\n  containers: Docker and Podman aren't running\n    \
             hint: start Docker or a Podman machine, or set enabled = false in \
             [targets.containers]\n"
        );
        assert!(!containers.has_failed_steps());
        assert_eq!(
            containers.left_behind().skipped_checks,
            ["containers: Docker and Podman aren't running"]
        );
    }

    #[test]
    fn a_list_that_fails_is_a_failed_step_and_asks_nothing() {
        let fakes = Fakes::new();
        let cases = "  info*) echo colima ;;\n  \
                     'container ls'*) echo 'permission denied' >&2; exit 1 ;;";
        let mut containers = planned(vec![fakes.runtime(Kind::Docker, cases)]);

        let (script, applied) = apply(&mut containers, Vec::new());

        applied.unwrap();
        assert!(script.questions.is_empty());
        let listing = render(&*containers.listing(VIEW));
        assert!(
            listing.starts_with("\nFailed\n  x Docker: ")
                && listing.contains("container ls --no-trunc --format")
                && listing.ends_with("exited with code 1\n    permission denied\n"),
            "{listing}"
        );
        assert!(containers.has_failed_steps());
    }

    #[test]
    fn a_prune_that_fails_is_a_failed_step_and_the_other_prunes_still_run() {
        let fakes = Fakes::new();
        let cases = format!(
            "  'image prune'*) echo 'image is in use' >&2; exit 1 ;;\n{}",
            docker_lists("colima")
        );
        let mut containers = planned(vec![fakes.runtime(Kind::Docker, &cases)]);

        let (script, applied) = apply(&mut containers, vec![Reply::Yes]);

        applied.unwrap();
        assert_eq!(
            script.events.events().last().map(String::as_str),
            Some(r#"Failed("Pruned Docker · 1.5 MB · 1 failed")"#)
        );
        assert!(
            fakes
                .calls()
                .iter()
                .any(|call| call.starts_with("network prune"))
        );
        let outcome = render(&*containers.outcome(VIEW));
        assert!(
            outcome.starts_with("\nPruned Docker. Freed 1.5 MB.\n\nFailed\n  x Docker: ")
                && outcome.ends_with("exited with code 1\n    image is in use\n"),
            "{outcome}"
        );
        assert!(containers.has_failed_steps());
        let failed_steps = containers.left_behind().failed_steps;
        assert!(
            matches!(&failed_steps[..], [step] if step.starts_with("Docker: ")),
            "{failed_steps:?}"
        );
    }

    #[test]
    fn no_prunes_nothing() {
        let fakes = Fakes::new();
        let mut containers = planned(vec![fakes.runtime(Kind::Docker, &docker_lists("colima"))]);

        let (_, applied) = apply(&mut containers, vec![Reply::No]);

        applied.unwrap();
        assert!(!fakes.calls().iter().any(|call| call.contains("prune")));
        assert_eq!(
            render(&*containers.outcome(VIEW)),
            "\nSkipped pruning Docker.\n"
        );
        assert_eq!(containers.freed(), None);
        let held: Vec<String> = containers
            .left_behind()
            .held
            .into_iter()
            .map(|held| held.candidate)
            .collect();
        assert_eq!(
            held,
            [
                "Docker container old-web-1",
                "Docker container never-started",
                "Docker image redis:7.0, redis:7",
                "Docker image ddd012345678",
                "Docker network old_default",
            ]
        );
    }

    #[test]
    fn names_with_control_characters_are_escaped() {
        let fakes = Fakes::new();
        let cases = lists(
            "",
            &[("container ls --all", &[format!("c1\t{OLD}\tweb\x1b[2J")])],
        );
        let containers = planned(vec![fakes.runtime(Kind::Docker, &cases)]);

        assert_eq!(
            render(&*containers.listing(VIEW)),
            "\n+ Prune Docker  size unknown until it runs\n  container  web\\u{1b}[2J\n"
        );
    }

    #[test]
    fn creation_times_are_read_with_their_offset() {
        assert_eq!(parse_time("1970-01-01 00:00:00 +0000 UTC"), Some(0));
        assert_eq!(
            parse_time("2026-01-01 10:00:00 +0100 CET"),
            Some(1_767_258_000)
        );
        assert_eq!(
            parse_time("2026-01-01 03:00:00.123456789 -0600 CST"),
            Some(1_767_258_000)
        );
        assert_eq!(
            parse_time("2024-02-29 00:00:00 +0000 UTC"),
            Some(1_709_164_800)
        );
        for unreadable in [
            "2 weeks ago",
            "2026-01-01 10:00:00",
            "2026-13-01 10:00:00 +0000",
        ] {
            assert_eq!(parse_time(unreadable), None, "{unreadable}");
        }
    }

    #[test]
    fn reclaimed_space_is_summed_in_powers_of_1000() {
        assert_eq!(
            reclaimed("Total reclaimed space: 1.5MB\nTotal reclaimed space: 4.1kB\n"),
            Some(Size {
                bytes: 1_504_100,
                is_lower_bound: false
            })
        );
        assert_eq!(reclaimed("Deleted Networks:\nold_default\n"), None);
        assert!(reclaimed("Total reclaimed space: lots\n").is_some_and(|size| size.is_lower_bound));
    }
}
