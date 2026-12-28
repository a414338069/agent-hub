#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use agent_hub::*;
use tempfile::TempDir;

#[cfg(windows)]
pub const PASS_VERIFY_CMD: &str = "echo VERIFY-OK & exit /b 0";
#[cfg(not(windows))]
pub const PASS_VERIFY_CMD: &str = "echo VERIFY-OK";

#[cfg(windows)]
pub const FAIL_VERIFY_CMD: &str = "echo VERIFY-FAIL 1>&2 & exit /b 7";
#[cfg(not(windows))]
pub const FAIL_VERIFY_CMD: &str = "echo VERIFY-FAIL >&2; exit 7";

#[cfg(windows)]
pub const LONG_VERIFY_CMD: &str =
    "echo 0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ & exit /b 0";
#[cfg(not(windows))]
pub const LONG_VERIFY_CMD: &str =
    "echo 0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainState {
    pub branch: String,
    pub head: String,
    pub status: String,
    pub diff: String,
    pub cached_diff: String,
}

pub struct GitFixture {
    _temp: TempDir,
    pub root: PathBuf,
    pub repo: PathBuf,
    pub worktree_root: PathBuf,
    pub hub: Hub,
    pub engine: LocalGitEngine,
}

impl GitFixture {
    pub fn new() -> Self {
        Self::build(None)
    }

    pub fn with_limits(limits: GateLimits) -> Self {
        Self::build(Some(limits))
    }

    fn build(limits: Option<GateLimits>) -> Self {
        let temp = tempfile::tempdir().expect("create test temp dir");
        let root = temp.path().to_path_buf();
        let repo = root.join("repo");
        let worktree_root = root.join("worktrees");
        fs::create_dir_all(&repo).expect("create fixture repo");
        fs::create_dir_all(&worktree_root).expect("create fixture worktree root");
        let engine = match limits {
            Some(limits) => LocalGitEngine::with_limits(&worktree_root, limits),
            None => LocalGitEngine::new(&worktree_root),
        };
        let hub =
            Hub::open(root.join("hub.sqlite3"), HubConfig::default()).expect("open fixture hub");
        let fixture = Self {
            _temp: temp,
            root,
            repo,
            worktree_root,
            hub,
            engine,
        };
        fixture.init_repo();
        fixture
    }

    fn init_repo(&self) {
        fs::write(self.repo.join("README.md"), "# fixture repo\n").expect("write README");
        fs::write(self.repo.join("shared.txt"), "base\n").expect("write shared");
        fs::write(self.repo.join(".gitignore"), "ignored.txt\nbuild/\n").expect("write gitignore");
        self.git(&self.repo, &["init", "-b", "main"]);
        self.git(&self.repo, &["config", "user.name", "Agent Hub Test"]);
        self.git(
            &self.repo,
            &["config", "user.email", "agent-hub-test@example.invalid"],
        );
        self.git(&self.repo, &["config", "commit.gpgsign", "false"]);
        self.git(&self.repo, &["config", "core.autocrlf", "false"]);
        self.git(&self.repo, &["add", "-A"]);
        self.git(&self.repo, &["commit", "-m", "initial fixture"]);
    }

    pub fn git_raw(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new("git")
            .current_dir(cwd)
            .arg("-c")
            .arg("core.quotepath=false")
            .arg("--no-pager")
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap_or_else(|error| {
                panic!("failed to start git {args:?} in {}: {error}", cwd.display())
            })
    }

    pub fn git(&self, cwd: &Path, args: &[&str]) -> String {
        let output = self.git_raw(cwd, args);
        assert!(
            output.status.success(),
            "git {args:?} failed in {}\nstdout: {}\nstderr: {}",
            cwd.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    pub fn write_file(&self, cwd: &Path, relative: &str, content: &str) {
        let path = cwd.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create file parent");
        }
        fs::write(&path, content).expect("write fixture file");
    }

    pub fn write_repo_file(&self, relative: &str, content: &str) {
        self.write_file(&self.repo, relative, content);
    }

    pub fn commit_all(&self, cwd: &Path, message: &str) -> String {
        self.git(cwd, &["add", "-A"]);
        self.git(cwd, &["commit", "-m", message]);
        self.git(cwd, &["rev-parse", "HEAD"]).trim().to_owned()
    }

    pub fn create_initiative(&mut self, blueprint: &str) -> Initiative {
        let request = NewInitiative::new(
            "WP-02 真实 Git 集成测试",
            self.repo.to_string_lossy().into_owned(),
            "main",
            blueprint,
        );
        self.hub
            .create_initiative(request)
            .expect("create fixture initiative")
    }

    pub fn create_locked_initiative(&mut self, blueprint: &str) -> Initiative {
        let initiative = self.create_initiative(blueprint);
        self.hub
            .lock_blueprint(initiative.id)
            .expect("lock fixture blueprint")
    }

    pub fn create_packages(
        &mut self,
        initiative_id: i64,
        packages: Vec<NewWorkPackage>,
    ) -> Vec<WorkPackage> {
        self.hub
            .create_work_packages(initiative_id, packages)
            .expect("create fixture packages")
    }

    pub fn create_package(
        &mut self,
        initiative_id: i64,
        code: &str,
        verify_cmd: Option<&str>,
    ) -> WorkPackage {
        let mut package = NewWorkPackage::coded(code, format!("工作包 {code}"));
        package.verify_cmd = verify_cmd.map(str::to_owned);
        self.create_packages(initiative_id, vec![package]).remove(0)
    }

    pub fn main_state(&self) -> MainState {
        MainState {
            branch: self
                .git(&self.repo, &["branch", "--show-current"])
                .trim()
                .to_owned(),
            head: self
                .git(&self.repo, &["rev-parse", "HEAD"])
                .trim()
                .to_owned(),
            status: self.git(
                &self.repo,
                &["status", "--porcelain=v1", "--untracked-files=all"],
            ),
            diff: self.git(&self.repo, &["diff", "--no-ext-diff", "--no-color"]),
            cached_diff: self.git(
                &self.repo,
                &["diff", "--cached", "--no-ext-diff", "--no-color"],
            ),
        }
    }

    pub fn worktrees(&self) -> Vec<PathBuf> {
        self.git(&self.repo, &["worktree", "list", "--porcelain"])
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .map(PathBuf::from)
            .collect()
    }

    pub fn branches(&self) -> Vec<String> {
        self.git(
            &self.repo,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
    }

    pub fn branch_exists(&self, branch: &str) -> bool {
        self.branches().iter().any(|candidate| candidate == branch)
    }

    pub fn temp_branches(&self, initiative: &Initiative) -> Vec<String> {
        let prefix = format!("hub-wp/{}/", initiative.code);
        self.branches()
            .into_iter()
            .filter(|branch| branch.starts_with(&prefix))
            .collect()
    }

    pub fn worktree_path(&self, initiative: &Initiative, work_package_code: &str) -> PathBuf {
        self.worktree_root
            .join(&initiative.code)
            .join(work_package_code)
    }

    pub fn temp_branch(&self, initiative: &Initiative, work_package_code: &str) -> String {
        format!("hub-wp/{}/{}", initiative.code, work_package_code)
    }

    pub fn worktree_exists(&self, path: &Path) -> bool {
        self.worktrees()
            .iter()
            .any(|candidate| path_eq(candidate, path))
    }

    pub fn only_main_worktree_remains(&self) -> bool {
        let worktrees = self.worktrees();
        worktrees.len() == 1 && path_eq(&worktrees[0], &self.repo)
    }

    pub fn git_show(&self, revision: &str, path: &str) -> String {
        self.git(&self.repo, &["show", &format!("{revision}:{path}")])
    }
}

pub fn path_eq(left: &Path, right: &Path) -> bool {
    fn normalized(path: &Path) -> String {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().unwrap_or_default().join(path)
        };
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
    normalized(left) == normalized(right)
}

pub fn package(code: &str, verify_cmd: Option<&str>) -> NewWorkPackage {
    let mut package = NewWorkPackage::coded(code, format!("工作包 {code}"));
    package.verify_cmd = verify_cmd.map(str::to_owned);
    package
}
