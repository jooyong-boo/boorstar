use crate::{
    AppConfig,
    config::git_root,
    harness::{cli_path, run},
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{collections::HashSet, path::PathBuf, process::Command};

#[derive(Clone, Debug)]
pub struct RepoCandidate {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Deserialize)]
struct OrcaReply {
    ok: bool,
    result: Option<OrcaRepos>,
}
#[derive(Deserialize)]
struct OrcaRepos {
    repos: Vec<OrcaRepo>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrcaRepo {
    kind: String,
    path: Option<PathBuf>,
    display_name: Option<String>,
}

pub fn discover_orca(connected: &[PathBuf]) -> Result<Vec<RepoCandidate>> {
    let program = std::env::var_os("ORCA_CLI_COMMAND")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            if std::env::var_os("ORCA_DEV_REPO_ROOT").is_some() {
                "orca-dev"
            } else if cfg!(target_os = "linux") {
                "orca-ide"
            } else {
                "orca"
            }
            .into()
        });
    let mut cmd = Command::new(program);
    cli_path(&mut cmd);
    cmd.args(["repo", "list", "--json"]);
    let (code, text) = run(cmd, None, 15)
        .context("Orca를 실행할 수 없습니다. 폴더를 끌어놓거나 경로를 입력하세요.")?;
    ensure!(
        code == 0,
        "Orca 목록을 읽지 못했습니다. Orca 실행 상태를 확인하세요."
    );
    candidates(&text, connected)
}

fn candidates(text: &str, connected: &[PathBuf]) -> Result<Vec<RepoCandidate>> {
    let reply: OrcaReply =
        serde_json::from_str(text).context("Orca의 레포 목록을 해석하지 못했습니다")?;
    ensure!(reply.ok, "Orca가 레포 목록을 반환하지 않았습니다");
    let mut seen = registered_roots(connected);
    let mut out = Vec::new();
    for repo in reply
        .result
        .context("Orca 응답에 레포 목록이 없습니다")?
        .repos
    {
        let Some(path) = repo.path else { continue };
        if repo.kind != "git" || !path.is_absolute() {
            continue;
        }
        let Ok(root) = git_root(&path) else { continue };
        if seen.insert(root.clone()) {
            let name = repo
                .display_name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    root.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                });
            out.push(RepoCandidate { name, path: root });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then(a.path.cmp(&b.path)));
    Ok(out)
}
fn registered_roots(paths: &[PathBuf]) -> HashSet<PathBuf> {
    paths
        .iter()
        .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()))
        .collect()
}

#[derive(Default)]
pub struct FolderImport {
    pub roots: Vec<PathBuf>,
    pub invalid: usize,
    pub total: usize,
}
impl FolderImport {
    pub fn resolve(paths: &[PathBuf]) -> Self {
        let mut batch = Self {
            total: paths.len(),
            ..Default::default()
        };
        for path in paths {
            match git_root(path) {
                Ok(root) if !batch.roots.contains(&root) => batch.roots.push(root),
                Ok(_) => (),
                Err(_) => batch.invalid += 1,
            }
        }
        batch
    }
    pub fn apply(&self, config: &mut AppConfig) -> usize {
        let before = config.repos.len();
        let mut seen = registered_roots(&config.repos);
        for root in &self.roots {
            if seen.insert(root.clone()) {
                config.repos.push(root.clone());
            }
        }
        config.repos.len() - before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, process::Command};
    #[test]
    fn connection_orca_candidates() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let known = tmp.path().join("linked");
        let new = tmp.path().join("new one");
        for dir in [&known, &new] {
            assert!(
                Command::new("git")
                    .args(["init", "-q"])
                    .arg(dir)
                    .status()?
                    .success()
            );
        }
        let sub = new.join("src");
        fs::create_dir(&sub)?;
        let payload = json!({"ok":true,"result":{"repos":[
            {"kind":"git","path":&known,"displayName":"기존"},
            {"kind":"git","path":&new,"displayName":"작업 레포"},
            {"kind":"git","path":sub,"displayName":"같은 작업 폴더"},
            {"kind":"folder","path":&known,"displayName":"폴더"},
            {"kind":"git","path":tmp.path().join("missing"),"displayName":"삭제됨"},
            {"kind":"git","path":tmp.path(),"displayName":"일반 폴더"}
        ]}})
        .to_string();
        let list = candidates(&payload, &[known])?;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, new.canonicalize()?);
        assert_eq!(list[0].name, "작업 레포");
        assert!(candidates(r#"{"ok":false,"error":{}}"#, &[]).is_err());
        assert!(candidates(r#"{"ok":true,"result":{"repos":[]}}"#, &[])?.is_empty());
        Ok(())
    }
}
