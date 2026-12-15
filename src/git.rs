//! Adapter around the `git` binary — gerenuk's second and last impure seam.
//!
//! Like [`crate::tyf::Runner`], everything this module returns is plain data:
//! diff text for [`crate::diff`] to parse, and file contents for
//! [`crate::pysource`]. Nothing downstream spawns a process, so the whole
//! change-classification path is unit-testable without a repository.
//!
//! Shelling out beats a git library here. `git diff -M` rename detection and
//! merge-base resolution are exactly the parts a reimplementation gets subtly
//! wrong, and phase 1 runs them a handful of times per invocation.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{anyhow, bail, Context, Result};

/// Binary name looked up on `PATH` when `GERENUK_GIT` is unset.
pub const DEFAULT_GIT_BIN: &str = "git";

/// Environment variable that overrides which `git` binary is used.
pub const GIT_BIN_ENV: &str = "GERENUK_GIT";

/// Base refs tried in order when `--base` is not given.
pub const DEFAULT_BASES: &[&str] = &["origin/main", "main", "master"];

/// The ref the last-commit scope diffs against.
pub const LAST_COMMIT_BASE: &str = "HEAD~1";

/// The ref the last-commit scope diffs against while a merge is in progress.
pub const MERGE_BASE_REF: &str = "MERGE_HEAD";

/// The ref the last-commit scope diffs against for a commit made on top of a
/// merge commit.
pub const MERGE_COMMIT_BASE: &str = "HEAD";

/// The base a run was diffed against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    /// The ref that was used, e.g. `origin/main`.
    pub name: String,
    /// `merge-base(HEAD, name)`, the commit the diff actually starts from.
    pub merge_base: String,
}

/// A commit to replay, and the base its diff starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replay {
    /// The commit's full sha.
    pub commit: String,
    pub base: Base,
}

/// One completed `git` invocation.
struct GitOutput {
    success: bool,
    /// `ExitStatus`'s own rendering, e.g. `exit status: 128`.
    status: String,
    stdout: String,
    stderr: String,
}

/// Whether a [`Git`] hands its child the repository-local variables a hook
/// exports ([`crate::pytest::LOCAL_GIT_ENV`]: `GIT_DIR`, `GIT_INDEX_FILE`, …).
///
/// Inside a hook they describe the repository being committed. That is what
/// the diff of the hook's own checkout must see — the hook's index is the
/// commit being made — so [`Git::discover`] inherits them. Aimed at any other
/// checkout they are wrong: a relative `GIT_INDEX_FILE` cannot be opened from
/// a worktree, and an absolute `GIT_DIR` points every command back at the
/// user's checkout. Those calls isolate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvPolicy {
    Inherit,
    Isolate,
}

/// Runs `git` inside one repository.
#[derive(Debug, Clone)]
pub struct Git {
    bin: PathBuf,
    repo: PathBuf,
    env: EnvPolicy,
}

impl Git {
    /// Resolve the `git` binary and bind it to `repo`, inheriting whatever
    /// repository-local git variables gerenuk was started with.
    pub fn discover(repo: impl Into<PathBuf>) -> Result<Self> {
        let bin = match std::env::var_os(GIT_BIN_ENV) {
            Some(explicit) => PathBuf::from(explicit),
            None => which::which(DEFAULT_GIT_BIN)
                .with_context(|| format!("`{DEFAULT_GIT_BIN}` not found on PATH"))?,
        };
        Ok(Self { bin, repo: repo.into(), env: EnvPolicy::Inherit })
    }

    /// The same binary, bound to a different directory of the same checkout.
    ///
    /// Cheaper than a second [`Self::discover`], which would re-scan `PATH`.
    /// The environment policy carries over; a different checkout wants
    /// [`Self::isolated`].
    #[must_use]
    pub fn rebind(&self, repo: impl Into<PathBuf>) -> Self {
        Self { bin: self.bin.clone(), repo: repo.into(), env: self.env }
    }

    /// The same binary, bound to `repo`, and never handing git the
    /// repository-local variables gerenuk was started with: for a checkout
    /// that is not the one a hook was run for.
    #[must_use]
    pub fn isolated(&self, repo: impl Into<PathBuf>) -> Self {
        Self { bin: self.bin.clone(), repo: repo.into(), env: EnvPolicy::Isolate }
    }

    /// Run `git <args>` in the repository and return stdout.
    ///
    /// This and [`Self::try_run`] are the only ways into [`Self::output`],
    /// which is the one place outside [`crate::tyf`] that spawns a process.
    /// A non-zero exit is an error carrying git's stderr.
    pub fn run<I, S>(&self, args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let out = self.output(args)?;
        if !out.success {
            bail!("`git` {} — {}", out.status, out.stderr.trim());
        }
        Ok(out.stdout)
    }

    /// Like [`Self::run`], but a non-zero exit yields `None` instead of an error.
    ///
    /// Used for the "does this ref exist?" and "did this path exist then?"
    /// questions, where failure is an answer rather than a fault.
    pub fn try_run<I, S>(&self, args: I) -> Result<Option<String>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let out = self.output(args)?;
        Ok(out.success.then_some(out.stdout))
    }

    /// Spawn `git` and collect the whole result.
    fn output<I, S>(&self, args: I) -> Result<GitOutput>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut cmd = Command::new(&self.bin);
        // `core.quotePath=false` keeps non-ASCII paths literal instead of
        // C-escaped, so the diff parser never has to unescape.
        cmd.current_dir(&self.repo).arg("-c").arg("core.quotePath=false").args(args);
        if self.env == EnvPolicy::Isolate {
            for name in crate::pytest::LOCAL_GIT_ENV {
                cmd.env_remove(name);
            }
        }

        let output =
            cmd.output().with_context(|| format!("failed to spawn `{}`", self.bin.display()))?;

        Ok(GitOutput {
            success: output.status.success(),
            status: output.status.to_string(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// Absolute path of the repository's top level.
    pub fn top_level(&self) -> Result<PathBuf> {
        let out = self
            .run(["rev-parse", "--show-toplevel"])
            .with_context(|| format!("{} is not inside a git repository", self.repo.display()))?;
        Ok(PathBuf::from(out.trim()))
    }

    /// Pick a base ref and compute `merge-base(HEAD, base)`.
    ///
    /// An explicit `--base` is used as given and its absence is an error; with
    /// no `--base`, [`DEFAULT_BASES`] are tried in order.
    pub fn resolve_base(&self, explicit: Option<&str>) -> Result<Base> {
        let candidates: Vec<&str> = explicit.map_or_else(|| DEFAULT_BASES.to_vec(), |e| vec![e]);

        for candidate in &candidates {
            if !self.rev_exists(candidate)? {
                continue;
            }
            let merge_base = self
                .run(["merge-base", "HEAD", candidate])
                .with_context(|| format!("no common ancestor between HEAD and `{candidate}`"))?;
            return Ok(Base {
                name: (*candidate).to_string(),
                merge_base: merge_base.trim().into(),
            });
        }

        bail!(
            "no usable base ref (tried {}). Pass --base with a ref that exists.",
            candidates.join(", ")
        )
    }

    /// The base for the last commit alone: `HEAD~1`, HEAD's first parent.
    ///
    /// The working tree is still what gets diffed, so uncommitted work counts
    /// too — in a pre-commit hook that is the commit being made. A root commit
    /// has no parent, and then the [`DEFAULT_BASES`] chain answers instead,
    /// which is what gerenuk did before this scope existed.
    ///
    /// While a merge is in progress the commit being made is the merge, and
    /// `HEAD~1` would also count everything the incoming side brings. That
    /// side was checked where it was made, so the diff starts at `MERGE_HEAD`
    /// itself — not a merge base — and holds this side's work plus any
    /// conflict resolution (ADR 0027).
    ///
    /// Once the merge is committed, `HEAD~1` is this side from before it, so
    /// the next commit's diff would hold the incoming side again. The merge
    /// was checked by its own hook, so a commit made on top of it is diffed
    /// from `HEAD` (ADR 0028).
    pub fn resolve_last_commit(&self) -> Result<Base> {
        if let Some(incoming) = self.commit_sha(MERGE_BASE_REF)? {
            return Ok(Base { name: MERGE_BASE_REF.to_string(), merge_base: incoming });
        }
        if let Some(merge) = self.merge_being_built_on()? {
            return Ok(Base { name: MERGE_COMMIT_BASE.to_string(), merge_base: merge });
        }
        match self.commit_sha(LAST_COMMIT_BASE)? {
            Some(parent) => Ok(Base { name: LAST_COMMIT_BASE.to_string(), merge_base: parent }),
            None => self.resolve_base(None).map_err(|_| {
                anyhow!(
                    "no usable base ref: {LAST_COMMIT_BASE} was tried first and does not exist, \
                     because HEAD is a root commit; the branch chain ({}) has no ref either. \
                     Pass --base with a ref that exists.",
                    DEFAULT_BASES.join(", ")
                )
            }),
        }
    }

    /// `HEAD`'s sha when it is a merge commit with tracked changes on top of
    /// it: a commit being made after a merge.
    ///
    /// A clean tree answers `None` — from `HEAD` its diff would be empty, and
    /// an empty diff selects nothing. Untracked files do not count either: a
    /// stray artifact in a CI checkout is not a commit being made.
    fn merge_being_built_on(&self) -> Result<Option<String>> {
        if self.commit_sha("HEAD^2")?.is_none() || self.differs_from("HEAD")?.is_empty() {
            return Ok(None);
        }
        self.commit_sha("HEAD")
    }

    /// Whether `HEAD` names a branch that has no commit yet.
    ///
    /// Both halves matter: `symbolic-ref` succeeds when `HEAD`
    /// is a branch name, and `rev-parse` then fails only if that branch is
    /// unborn. A detached or corrupt `HEAD` fails the first and is not unborn.
    pub fn head_is_unborn(&self) -> Result<bool> {
        if self.try_run(["symbolic-ref", "-q", "HEAD"])?.is_none() {
            return Ok(false);
        }
        Ok(!self.rev_exists("HEAD")?)
    }

    /// Resolve `commit` for a replay, and the base its diff starts from.
    ///
    /// With no `explicit` base that is the commit's first parent, so only the
    /// commit's own change is replayed. With one it is `merge-base(commit,
    /// explicit)` — what a hook on a branch forked from `explicit` saw.
    pub fn resolve_commit(&self, commit: &str, explicit: Option<&str>) -> Result<Replay> {
        let sha = self
            .commit_sha(commit)?
            .with_context(|| format!("`{commit}` does not name a commit in this repository"))?;

        let base = if let Some(name) = explicit {
            if !self.rev_exists(name)? {
                bail!("no usable base ref (tried {name}). Pass --base with a ref that exists.");
            }
            let merge_base = self
                .run(["merge-base", sha.as_str(), name])
                .with_context(|| format!("no common ancestor between `{commit}` and `{name}`"))?;
            Base { name: name.to_string(), merge_base: merge_base.trim().into() }
        } else {
            let parent = self.commit_sha(&format!("{sha}^1"))?.with_context(|| {
                format!("`{commit}` has no parent to diff against; pass --base")
            })?;
            Base { name: format!("{commit}^"), merge_base: parent }
        };
        Ok(Replay { commit: sha, base })
    }

    /// The full sha `rev` names, or `None` when it names no commit.
    fn commit_sha(&self, rev: &str) -> Result<Option<String>> {
        let spec = format!("{rev}^{{commit}}");
        Ok(self
            .try_run(["rev-parse", "--verify", "--quiet", &spec])?
            .map(|out| out.trim().to_string()))
    }

    /// Tracked paths whose working-tree contents differ from `commit`'s tree.
    ///
    /// Empty means the checkout *is* that commit as far as any diff can tell,
    /// whatever `HEAD` says. Untracked files are in neither tree.
    pub fn differs_from(&self, commit: &str) -> Result<Vec<PathBuf>> {
        self.paths(
            ["diff", "--name-only", "-z", "--no-ext-diff", "--no-textconv", commit, "--"],
            "could not compare the working tree with a commit",
        )
    }

    /// Check `commit` out into the worktree gerenuk keeps for replays, and
    /// return its path.
    ///
    /// The worktree lives at `<git-common-dir>/gerenuk/replay` and is kept
    /// between runs: the first replay pays for a full checkout, a later one
    /// only rewrites the files that differ. Its HEAD is detached, so no branch
    /// is touched, and untracked files left by an earlier replay are removed
    /// (ignored ones — a `.venv`, caches — are kept). A directory there that
    /// is not a worktree of this repository is an error, never overwritten.
    ///
    /// Everything past locating the git directory runs [`Self::isolated`]:
    /// inside a hook, `worktree add` hands its own checkout child the hook's
    /// `GIT_INDEX_FILE`, and a checkout in the worktree would follow an
    /// exported `GIT_DIR` back into the user's checkout.
    pub fn replay_worktree(&self, commit: &str) -> Result<PathBuf> {
        let common = self
            .run(["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .context("could not locate the repository's git directory")?;
        let dir = PathBuf::from(common.trim()).join("gerenuk").join("replay");
        let main = self.isolated(&self.repo);

        if main.is_worktree(&dir)? {
            let worktree = self.isolated(&dir);
            worktree
                .run(["checkout", "--quiet", "--detach", "--force", commit])
                .with_context(|| format!("could not check {commit} out in {}", dir.display()))?;
            worktree
                .run(["clean", "-d", "--force", "--quiet"])
                .with_context(|| format!("could not clean {}", dir.display()))?;
            return Ok(dir);
        }

        // A registration whose directory was deleted would block the add.
        main.run(["worktree", "prune"]).context("could not prune stale worktrees")?;
        if dir.exists() {
            bail!(
                "{} exists and is not a worktree of this repository; remove it and replay again",
                dir.display()
            );
        }
        main.run([
            OsStr::new("worktree"),
            OsStr::new("add"),
            OsStr::new("--quiet"),
            OsStr::new("--detach"),
            dir.as_os_str(),
            OsStr::new(commit),
        ])
        .with_context(|| {
            format!("could not create a worktree for {commit} at {}", dir.display())
        })?;
        Ok(dir)
    }

    /// Whether `dir` exists and is a registered worktree of this repository.
    fn is_worktree(&self, dir: &Path) -> Result<bool> {
        let Ok(dir) = dir.canonicalize() else {
            return Ok(false);
        };
        let listed =
            self.run(["worktree", "list", "--porcelain"]).context("could not list worktrees")?;
        Ok(listed
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .any(|path| Path::new(path).canonicalize().is_ok_and(|path| path == dir)))
    }

    /// Whether `rev` resolves to a commit.
    fn rev_exists(&self, rev: &str) -> Result<bool> {
        let spec = format!("{rev}^{{commit}}");
        Ok(self.try_run(["rev-parse", "--verify", "--quiet", &spec])?.is_some())
    }

    /// The whole `merge_base`-to-working-tree diff, with no context lines.
    ///
    /// No `--cached`, no second revision: this is staged *and* unstaged work,
    /// which is what phase 1 asked for. The prefixes are pinned so user
    /// configuration cannot change what [`crate::diff`] has to parse.
    pub fn diff(&self, merge_base: &str) -> Result<String> {
        self.run([
            "diff",
            "-U0",
            "--no-color",
            // `diff.external` (difftastic and friends) replaces git's diff
            // generator outright, and a `.gitattributes` textconv filter
            // renumbers every line. Both would be silent: an empty or
            // misattributed report with exit code 0.
            "--no-ext-diff",
            "--no-textconv",
            "-M",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            merge_base,
            "--",
        ])
        .context("could not diff the working tree against the merge base")
    }

    /// Files git is not tracking and is not ignoring.
    ///
    /// `git diff` cannot see these, but a brand-new module that has not been
    /// staged yet is the most common thing a pre-commit hook meets.
    pub fn untracked(&self) -> Result<Vec<PathBuf>> {
        self.paths(
            ["ls-files", "--others", "--exclude-standard", "-z"],
            "could not list untracked files",
        )
    }

    /// Every path git tracks, repository-relative.
    ///
    /// Used to enumerate the workspace's Python files for the textual scans:
    /// `.gitignore` already encodes which directories are not worth reading
    /// (`.venv`, `node_modules`, vendored trees), correctly and per project.
    pub fn ls_files(&self) -> Result<Vec<PathBuf>> {
        self.paths(["ls-files", "-z"], "could not list tracked files")
    }

    /// Run a `-z` listing command and split its NUL-separated paths.
    fn paths<const N: usize>(
        &self,
        args: [&str; N],
        context: &'static str,
    ) -> Result<Vec<PathBuf>> {
        let out = self.run(args).context(context)?;
        Ok(out.split('\0').filter(|s| !s.is_empty()).map(PathBuf::from).collect())
    }

    /// Contents of `path` at `rev`, or `None` if it did not exist there.
    pub fn show(&self, rev: &str, path: &Path) -> Result<Option<String>> {
        let spec = format!("{rev}:{}", path.display());
        self.try_run(["show", &spec])
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        reason = "these tests drive a real git binary; a failed setup step should abort loudly"
    )]

    use tempfile::TempDir;

    use super::*;

    /// The test suite also runs inside this repository's own pre-commit hook,
    /// where `GIT_INDEX_FILE` and friends point at the outer repository and
    /// would hijack every git a test spawns, including gerenuk's own. Dropped
    /// once, before the first repository is made.
    fn drop_hook_git_env() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            for name in crate::pytest::LOCAL_GIT_ENV {
                std::env::remove_var(name);
            }
        });
    }

    /// A throwaway repository, isolated from the developer's git configuration.
    struct TestRepo {
        dir: TempDir,
    }

    impl TestRepo {
        fn new() -> Self {
            drop_hook_git_env();
            let repo = Self { dir: TempDir::new().expect("temp dir") };
            repo.git(&["init", "--initial-branch=main"]);
            repo.git(&["config", "user.email", "test@example.com"]);
            repo.git(&["config", "user.name", "Test"]);
            repo
        }

        fn path(&self) -> &Path {
            self.dir.path()
        }

        fn git(&self, args: &[&str]) -> String {
            let output = Command::new("git")
                .current_dir(self.path())
                // Ignore the developer's global config: signing keys, hooks and
                // a different default branch would all break these tests.
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .args(args)
                .output()
                .expect("git should be on PATH for the test suite");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).into_owned()
        }

        fn write(&self, rel: &str, body: &str) {
            let path = self.path().join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create parent dir");
            }
            std::fs::write(path, body).expect("write file");
        }

        fn commit(&self, message: &str) {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-m", message]);
        }

        fn gerenuk_git(&self) -> Git {
            Git::discover(self.path()).expect("git should be discoverable")
        }
    }

    #[test]
    fn the_default_bases_are_tried_in_order() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");

        let base = repo.gerenuk_git().resolve_base(None).expect("`main` exists");
        assert_eq!(base.name, "main", "origin/main is absent, so `main` wins");
        assert_eq!(
            base.merge_base.len(),
            40,
            "a full sha should come back, got {}",
            base.merge_base
        );
    }

    #[test]
    fn the_last_commit_is_diffed_from_heads_parent() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("first");
        let parent = repo.git(&["rev-parse", "HEAD"]);
        repo.write("a.py", "x = 2\n");
        repo.commit("second");

        let base = repo.gerenuk_git().resolve_last_commit().expect("HEAD has a parent");
        assert_eq!(base.name, "HEAD~1", "the report names the ref it diffed against");
        assert_eq!(base.merge_base, parent.trim(), "the diff starts at HEAD's first parent");
    }

    /// `feature` merged `main` and committed the merge: `HEAD` has two parents.
    fn merged_main_into_a_branch() -> TestRepo {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");
        repo.git(&["checkout", "-b", "feature"]);
        repo.write("a.py", "x = 2\n");
        repo.commit("feature work");
        repo.git(&["checkout", "main"]);
        repo.write("b.py", "y = 1\n");
        repo.commit("main moves on");
        repo.git(&["checkout", "feature"]);
        repo.git(&["merge", "--no-ff", "-m", "merge main", "main"]);
        repo
    }

    #[test]
    fn a_commit_on_top_of_a_merge_is_diffed_from_the_merge() {
        // HEAD~1 is the branch before the merge, so the diff from it holds
        // everything the merge brought in as well as the edit being committed.
        let repo = merged_main_into_a_branch();
        let merge = repo.git(&["rev-parse", "HEAD"]);
        repo.write("a.py", "x = 3\n");

        let base = repo.gerenuk_git().resolve_last_commit().expect("HEAD exists");
        assert_eq!(base.name, "HEAD", "the report names the ref it diffed against");
        assert_eq!(base.merge_base, merge.trim(), "the diff starts at the merge commit");
    }

    #[test]
    fn a_staged_change_on_top_of_a_merge_is_diffed_from_the_merge() {
        let repo = merged_main_into_a_branch();
        repo.write("c.py", "z = 1\n");
        repo.git(&["add", "c.py"]);

        let base = repo.gerenuk_git().resolve_last_commit().expect("HEAD exists");
        assert_eq!(base.name, "HEAD", "a new file in the index is a commit being made");
    }

    #[test]
    fn a_clean_merge_commit_is_diffed_from_its_first_parent() {
        // Pre-push, CI, by hand: from HEAD the diff would be empty, and an
        // empty diff selects nothing and exits 0.
        let repo = merged_main_into_a_branch();

        let base = repo.gerenuk_git().resolve_last_commit().expect("HEAD has a parent");
        assert_eq!(base.name, "HEAD~1", "a clean tree is never diffed from HEAD");
    }

    #[test]
    fn an_untracked_file_alone_does_not_move_the_base_to_the_merge() {
        // A stray artifact in a CI checkout must not hide the merge's content.
        let repo = merged_main_into_a_branch();
        repo.write("scratch.py", "z = 1\n");

        let base = repo.gerenuk_git().resolve_last_commit().expect("HEAD has a parent");
        assert_eq!(base.name, "HEAD~1", "only a tracked change says a commit is being made");
    }

    #[test]
    fn a_merge_in_progress_on_top_of_a_merge_starts_at_the_incoming_side() {
        let repo = merged_main_into_a_branch();
        repo.git(&["checkout", "main"]);
        repo.write("d.py", "w = 1\n");
        repo.commit("main moves on again");
        repo.git(&["checkout", "feature"]);
        repo.git(&["merge", "--no-commit", "--no-ff", "main"]);

        let base = repo.gerenuk_git().resolve_last_commit().expect("MERGE_HEAD exists");
        assert_eq!(base.name, "MERGE_HEAD", "the merge being made wins over the one made");
    }

    #[test]
    fn a_root_commit_falls_back_to_the_default_chain() {
        // No parent to diff from: the branch chain is what gerenuk did before
        // the last-commit scope existed, so a fresh repository is no worse off.
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");

        let base = repo.gerenuk_git().resolve_last_commit().expect("`main` exists");
        assert_eq!(base.name, "main", "the default chain answers instead");
    }

    #[test]
    fn head_is_unborn_right_after_init() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.git(&["add", "-A"]);
        assert!(repo.gerenuk_git().head_is_unborn().expect("asks git"));
    }

    #[test]
    fn head_is_not_unborn_after_a_commit() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");
        assert!(!repo.gerenuk_git().head_is_unborn().expect("asks git"));
    }

    #[test]
    fn a_detached_head_is_not_unborn() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");
        repo.git(&["checkout", "--detach", "HEAD"]);
        assert!(!repo.gerenuk_git().head_is_unborn().expect("asks git"));
    }

    #[test]
    fn a_root_commit_with_no_chain_names_head_parent() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");
        repo.git(&["branch", "-m", "main", "trunk"]);

        let err = repo.gerenuk_git().resolve_last_commit().expect_err("nothing to diff from");
        let msg = err.to_string();
        assert!(msg.contains("HEAD~1"), "names the ref tried first: {msg}");
        assert!(msg.contains("root commit"), "says why it is missing: {msg}");
        assert!(msg.contains("origin/main, main, master"), "names the chain: {msg}");
    }

    #[test]
    fn the_branch_chain_error_is_unchanged() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");
        repo.git(&["branch", "-m", "main", "trunk"]);

        let err = repo.gerenuk_git().resolve_base(None).expect_err("no chain ref");
        assert_eq!(
            err.to_string(),
            "no usable base ref (tried origin/main, main, master). Pass --base with a ref that exists."
        );
    }

    #[test]
    fn a_missing_explicit_base_message_is_exact() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");

        let err = repo.gerenuk_git().resolve_base(Some("nope")).expect_err("missing");
        assert_eq!(
            err.to_string(),
            "no usable base ref (tried nope). Pass --base with a ref that exists."
        );
    }

    #[test]
    fn master_is_the_last_resort() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");
        repo.git(&["branch", "-m", "main", "master"]);

        let base = repo.gerenuk_git().resolve_base(None).expect("`master` exists");
        assert_eq!(base.name, "master", "the fallback chain reaches master");
    }

    #[test]
    fn an_explicit_base_is_used_verbatim() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");
        repo.git(&["branch", "release"]);

        let base = repo.gerenuk_git().resolve_base(Some("release")).expect("`release` exists");
        assert_eq!(base.name, "release", "--base overrides the default chain");
    }

    #[test]
    fn a_missing_explicit_base_names_what_was_tried() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");

        let err = repo
            .gerenuk_git()
            .resolve_base(Some("origin/nope"))
            .expect_err("a missing base must not fall back silently");
        assert!(
            err.to_string().contains("origin/nope"),
            "the error should name the ref that was asked for, got: {err}"
        );
    }

    #[test]
    fn the_merge_base_is_the_fork_point_not_the_branch_tip() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");
        let fork = repo.git(&["rev-parse", "HEAD"]).trim().to_string();

        repo.git(&["checkout", "-b", "feature"]);
        repo.write("a.py", "x = 2\n");
        repo.commit("feature work");

        repo.git(&["checkout", "main"]);
        repo.write("b.py", "y = 1\n");
        repo.commit("main moves on");
        repo.git(&["checkout", "feature"]);

        let base = repo.gerenuk_git().resolve_base(Some("main")).expect("main exists");
        assert_eq!(
            base.merge_base, fork,
            "diverged branches must diff from the fork point, or main's own work shows up"
        );
    }

    #[test]
    fn the_diff_covers_staged_and_unstaged_work_together() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.write("b.py", "y = 1\n");
        repo.commit("base");

        repo.write("a.py", "x = 2\n");
        repo.git(&["add", "a.py"]);
        repo.write("b.py", "y = 2\n");

        let git = repo.gerenuk_git();
        let base = git.resolve_base(None).expect("main exists");
        let text = git.diff(&base.merge_base).expect("diff runs");

        assert!(text.contains("a/a.py"), "the staged change must appear:\n{text}");
        assert!(text.contains("a/b.py"), "the unstaged change must appear too:\n{text}");
        assert!(text.contains("@@ -1 +1 @@"), "-U0 should give exact single-line hunks:\n{text}");
    }

    #[test]
    fn untracked_files_are_listed_but_ignored_ones_are_not() {
        let repo = TestRepo::new();
        repo.write(".gitignore", "ignored.py\n");
        repo.commit("base");
        repo.write("fresh.py", "def f(): pass\n");
        repo.write("ignored.py", "def g(): pass\n");

        let untracked = repo.gerenuk_git().untracked().expect("ls-files runs");
        assert_eq!(
            untracked,
            vec![PathBuf::from("fresh.py")],
            "--exclude-standard must honour .gitignore"
        );
    }

    #[test]
    fn ls_files_lists_tracked_paths_and_skips_ignored_ones() {
        let repo = TestRepo::new();
        repo.write(".gitignore", "build/\n");
        repo.write("pkg/mod.py", "x = 1\n");
        repo.write("build/generated.py", "y = 1\n");
        repo.commit("base");

        let tracked = repo.gerenuk_git().ls_files().expect("ls-files runs");
        assert!(tracked.contains(&PathBuf::from("pkg/mod.py")), "tracked source is listed");
        assert!(
            !tracked.contains(&PathBuf::from("build/generated.py")),
            "an ignored file was never added, so it is not tracked either: {tracked:?}"
        );
    }

    #[test]
    fn show_returns_the_old_contents_of_a_deleted_file() {
        let repo = TestRepo::new();
        repo.write("gone.py", "def f():\n    return 1\n");
        repo.commit("base");
        std::fs::remove_file(repo.path().join("gone.py")).expect("delete the file");

        let git = repo.gerenuk_git();
        let base = git.resolve_base(None).expect("main exists");
        let body = git.show(&base.merge_base, Path::new("gone.py")).expect("show runs");
        assert_eq!(
            body.as_deref(),
            Some("def f():\n    return 1\n"),
            "deletion analysis reads the old blob, so this is the load-bearing call"
        );
    }

    #[test]
    fn show_returns_none_for_a_path_that_did_not_exist() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");

        let git = repo.gerenuk_git();
        let base = git.resolve_base(None).expect("main exists");
        assert_eq!(
            git.show(&base.merge_base, Path::new("added_later.py")).expect("show runs"),
            None,
            "an added file has no old blob, and that is not an error"
        );
    }

    #[test]
    fn top_level_finds_the_repository_root_from_a_subdirectory() {
        let repo = TestRepo::new();
        repo.write("pkg/mod.py", "x = 1\n");
        repo.commit("base");

        let git = Git::discover(repo.path().join("pkg")).expect("git discoverable");
        let top = git.top_level().expect("we are inside a repository");
        assert_eq!(
            std::fs::canonicalize(top).expect("canonicalize"),
            std::fs::canonicalize(repo.path()).expect("canonicalize"),
            "the root is the repo, not the subdirectory we started in"
        );
    }

    #[test]
    fn a_directory_outside_any_repository_is_an_error() {
        let tmp = TempDir::new().expect("temp dir");
        let git = Git::discover(tmp.path()).expect("git discoverable");

        match git.top_level() {
            // Some images have a git-tracked /tmp. Say so rather than passing
            // silently, or this test quietly stops covering anything.
            Ok(root) => {
                eprintln!("SKIPPED: the temp dir is inside a repository at {}", root.display());
            }
            Err(err) => assert!(
                err.to_string().contains("not inside a git repository"),
                "the error should say what is wrong, got: {err}"
            ),
        }
    }

    /// `base` then `feature` on top of it; returns their full shas.
    fn two_commits(repo: &TestRepo) -> (String, String) {
        repo.write("a.py", "x = 1\n");
        repo.commit("base");
        let base = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
        repo.write("a.py", "x = 2\n");
        repo.commit("feature");
        let feature = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
        (base, feature)
    }

    #[test]
    fn a_replayed_commit_diffs_against_its_parent_by_default() {
        let repo = TestRepo::new();
        let (parent, feature) = two_commits(&repo);

        let replay = repo.gerenuk_git().resolve_commit("HEAD", None).expect("HEAD has a parent");
        assert_eq!(replay.commit, feature, "the commit is resolved to a full sha");
        assert_eq!(replay.base.merge_base, parent, "only the commit's own change is replayed");
        assert_eq!(replay.base.name, "HEAD^", "the base is named after what was asked for");
    }

    #[test]
    fn a_replayed_commit_with_a_base_diffs_from_the_fork_point() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("base");
        let fork = repo.git(&["rev-parse", "HEAD"]).trim().to_string();
        repo.git(&["checkout", "-b", "feature"]);
        repo.write("a.py", "x = 2\n");
        repo.commit("one");
        repo.write("a.py", "x = 3\n");
        repo.commit("two");
        repo.git(&["checkout", "main"]);
        repo.write("b.py", "y = 1\n");
        repo.commit("main moves on");

        let replay =
            repo.gerenuk_git().resolve_commit("feature", Some("main")).expect("both exist");
        assert_eq!(
            replay.base.merge_base, fork,
            "what a hook on the branch saw: everything since the fork, not main's tip"
        );
        assert_eq!(replay.base.name, "main");
    }

    #[test]
    fn a_root_commit_cannot_be_replayed_without_a_base() {
        let repo = TestRepo::new();
        repo.write("a.py", "x = 1\n");
        repo.commit("root");

        let err = repo.gerenuk_git().resolve_commit("HEAD", None).expect_err("no parent");
        assert!(err.to_string().contains("no parent"), "got: {err}");
    }

    #[test]
    fn an_unknown_commit_is_named_in_the_error() {
        let repo = TestRepo::new();
        two_commits(&repo);

        let err = repo.gerenuk_git().resolve_commit("deadbeef", None).expect_err("unknown");
        assert!(err.to_string().contains("deadbeef"), "got: {err}");
    }

    #[test]
    fn the_checkout_matches_the_commit_it_was_built_from() {
        let repo = TestRepo::new();
        let (parent, feature) = two_commits(&repo);
        let git = repo.gerenuk_git();
        repo.write("untracked.py", "z = 1\n");

        assert!(
            git.differs_from(&feature).expect("diffable").is_empty(),
            "an untracked file is not part of either tree"
        );
        assert_eq!(git.differs_from(&parent).expect("diffable"), vec![PathBuf::from("a.py")]);

        repo.write("a.py", "x = 9\n");
        assert_eq!(
            git.differs_from(&feature).expect("diffable"),
            vec![PathBuf::from("a.py")],
            "an uncommitted edit to a tracked file is a mismatch"
        );
    }

    /// The commit `dir` has checked out.
    fn head_of(repo: &TestRepo, dir: &Path) -> String {
        repo.git(&["-C", &dir.display().to_string(), "rev-parse", "HEAD"]).trim().to_string()
    }

    #[test]
    fn a_replay_worktree_checks_the_commit_out_and_leaves_the_checkout_alone() {
        let repo = TestRepo::new();
        let (parent, feature) = two_commits(&repo);
        repo.write("a.py", "x = 9\n");

        let dir = repo.gerenuk_git().replay_worktree(&parent).expect("a worktree is made");

        assert_eq!(head_of(&repo, &dir), parent, "the worktree is at the commit");
        assert_eq!(std::fs::read_to_string(dir.join("a.py")).expect("checked out"), "x = 1\n");
        assert_eq!(head_of(&repo, repo.path()), feature, "HEAD does not move");
        assert_eq!(
            std::fs::read_to_string(repo.path().join("a.py")).expect("still there"),
            "x = 9\n",
            "an uncommitted edit survives"
        );
        assert!(
            repo.git(&["status", "--porcelain"]).lines().all(|line| line == " M a.py"),
            "the worktree is invisible to the checkout's status"
        );
    }

    #[test]
    fn a_replay_worktree_is_reused_and_cleaned_for_the_next_commit() {
        let repo = TestRepo::new();
        let (parent, feature) = two_commits(&repo);
        let git = repo.gerenuk_git();

        let first = git.replay_worktree(&parent).expect("a worktree is made");
        std::fs::write(first.join("stray.py"), "y = 1\n").expect("write");
        std::fs::write(first.join("a.py"), "x = 7\n").expect("write");
        let second = git.replay_worktree(&feature).expect("the worktree moves");

        assert_eq!(first, second, "one worktree, reused");
        assert_eq!(head_of(&repo, &second), feature);
        assert!(git.rebind(&second).differs_from(&feature).expect("diffable").is_empty());
        assert!(!second.join("stray.py").exists(), "an untracked leftover is removed");
        let worktrees = repo.git(&["worktree", "list", "--porcelain"]);
        assert_eq!(worktrees.matches("worktree ").count(), 2, "got:\n{worktrees}");
    }

    #[test]
    fn a_replay_worktree_whose_directory_was_deleted_is_made_again() {
        let repo = TestRepo::new();
        let (parent, _) = two_commits(&repo);
        let git = repo.gerenuk_git();

        let dir = git.replay_worktree(&parent).expect("a worktree is made");
        std::fs::remove_dir_all(&dir).expect("delete it");
        let again = git.replay_worktree(&parent).expect("a stale registration is pruned");
        assert_eq!(head_of(&repo, &again), parent);
    }

    #[test]
    fn a_directory_that_is_not_the_replay_worktree_is_never_overwritten() {
        let repo = TestRepo::new();
        let (parent, _) = two_commits(&repo);
        let git = repo.gerenuk_git();
        let dir = git.replay_worktree(&parent).expect("a worktree is made");
        repo.git(&["worktree", "remove", "--force", &dir.display().to_string()]);
        std::fs::create_dir_all(&dir).expect("recreate");
        std::fs::write(dir.join("precious.txt"), "keep\n").expect("write");

        let err = git.replay_worktree(&parent).expect_err("someone else's directory");
        assert!(err.to_string().contains(&dir.display().to_string()), "names it: {err}");
        assert!(dir.join("precious.txt").exists(), "and leaves it alone");
    }
}
