//! Which project a directory belongs to.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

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
            project: origin(&git).or_else(|| name_from_path(root)),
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

/// The repository name in the origin URL, the same for every clone and worktree.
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
            let url = url.trim_start().strip_prefix('=')?.trim();
            // Tests clone from a directory next to theirs; its name says nothing.
            if url.starts_with(['/', '.']) || url.starts_with("file:") {
                return None;
            }
            let name = url.trim_end_matches('/').rsplit(['/', ':']).next()?;
            let name = name.trim_end_matches(".git");
            return (!name.is_empty()).then(|| name.to_owned());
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
    if holder.join(name).is_dir() && parts[at] != "repos" {
        return Some(name.to_owned());
    }
    // `acme-studio-roof-edge` was a clone of `acme-studio` that sat beside it.
    let mut shorter = name;
    while let Some((head, _)) = shorter.rsplit_once('-') {
        if holder.join(head).join(".git").is_dir() {
            return Some(head.to_owned());
        }
        shorter = head;
    }
    Some(name.to_owned())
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

        let fixture = temp.path().join("fixture");
        clone(&fixture, "/tmp/x/origin.git");
        assert_eq!(locate(&fixture).project, None);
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
    fn names_targets_the_same_in_every_checkout() {
        let relative = |target| relative_target(target, Path::new("/w/abc"));
        assert_eq!(relative("/w/abc"), None);
        assert_eq!(
            relative("/w/abc/src/a.test.ts b.test.ts /etc/x +4").as_deref(),
            Some("src/a.test.ts b.test.ts /etc/x +4")
        );
    }
}
