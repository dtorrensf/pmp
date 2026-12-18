// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Isolated Git worktrees for agent runs (C22).
//!
//! Every run works on its own branch and worktree, created by PMP from the
//! checkout's HEAD before the agent starts. The checkout the user works in is
//! never written by the agent, and the work of a finished run stays in its
//! branch for review: nothing here merges or deletes it on its own.
//!
//! The module only shells out to `git` and owns the rules that depend on Git
//! (clean checkout, unique names, what counts as pristine). It holds no
//! persisted state; [`crate::application::runs`] stores the metadata.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::domain::agent_run::{CleanupState, RunWorkspace};
use crate::domain::error::AppError;

/// Name of the branch of one run. The run id keeps it unique; the task id
/// makes it readable in `git branch`.
pub fn branch_name(task_id: i64, run_id: i64) -> String {
    format!("pmp/task-{task_id}-run-{run_id}")
}

/// Directory name of one run's worktree under the managed worktrees root.
pub fn worktree_dir_name(run_id: i64) -> String {
    format!("run-{run_id}")
}

/// A worktree created for a run, before its metadata is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    /// Checkout the worktree was created from.
    pub repository_path: PathBuf,
    /// Worktree directory the agent runs in.
    pub path: PathBuf,
    pub branch: String,
    /// Commit the branch starts from.
    pub base_commit: String,
}

impl Workspace {
    /// The metadata stored in `agent_runs`, in the `active` state.
    pub fn record(&self) -> RunWorkspace {
        RunWorkspace {
            repository_path: self.repository_path.display().to_string(),
            path: self.path.display().to_string(),
            branch: self.branch.clone(),
            base_commit: self.base_commit.clone(),
            state: CleanupState::Active,
        }
    }
}

/// Runs `git -C <dir> <args>` and returns its trimmed stdout.
fn git(dir: &Path, args: &[&str]) -> Result<String, GitError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|error| GitError::Missing(error.to_string()))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string())
    } else {
        Err(GitError::Failed(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ))
    }
}

/// Why a `git` call did not succeed.
#[derive(Debug)]
enum GitError {
    /// The `git` executable could not be started.
    Missing(String),
    /// `git` ran and reported an error on stderr.
    Failed(String),
}

impl GitError {
    fn into_app_error(self, action: &str) -> AppError {
        match self {
            Self::Missing(detail) => AppError::Validation(format!(
                "git is required to run agents in isolated worktrees, but it could not be started ({detail}); install git and try again"
            )),
            Self::Failed(detail) => {
                tracing::warn!(action, detail, "git command failed");
                AppError::Validation(format!("{action} failed: {detail}"))
            }
        }
    }
}

/// Top level of the Git repository that contains `dir`.
///
/// A directory outside any repository is refused with the steps to fix it,
/// because its files could not be copied into a worktree.
pub fn repository_root(dir: &Path) -> Result<PathBuf, AppError> {
    match git(dir, &["rev-parse", "--show-toplevel"]) {
        Ok(top) if !top.is_empty() => Ok(PathBuf::from(top)),
        Ok(_) | Err(GitError::Failed(_)) => Err(AppError::Validation(format!(
            "working directory '{}' is not a Git repository. Agents run in an isolated worktree created from a commit, so the project directory must be a Git repository: run `git init` there, commit your files and try again.",
            dir.display()
        ))),
        Err(error @ GitError::Missing(_)) => Err(error.into_app_error("inspect the repository")),
    }
}

/// Refuses a checkout with uncommitted or untracked changes. Those files would
/// not exist in the new worktree, which starts from the last commit.
pub fn ensure_clean(root: &Path) -> Result<(), AppError> {
    let status = git(root, &["status", "--porcelain"])
        .map_err(|error| error.into_app_error("check the working tree"))?;
    if status.is_empty() {
        return Ok(());
    }
    let changes: Vec<&str> = status.lines().collect();
    let shown = changes
        .iter()
        .take(5)
        .map(|line| line.trim())
        .collect::<Vec<_>>()
        .join(", ");
    let more = if changes.len() > 5 {
        format!(" and {} more", changes.len() - 5)
    } else {
        String::new()
    };
    Err(AppError::Validation(format!(
        "the checkout '{}' has {} uncommitted change(s) ({shown}{more}). Commit or stash them before launching an agent: each run starts from the last commit, so these changes would not reach its worktree.",
        root.display(),
        changes.len()
    )))
}

/// The commit `HEAD` points to. A repository without commits has no base for
/// a worktree and is refused.
pub fn head_commit(root: &Path) -> Result<String, AppError> {
    git(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .ok()
        .filter(|sha| !sha.is_empty())
        .ok_or_else(|| {
            AppError::Validation(format!(
                "the repository '{}' has no commits yet; create an initial commit so agents have a base to start from",
                root.display()
            ))
        })
}

/// Checks that `dir` can host an agent run and returns its checkout root.
pub fn check_ready(dir: &Path) -> Result<PathBuf, AppError> {
    let root = repository_root(dir)?;
    ensure_clean(&root)?;
    head_commit(&root)?;
    Ok(root)
}

/// `path` with its deepest existing ancestor resolved, so two spellings of the
/// same directory compare equal: macOS reports `/private/var/...` for a
/// `/var/...` directory, and a symlink inside a project points elsewhere than
/// it reads. Components that do not exist yet are kept as they are, because the
/// worktrees directory is only created once the check has passed.
fn resolved(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    for ancestor in absolute.ancestors() {
        if let Ok(canonical) = ancestor.canonicalize() {
            let rest = absolute.strip_prefix(ancestor).unwrap_or(Path::new(""));
            return canonical.join(rest);
        }
    }
    absolute
}

/// Creates the worktree and branch of one run from the checkout's HEAD.
///
/// `worktrees_dir` must live outside the checkout. Both names embed the run id,
/// and an existing path or branch is refused instead of reused. A failure
/// removes what this call created, so nothing incomplete is left behind.
pub fn create(
    root: &Path,
    worktrees_dir: &Path,
    task_id: i64,
    run_id: i64,
) -> Result<Workspace, AppError> {
    ensure_clean(root)?;
    let base_commit = head_commit(root)?;
    if resolved(worktrees_dir).starts_with(resolved(root)) {
        return Err(AppError::Validation(format!(
            "the worktree directory '{}' is inside the checkout '{}'; PMP keeps worktrees outside the project",
            worktrees_dir.display(),
            root.display()
        )));
    }
    std::fs::create_dir_all(worktrees_dir).map_err(|error| {
        AppError::Validation(format!(
            "cannot create the worktree directory '{}': {error}",
            worktrees_dir.display()
        ))
    })?;
    let path = worktrees_dir.join(worktree_dir_name(run_id));
    let branch = branch_name(task_id, run_id);
    if path.exists() {
        return Err(AppError::Validation(format!(
            "the worktree path '{}' already exists; remove it before starting run #{run_id}",
            path.display()
        )));
    }
    if branch_exists(root, &branch) {
        return Err(AppError::Validation(format!(
            "the branch '{branch}' already exists; delete it before starting run #{run_id}"
        )));
    }

    let path_text = path.display().to_string();
    if let Err(error) = git(
        root,
        &["worktree", "add", "-b", &branch, &path_text, &base_commit],
    ) {
        // Git may have left the directory or the branch behind: remove both.
        let _ = std::fs::remove_dir_all(&path);
        let _ = git(root, &["worktree", "prune"]);
        if branch_exists(root, &branch) {
            let _ = git(root, &["branch", "-D", &branch]);
        }
        return Err(error.into_app_error("create the agent worktree"));
    }
    Ok(Workspace {
        repository_path: root.to_path_buf(),
        path,
        branch,
        base_commit,
    })
}

/// Whether `branch` exists in the repository at `root`.
pub fn branch_exists(root: &Path, branch: &str) -> bool {
    git(
        root,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_ok()
}

/// Whether the worktree at `path` has uncommitted or untracked changes.
pub fn has_uncommitted_changes(path: &Path) -> Result<bool, AppError> {
    let status = git(path, &["status", "--porcelain"])
        .map_err(|error| error.into_app_error("check the agent worktree"))?;
    Ok(!status.is_empty())
}

/// Commits on `branch` that the checkout's HEAD does not contain yet. Deleting
/// the branch would lose them, so they are what cleanup must confirm.
pub fn unmerged_commits(root: &Path, branch: &str) -> Result<u32, AppError> {
    let count = git(root, &["rev-list", "--count", &format!("HEAD..{branch}")])
        .map_err(|error| error.into_app_error("count the commits of the branch"))?;
    Ok(count.parse().unwrap_or(0))
}

/// Commits the agent made on `branch` since `base_commit`.
pub fn commits_since(root: &Path, base_commit: &str, branch: &str) -> Result<u32, AppError> {
    let count = git(
        root,
        &["rev-list", "--count", &format!("{base_commit}..{branch}")],
    )
    .map_err(|error| error.into_app_error("count the agent commits"))?;
    Ok(count.parse().unwrap_or(0))
}

/// Removes the worktree directory and its Git registration.
///
/// Uncommitted changes stop the removal unless `discard` is set; the caller
/// asks the user before passing it. A worktree already gone is only pruned.
pub fn remove_worktree(root: &Path, path: &Path, discard: bool) -> Result<(), AppError> {
    if path.exists() {
        let path_text = path.display().to_string();
        let mut args = vec!["worktree", "remove"];
        if discard {
            args.push("--force");
        }
        args.push(&path_text);
        if let Err(error) = git(root, &args) {
            return Err(match error {
                GitError::Failed(detail) if !discard => AppError::ConfirmationRequired {
                    message: format!(
                        "the worktree '{}' still has files that are not committed ({detail}). Confirm to discard them.",
                        path.display()
                    ),
                    blockers: Vec::new(),
                },
                other => other.into_app_error("remove the agent worktree"),
            });
        }
    }
    let _ = git(root, &["worktree", "prune"]);
    Ok(())
}

/// Deletes `branch`. A branch with commits the checkout does not have is kept
/// unless `discard_commits` is set, so committed work is never lost silently.
/// A branch already gone is not an error.
pub fn delete_branch(root: &Path, branch: &str, discard_commits: bool) -> Result<(), AppError> {
    if !branch_exists(root, branch) {
        return Ok(());
    }
    let unmerged = unmerged_commits(root, branch)?;
    if unmerged > 0 && !discard_commits {
        return Err(AppError::ConfirmationRequired {
            message: format!(
                "the branch '{branch}' has {unmerged} commit(s) not merged into the checkout. Merge them yourself, or confirm to delete them."
            ),
            blockers: Vec::new(),
        });
    }
    let flag = if unmerged == 0 { "-d" } else { "-D" };
    git(root, &["branch", flag, branch])
        .map(|_| ())
        .map_err(|error| error.into_app_error("delete the agent branch"))
}

/// Removes the workspace of a run that failed before doing any work. Returns
/// `false` and keeps everything when the worktree has changes or commits.
pub fn release_if_pristine(
    root: &Path,
    path: &Path,
    branch: &str,
    base_commit: &str,
) -> Result<bool, AppError> {
    if path.exists() && has_uncommitted_changes(path)? {
        return Ok(false);
    }
    if branch_exists(root, branch) && commits_since(root, base_commit, branch)? > 0 {
        return Ok(false);
    }
    remove_worktree(root, path, false)?;
    delete_branch(root, branch, false)?;
    Ok(true)
}

/// Worktrees Git has registered for the repository at `root`, as paths.
pub fn registered_worktrees(root: &Path) -> Result<Vec<PathBuf>, AppError> {
    let listing = git(root, &["worktree", "list", "--porcelain"])
        .map_err(|error| error.into_app_error("list the worktrees"))?;
    Ok(listing
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(PathBuf::from)
        .collect())
}

/// Test helpers that build real Git repositories in temporary directories.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;
    use std::process::Command;

    /// Runs git with a fixed identity so commits work on any machine.
    pub fn git_in(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=PMP Test",
                "-c",
                "user.email=pmp@example.test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git should run");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A repository with one committed file, ready for agent runs.
    pub fn repo_with_commit(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git_in(dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "initial\n").unwrap();
        git_in(dir, &["add", "README.md"]);
        git_in(dir, &["commit", "-q", "-m", "initial"]);
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{git_in, repo_with_commit};
    use super::*;

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("checkout");
        repo_with_commit(&root);
        let worktrees = temp.path().join("data").join("worktrees");
        (temp, root, worktrees)
    }

    #[test]
    fn a_directory_outside_git_is_refused_with_the_fix() {
        let temp = tempfile::tempdir().unwrap();
        // The temp dir itself is not inside any repository.
        let error = check_ready(temp.path()).unwrap_err();
        let AppError::Validation(message) = error else {
            panic!("expected a validation error, got {error:?}");
        };
        assert!(message.contains("not a Git repository"), "{message}");
        assert!(message.contains("git init"), "{message}");
    }

    #[test]
    fn a_repository_without_commits_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        git_in(temp.path(), &["init", "-q", "-b", "main"]);
        let error = check_ready(temp.path()).unwrap_err();
        assert!(
            matches!(&error, AppError::Validation(m) if m.contains("no commits")),
            "{error:?}"
        );
    }

    #[test]
    fn uncommitted_and_untracked_changes_are_refused_with_the_files() {
        let (_temp, root, _worktrees) = fixture();
        std::fs::write(root.join("README.md"), "edited\n").unwrap();
        std::fs::write(root.join("notes.txt"), "untracked\n").unwrap();

        let error = check_ready(&root).unwrap_err();
        let AppError::Validation(message) = error else {
            panic!("expected a validation error, got {error:?}");
        };
        assert!(message.contains("2 uncommitted change(s)"), "{message}");
        assert!(message.contains("README.md"), "{message}");
        assert!(message.contains("notes.txt"), "{message}");
    }

    #[test]
    fn a_clean_repository_is_ready_and_resolves_its_top_level() {
        let (_temp, root, _worktrees) = fixture();
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            check_ready(&nested).unwrap().canonicalize().unwrap(),
            root.canonicalize().unwrap()
        );
    }

    #[test]
    fn create_builds_a_branch_and_worktree_from_head_and_leaves_the_checkout_alone() {
        let (_temp, root, worktrees) = fixture();
        let head = git_in(&root, &["rev-parse", "HEAD"]);

        let workspace = create(&root, &worktrees, 7, 42).unwrap();

        assert_eq!(workspace.branch, "pmp/task-7-run-42");
        assert_eq!(workspace.base_commit, head);
        assert_eq!(workspace.path, worktrees.join("run-42"));
        assert!(workspace.path.join("README.md").is_file());
        assert_eq!(
            git_in(&workspace.path, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "pmp/task-7-run-42"
        );
        assert_eq!(git_in(&root, &["rev-parse", "HEAD"]), head);
        assert_eq!(git_in(&root, &["status", "--porcelain"]), "");
        assert!(
            registered_worktrees(&root)
                .unwrap()
                .iter()
                .any(|path| path.canonicalize().unwrap() == workspace.path.canonicalize().unwrap())
        );
    }

    #[test]
    fn create_refuses_a_worktree_inside_the_checkout_and_leaves_nothing_behind() {
        let (_temp, root, _worktrees) = fixture();
        let inside = root.join(".pmp-worktrees");
        assert!(matches!(
            create(&root, &inside, 1, 1),
            Err(AppError::Validation(message)) if message.contains("inside the checkout")
        ));
        assert!(!branch_exists(&root, "pmp/task-1-run-1"));
    }

    #[cfg(unix)]
    #[test]
    fn create_refuses_a_worktree_inside_the_checkout_through_a_symlink() {
        let (_temp, root, _worktrees) = fixture();
        // The trap macOS sets for the plain check: a temporary directory reads
        // as `/var/...` while Git reports `/private/var/...`. A symlink is the
        // same aliasing on any Unix.
        let alias = root.parent().unwrap().join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();

        assert!(matches!(
            create(&root, &alias.join(".pmp-worktrees"), 1, 2),
            Err(AppError::Validation(message)) if message.contains("inside the checkout")
        ));
        assert!(!root.join(".pmp-worktrees").exists());
        assert!(!branch_exists(&root, "pmp/task-1-run-2"));
    }

    #[test]
    fn create_refuses_an_existing_path_or_branch_instead_of_reusing_it() {
        let (_temp, root, worktrees) = fixture();
        std::fs::create_dir_all(worktrees.join("run-5")).unwrap();
        assert!(matches!(
            create(&root, &worktrees, 1, 5),
            Err(AppError::Validation(message)) if message.contains("already exists")
        ));

        git_in(&root, &["branch", "pmp/task-2-run-6"]);
        assert!(matches!(
            create(&root, &worktrees, 2, 6),
            Err(AppError::Validation(message)) if message.contains("branch")
        ));
    }

    #[test]
    fn a_dirty_checkout_is_refused_before_any_worktree_exists() {
        let (_temp, root, worktrees) = fixture();
        std::fs::write(root.join("README.md"), "dirty\n").unwrap();
        assert!(matches!(
            create(&root, &worktrees, 1, 9),
            Err(AppError::Validation(_))
        ));
        assert!(!worktrees.join("run-9").exists());
        assert!(!branch_exists(&root, "pmp/task-1-run-9"));
    }

    #[test]
    fn agent_commits_stay_on_the_branch_and_count_as_unmerged() {
        let (_temp, root, worktrees) = fixture();
        let workspace = create(&root, &worktrees, 3, 11).unwrap();
        std::fs::write(workspace.path.join("feature.txt"), "work\n").unwrap();
        git_in(&workspace.path, &["add", "feature.txt"]);
        git_in(&workspace.path, &["commit", "-q", "-m", "agent work"]);

        assert_eq!(
            commits_since(&root, &workspace.base_commit, &workspace.branch).unwrap(),
            1
        );
        assert_eq!(unmerged_commits(&root, &workspace.branch).unwrap(), 1);
        assert!(
            !root.join("feature.txt").exists(),
            "the checkout is untouched"
        );
        assert!(!has_uncommitted_changes(&workspace.path).unwrap());
    }

    #[test]
    fn cleanup_keeps_committed_work_unless_the_user_confirms() {
        let (_temp, root, worktrees) = fixture();
        let workspace = create(&root, &worktrees, 3, 12).unwrap();
        std::fs::write(workspace.path.join("feature.txt"), "work\n").unwrap();
        git_in(&workspace.path, &["add", "feature.txt"]);
        git_in(&workspace.path, &["commit", "-q", "-m", "agent work"]);

        // Removing the worktree keeps the branch with its commit.
        remove_worktree(&root, &workspace.path, false).unwrap();
        assert!(!workspace.path.exists());
        assert!(branch_exists(&root, &workspace.branch));

        // Deleting the branch needs confirmation while it has unmerged commits.
        assert!(matches!(
            delete_branch(&root, &workspace.branch, false),
            Err(AppError::ConfirmationRequired { .. })
        ));
        assert!(branch_exists(&root, &workspace.branch));

        delete_branch(&root, &workspace.branch, true).unwrap();
        assert!(!branch_exists(&root, &workspace.branch));
        // Deleting twice is harmless.
        delete_branch(&root, &workspace.branch, true).unwrap();
    }

    #[test]
    fn a_worktree_with_changes_needs_confirmation_to_be_removed() {
        let (_temp, root, worktrees) = fixture();
        let workspace = create(&root, &worktrees, 3, 13).unwrap();
        std::fs::write(workspace.path.join("draft.txt"), "wip\n").unwrap();

        assert!(matches!(
            remove_worktree(&root, &workspace.path, false),
            Err(AppError::ConfirmationRequired { .. })
        ));
        assert!(workspace.path.exists());

        remove_worktree(&root, &workspace.path, true).unwrap();
        assert!(!workspace.path.exists());
    }

    #[test]
    fn a_pristine_failed_workspace_is_released_and_a_used_one_is_kept() {
        let (_temp, root, worktrees) = fixture();
        let pristine = create(&root, &worktrees, 4, 20).unwrap();
        assert!(
            release_if_pristine(
                &root,
                &pristine.path,
                &pristine.branch,
                &pristine.base_commit
            )
            .unwrap()
        );
        assert!(!pristine.path.exists());
        assert!(!branch_exists(&root, &pristine.branch));

        let used = create(&root, &worktrees, 4, 21).unwrap();
        std::fs::write(used.path.join("partial.txt"), "x\n").unwrap();
        assert!(!release_if_pristine(&root, &used.path, &used.branch, &used.base_commit).unwrap());
        assert!(used.path.exists());
        assert!(branch_exists(&root, &used.branch));
    }

    #[test]
    fn a_worktree_deleted_by_hand_is_pruned_and_its_branch_can_be_removed() {
        let (_temp, root, worktrees) = fixture();
        let workspace = create(&root, &worktrees, 5, 30).unwrap();
        std::fs::remove_dir_all(&workspace.path).unwrap();

        remove_worktree(&root, &workspace.path, false).unwrap();
        assert!(
            registered_worktrees(&root)
                .unwrap()
                .iter()
                .all(|path| path != &workspace.path)
        );
        delete_branch(&root, &workspace.branch, false).unwrap();
        assert!(!branch_exists(&root, &workspace.branch));
    }
}
