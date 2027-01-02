use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use super::model::{
    BranchSetup, CleanupReport, GateEvidence, GateLimits, GateOutcome, GitEngineConfig,
    MergeCompletion, MergeOutcome, PreparedWorktree,
};
use super::{GitGateEngine, GitOpsError, GitPhaseEngine};
use crate::error::HubError;
use crate::hub::Hub;
use crate::model::{
    Initiative, InitiativeStatus, MainMergeStatus, WorkPackage, WorkPackageStatus,
};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
struct ProcOutput {
    success: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl ProcOutput {
    fn into_git_error(self, cwd: &Path, operation: &str) -> GitOpsError {
        GitOpsError::GitCommand {
            operation: operation.to_owned(),
            cwd: cwd.to_path_buf(),
            code: self.code,
            stdout: self.stdout.trim_end().to_owned(),
            stderr: self.stderr.trim_end().to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
struct WorktreeEntry {
    path: PathBuf,
    branch: Option<String>,
}

#[derive(Debug, Clone)]
struct Binding {
    worktree_path: PathBuf,
    branch_name: String,
}

#[derive(Debug)]
enum MergeAttempt {
    Merged,
    Conflict { detail: String },
}

#[derive(Debug)]
struct VerifyInvocation {
    cwd: PathBuf,
    command: String,
}

#[derive(Debug)]
pub(crate) struct PreparedGate {
    evidence: GateEvidence,
    verify: Option<VerifyInvocation>,
}

fn finish_gate(
    mut prepared: PreparedGate,
    verify_result: Option<(Option<i32>, String)>,
) -> GateEvidence {
    if let Some((code, output)) = verify_result {
        if code != Some(0) {
            prepared.evidence.failure_reasons.push(format!(
                "verify_cmd failed with exit code {code:?}; output tail:\n{output}"
            ));
        }
        prepared.evidence.verify_exit_code = code;
        prepared.evidence.verify_output = output;
    }
    prepared.evidence.passed = prepared.evidence.failure_reasons.is_empty();
    prepared.evidence
}

#[derive(Default)]
struct WorktreeCache {
    entries: Option<Vec<WorktreeEntry>>,
}

impl WorktreeCache {
    fn invalidate(&mut self) {
        self.entries = None;
    }

    fn remove(&mut self, path: &Path) {
        if let Some(entries) = self.entries.as_mut() {
            entries.retain(|entry| !same_path(&entry.path, path));
        }
    }

    fn add(&mut self, path: PathBuf, branch: String) {
        if let Some(entries) = self.entries.as_mut() {
            entries.push(WorktreeEntry {
                path,
                branch: Some(branch),
            });
        }
    }
}

fn finish_command(
    mut command: Command,
    cwd: &Path,
    operation: &str,
) -> Result<ProcOutput, GitOpsError> {
    let output = command.output().map_err(|source| GitOpsError::Spawn {
        operation: operation.to_owned(),
        cwd: cwd.to_path_buf(),
        source,
    })?;
    Ok(ProcOutput {
        success: output.status.success(),
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn git_command(cwd: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .arg("-c")
        .arg("core.quotepath=false")
        .arg("--no-pager")
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

fn normalized_path(path: &Path) -> String {
    let absolute = absolute_path(path);
    let text = absolute.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        text.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        text
    }
}

fn same_path(left: &Path, right: &Path) -> bool {
    normalized_path(left) == normalized_path(right)
}

fn path_is_within(path: &Path, root: &Path) -> bool {
    let path = normalized_path(path);
    let root = normalized_path(root);
    let root = root.trim_end_matches('/');
    path == root || path.starts_with(&format!("{root}/"))
}

fn parse_worktree_entries(text: &str) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut current: Option<WorktreeEntry> = None;
    for line in text.lines() {
        if line.is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            current = Some(WorktreeEntry {
                path: PathBuf::from(path),
                branch: None,
            });
        } else if let Some(branch) = line.strip_prefix("branch ")
            && let Some(entry) = current.as_mut()
        {
            let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
            entry.branch = Some(short.to_owned());
        }
    }
    if let Some(entry) = current {
        entries.push(entry);
    }
    entries
}

fn tail_text(text: &str, max_chars: usize) -> (String, bool) {
    // Walk only the retained tail backwards to a UTF-8 boundary. Counting the
    // skipped prefix afterwards avoids two full scans over the whole output.
    let boundary = if max_chars == 0 {
        Some(text.len())
    } else {
        text.char_indices()
            .rev()
            .nth(max_chars - 1)
            .map(|(index, _)| index)
    }
    .filter(|index| *index > 0);
    let Some(boundary) = boundary else {
        return (text.to_owned(), false);
    };
    let skipped = text[..boundary].chars().count();
    let tail = &text[boundary..];
    (format!("...[truncated {skipped} characters]\n{tail}"), true)
}

fn repo_path(initiative: &Initiative) -> &Path {
    Path::new(&initiative.repo_path)
}

fn require_worktree_binding(package: &WorkPackage) -> Result<Binding, GitOpsError> {
    let worktree_path = package
        .worktree_path
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or(GitOpsError::MissingWorktreeBinding {
            work_package_id: package.id,
        })?;
    let branch_name = package
        .branch_name
        .as_deref()
        .filter(|branch| !branch.trim().is_empty())
        .ok_or(GitOpsError::MissingWorktreeBinding {
            work_package_id: package.id,
        })?;
    Ok(Binding {
        worktree_path: PathBuf::from(worktree_path),
        branch_name: branch_name.to_owned(),
    })
}

#[derive(Debug, Clone)]
pub struct LocalGitEngine {
    config: GitEngineConfig,
}

impl Default for LocalGitEngine {
    fn default() -> Self {
        Self::from_config(GitEngineConfig::default())
    }
}

impl LocalGitEngine {
    pub fn new(worktree_root: impl Into<PathBuf>) -> Self {
        Self::from_config(GitEngineConfig::new(worktree_root))
    }

    pub fn with_limits(worktree_root: impl Into<PathBuf>, gate_limits: GateLimits) -> Self {
        let mut config = GitEngineConfig::new(worktree_root);
        config.gate_limits = gate_limits;
        Self::from_config(config)
    }

    pub fn from_config(mut config: GitEngineConfig) -> Self {
        config.worktree_root = absolute_path(&config.worktree_root);
        Self { config }
    }

    pub fn config(&self) -> &GitEngineConfig {
        &self.config
    }

    pub fn worktree_root(&self) -> &Path {
        &self.config.worktree_root
    }

    fn worktree_path_for(&self, initiative_code: &str, work_package_code: &str) -> PathBuf {
        self.config
            .worktree_root
            .join(initiative_code)
            .join(work_package_code)
    }

    fn helper_path_for(&self, initiative_code: &str) -> PathBuf {
        self.config
            .worktree_root
            .join(initiative_code)
            .join(".integration")
    }

    fn git_text(
        &self,
        cwd: &Path,
        args: &[&str],
        operation: &str,
    ) -> Result<ProcOutput, GitOpsError> {
        let mut command = git_command(cwd);
        command.args(args);
        finish_command(command, cwd, operation)
    }

    fn git_ok(
        &self,
        cwd: &Path,
        args: &[&str],
        operation: &str,
    ) -> Result<ProcOutput, GitOpsError> {
        let output = self.git_text(cwd, args, operation)?;
        if output.success {
            Ok(output)
        } else {
            Err(output.into_git_error(cwd, operation))
        }
    }

    fn validate_branch_name(&self, repo: &Path, branch: &str) -> Result<(), GitOpsError> {
        if branch.is_empty() || branch.trim() != branch || branch.starts_with('-') {
            return Err(GitOpsError::Validation(format!(
                "invalid branch name: {branch:?}"
            )));
        }
        let output = self.git_text(
            repo,
            &["check-ref-format", "--branch", branch],
            "check-ref-format",
        )?;
        if output.success {
            Ok(())
        } else {
            Err(GitOpsError::Validation(format!(
                "invalid branch name: {branch:?}"
            )))
        }
    }

    fn branch_exists(&self, repo: &Path, branch: &str) -> Result<bool, GitOpsError> {
        let reference = format!("refs/heads/{branch}");
        let output = self.git_text(
            repo,
            &["show-ref", "--verify", "--quiet", &reference],
            "show-ref",
        )?;
        match output.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(output.into_git_error(repo, "show-ref")),
        }
    }

    fn resolve_commit(&self, repo: &Path, revision: &str) -> Result<String, GitOpsError> {
        if revision.is_empty() || revision.starts_with('-') {
            return Err(GitOpsError::Validation(format!(
                "invalid revision: {revision:?}"
            )));
        }
        let specification = format!("{revision}^{{commit}}");
        let output = self.git_text(
            repo,
            &["rev-parse", "--verify", "--quiet", &specification],
            "rev-parse",
        )?;
        if output.success && !output.stdout.trim().is_empty() {
            Ok(output.stdout.trim().to_owned())
        } else {
            Err(GitOpsError::Validation(format!(
                "cannot resolve base branch or commit: {revision:?}"
            )))
        }
    }

    fn branch_oid(&self, repo: &Path, branch: &str) -> Result<Option<String>, GitOpsError> {
        let specification = format!("refs/heads/{branch}^{{commit}}");
        let output = self.git_text(
            repo,
            &["rev-parse", "--verify", "--quiet", &specification],
            "rev-parse",
        )?;
        match output.code {
            Some(0) if !output.stdout.trim().is_empty() => {
                Ok(Some(output.stdout.trim().to_owned()))
            }
            Some(1) => Ok(None),
            _ => Err(output.into_git_error(repo, "rev-parse")),
        }
    }

    /// Attempt the in-memory integration merge first. Returns `None` for a
    /// conflict or an unsupported/erroring `merge-tree` invocation so the
    /// caller can use the legacy isolated `.integration` worktree fallback.
    fn try_merge_tree(
        &self,
        repo: &Path,
        integration_branch: &str,
        source_branch: &str,
        integration_oid: &str,
        source_oid: &str,
    ) -> Result<Option<MergeAttempt>, GitOpsError> {
        let output = self.git_text(
            repo,
            &[
                "merge-tree",
                "--write-tree",
                "--no-messages",
                integration_branch,
                source_branch,
            ],
            "merge-tree",
        )?;
        if !output.success {
            return Ok(None);
        }
        let Some(tree_oid) = output
            .stdout
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
        else {
            return Ok(None);
        };
        let message = format!("Merge {source_branch} into {integration_branch}");
        let commit = self.git_ok(
            repo,
            &[
                "commit-tree",
                tree_oid,
                "-p",
                integration_oid,
                "-p",
                source_oid,
                "-m",
                &message,
            ],
            "commit-tree",
        )?;
        let commit_oid = commit.stdout.trim();
        if commit_oid.is_empty() {
            return Err(GitOpsError::Validation(
                "git commit-tree returned an empty commit id".into(),
            ));
        }
        let reference = format!("refs/heads/{integration_branch}");
        self.git_ok(
            repo,
            &["update-ref", &reference, commit_oid, integration_oid],
            "update-ref",
        )?;
        Ok(Some(MergeAttempt::Merged))
    }

    fn ensure_integration_branch_at(
        &self,
        repo: &Path,
        base_branch: &str,
        integration_branch: &str,
    ) -> Result<BranchSetup, GitOpsError> {
        if base_branch == integration_branch {
            return Err(GitOpsError::Validation(format!(
                "integration branch {integration_branch:?} must differ from base branch"
            )));
        }
        self.validate_branch_name(repo, integration_branch)?;
        if self.branch_exists(repo, integration_branch)? {
            return Ok(BranchSetup {
                integration_branch: integration_branch.to_owned(),
                created: false,
            });
        }
        let base_commit = self.resolve_commit(repo, base_branch)?;
        let output = self.git_text(
            repo,
            &["branch", integration_branch, &base_commit],
            "branch create",
        )?;
        if output.success {
            Ok(BranchSetup {
                integration_branch: integration_branch.to_owned(),
                created: true,
            })
        } else if self.branch_exists(repo, integration_branch)? {
            Ok(BranchSetup {
                integration_branch: integration_branch.to_owned(),
                created: false,
            })
        } else {
            Err(output.into_git_error(repo, "branch create"))
        }
    }

    fn worktree_entries(&self, repo: &Path) -> Result<Vec<WorktreeEntry>, GitOpsError> {
        let output = self.git_ok(repo, &["worktree", "list", "--porcelain"], "worktree list")?;
        Ok(parse_worktree_entries(&output.stdout))
    }

    fn cached_worktree_entries(
        &self,
        repo: &Path,
        cache: &mut WorktreeCache,
    ) -> Result<Vec<WorktreeEntry>, GitOpsError> {
        if let Some(entries) = cache.entries.as_ref() {
            return Ok(entries.clone());
        }
        let entries = self.worktree_entries(repo)?;
        cache.entries = Some(entries.clone());
        Ok(entries)
    }

    fn main_worktree_path(&self, repo: &Path) -> Result<PathBuf, GitOpsError> {
        let output = self.git_ok(
            repo,
            &["rev-parse", "--show-toplevel"],
            "rev-parse --show-toplevel",
        )?;
        Ok(PathBuf::from(output.stdout.trim()))
    }

    fn prune(&self, repo: &Path) -> Result<(), GitOpsError> {
        self.git_ok(repo, &["worktree", "prune"], "worktree prune")?;
        Ok(())
    }

    fn temp_branches(&self, repo: &Path, req_code: &str) -> Result<Vec<String>, GitOpsError> {
        // The integration branch lives at hub/<req>, so Git cannot also store
        // child refs below it. Temporary branches use a sibling namespace.
        let pattern = format!("refs/heads/hub-wp/{req_code}/");
        let output = self.git_ok(
            repo,
            &["for-each-ref", "--format=%(refname:short)", &pattern],
            "for-each-ref",
        )?;
        Ok(output
            .stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect())
    }

    fn remove_worktree_path(
        &self,
        repo: &Path,
        path: &Path,
        cache: &mut WorktreeCache,
    ) -> Result<(), GitOpsError> {
        let registered = self
            .cached_worktree_entries(repo, cache)?
            .iter()
            .any(|entry| same_path(&entry.path, path));
        if registered {
            let mut command = git_command(repo);
            command
                .arg("worktree")
                .arg("remove")
                .arg("--force")
                .arg(path);
            let output = finish_command(command, repo, "worktree remove")?;
            if !output.success {
                let original = output.into_git_error(repo, "worktree remove");
                if path.exists() {
                    fs::remove_dir_all(path).map_err(|source| GitOpsError::Io {
                        context: format!("remove worktree directory {}", path.display()),
                        source,
                    })?;
                    self.prune(repo)?;
                }
                cache.invalidate();
                let still_registered = self
                    .cached_worktree_entries(repo, cache)?
                    .iter()
                    .any(|entry| same_path(&entry.path, path));
                if still_registered {
                    return Err(original);
                }
            } else {
                cache.remove(path);
            }
            return Ok(());
        }
        if path.exists() {
            fs::remove_dir_all(path).map_err(|source| GitOpsError::Io {
                context: format!("remove stale worktree directory {}", path.display()),
                source,
            })?;
            self.prune(repo)?;
            cache.invalidate();
        }
        Ok(())
    }

    fn reset_helper_worktree(
        &self,
        repo: &Path,
        helper: &Path,
        cache: &mut WorktreeCache,
    ) -> Result<(), GitOpsError> {
        let registered = self
            .cached_worktree_entries(repo, cache)?
            .iter()
            .any(|entry| same_path(&entry.path, helper));
        if registered || helper.exists() {
            self.remove_worktree_path(repo, helper, cache)?;
        }
        self.prune(repo)?;
        cache.invalidate();
        Ok(())
    }

    fn create_worktree(
        &self,
        repo: &Path,
        initiative: &Initiative,
        package: &WorkPackage,
        cache: &mut WorktreeCache,
    ) -> Result<Binding, GitOpsError> {
        let target = self.worktree_path_for(&initiative.code, &package.code);
        let already_registered = self
            .cached_worktree_entries(repo, cache)?
            .iter()
            .any(|entry| same_path(&entry.path, &target));
        if target.exists() || already_registered {
            return Err(GitOpsError::WorktreePathExists(target));
        }
        let branch = format!("hub-wp/{}/{}", initiative.code, package.code);
        self.validate_branch_name(repo, &branch)?;
        if self.branch_exists(repo, &branch)? {
            return Err(GitOpsError::BranchAlreadyExists(branch));
        }
        let request_dir = self.config.worktree_root.join(&initiative.code);
        fs::create_dir_all(&request_dir).map_err(|source| GitOpsError::Io {
            context: format!("create worktree root directory {}", request_dir.display()),
            source,
        })?;
        let mut command = git_command(repo);
        command
            .arg("worktree")
            .arg("add")
            .arg("-b")
            .arg(&branch)
            .arg(&target)
            .arg(&initiative.integration_branch);
        let output = finish_command(command, repo, "worktree add")?;
        if !output.success {
            let error = output.into_git_error(repo, "worktree add");
            let _ = self.remove_worktree_path(repo, &target, cache);
            if self.branch_exists(repo, &branch).unwrap_or(false) {
                let _ = self.git_text(repo, &["branch", "-D", &branch], "branch -D");
            }
            let _ = self.prune(repo);
            cache.invalidate();
            return Err(error);
        }
        cache.add(target.clone(), branch.clone());
        Ok(Binding {
            worktree_path: target,
            branch_name: branch,
        })
    }

    fn run_verify_command(
        &self,
        cwd: &Path,
        verify_cmd: &str,
    ) -> Result<(Option<i32>, String), GitOpsError> {
        let mut command;
        #[cfg(windows)]
        {
            command = Command::new("cmd");
            // MSVCRT argument quoting would escape embedded quotes in
            // verify_cmd as \". raw_arg bypasses that encoding so cmd.exe
            // receives the command line exactly as configured.
            let raw = format!("/D /S /C \"{verify_cmd}\"");
            command.raw_arg(raw);
            command.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(not(windows))]
        {
            command = Command::new("/bin/sh");
            command.args(["-c", verify_cmd]);
        }
        command.current_dir(cwd).stdin(Stdio::null());
        let output = finish_command(command, cwd, "verify_cmd")?;
        let combined = format!(
            "stdout:\n{}\nstderr:\n{}",
            output.stdout.trim_end(),
            output.stderr.trim_end()
        );
        let (tail, _) = tail_text(&combined, self.config.gate_limits.max_output_chars);
        Ok((output.code, tail))
    }

    /// Asynchronous mechanical verification. The caller drops the per-repo
    /// async mutex before awaiting this method, so a long `verify_cmd` never
    /// blocks another claim or Git mutation.
    async fn run_verify_command_async(
        &self,
        cwd: &Path,
        verify_cmd: &str,
    ) -> Result<(Option<i32>, String), GitOpsError> {
        let mut command;
        #[cfg(windows)]
        {
            command = tokio::process::Command::new("cmd");
            let raw = format!("/D /S /C \"{verify_cmd}\"");
            command.raw_arg(raw);
            command.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(not(windows))]
        {
            command = tokio::process::Command::new("/bin/sh");
            command.args(["-c", verify_cmd]);
        }
        command.current_dir(cwd).stdin(Stdio::null());
        let output = command
            .output()
            .await
            .map_err(|source| GitOpsError::Spawn {
                operation: "verify_cmd".to_owned(),
                cwd: cwd.to_path_buf(),
                source,
            })?;
        let combined = format!(
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout).trim_end(),
            String::from_utf8_lossy(&output.stderr).trim_end()
        );
        let (tail, _) = tail_text(&combined, self.config.gate_limits.max_output_chars);
        Ok((output.status.code(), tail))
    }

    fn prepare_gate(
        &self,
        repo: &Path,
        binding: &Binding,
        integration_branch: &str,
        verify_cmd: Option<&str>,
    ) -> Result<PreparedGate, GitOpsError> {
        self.validate_branch_name(repo, integration_branch)?;
        let workdir = &binding.worktree_path;
        if !workdir.is_dir() {
            return Err(GitOpsError::Validation(format!(
                "worktree directory does not exist: {}",
                workdir.display()
            )));
        }
        let status = self.git_ok(
            workdir,
            &["status", "--porcelain=v1", "--untracked-files=all"],
            "status",
        )?;
        let clean = status.stdout.trim().is_empty();
        let range = format!("{integration_branch}..HEAD");
        // The gate reviews what this worktree adds on top of the merge base.
        // Two-dot display would include sibling commits merged into the
        // integration branch as reverse changes once this branch is stale.
        let diff_range = format!("{integration_branch}...HEAD");
        let count_output = self.git_ok(
            workdir,
            &["rev-list", "--count", &range],
            "rev-list --count",
        )?;
        let commit_count = count_output.stdout.trim().parse::<u32>().map_err(|_| {
            GitOpsError::Validation(format!(
                "unexpected git rev-list output: {:?}",
                count_output.stdout
            ))
        })?;
        let diff_stat = self
            .git_ok(
                workdir,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--stat",
                    &diff_range,
                ],
                "diff --stat",
            )?
            .stdout;
        let preview_raw = self
            .git_ok(
                workdir,
                &[
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-color",
                    "--unified=3",
                    &diff_range,
                ],
                "diff",
            )?
            .stdout;
        let line_count = preview_raw.lines().count();
        let max_lines = self.config.gate_limits.max_diff_lines;
        let diff_preview = preview_raw
            .lines()
            .take(max_lines)
            .collect::<Vec<_>>()
            .join("\n");
        let diff_truncated = line_count > max_lines;

        let mut failure_reasons = Vec::new();
        if !clean {
            let (status_tail, _) = tail_text(
                status.stdout.trim(),
                self.config.gate_limits.max_output_chars,
            );
            failure_reasons.push(format!(
                "worktree is not clean; git status --porcelain:\n{status_tail}"
            ));
        }
        if commit_count == 0 {
            failure_reasons.push(format!(
                "no new commits relative to integration branch {integration_branch}"
            ));
        }
        let verify_cmd = verify_cmd.map(str::trim).filter(|cmd| !cmd.is_empty());
        Ok(PreparedGate {
            evidence: GateEvidence {
                passed: failure_reasons.is_empty(),
                clean,
                commit_count,
                diff_stat,
                diff_preview,
                diff_truncated,
                verify_cmd: verify_cmd.map(str::to_owned),
                verify_exit_code: None,
                verify_output: String::new(),
                failure_reasons,
            },
            verify: verify_cmd.map(|command| VerifyInvocation {
                cwd: workdir.clone(),
                command: command.to_owned(),
            }),
        })
    }

    fn run_gate(
        &self,
        repo: &Path,
        binding: &Binding,
        integration_branch: &str,
        verify_cmd: Option<&str>,
    ) -> Result<GateEvidence, GitOpsError> {
        let prepared = self.prepare_gate(repo, binding, integration_branch, verify_cmd)?;
        let result = match prepared.verify.as_ref() {
            Some(invocation) => {
                Some(self.run_verify_command(&invocation.cwd, &invocation.command)?)
            }
            None => None,
        };
        Ok(finish_gate(prepared, result))
    }

    pub(crate) fn prepare_async_gate(
        &self,
        initiative: &Initiative,
        package: &WorkPackage,
        prepared: &PreparedWorktree,
    ) -> Result<PreparedGate, GitOpsError> {
        let binding = Binding {
            worktree_path: prepared.worktree_path.clone(),
            branch_name: prepared.branch_name.clone(),
        };
        self.prepare_gate(
            repo_path(initiative),
            &binding,
            &initiative.integration_branch,
            package.verify_cmd.as_deref(),
        )
    }

    pub(crate) async fn complete_async_gate(
        &self,
        prepared: PreparedGate,
    ) -> Result<GateEvidence, GitOpsError> {
        let result = match prepared.verify.as_ref() {
            Some(invocation) => Some(
                self.run_verify_command_async(&invocation.cwd, &invocation.command)
                    .await?,
            ),
            None => None,
        };
        Ok(finish_gate(prepared, result))
    }

    fn merge_to_integration(
        &self,
        repo: &Path,
        initiative_code: &str,
        integration_branch: &str,
        source_branch: &str,
    ) -> Result<MergeAttempt, GitOpsError> {
        self.validate_branch_name(repo, integration_branch)?;
        self.validate_branch_name(repo, source_branch)?;
        if integration_branch == source_branch {
            return Err(GitOpsError::Validation(format!(
                "cannot merge branch {source_branch:?} into itself"
            )));
        }
        let Some(integration_oid) = self.branch_oid(repo, integration_branch)? else {
            return Err(GitOpsError::Validation(format!(
                "integration branch does not exist: {integration_branch}"
            )));
        };
        let Some(source_oid) = self.branch_oid(repo, source_branch)? else {
            return Err(GitOpsError::Validation(format!(
                "source branch does not exist: {source_branch}"
            )));
        };
        let mut cache = WorktreeCache::default();
        let entries = self.cached_worktree_entries(repo, &mut cache)?;
        if let Some(entry) = entries
            .iter()
            .find(|entry| entry.branch.as_deref() == Some(integration_branch))
        {
            return Err(GitOpsError::IntegrationBranchCheckedOut {
                branch: integration_branch.to_owned(),
                worktree: entry.path.clone(),
            });
        }
        if let Some(outcome) = self.try_merge_tree(
            repo,
            integration_branch,
            source_branch,
            &integration_oid,
            &source_oid,
        )? {
            return Ok(outcome);
        }

        // Conflict (or Git < 2.38 / unsupported merge-tree): preserve the
        // battle-tested helper path for exact conflict diagnostics and abort.
        let helper = self.helper_path_for(initiative_code);
        let request_dir = self.config.worktree_root.join(initiative_code);
        fs::create_dir_all(&request_dir).map_err(|source| GitOpsError::Io {
            context: format!(
                "create worktree request directory {}",
                request_dir.display()
            ),
            source,
        })?;
        self.reset_helper_worktree(repo, &helper, &mut cache)?;
        let mut command = git_command(repo);
        command
            .arg("worktree")
            .arg("add")
            .arg(&helper)
            .arg(integration_branch);
        let create = finish_command(command, repo, "worktree add (integration helper)")?;
        if !create.success {
            let error = create.into_git_error(repo, "worktree add (integration helper)");
            let _ = self.prune(repo);
            cache.invalidate();
            return Err(error);
        }
        cache.add(helper.clone(), integration_branch.to_owned());

        let attempt = (|| -> Result<MergeAttempt, GitOpsError> {
            let message = format!("Merge {source_branch} into {integration_branch}");
            let mut command = git_command(&helper);
            command
                .arg("merge")
                .arg("--no-ff")
                .arg("-m")
                .arg(&message)
                .arg(source_branch);
            let merge_output = finish_command(command, &helper, "merge")?;
            if merge_output.success {
                return Ok(MergeAttempt::Merged);
            }
            let ProcOutput {
                code,
                stdout,
                stderr,
                ..
            } = merge_output;
            let conflicts = self
                .git_text(
                    &helper,
                    &["diff", "--name-only", "--diff-filter=U"],
                    "diff unmerged",
                )?
                .stdout
                .trim()
                .to_owned();
            if !conflicts.is_empty() {
                let abort = self.git_text(&helper, &["merge", "--abort"], "merge --abort")?;
                if !abort.success {
                    return Err(abort.into_git_error(&helper, "merge --abort"));
                }
                let raw = if stderr.trim().is_empty() {
                    stdout.trim()
                } else {
                    stderr.trim()
                };
                let (git_tail, _) = tail_text(raw, self.config.gate_limits.max_output_chars);
                let detail = format!(
                    "Merge conflict merging {source_branch} into {integration_branch}; conflicted files: {conflicts}; git output tail: {git_tail}"
                );
                return Ok(MergeAttempt::Conflict { detail });
            }
            let _ = self.git_text(&helper, &["merge", "--abort"], "merge --abort");
            Err(ProcOutput {
                success: false,
                code,
                stdout,
                stderr,
            }
            .into_git_error(&helper, "merge --no-ff"))
        })();

        let cleanup = self
            .remove_worktree_path(repo, &helper, &mut cache)
            .and_then(|()| self.prune(repo));
        cache.invalidate();
        match attempt {
            Ok(outcome) => {
                cleanup?;
                Ok(outcome)
            }
            Err(error) => {
                let _ = cleanup;
                Err(error)
            }
        }
    }

    fn cleanup_binding_git(
        &self,
        repo: &Path,
        initiative: &Initiative,
        binding: &Binding,
    ) -> Result<CleanupReport, GitOpsError> {
        let temp_prefix = format!("hub-wp/{}/", initiative.code);
        if !binding.branch_name.starts_with(&temp_prefix)
            || binding.branch_name == initiative.integration_branch
            || binding.branch_name == initiative.base_branch
        {
            return Err(GitOpsError::ProtectedBranch(binding.branch_name.clone()));
        }
        let main_path = self.main_worktree_path(repo)?;
        let mut cache = WorktreeCache::default();
        let entries = self.cached_worktree_entries(repo, &mut cache)?;
        let mut report = CleanupReport::default();
        for entry in entries {
            if same_path(&entry.path, &main_path) {
                continue;
            }
            let path_matches = same_path(&entry.path, &binding.worktree_path);
            let branch_matches = entry.branch.as_deref() == Some(binding.branch_name.as_str());
            if !path_matches && !branch_matches {
                continue;
            }
            if let Some(branch) = &entry.branch
                && branch != &binding.branch_name
            {
                return Err(GitOpsError::Validation(format!(
                    "refusing to remove worktree {} bound to {branch}; expected {}",
                    entry.path.display(),
                    binding.branch_name
                )));
            }
            self.remove_worktree_path(repo, &entry.path, &mut cache)?;
            report.removed_worktrees.push(entry.path);
        }
        if !same_path(&binding.worktree_path, &main_path)
            && path_is_within(&binding.worktree_path, self.worktree_root())
            && binding.worktree_path.exists()
        {
            self.remove_worktree_path(repo, &binding.worktree_path, &mut cache)?;
            if !report
                .removed_worktrees
                .iter()
                .any(|path| same_path(path, &binding.worktree_path))
            {
                report.removed_worktrees.push(binding.worktree_path.clone());
            }
        }
        if self.branch_exists(repo, &binding.branch_name)? {
            let output =
                self.git_text(repo, &["branch", "-D", &binding.branch_name], "branch -D")?;
            if !output.success {
                return Err(output.into_git_error(repo, "branch -D"));
            }
            report.removed_branches.push(binding.branch_name.clone());
        }
        self.prune(repo)?;
        cache.invalidate();
        report.pruned = true;
        Ok(report)
    }

    fn cleanup_all_git(
        &self,
        repo: &Path,
        req_code: &str,
        integration_branch: &str,
        base_branch: &str,
    ) -> Result<CleanupReport, GitOpsError> {
        let request_dir = self.config.worktree_root.join(req_code);
        let temp_prefix = format!("hub-wp/{req_code}/");
        let main_path = self.main_worktree_path(repo)?;
        let mut cache = WorktreeCache::default();
        let entries = self.cached_worktree_entries(repo, &mut cache)?;
        let mut report = CleanupReport::default();
        let mut errors = Vec::new();
        for entry in entries {
            if same_path(&entry.path, &main_path) {
                continue;
            }
            let under_request_dir = path_is_within(&entry.path, &request_dir);
            let is_temp_branch = entry
                .branch
                .as_deref()
                .is_some_and(|branch| branch.starts_with(&temp_prefix));
            if !under_request_dir && !is_temp_branch {
                continue;
            }
            if !under_request_dir
                && let Some(branch) = &entry.branch
                && (branch == integration_branch || branch == base_branch)
            {
                continue;
            }
            match self.remove_worktree_path(repo, &entry.path, &mut cache) {
                Ok(()) => report.removed_worktrees.push(entry.path),
                Err(error) => errors.push(error.to_string()),
            }
        }
        let helper = request_dir.join(".integration");
        if helper.exists() {
            match self.remove_worktree_path(repo, &helper, &mut cache) {
                Ok(()) => {
                    if !report
                        .removed_worktrees
                        .iter()
                        .any(|path| same_path(path, &helper))
                    {
                        report.removed_worktrees.push(helper.clone());
                    }
                }
                Err(error) => errors.push(error.to_string()),
            }
        }
        match self.prune(repo) {
            Ok(()) => report.pruned = true,
            Err(error) => errors.push(error.to_string()),
        }
        cache.invalidate();
        match self.temp_branches(repo, req_code) {
            Ok(branches) => {
                for branch in branches {
                    if branch == integration_branch || branch == base_branch {
                        continue;
                    }
                    match self.git_text(repo, &["branch", "-D", &branch], "branch -D") {
                        Ok(output) if output.success => report.removed_branches.push(branch),
                        Ok(output) => {
                            errors.push(output.into_git_error(repo, "branch -D").to_string())
                        }
                        Err(error) => errors.push(error.to_string()),
                    }
                }
            }
            Err(error) => errors.push(error.to_string()),
        }
        if !errors.is_empty() {
            return Err(GitOpsError::Cleanup { errors });
        }
        if request_dir.is_dir() {
            match fs::remove_dir(&request_dir) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::DirectoryNotEmpty | std::io::ErrorKind::NotFound
                    ) => {}
                Err(error) => errors.push(format!(
                    "remove empty request worktree directory {}: {error}",
                    request_dir.display()
                )),
            }
        }
        if !errors.is_empty() {
            return Err(GitOpsError::Cleanup { errors });
        }
        Ok(report)
    }

    fn check_active_and_status(
        &self,
        initiative: &Initiative,
        package: &WorkPackage,
        expected: WorkPackageStatus,
        next: WorkPackageStatus,
    ) -> Result<(), GitOpsError> {
        match initiative.status {
            crate::model::InitiativeStatus::Active => {}
            crate::model::InitiativeStatus::Paused => {
                return Err(HubError::InitiativePaused {
                    initiative_id: initiative.id,
                }
                .into());
            }
            _ => {
                return Err(HubError::InitiativeNotActive {
                    initiative_id: initiative.id,
                }
                .into());
            }
        }
        if package.status == WorkPackageStatus::Paused {
            return Err(HubError::WorkPackagePaused {
                work_package_id: package.id,
            }
            .into());
        }
        if package.status != expected {
            return Err(HubError::InvalidTransition {
                work_package_id: package.id,
                from: package.status,
                to: next,
            }
            .into());
        }
        Ok(())
    }
}

impl GitGateEngine for LocalGitEngine {
    fn ensure_integration_branch(
        &self,
        hub: &Hub,
        initiative_id: i64,
    ) -> Result<BranchSetup, GitOpsError> {
        let initiative = hub.get_initiative(initiative_id)?;
        self.ensure_integration_branch_at(
            repo_path(&initiative),
            &initiative.base_branch,
            &initiative.integration_branch,
        )
    }

    fn claim_work_package(
        &self,
        hub: &mut Hub,
        work_package_id: i64,
    ) -> Result<WorkPackage, GitOpsError> {
        let package = hub.get_work_package(work_package_id)?;
        let initiative = hub.get_initiative(package.initiative_id)?;
        self.check_active_and_status(
            &initiative,
            &package,
            WorkPackageStatus::ReadyForDev,
            WorkPackageStatus::InDev,
        )?;
        let repo = repo_path(&initiative);
        self.ensure_integration_branch_at(
            repo,
            &initiative.base_branch,
            &initiative.integration_branch,
        )?;
        let mut cache = WorktreeCache::default();
        let binding = self.create_worktree(repo, &initiative, &package, &mut cache)?;
        let worktree_path = binding.worktree_path.to_string_lossy().into_owned();
        if let Err(error) = hub.bind_worktree(work_package_id, &worktree_path, &binding.branch_name)
        {
            let _ = self.cleanup_binding_git(repo, &initiative, &binding);
            return Err(error.into());
        }
        if let Err(error) = hub.claim_work_package(work_package_id) {
            let _ = hub.clear_worktree(work_package_id);
            let _ = self.cleanup_binding_git(repo, &initiative, &binding);
            return Err(error.into());
        }
        Ok(hub.get_work_package(work_package_id)?)
    }

    fn submit_work_package(
        &self,
        hub: &mut Hub,
        work_package_id: i64,
        summary: &str,
    ) -> Result<GateOutcome, GitOpsError> {
        let package = hub.get_work_package(work_package_id)?;
        let initiative = hub.get_initiative(package.initiative_id)?;
        self.check_active_and_status(
            &initiative,
            &package,
            WorkPackageStatus::InDev,
            WorkPackageStatus::GateChecking,
        )?;
        let binding = require_worktree_binding(&package)?;
        let evidence = self.run_gate(
            repo_path(&initiative),
            &binding,
            &initiative.integration_branch,
            package.verify_cmd.as_deref(),
        )?;
        let evidence_value = serde_json::to_value(&evidence)
            .map_err(|error| GitOpsError::Serialization(error.to_string()))?;
        hub.submit_work_package_with_evidence(work_package_id, summary, &evidence_value)?;
        if evidence.passed {
            let updated = hub.record_gate_passed(work_package_id, "Mechanical gate passed")?;
            Ok(GateOutcome::Passed {
                work_package: updated,
                evidence,
            })
        } else {
            let failure_summary = evidence.failure_summary();
            let updated = hub.record_gate_failure(work_package_id, &failure_summary)?;
            let decision = if updated.status == WorkPackageStatus::BlockedOnHuman {
                hub.open_decision_for_work_package(work_package_id)?
            } else {
                None
            };
            Ok(GateOutcome::Failed {
                work_package: updated,
                evidence,
                decision,
            })
        }
    }

    fn merge_work_package(
        &self,
        hub: &mut Hub,
        work_package_id: i64,
    ) -> Result<MergeOutcome, GitOpsError> {
        let package = hub.get_work_package(work_package_id)?;
        let initiative = hub.get_initiative(package.initiative_id)?;
        self.check_active_and_status(
            &initiative,
            &package,
            WorkPackageStatus::Merging,
            WorkPackageStatus::Done,
        )?;
        let binding = require_worktree_binding(&package)?;
        let repo = repo_path(&initiative);
        let attempt = self.merge_to_integration(
            repo,
            &initiative.code,
            &initiative.integration_branch,
            &binding.branch_name,
        )?;
        match attempt {
            MergeAttempt::Merged => {
                hub.complete_merge(work_package_id)?;
                let _cleanup = self.cleanup_binding_git(repo, &initiative, &binding)?;
                hub.clear_worktree(work_package_id)?;
                let updated = hub.get_work_package(work_package_id)?;
                Ok(MergeOutcome::Merged {
                    work_package: updated,
                })
            }
            MergeAttempt::Conflict { detail } => {
                let updated = hub.report_merge_conflict(work_package_id, &detail)?;
                let decision = if updated.status == WorkPackageStatus::BlockedOnHuman {
                    hub.open_decision_for_work_package(work_package_id)?
                } else {
                    None
                };
                Ok(MergeOutcome::Conflict {
                    work_package: updated,
                    detail,
                    decision,
                })
            }
        }
    }

    fn complete_initiative(
        &self,
        hub: &mut Hub,
        initiative_id: i64,
    ) -> Result<Initiative, GitOpsError> {
        hub.complete_initiative(initiative_id)?;
        self.cleanup_initiative(hub, initiative_id)?;
        Ok(hub.get_initiative(initiative_id)?)
    }

    fn cancel_initiative(
        &self,
        hub: &mut Hub,
        initiative_id: i64,
    ) -> Result<Initiative, GitOpsError> {
        hub.cancel_initiative(initiative_id)?;
        self.cleanup_initiative(hub, initiative_id)?;
        Ok(hub.get_initiative(initiative_id)?)
    }

    fn cleanup_initiative(
        &self,
        hub: &mut Hub,
        initiative_id: i64,
    ) -> Result<CleanupReport, GitOpsError> {
        let initiative = hub.get_initiative(initiative_id)?;
        let repo = repo_path(&initiative);
        self.validate_branch_name(repo, &initiative.integration_branch)?;
        let mut report = self.cleanup_all_git(
            repo,
            &initiative.code,
            &initiative.integration_branch,
            &initiative.base_branch,
        )?;
        let packages = hub.list_work_packages(initiative_id)?;
        let mut cleared_bindings = 0_usize;
        for package in packages {
            if package.worktree_path.is_some() || package.branch_name.is_some() {
                hub.clear_worktree(package.id)?;
                cleared_bindings += 1;
            }
        }
        report.cleared_bindings = cleared_bindings;
        Ok(report)
    }
}

impl GitPhaseEngine for LocalGitEngine {
    fn prepare_claim(
        &self,
        initiative: &Initiative,
        package: &WorkPackage,
    ) -> Result<PreparedWorktree, GitOpsError> {
        self.check_active_and_status(
            initiative,
            package,
            WorkPackageStatus::ReadyForDev,
            WorkPackageStatus::InDev,
        )?;
        let repo = repo_path(initiative);
        self.ensure_integration_branch_at(
            repo,
            &initiative.base_branch,
            &initiative.integration_branch,
        )?;
        let mut cache = WorktreeCache::default();
        let binding = self.create_worktree(repo, initiative, package, &mut cache)?;
        Ok(PreparedWorktree {
            worktree_path: binding.worktree_path,
            branch_name: binding.branch_name,
        })
    }

    fn run_gate_phase(
        &self,
        initiative: &Initiative,
        package: &WorkPackage,
        prepared: &PreparedWorktree,
    ) -> Result<GateEvidence, GitOpsError> {
        let binding = Binding {
            worktree_path: prepared.worktree_path.clone(),
            branch_name: prepared.branch_name.clone(),
        };
        self.run_gate(
            repo_path(initiative),
            &binding,
            &initiative.integration_branch,
            package.verify_cmd.as_deref(),
        )
    }

    fn merge_into_integration(
        &self,
        initiative: &Initiative,
        package: &WorkPackage,
    ) -> Result<MergeCompletion, GitOpsError> {
        self.check_active_and_status(
            initiative,
            package,
            WorkPackageStatus::Merging,
            WorkPackageStatus::Done,
        )?;
        let binding = require_worktree_binding(package)?;
        let attempt = self.merge_to_integration(
            repo_path(initiative),
            &initiative.code,
            &initiative.integration_branch,
            &binding.branch_name,
        )?;
        Ok(match attempt {
            MergeAttempt::Merged => MergeCompletion::Merged,
            MergeAttempt::Conflict { detail } => MergeCompletion::Conflict { detail },
        })
    }

    fn cleanup_prepared(
        &self,
        initiative: &Initiative,
        prepared: &PreparedWorktree,
    ) -> Result<CleanupReport, GitOpsError> {
        let binding = Binding {
            worktree_path: prepared.worktree_path.clone(),
            branch_name: prepared.branch_name.clone(),
        };
        self.cleanup_binding_git(repo_path(initiative), initiative, &binding)
    }

    fn cleanup_binding(
        &self,
        initiative: &Initiative,
        worktree_path: &str,
        branch_name: &str,
    ) -> Result<CleanupReport, GitOpsError> {
        let binding = Binding {
            worktree_path: PathBuf::from(worktree_path),
            branch_name: branch_name.to_owned(),
        };
        self.cleanup_binding_git(repo_path(initiative), initiative, &binding)
    }

    fn cleanup_all(&self, initiative: &Initiative) -> Result<CleanupReport, GitOpsError> {
        let repo = repo_path(initiative);
        self.validate_branch_name(repo, &initiative.integration_branch)?;
        self.cleanup_all_git(
            repo,
            &initiative.code,
            &initiative.integration_branch,
            &initiative.base_branch,
        )
    }
}

const MAIN_MERGE_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MergeProbeKey {
    repo_key: String,
    base_branch: String,
    integration_branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RefFingerprint {
    base_ref_content: Option<String>,
    integration_ref_content: Option<String>,
    packed_refs_meta: Option<(u64, Option<SystemTime>)>,
    reftable_meta: Option<(u64, Option<SystemTime>)>,
}

#[derive(Debug, Clone)]
struct CachedMergeStatus {
    fingerprint: RefFingerprint,
    status: MainMergeStatus,
    cached_at: Instant,
}

struct PendingProbe {
    idx: usize,
    key: MergeProbeKey,
    fingerprint: Option<RefFingerprint>,
}

/// In-memory cache of live Git main-merge probes invalidated by ref
/// fingerprints (`refs/heads/<base>`, `refs/heads/<integration>`,
/// `packed-refs`, and `reftable/tables.list`) and a short TTL.
#[derive(Default)]
pub struct MainMergeProbeCache {
    entries: Mutex<HashMap<MergeProbeKey, CachedMergeStatus>>,
}

impl MainMergeProbeCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn probe_initiative(&self, initiative: &mut Initiative) {
        self.probe_initiatives(std::slice::from_mut(initiative));
    }

    pub fn probe_initiatives(&self, initiatives: &mut [Initiative]) {
        probe_initiatives_impl(initiatives, Some(self));
    }

    #[cfg(test)]
    fn cache_len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .len()
    }

    #[cfg(test)]
    fn cached_at(&self, key: &MergeProbeKey) -> Option<Instant> {
        self.entries
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(key)
            .map(|entry| entry.cached_at)
    }
}

fn resolve_git_dir(repo: &Path) -> Option<PathBuf> {
    let dot_git = repo.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    if dot_git.is_file() {
        let text = fs::read_to_string(&dot_git).ok()?;
        let raw = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("gitdir:"))?
            .trim();
        if raw.is_empty() {
            return None;
        }
        let path = PathBuf::from(raw);
        return Some(if path.is_absolute() {
            path
        } else {
            repo.join(path)
        });
    }
    None
}

fn file_meta_sig(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    fs::metadata(path)
        .ok()
        .map(|meta| (meta.len(), meta.modified().ok()))
}

fn read_ref_content(git_dir: &Path, branch: &str) -> Option<String> {
    fs::read_to_string(git_dir.join("refs/heads").join(branch))
        .ok()
        .map(|content| content.trim().to_owned())
}

fn compute_ref_fingerprint(
    repo: &Path,
    base_branch: &str,
    integration_branch: &str,
) -> Option<RefFingerprint> {
    let git_dir = resolve_git_dir(repo)?;
    Some(RefFingerprint {
        base_ref_content: read_ref_content(&git_dir, base_branch),
        integration_ref_content: read_ref_content(&git_dir, integration_branch),
        packed_refs_meta: file_meta_sig(&git_dir.join("packed-refs")),
        reftable_meta: file_meta_sig(&git_dir.join("reftable/tables.list")),
    })
}

fn run_git_probe(repo: &Path, args: &[&str]) -> Option<ProcOutput> {
    let output = git_command(repo).args(args).output().ok()?;
    Some(ProcOutput {
        success: output.status.success(),
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Probe a single initiative's live Git main-merge status without caching.
pub fn probe_initiative_main_merge_status(initiative: &mut Initiative) {
    probe_initiatives_main_merge_status(std::slice::from_mut(initiative));
}

/// Batch-probe live Git main-merge status for `COMPLETED` initiatives without caching.
///
/// Groups initiatives by normalized `repo_path` (case-insensitive on Windows)
/// so each repository runs `git show-ref` once and each unique base branch runs
/// `git for-each-ref --merged=...` once. Uses [`git_command`] so Windows spawns
/// with `CREATE_NO_WINDOW`.
pub fn probe_initiatives_main_merge_status(initiatives: &mut [Initiative]) {
    probe_initiatives_impl(initiatives, None);
}

fn probe_initiatives_impl(initiatives: &mut [Initiative], cache: Option<&MainMergeProbeCache>) {
    let mut by_repo: BTreeMap<String, (PathBuf, Vec<PendingProbe>)> = BTreeMap::new();
    let mut candidates: Vec<(usize, PathBuf, MergeProbeKey, Option<RefFingerprint>)> = Vec::new();

    for (idx, initiative) in initiatives.iter_mut().enumerate() {
        if initiative.status != InitiativeStatus::Completed {
            initiative.main_merge_status = None;
            continue;
        }
        let repo_path = initiative.repo_path.trim();
        let base_branch = initiative.base_branch.trim();
        let integration_branch = initiative.integration_branch.trim();

        if !base_branch.is_empty() && base_branch == integration_branch {
            initiative.main_merge_status = Some(MainMergeStatus::Merged);
            continue;
        }
        let repo_buf = PathBuf::from(repo_path);
        if repo_path.is_empty()
            || base_branch.is_empty()
            || integration_branch.is_empty()
            || base_branch.starts_with('-')
            || integration_branch.starts_with('-')
            || !repo_buf.is_dir()
        {
            initiative.main_merge_status = Some(MainMergeStatus::Unknown);
            continue;
        }

        let key = MergeProbeKey {
            repo_key: normalized_path(&repo_buf),
            base_branch: base_branch.to_owned(),
            integration_branch: integration_branch.to_owned(),
        };
        let fingerprint = cache
            .and_then(|_| compute_ref_fingerprint(&repo_buf, base_branch, integration_branch));
        candidates.push((idx, repo_buf, key, fingerprint));
    }

    if let Some(cache) = cache {
        let guard = cache.entries.lock().unwrap_or_else(|err| err.into_inner());
        for (idx, repo_buf, key, fingerprint) in candidates {
            if let Some(ref fp) = fingerprint
                && let Some(entry) = guard.get(&key)
                && entry.fingerprint == *fp
                && entry.cached_at.elapsed() < MAIN_MERGE_CACHE_TTL
            {
                initiatives[idx].main_merge_status = Some(entry.status);
                continue;
            }
            by_repo
                .entry(key.repo_key.clone())
                .or_insert_with(|| (repo_buf, Vec::new()))
                .1
                .push(PendingProbe {
                    idx,
                    key,
                    fingerprint,
                });
        }
    } else {
        for (idx, repo_buf, key, fingerprint) in candidates {
            by_repo
                .entry(key.repo_key.clone())
                .or_insert_with(|| (repo_buf, Vec::new()))
                .1
                .push(PendingProbe {
                    idx,
                    key,
                    fingerprint,
                });
        }
    }

    if by_repo.is_empty() {
        return;
    }

    let mut updates: Vec<(MergeProbeKey, RefFingerprint, MainMergeStatus)> = Vec::new();
    for (_repo_key, (repo, pending)) in by_repo {
        let Some(refs_output) = run_git_probe(&repo, &["show-ref", "--heads"]) else {
            for item in pending {
                initiatives[item.idx].main_merge_status = Some(MainMergeStatus::Unknown);
                if let Some(fp) = item.fingerprint {
                    updates.push((item.key, fp, MainMergeStatus::Unknown));
                }
            }
            continue;
        };
        if refs_output.code != Some(0) && refs_output.code != Some(1) {
            for item in pending {
                initiatives[item.idx].main_merge_status = Some(MainMergeStatus::Unknown);
                if let Some(fp) = item.fingerprint {
                    updates.push((item.key, fp, MainMergeStatus::Unknown));
                }
            }
            continue;
        }

        let existing_heads: HashSet<String> = refs_output
            .stdout
            .lines()
            .filter_map(|line| {
                let (_, reference) = line.split_once(char::is_whitespace)?;
                reference
                    .trim()
                    .strip_prefix("refs/heads/")
                    .map(str::to_owned)
            })
            .collect();

        let mut merged_into_base: HashMap<String, Option<HashSet<String>>> = HashMap::new();
        for item in &pending {
            let base_branch = &item.key.base_branch;
            if !existing_heads.contains(base_branch) || merged_into_base.contains_key(base_branch)
            {
                continue;
            }
            let merged_flag = format!("--merged=refs/heads/{base_branch}");
            let result = run_git_probe(
                &repo,
                &[
                    "for-each-ref",
                    &merged_flag,
                    "--format=%(refname:short)",
                    "refs/heads",
                ],
            )
            .filter(|output| output.success)
            .map(|output| {
                output
                    .stdout
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect::<HashSet<String>>()
            });
            merged_into_base.insert(base_branch.clone(), result);
        }

        for item in pending {
            let base_branch = item.key.base_branch.as_str();
            let integration_branch = item.key.integration_branch.as_str();

            let status = if !existing_heads.contains(base_branch) {
                MainMergeStatus::Unknown
            } else if existing_heads.contains(integration_branch) {
                match merged_into_base.get(base_branch) {
                    Some(Some(set)) if set.contains(integration_branch) => MainMergeStatus::Merged,
                    Some(Some(_)) => MainMergeStatus::Pending,
                    _ => MainMergeStatus::Unknown,
                }
            } else {
                let base_ref = format!("refs/heads/{base_branch}");
                let log_output = run_git_probe(
                    &repo,
                    &[
                        "log",
                        &base_ref,
                        "--fixed-strings",
                        "--grep",
                        integration_branch,
                        "-n",
                        "1",
                        "--format=%H",
                    ],
                );
                match log_output {
                    Some(output) if output.success && !output.stdout.trim().is_empty() => {
                        MainMergeStatus::Merged
                    }
                    _ => MainMergeStatus::Unknown,
                }
            };
            initiatives[item.idx].main_merge_status = Some(status);
            if let Some(fp) = item.fingerprint {
                updates.push((item.key, fp, status));
            }
        }
    }

    if let Some(cache) = cache
        && !updates.is_empty()
    {
        let now = Instant::now();
        let mut guard = cache.entries.lock().unwrap_or_else(|err| err.into_inner());
        for (key, fingerprint, status) in updates {
            guard.insert(
                key,
                CachedMergeStatus {
                    fingerprint,
                    status,
                    cached_at: now,
                },
            );
        }
    }
}

#[cfg(test)]
mod main_merge_cache_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "agent-hub-{prefix}-{}-{id}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn git(repo: &Path, args: &[&str]) {
        let output = git_command(repo).args(args).output().expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn make_completed_initiative(repo_path: &Path, integration_branch: &str) -> Initiative {
        Initiative {
            id: 1,
            code: "REQ-CACHE".into(),
            title: "cache test".into(),
            repo_path: repo_path.to_string_lossy().into_owned(),
            base_branch: "main".into(),
            integration_branch: integration_branch.into(),
            blueprint_markdown: String::new(),
            blueprint_version: 1,
            blueprint_locked: true,
            status: InitiativeStatus::Completed,
            max_concurrency: 1,
            profile_id: None,
            profile_name: None,
            architect_harness: None,
            delivery_harnesses: None,
            main_merge_status: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn cache_reuses_entry_and_invalidates_on_ref_change_delete_and_repo_removal() {
        let temp = TempDir::new("merge-cache");
        let repo = &temp.0;
        git(repo, &["init", "-b", "main"]);
        git(repo, &["config", "user.email", "test@example.com"]);
        git(repo, &["config", "user.name", "Test"]);
        fs::write(repo.join("a.txt"), "init\n").unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "init"]);
        git(repo, &["checkout", "-b", "hub/REQ-CACHE"]);
        fs::write(repo.join("b.txt"), "feature\n").unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "feature"]);
        git(repo, &["checkout", "main"]);

        let cache = MainMergeProbeCache::new();
        let key = MergeProbeKey {
            repo_key: normalized_path(repo),
            base_branch: "main".into(),
            integration_branch: "hub/REQ-CACHE".into(),
        };

        // First call misses cache and probes Pending.
        let mut init = make_completed_initiative(repo, "hub/REQ-CACHE");
        cache.probe_initiative(&mut init);
        assert_eq!(init.main_merge_status, Some(MainMergeStatus::Pending));
        assert_eq!(cache.cache_len(), 1);
        let first_ts = cache.cached_at(&key).expect("cached timestamp");

        // Second call with identical refs hits the cache (same cached_at).
        init.main_merge_status = None;
        cache.probe_initiative(&mut init);
        assert_eq!(init.main_merge_status, Some(MainMergeStatus::Pending));
        assert_eq!(cache.cached_at(&key), Some(first_ts));

        // Merging updates refs/heads/main -> immediate invalidation to Merged.
        git(
            repo,
            &[
                "merge",
                "--no-ff",
                "hub/REQ-CACHE",
                "-m",
                "Merge branch 'hub/REQ-CACHE' into main",
            ],
        );
        init.main_merge_status = None;
        cache.probe_initiative(&mut init);
        assert_eq!(init.main_merge_status, Some(MainMergeStatus::Merged));
        let merged_ts = cache.cached_at(&key).expect("refreshed timestamp");

        // Deleting integration branch updates refs/heads/hub/REQ-CACHE -> re-probes Merged.
        git(repo, &["branch", "-d", "hub/REQ-CACHE"]);
        init.main_merge_status = None;
        cache.probe_initiative(&mut init);
        assert_eq!(init.main_merge_status, Some(MainMergeStatus::Merged));
        assert!(cache.cached_at(&key).unwrap() >= merged_ts);

        // Removing the repo directory immediately returns Unknown without spawning git.
        drop(temp);
        init.main_merge_status = None;
        cache.probe_initiative(&mut init);
        assert_eq!(init.main_merge_status, Some(MainMergeStatus::Unknown));
    }
}

#[cfg(test)]
mod tail_text_tests {
    use super::tail_text;

    #[test]
    fn tail_text_slices_unicode_on_valid_boundaries() {
        let text = "a中🙂文z";
        assert_eq!(tail_text(text, 5), (text.to_owned(), false));
        assert_eq!(tail_text(text, 8), (text.to_owned(), false));
        assert_eq!(
            tail_text(text, 3),
            ("...[truncated 2 characters]\n🙂文z".to_owned(), true)
        );
        // The retained text always begins at a UTF-8 scalar boundary, and the
        // skipped count is measured in characters rather than bytes.
        for limit in 0..=5 {
            let (tail, truncated) = tail_text(text, limit);
            assert_eq!(truncated, limit < 5, "limit={limit}");
            if truncated {
                let (_, retained) = tail.split_once('\n').expect("truncation marker line");
                assert!(retained.chars().count() <= limit);
                assert!(text.ends_with(retained));
            } else {
                assert_eq!(tail, text);
            }
        }
        assert_eq!(tail_text(text, 0).0, "...[truncated 5 characters]\n");
        assert_eq!(tail_text("", 0), (String::new(), false));
    }
}
