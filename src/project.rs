//! Which project a directory belongs to.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

/// How many copies of copies to follow back to a repository.
const LOCAL_ORIGINS: usize = 5;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Location {
    pub project: Option<String>,
    /// The checkout, or the directory itself when it is in none.
    pub root: PathBuf,
    /// Path inside the checkout; empty at its root.
    pub directory: String,
    pub branch: Option<String>,
    /// The relay-jobs workspace holding the directory. Workspaces have no Git history,
    /// so the coordinator's records name their project.
    pub workspace: Option<String>,
}

pub fn locate(directory: &Path) -> Location {
    if let Some((workspace, inside)) = relay_workspace(directory) {
        return Location {
            root: outer(directory, &inside),
            directory: inside,
            workspace: Some(workspace),
            ..Location::default()
        };
    }
    for root in directory.ancestors() {
        let Some(git) = git_directory(root) else {
            continue;
        };
        let inside = directory.strip_prefix(root).unwrap_or(Path::new(""));
        return Location {
            project: repository(&git, LOCAL_ORIGINS).or_else(|| name_from_path(root)),
            root: root.to_owned(),
            directory: inside.to_string_lossy().into_owned(),
            branch: branch(&git),
            workspace: None,
        };
    }
    Location {
        project: name_from_path(directory),
        root: directory.to_owned(),
        ..Location::default()
    }
}

/// `directory` without its last part, `inside`.
fn outer(directory: &Path, inside: &str) -> PathBuf {
    let depth = Path::new(inside).components().count();
    directory
        .ancestors()
        .nth(depth)
        .unwrap_or(directory)
        .to_owned()
}

/// Shortens the files a command was pointed at to paths inside `root`, so the same
/// command has the same target in every checkout. The root itself is no target.
pub fn relative_target(target: &str, root: &Path) -> Option<String> {
    let files: Vec<&str> = target
        .split(' ')
        .map(|file| {
            Path::new(file)
                .strip_prefix(root)
                .ok()
                .and_then(Path::to_str)
                .unwrap_or(file)
        })
        .filter(|file| !file.is_empty())
        .collect();
    (!files.is_empty()).then(|| files.join(" "))
}

fn relay_workspace(directory: &Path) -> Option<(String, String)> {
    let text = directory.to_str()?;
    let (_, rest) = text.split_once("/relay-jobs-worker/workspaces/")?;
    let (id, inside) = rest.split_once('/').unwrap_or((rest, ""));
    (!id.is_empty()).then(|| (id.to_owned(), inside.to_owned()))
}

/// The Git directory of a checkout or linked worktree rooted at `root`.
fn git_directory(root: &Path) -> Option<PathBuf> {
    let entry = root.join(".git");
    if entry.is_dir() {
        return Some(entry);
    }
    let text = fs::read_to_string(entry).ok()?;
    let target = root.join(text.strip_prefix("gitdir:")?.trim());
    target.is_dir().then_some(target)
}

fn branch(git: &Path) -> Option<String> {
    let head = fs::read_to_string(git.join("HEAD")).ok()?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .map(str::to_owned)
}

/// The repository name in the origin URL, the same for every clone and worktree. A copy
/// of a local checkout belongs to that checkout's repository, `hops` copies back at most.
fn repository(git: &Path, hops: usize) -> Option<String> {
    let url = origin(git)?;
    if !url.starts_with(['/', '.']) && !url.starts_with("file:") {
        let name = url.trim_end_matches('/').rsplit(['/', ':']).next()?;
        let name = name.trim_end_matches(".git");
        return (!name.is_empty()).then(|| name.to_owned());
    }
    let hops = hops.checked_sub(1)?;
    let source = git
        .parent()?
        .join(url.strip_prefix("file://").unwrap_or(&url));
    git_directory(&source)
        .and_then(|git| repository(&git, hops))
        .or_else(|| name_from_path(&source))
}

fn origin(git: &Path) -> Option<String> {
    let common = fs::read_to_string(git.join("commondir"))
        .map(|text| git.join(text.trim()))
        .unwrap_or_else(|_| git.to_owned());
    let config = fs::read_to_string(common.join("config")).ok()?;
    let mut in_origin = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line == "[remote \"origin\"]";
        } else if in_origin && let Some(url) = line.strip_prefix("url") {
            return Some(url.trim_start().strip_prefix('=')?.trim().to_owned());
        }
    }
    None
}

/// The project a path names, for checkouts that are gone or have no origin.
pub fn name_from_path(path: &Path) -> Option<String> {
    let parts: Vec<&str> = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    let at = parts
        .iter()
        .rposition(|part| matches!(*part, "repos" | "worktrees" | "t3-worktrees"))?;
    let name = *parts.get(at + 1)?;
    let holder: PathBuf = std::iter::once("/")
        .chain(parts[..=at].iter().copied())
        .collect();
    let holder = here(holder);
    if holder.join(name).is_dir() && parts[at] != "repos" {
        return Some(name.to_owned());
    }
    // `acme-studio-roof-edge` was a copy of `acme-studio` that sat beside it.
    let mut head = name;
    loop {
        if let Some(git) = git_directory(&holder.join(head)) {
            return repository(&git, 1).or_else(|| Some(head.to_owned()));
        }
        if head != name
            && let Some(project) = shared_by_worktrees(&holder, head)
        {
            return Some(project);
        }
        let Some((shorter, _)) = head.rsplit_once(['-', '.']) else {
            return Some(name.to_owned());
        };
        head = shorter;
    }
}

/// The same directory on this machine, when `path` comes from one that keeps home
/// directories elsewhere.
fn here(path: PathBuf) -> PathBuf {
    if path.is_dir() {
        return path;
    }
    [("/Users", "/home"), ("/home", "/Users")]
        .iter()
        .filter_map(|(theirs, ours)| Some(Path::new(ours).join(path.strip_prefix(theirs).ok()?)))
        .find(|candidate| candidate.is_dir())
        .unwrap_or(path)
}

/// The one repository of every checkout in `holder` named `prefix-…`, if any of them is a
/// linked worktree. `acme-1201-heap` was one too when that holds for `acme`.
fn shared_by_worktrees(holder: &Path, prefix: &str) -> Option<String> {
    let mut shared = None;
    let mut linked = false;
    for entry in fs::read_dir(holder).ok()?.flatten() {
        let name = entry.file_name();
        if !name
            .to_str()
            .and_then(|name| name.strip_prefix(prefix))
            .is_some_and(|rest| rest.starts_with('-'))
        {
            continue;
        }
        let Some(git) = git_directory(&entry.path()) else {
            continue;
        };
        linked |= entry.path().join(".git").is_file();
        let project = repository(&git, 1)?;
        if shared.get_or_insert_with(|| project.clone()) != &project {
            return None;
        }
    }
    shared.filter(|_| linked)
}

/// The project of the coding-agent session that owns a scratch directory. Claude Code
/// names it after the directory the session runs in: `/tmp/claude-1000/-home-me-repos-app/…`.
pub fn session_project(directory: &Path) -> Option<String> {
    let mut parts = directory
        .components()
        .filter_map(|part| part.as_os_str().to_str());
    parts.find(|part| part.starts_with("claude-"))?;
    let session = parts.next().filter(|name| name.starts_with('-'))?;
    let (reached, rest) = decode(Path::new("/"), session);
    locate(&reached.join(rest.trim_start_matches('-'))).project
}

/// Follows a path whose separators and punctuation were all written as `-` as far as it
/// still exists. Returns that directory and what is left.
fn decode(directory: &Path, encoded: &str) -> (PathBuf, String) {
    let mut best = (directory.to_owned(), encoded.to_owned());
    let Some(wanted) = encoded.strip_prefix('-') else {
        return best;
    };
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let name: String = entry
            .file_name()
            .to_string_lossy()
            .chars()
            .map(|letter| {
                if letter.is_ascii_alphanumeric() {
                    letter
                } else {
                    '-'
                }
            })
            .collect();
        if let Some(rest) = wanted.strip_prefix(&name)
            && (rest.is_empty() || rest.starts_with('-'))
            && entry.path().is_dir()
        {
            let found = decode(&entry.path(), rest);
            if found.1.len() < best.1.len() {
                best = found;
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn clone(root: &Path, url: &str) {
        write(root.join(".git/HEAD"), "ref: refs/heads/fix/roof\n");
        write(
            root.join(".git/config"),
            &format!("[core]\n\turl = no\n[remote \"origin\"]\n\tfetch = x\n\turl = {url}\n"),
        );
    }

    #[test]
    fn names_a_checkout_after_its_origin() {
        let temp = tempfile::tempdir().unwrap();
        for url in [
            "git@github.com:me/studio.git",
            "https://github.com/me/studio",
            "ssh://host/me/studio.git/",
        ] {
            clone(temp.path(), url);
            fs::create_dir_all(temp.path().join("packages/web")).unwrap();
            assert_eq!(
                locate(&temp.path().join("packages/web")),
                Location {
                    project: Some("studio".into()),
                    root: temp.path().to_owned(),
                    directory: "packages/web".into(),
                    branch: Some("fix/roof".into()),
                    workspace: None,
                }
            );
        }
    }

    #[test]
    fn follows_a_linked_worktree_to_its_repository() {
        let temp = tempfile::tempdir().unwrap();
        let main = temp.path().join("main");
        clone(&main, "git@github.com:me/studio.git");
        write(main.join(".git/worktrees/t3/HEAD"), "0123abcd\n");
        write(main.join(".git/worktrees/t3/commondir"), "../..\n");
        let worktree = temp.path().join("t3");
        write(
            worktree.join(".git"),
            &format!("gitdir: {}\n", main.join(".git/worktrees/t3").display()),
        );
        let found = locate(&worktree);
        assert_eq!(found.project.as_deref(), Some("studio"));
        assert_eq!(found.branch, None);

        let copy = temp.path().join("copy");
        clone(&copy, worktree.to_str().unwrap());
        assert_eq!(locate(&copy).project.as_deref(), Some("studio"));
        let again = temp.path().join("again");
        clone(&again, &format!("file://{}", copy.display()));
        assert_eq!(locate(&again).project.as_deref(), Some("studio"));

        let fixture = temp.path().join("fixture");
        clone(&fixture, "/tmp/x/origin.git");
        assert_eq!(locate(&fixture).project, None);
        let own = temp.path().join("own");
        clone(&own, own.to_str().unwrap());
        assert_eq!(locate(&own).project, None);
    }

    #[test]
    fn reports_the_relay_workspace_instead_of_guessing() {
        let found = locate(Path::new(
            "/h/.cache/relay-jobs-worker/workspaces/abc123/src/ui",
        ));
        assert_eq!(found.workspace.as_deref(), Some("abc123"));
        assert_eq!(found.directory, "src/ui");
        assert_eq!(found.project, None);
        let root = locate(Path::new("/h/.cache/relay-jobs-worker/workspaces/abc123"));
        assert_eq!(root.directory, "");
        assert_eq!(found.root, root.root);
        assert!(root.root.ends_with("workspaces/abc123"));
    }

    #[test]
    fn falls_back_to_the_path() {
        let temp = tempfile::tempdir().unwrap();
        let repos = temp.path().join("repos");
        fs::create_dir_all(repos.join("studio/.git")).unwrap();
        assert_eq!(
            name_from_path(&repos.join("studio-roof-edge")).as_deref(),
            Some("studio")
        );
        assert_eq!(
            name_from_path(&repos.join("other-tool/src")).as_deref(),
            Some("other-tool")
        );
        fs::create_dir_all(temp.path().join("worktrees/road-crossing/t3-1")).unwrap();
        assert_eq!(
            name_from_path(&temp.path().join("worktrees/road-crossing/t3-1")).as_deref(),
            Some("road-crossing")
        );
        assert_eq!(name_from_path(Path::new("/tmp/x")), None);
        assert_eq!(
            locate(&repos.join("studio")).project.as_deref(),
            Some("studio")
        );
        let nowhere = locate(Path::new("/nonexistent/x"));
        assert_eq!(
            (nowhere.project, nowhere.root),
            (None, "/nonexistent/x".into())
        );
    }

    #[test]
    fn names_a_deleted_worktree_after_the_repository_its_siblings_share() {
        let temp = tempfile::tempdir().unwrap();
        let repos = temp.path().join("repos");
        let worktree = |main: &str, name: &str| {
            let git = repos.join(main).join(".git/worktrees").join(name);
            write(git.join("commondir"), "../..\n");
            write(
                repos.join(name).join(".git"),
                &format!("gitdir: {}\n", git.display()),
            );
        };
        let name = |gone: &str| name_from_path(&repos.join(gone)).unwrap();
        clone(
            &repos.join("acme-studio"),
            "git@github.com:me/acme-studio.git",
        );
        fs::create_dir_all(repos.join("acme-notes")).unwrap();
        assert_eq!(name("acme-1201-heap"), "acme-1201-heap");
        worktree("acme-studio", "acme-1230-create");
        assert_eq!(name("acme-1201-heap"), "acme-studio");
        assert_eq!(name("acme-studio.fix-1"), "acme-studio");
        assert_eq!(name("other"), "other");

        // Different projects share this prefix, so it says nothing.
        clone(
            &repos.join("agent-wrap"),
            "git@github.com:me/agent-wrap.git",
        );
        clone(
            &repos.join("agent-snip"),
            "git@github.com:me/agent-snip.git",
        );
        worktree("agent-wrap", "agent-wrap-fix");
        assert_eq!(name("agent-old"), "agent-old");

        // A directory deleted from a checkout that has another name than its repository.
        clone(&repos.join("cli-go"), "git@github.com:me/cli.git");
        assert_eq!(name("cli-go/.workspaces/land"), "cli");
    }

    #[test]
    fn names_scratch_directories_after_the_session_that_owns_them() {
        let temp = tempfile::tempdir().unwrap();
        clone(
            &temp.path().join("repos/road-crossing"),
            "git@github.com:me/crossing.git",
        );
        fs::create_dir_all(temp.path().join(".t3/worktrees/studio")).unwrap();
        let project = |session: &str| {
            let encoded: String = temp
                .path()
                .join(session)
                .to_str()
                .unwrap()
                .replace(['/', '.', '_'], "-");
            session_project(
                &Path::new("/tmp/claude-1000")
                    .join(encoded)
                    .join("5d/scratch"),
            )
        };
        assert_eq!(project("repos/road-crossing").as_deref(), Some("crossing"));
        assert_eq!(
            project("repos/road-crossing-fix").as_deref(),
            Some("crossing")
        );
        // The worktree is gone.
        assert_eq!(
            project(".t3/worktrees/studio/t3-1f-2e").as_deref(),
            Some("studio")
        );
        assert_eq!(project("elsewhere"), None);
        assert_eq!(session_project(Path::new("/tmp/claude-1000/notes")), None);
        assert_eq!(session_project(Path::new("/tmp/x")), None);
    }

    #[test]
    fn names_targets_the_same_in_every_checkout() {
        let relative = |target| relative_target(target, Path::new("/w/abc"));
        assert_eq!(relative("/w/abc"), None);
        assert_eq!(
            relative("/w/abc/src/a.test.ts b.test.ts /etc/x +4").as_deref(),
            Some("src/a.test.ts b.test.ts /etc/x +4")
        );
    }
}
