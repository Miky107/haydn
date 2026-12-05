//! The egress edge on a real machine (ADR 0101): Git for what a push would
//! send, an external scanner for its SARIF, files for the ledger.
//!
//! Git and the scanner run as the user's own commands, with `git` and the
//! scanner found on the path; nothing is installed or wrapped.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use haydn_core::Result;
use haydn_core::egress::ledger::{Anchor, LedgerStore, Segment};
use haydn_core::egress::scan::{Content, FileAdds, Seeds, Unit};
use haydn_core::egress::{Basis, Edge, EgressPolicy, Outcome, PushPlan, PushSpec, Raw, Scanner};
use haydn_core::redact::RedactPolicy;

/// Command-line tools of other model providers whose prompts are always
/// scanned, one per line of the data file beside the crate's manifest.
pub fn model_clis() -> Vec<String> {
    include_str!("../model-clis.txt")
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The `[redact]` patterns of a project policy's text. A pattern only ever
/// adds, so whatever the text holds can redact more and never less.
pub fn project_patterns(policy: &str) -> Vec<haydn_core::redact::Pattern> {
    haydn_core::egress::tables(policy).1.patterns
}

/// A push larger than this is not scanned, so it is not sent.
const LIMIT: usize = 64 * 1024 * 1024;
/// How long a scanner may run before it counts as unqualified.
const SCANNER_SECONDS: u64 = 20;

/// Reads the project's policy text at a directory.
pub type ProjectPolicy = Box<dyn Fn(&Path) -> Option<String>>;

/// Reads the machine for the hook's egress decisions.
pub struct SystemEdge {
    ledger: FileLedger,
    operator: (EgressPolicy, RedactPolicy),
    /// The project's policy text at a directory, from Haydn's home, which
    /// the Git adapter knows how to find.
    project: ProjectPolicy,
}

impl SystemEdge {
    /// `ledger` is the directory the ledger's segments live in; `project`
    /// reads the project's policy at a directory.
    pub fn new(
        ledger: PathBuf,
        operator: (EgressPolicy, RedactPolicy),
        project: ProjectPolicy,
    ) -> Self {
        Self {
            ledger: FileLedger(ledger),
            operator,
            project,
        }
    }

    pub fn ledger_store(&self) -> &dyn LedgerStore {
        &self.ledger
    }
}

fn git(directory: &Path, arguments: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(["-c", "core.quotepath=false"])
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            arguments.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn git_ok(directory: &Path, arguments: &[&str]) -> Option<String> {
    git(directory, arguments)
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

impl Edge for SystemEdge {
    fn model_clis(&self) -> Vec<String> {
        model_clis()
    }

    fn environment(&self) -> Vec<(String, String)> {
        std::env::vars().collect()
    }

    fn operator(&self) -> (EgressPolicy, RedactPolicy) {
        self.operator.clone()
    }

    fn project(&self, cwd: &Path) -> Option<String> {
        (self.project)(cwd)
    }

    fn plan_push(&self, cwd: &Path, spec: &PushSpec) -> Result<Option<PushPlan>> {
        let mut directory = cwd.to_path_buf();
        for moved in &spec.directories {
            directory = directory.join(moved);
        }
        let Some(root) = git_ok(&directory, &["rev-parse", "--show-toplevel"]) else {
            return Ok(None);
        };
        let root = PathBuf::from(root);
        let branch = git_ok(&root, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
        let remote = spec
            .remote
            .clone()
            .or_else(|| {
                branch
                    .as_deref()
                    .and_then(|b| git_ok(&root, &["config", &format!("branch.{b}.remote")]))
            })
            .unwrap_or_else(|| "origin".to_owned());
        let named = git_ok(&root, &["remote"])
            .is_some_and(|remotes| remotes.lines().any(|name| name == remote));
        let targets = targets(&root, spec, branch.as_deref())?;
        let shallow =
            git_ok(&root, &["rev-parse", "--is-shallow-repository"]).as_deref() == Some("true");
        let shallow_commits: Vec<String> = if shallow {
            let dir = git_ok(&root, &["rev-parse", "--absolute-git-dir"]).unwrap_or_default();
            fs::read_to_string(Path::new(&dir).join("shallow"))
                .map(|text| text.lines().map(str::to_owned).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let remote_has_refs = named
            && git_ok(
                &root,
                &[
                    "for-each-ref",
                    "--count=1",
                    "--format=%(refname)",
                    &format!("refs/remotes/{remote}"),
                ],
            )
            .is_some();
        let mut content = Content::default();
        let mut changed = Vec::new();
        let mut destinations = Vec::new();
        let mut first: Option<Basis> = None;
        let mut refs: Vec<String> = Vec::new();
        let mut size = 0usize;
        for (tip, destination) in targets {
            let tracking = named
                .then(|| {
                    git_ok(
                        &root,
                        &[
                            "rev-parse",
                            "--verify",
                            "--quiet",
                            &format!("refs/remotes/{remote}/{destination}^{{commit}}"),
                        ],
                    )
                })
                .flatten();
            // What the remote lacks: the commits after its tracking ref of
            // this branch, else those no ref of the remote reaches.
            let (listing, base) = match tracking {
                Some(base) if base == tip => continue,
                Some(base) => (
                    Some(git(
                        &root,
                        &["rev-list", "--reverse", &format!("{base}..{tip}")],
                    )?),
                    Some(base),
                ),
                None if remote_has_refs => (
                    Some(git(
                        &root,
                        &[
                            "rev-list",
                            "--reverse",
                            &tip,
                            "--not",
                            &format!("--remotes={remote}"),
                        ],
                    )?),
                    None,
                ),
                None => (None, None),
            };
            let reading = |snapshot: Option<&str>, commits: usize| Reading {
                remote: &remote,
                destination: &destination,
                commits,
                snapshot: snapshot.map(str::to_owned),
            };
            let basis = match listing {
                Some(listing) => {
                    let commits: Vec<&str> = listing.lines().collect();
                    if commits.is_empty() {
                        continue;
                    }
                    let boundary = base
                        .as_ref()
                        .is_some_and(|base| shallow_commits.contains(base))
                        || commits
                            .iter()
                            .any(|commit| shallow_commits.contains(&(*commit).to_owned()));
                    if boundary {
                        Basis::Snapshot {
                            reason: "the clone is shallow at the boundary of what is pushed"
                                .to_owned(),
                        }
                    } else {
                        let reading = reading(None, commits.len());
                        for commit in &commits {
                            add_commit(&root, commit, &mut content, &mut changed, &mut size)
                                .map_err(|error| reading.explain(error))?;
                        }
                        match base {
                            Some(base) => Basis::Range { base },
                            None => Basis::Unpushed {
                                remote: remote.clone(),
                            },
                        }
                    }
                }
                None => Basis::Snapshot {
                    reason: format!("{remote} has no refs here to tell what it already holds"),
                },
            };
            if let Basis::Snapshot { reason } = &basis {
                snapshot(&root, &tip, &remote, &mut content, &mut size)
                    .map_err(|error| reading(Some(reason), 0).explain(error))?;
            }
            destinations.push(format!("{remote}/{destination}"));
            first.get_or_insert(basis);
            refs.push(tip);
        }
        let Some(basis) = first else {
            return Ok(None);
        };
        changed.sort();
        changed.dedup();
        Ok(Some(PushPlan {
            root: root.clone(),
            destination: destinations.join(", "),
            refs,
            basis,
            content,
            changed,
        }))
    }

    fn scan(
        &self,
        scanner: &Scanner,
        plan: &PushPlan,
        tip: &str,
        seeds: &Seeds,
    ) -> Result<Outcome> {
        let root = plan.root.clone();
        let work = tempfile::tempdir()?;
        // The scanner's rules are the pushed commit's, never the work tree's.
        let config = match &scanner.config {
            Some(path) => {
                let text = git(&root, &["show", &format!("{tip}:{path}")]).map_err(|_| {
                    format!("{path} is not in the pushed commit, where the scanner's config is read from")
                })?;
                let file = work
                    .path()
                    .join("config")
                    .join(Path::new(path).file_name().unwrap_or_default());
                fs::create_dir_all(file.parent().unwrap_or(work.path()))?;
                fs::write(&file, text)?;
                Some(file)
            }
            None => None,
        };
        let seeded = work.path().join("seeded");
        for (path, text) in seeds.files() {
            let file = seeded.join(path);
            fs::create_dir_all(file.parent().unwrap_or(&seeded))?;
            fs::write(file, text)?;
        }
        let qualification = run(scanner, &seeded, config.as_deref(), &work.path().join("q"))?;
        if !seeds.caught(&qualification) {
            return Ok(Outcome {
                qualified: false,
                findings: Vec::new(),
                note: format!(
                    "it missed a secret Haydn seeded ({} findings on the seeds), so only the built-in scan counts",
                    qualification.len()
                ),
            });
        }
        let tree = work.path().join("tree");
        fs::create_dir_all(&tree)?;
        let archive = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["archive", "--format=tar", tip])
            .stdin(Stdio::null())
            .output()?;
        if !archive.status.success() {
            return Err("git archive failed".into());
        }
        let mut untar = Command::new("tar")
            .arg("-x")
            .arg("-C")
            .arg(&tree)
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        untar
            .stdin
            .take()
            .ok_or("tar has no input")?
            .write_all(&archive.stdout)?;
        if !untar.wait()?.success() {
            return Err("tar failed".into());
        }
        let findings = run(scanner, &tree, config.as_deref(), &work.path().join("s"))?;
        Ok(Outcome {
            qualified: true,
            findings,
            note: String::new(),
        })
    }

    fn read_files(&self, cwd: &Path, paths: &[String]) -> Vec<(String, String)> {
        paths
            .iter()
            .filter_map(|path| {
                let mut text = String::new();
                fs::File::open(cwd.join(path))
                    .ok()?
                    .take(4 * 1024 * 1024)
                    .read_to_string(&mut text)
                    .ok()?;
                Some((path.clone(), text))
            })
            .collect()
    }

    fn entropy(&self) -> String {
        format!(
            "{}:{}",
            uuid::Uuid::new_v4(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos())
        )
    }

    fn ledger(&self) -> &dyn LedgerStore {
        &self.ledger
    }
}

/// `(tip, branch on the remote)` for each ref the push sends.
fn targets(root: &Path, spec: &PushSpec, branch: Option<&str>) -> Result<Vec<(String, String)>> {
    // A name that resolves to no commit sends nothing: Git itself refuses
    // to push it.
    let resolve = |name: &str| -> Result<Option<String>> {
        Ok(git_ok(
            root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{name}^{{commit}}"),
            ],
        )
        .map(|tip| tip.trim().to_owned()))
    };
    let mut targets = Vec::new();
    if spec.all {
        for name in git(
            root,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )?
        .lines()
        {
            if let Some(tip) = resolve(name)? {
                targets.push((tip, name.to_owned()));
            }
        }
    } else if spec.refspecs.is_empty() {
        if spec.tags {
            return Ok(targets);
        }
        let name = branch.ok_or("a detached HEAD names no branch to push to; name the refspec")?;
        if let Some(tip) = resolve("HEAD")? {
            targets.push((tip, name.to_owned()));
        }
    } else {
        for refspec in &spec.refspecs {
            let refspec = refspec.trim_start_matches('+');
            let (source, destination) = refspec.split_once(':').unwrap_or((refspec, refspec));
            if source.is_empty() {
                continue;
            }
            let destination = if source == "HEAD" && !refspec.contains(':') {
                branch.unwrap_or("HEAD")
            } else {
                destination
            };
            if let Some(tip) = resolve(source)? {
                targets.push((
                    tip,
                    destination.trim_start_matches("refs/heads/").to_owned(),
                ));
            }
        }
    }
    Ok(targets)
}

/// A push read past [`LIMIT`]: `bytes` is how far reading got.
#[derive(Debug)]
struct TooLarge {
    bytes: usize,
}

impl std::fmt::Display for TooLarge {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            out,
            "the push is too large to scan: reading stopped at {} MiB, past the limit of {} MiB",
            self.bytes >> 20,
            LIMIT >> 20
        )
    }
}

impl std::error::Error for TooLarge {}

fn charge(size: &mut usize, more: usize) -> Result<()> {
    *size += more;
    if *size > LIMIT {
        return Err(Box::new(TooLarge { bytes: *size }));
    }
    Ok(())
}

/// What was being read for one ref when the push proved too large to scan.
struct Reading<'a> {
    remote: &'a str,
    destination: &'a str,
    /// The commits the remote lacks, when they were what was read.
    commits: usize,
    /// Why the whole snapshot was read instead.
    snapshot: Option<String>,
}

impl Reading<'_> {
    /// `error`, with what was measured and the fix that applies to it,
    /// when it is the size limit; any other error as it was.
    fn explain(&self, error: Box<dyn std::error::Error>) -> Box<dyn std::error::Error> {
        let Some(large) = error.downcast_ref::<TooLarge>() else {
            return error;
        };
        let (remote, destination) = (self.remote, self.destination);
        let (measured, fix) = match &self.snapshot {
            None => (
                format!(
                    "the {} not on {remote} yet",
                    match self.commits {
                        1 => "1 commit".to_owned(),
                        count => format!("{count} commits"),
                    }
                ),
                format!(
                    "push them in parts, oldest first (`git push {remote} COMMIT:refs/heads/{destination}`), or take the large files out of them"
                ),
            ),
            Some(reason) => (
                format!("the whole tracked tree at the tip, because {reason}"),
                if reason.contains("shallow") {
                    format!(
                        "run `git fetch --unshallow {remote}`, so that only the commits {remote} lacks are read"
                    )
                } else {
                    format!(
                        "push an ancestor with a smaller tree first (`git push {remote} ANCESTOR:refs/heads/{destination}`), or stop tracking the large files"
                    )
                },
            ),
        };
        format!("{large}. Read: {measured}. To fix: {fix}").into()
    }
}

/// The lines one commit adds, and its message.
fn add_commit(
    root: &Path,
    commit: &str,
    content: &mut Content,
    changed: &mut Vec<String>,
    size: &mut usize,
) -> Result<()> {
    let message = git(root, &["log", "-n", "1", "--format=%B", commit])?;
    charge(size, message.len())?;
    content.units.push(Unit::File(FileAdds {
        commit: Some(commit.to_owned()),
        path: "(commit message)".to_owned(),
        lines: message
            .lines()
            .enumerate()
            .map(|(at, line)| (at + 1, line.to_owned()))
            .collect(),
    }));
    let parents = git(root, &["rev-list", "--parents", "-n", "1", commit])?;
    let first_parent = parents.split_whitespace().nth(1).map(str::to_owned);
    let flags = [
        "-U0",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
    ];
    let patch = match &first_parent {
        Some(parent) => {
            let mut arguments = vec!["diff"];
            arguments.extend(flags);
            arguments.extend([parent.as_str(), commit]);
            git(root, &arguments)?
        }
        None => {
            let mut arguments = vec!["diff-tree", "--root", "-p", "-r"];
            arguments.extend(flags);
            arguments.push(commit);
            git(root, &arguments)?
        }
    };
    charge(size, patch.len())?;
    for file in parse_patch(&patch, commit) {
        changed.push(file.path.clone());
        content.units.push(Unit::File(file));
    }
    Ok(())
}

/// The added lines of a unified diff, by file, with their numbers there.
fn parse_patch(patch: &str, commit: &str) -> Vec<FileAdds> {
    let mut files: Vec<FileAdds> = Vec::new();
    let mut open = false;
    let mut line = 0usize;
    for text in patch.lines() {
        if let Some(path) = text.strip_prefix("+++ ") {
            open = path != "/dev/null";
            if open {
                let path = path.trim_matches('"');
                files.push(FileAdds {
                    commit: Some(commit.to_owned()),
                    path: path.strip_prefix("b/").unwrap_or(path).to_owned(),
                    lines: Vec::new(),
                });
            }
        } else if text.starts_with("--- ") || text.starts_with("diff --git") {
            if text.starts_with("diff --git") {
                open = false;
            }
        } else if let Some(hunk) = text.strip_prefix("@@ ") {
            line = hunk
                .split_whitespace()
                .find_map(|part| part.strip_prefix('+'))
                .and_then(|part| part.split(',').next())
                .and_then(|part| part.parse().ok())
                .unwrap_or(0);
        } else if let Some(added) = text.strip_prefix('+')
            && open
            && let Some(file) = files.last_mut()
        {
            file.lines.push((line, added.to_owned()));
            line += 1;
        }
    }
    files.retain(|file| !file.lines.is_empty());
    files
}

/// Every tracked text file at `tip`, as added lines, and the messages of
/// the commits the remote does not have.
fn snapshot(
    root: &Path,
    tip: &str,
    remote: &str,
    content: &mut Content,
    size: &mut usize,
) -> Result<()> {
    let listing = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-tree", "-r", "-z", "--full-tree", tip])
        .output()?;
    if !listing.status.success() {
        return Err("git ls-tree failed".into());
    }
    let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
    let mut entries = Vec::new();
    for entry in listing.split('\0').filter(|entry| !entry.is_empty()) {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let mut meta = meta.split(' ');
        let (mode, kind, object) = (meta.next(), meta.next(), meta.next());
        if kind == Some("blob") && mode != Some("120000") {
            entries.push((path.to_owned(), object.unwrap_or_default().to_owned()));
        }
    }
    let mut batch = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = batch.stdin.take().ok_or("git has no input")?;
    let objects: String = entries
        .iter()
        .map(|(_, object)| format!("{object}\n"))
        .collect();
    let writer = std::thread::spawn(move || input.write_all(objects.as_bytes()));
    let mut output = Vec::new();
    batch
        .stdout
        .take()
        .ok_or("git has no output")?
        .read_to_end(&mut output)?;
    let _ = writer.join();
    batch.wait()?;
    let mut at = 0usize;
    for (path, _) in &entries {
        let Some(end) = output[at..].iter().position(|&byte| byte == b'\n') else {
            break;
        };
        let header = String::from_utf8_lossy(&output[at..at + end]).into_owned();
        let length: usize = header
            .split(' ')
            .nth(2)
            .and_then(|length| length.parse().ok())
            .ok_or("git cat-file gave an unreadable header")?;
        let body = &output[at + end + 1..at + end + 1 + length];
        at += end + 1 + length + 1;
        charge(size, length)?;
        if body.contains(&0) {
            continue;
        }
        content.units.push(Unit::File(FileAdds {
            commit: None,
            path: path.clone(),
            lines: String::from_utf8_lossy(body)
                .lines()
                .enumerate()
                .map(|(number, text)| (number + 1, text.to_owned()))
                .collect(),
        }));
    }
    let unsent = git(
        root,
        &[
            "rev-list",
            "--max-count=500",
            tip,
            "--not",
            &format!("--remotes={remote}"),
        ],
    )
    .unwrap_or_default();
    for commit in unsent.lines() {
        let message = git(root, &["log", "-n", "1", "--format=%B", commit])?;
        charge(size, message.len())?;
        content.units.push(Unit::File(FileAdds {
            commit: Some(commit.to_owned()),
            path: "(commit message)".to_owned(),
            lines: message
                .lines()
                .enumerate()
                .map(|(number, text)| (number + 1, text.to_owned()))
                .collect(),
        }));
    }
    Ok(())
}

/// Run `scanner` on `root`, with `config` where its command asks for it,
/// and read its SARIF. The exit status is ignored: scanners exit non-zero
/// when they find something.
fn run(scanner: &Scanner, root: &Path, config: Option<&Path>, out: &Path) -> Result<Vec<Raw>> {
    fs::create_dir_all(out)?;
    let report = (scanner.sarif != "-").then(|| out.join(&scanner.sarif));
    let stdout = out.join("stdout");
    let fill = |word: &str| {
        word.replace("{root}", &root.display().to_string())
            .replace(
                "{sarif}",
                &report
                    .as_deref()
                    .map_or_else(|| "-".to_owned(), |path| path.display().to_string()),
            )
            .replace(
                "{config}",
                &config.map_or_else(String::new, |path| path.display().to_string()),
            )
    };
    let mut words = scanner.command.iter().map(|word| fill(word));
    let program = words.next().ok_or("the scanner has no command")?;
    let mut child = Command::new(&program)
        .args(words)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout)?)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot run {program}: {error}"))?;
    let started = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if started.elapsed() > Duration::from_secs(SCANNER_SECONDS) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "{} did not finish in {SCANNER_SECONDS} seconds",
                scanner.name
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let text = fs::read_to_string(report.as_deref().unwrap_or(&stdout))
        .map_err(|error| format!("{} wrote no SARIF report: {error}", scanner.name))?;
    let parsed = haydn_core::reports::sarif::parse(&text)?;
    let roots: Vec<String> = [root.to_path_buf(), root.canonicalize().unwrap_or_default()]
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    Ok(parsed
        .findings()
        .map(|finding| Raw {
            rule: finding.rule_id.clone(),
            path: finding.path.as_deref().map(|path| {
                let path = path.trim_start_matches("file://");
                let path = roots
                    .iter()
                    .find_map(|root| path.strip_prefix(root.as_str()))
                    .unwrap_or(path);
                path.trim_start_matches('/')
                    .trim_start_matches("./")
                    .to_owned()
            }),
            line: finding.line,
        })
        .collect())
}

/// Segments as files: `ledger-000001.jsonl`, each starting with a header
/// line that holds the hash it continues from.
pub struct FileLedger(PathBuf);

impl FileLedger {
    /// The ledger kept in `directory`.
    pub fn new(directory: PathBuf) -> Self {
        Self(directory)
    }

    /// The directory, made private like the store's own.
    fn directory(&self) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.0)?;
        }
        #[cfg(not(unix))]
        fs::create_dir_all(&self.0)?;
        Ok(())
    }

    fn path(&self, index: u32) -> PathBuf {
        self.0.join(format!("ledger-{index:06}.jsonl"))
    }

    /// The anchor lives beside the ledger directory, not in it, so removing
    /// or rewriting the segments does not take it along.
    fn anchor_path(&self) -> PathBuf {
        let mut name = self.0.file_name().unwrap_or_default().to_owned();
        name.push(".anchor");
        self.0.with_file_name(name)
    }
}

fn private() -> fs::OpenOptions {
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

impl LedgerStore for FileLedger {
    fn segments(&self) -> Result<Vec<Segment>> {
        let Ok(entries) = fs::read_dir(&self.0) else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(index) = name
                .strip_prefix("ledger-")
                .and_then(|rest| rest.strip_suffix(".jsonl"))
                .and_then(|number| number.parse::<u32>().ok())
            else {
                continue;
            };
            let text = fs::read_to_string(entry.path())?;
            let mut lines = text.lines();
            let header: serde_json::Value =
                serde_json::from_str(lines.next().unwrap_or_default()).unwrap_or_default();
            found.push(Segment {
                index,
                prev: header["prev"].as_str().unwrap_or_default().to_owned(),
                lines: lines
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect(),
            });
        }
        found.sort_by_key(|segment| segment.index);
        Ok(found)
    }

    fn append(&self, index: u32, prev: &str, line: &str) -> Result<()> {
        self.directory()?;
        let path = self.path(index);
        let mut text = String::new();
        let mut file = match private().append(true).create_new(true).open(&path) {
            Ok(file) => {
                text.push_str(&serde_json::json!({"segment": index, "prev": prev}).to_string());
                text.push('\n');
                file
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                private().append(true).open(&path)?
            }
            Err(error) => return Err(error.into()),
        };
        text.push_str(line);
        text.push('\n');
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        Ok(())
    }

    fn remove(&self, index: u32) -> Result<()> {
        fs::remove_file(self.path(index))?;
        Ok(())
    }

    fn anchor(&self) -> Result<Option<Anchor>> {
        match fs::read_to_string(self.anchor_path()) {
            Ok(text) => serde_json::from_str(&text).map(Some).map_err(|error| {
                format!("the ledger's anchor is not readable ({error}); it was edited").into()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn set_anchor(&self, anchor: &Anchor) -> Result<()> {
        self.directory()?;
        let path = self.anchor_path();
        let temporary = path.with_extension("anchor.tmp");
        let mut file = private()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)?;
        file.write_all(serde_json::to_string(anchor)?.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, &path)?;
        Ok(())
    }

    fn lock(&self) -> Result<Box<dyn std::any::Any>> {
        self.directory()?;
        let file = private()
            .create(true)
            .append(true)
            .open(self.0.join("ledger.lock"))?;
        file.lock()?;
        Ok(Box::new(file))
    }
}
