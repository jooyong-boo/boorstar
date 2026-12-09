//! boo-harness `memory_sync.py` 가 쓰는 Claude 메모리 저장소(기본 ~/.boo-memory)의 상태를 읽는다.
//! 메모리 본문은 읽지 않는다. 키 이름·파일 수·링크 수·git 상태만 본다.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Clone, PartialEq)]
pub struct KeyStatus {
    pub key: String,
    pub files: usize,
    pub linked: usize,
    pub conflicts: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct MemoryStatus {
    pub store: PathBuf,
    pub exists: bool,
    pub remote: Option<String>,
    pub branch: Option<String>,
    /// (커밋 시각, 장비 이름)
    pub last_sync: Option<(String, String)>,
    pub dirty: usize,
    /// 원격 추적 브랜치가 없으면 None
    pub unpushed: Option<usize>,
    pub in_progress: bool,
    pub keys: Vec<KeyStatus>,
}

const SYNC_SECONDS: u64 = 60;

pub fn default_store(home: &Path) -> PathBuf {
    std::env::var_os("BOO_MEMORY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".boo-memory"))
}

/// 동기화 훅의 `git add` 와 부딪히지 않게 optional lock 없이 읽는다.
fn git(store: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(store)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// 하위 폴더(링크는 따라가지 않음, .git 제외)
fn dirs(path: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name() != ".git")
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
    {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            files(&entry.path(), out);
        } else {
            out.push(entry.path());
        }
    }
}

/// memory_sync 가 남기는 `X.<장비>.md`(장비 이름엔 점이 없다) 중 같은 폴더에 `X.md` 가 있는 것.
fn conflict_copy(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.strip_suffix(".md")
        .and_then(|stem| stem.rsplit_once('.'))
        .is_some_and(|(base, _)| path.with_file_name(format!("{base}.md")).is_file())
}

fn key_status(store: &Path, key: String, links: &[PathBuf]) -> KeyStatus {
    let dir = store.join(&key);
    let mut all = Vec::new();
    files(&dir, &mut all);
    let mut conflicts: Vec<String> = all
        .iter()
        .filter(|p| conflict_copy(p))
        .map(|p| p.strip_prefix(&dir).unwrap_or(p).display().to_string())
        .collect();
    conflicts.sort();
    let target = dir.canonicalize().ok();
    KeyStatus {
        key,
        files: all.len(),
        linked: links.iter().filter(|l| Some(*l) == target.as_ref()).count(),
        conflicts,
    }
}

/// 저장소의 키: `<owner>/<repo>` 와 `_path/<이름>`.
fn keys(store: &Path) -> Vec<String> {
    let name = |p: &Path| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string()
    };
    dirs(store)
        .iter()
        .flat_map(|owner| {
            let owner_name = name(owner);
            dirs(owner)
                .into_iter()
                .map(move |repo| format!("{owner_name}/{}", name(&repo)))
        })
        .collect()
}

/// 프로젝트 폴더들의 memory 링크가 가리키는 실제 경로
fn link_targets(projects: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(projects)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path().join("memory"))
        .filter(|m| m.is_symlink())
        .filter_map(|m| m.canonicalize().ok())
        .collect()
}

pub fn read_status(store: &Path, projects: &Path) -> MemoryStatus {
    let mut status = MemoryStatus {
        store: store.to_path_buf(),
        ..Default::default()
    };
    if !store.join(".git").is_dir() {
        return status;
    }
    status.exists = true;
    status.remote = git(store, &["remote", "get-url", "origin"]);
    status.branch = git(store, &["branch", "--show-current"]).filter(|b| !b.is_empty());
    status.last_sync = git(
        store,
        &[
            "log",
            "-1",
            "--format=%cd%x09%s",
            "--date=format:%Y-%m-%d %H:%M",
        ],
    )
    .and_then(|line| {
        let (time, subject) = line.split_once('\t')?;
        let host = subject.strip_prefix("memory: ").unwrap_or(subject);
        Some((time.to_string(), host.to_string()))
    });
    status.dirty = git(store, &["status", "--porcelain", "--untracked-files=all"])
        .map(|s| s.lines().filter(|l| !l.is_empty()).count())
        .unwrap_or(0);
    status.unpushed =
        git(store, &["rev-list", "--count", "@{u}..HEAD"]).and_then(|n| n.parse().ok());
    let g = store.join(".git");
    status.in_progress = ["rebase-merge", "rebase-apply", "MERGE_HEAD"]
        .iter()
        .any(|n| g.join(n).exists());
    let links = link_targets(projects);
    status.keys = keys(store)
        .into_iter()
        .map(|k| key_status(store, k, &links))
        .collect();
    status
}

pub fn summary_rows(s: &MemoryStatus) -> Vec<(&'static str, String)> {
    let none = || "없음".to_string();
    vec![
        ("저장소", s.store.display().to_string()),
        ("원격", s.remote.clone().unwrap_or_else(none)),
        ("브랜치", s.branch.clone().unwrap_or_else(none)),
        (
            "마지막 동기화",
            s.last_sync
                .as_ref()
                .map(|(t, h)| format!("{t} · {h}"))
                .unwrap_or_else(none),
        ),
        ("커밋 안 된 변경", s.dirty.to_string()),
        (
            "push 안 된 커밋",
            s.unpushed
                .map(|n| n.to_string())
                .unwrap_or_else(|| "원격 추적 없음".into()),
        ),
    ]
}

pub fn notices(s: &MemoryStatus) -> Vec<String> {
    if !s.exists {
        return vec![format!(
            "메모리 저장소({})가 없어요. boo-harness 에서 `make link-profile` 을 실행하면 만들어져요.",
            s.store.display()
        )];
    }
    let mut out = Vec::new();
    if s.in_progress {
        out.push(format!(
            "저장소가 rebase·merge 중이라 동기화가 멈춰 있어요. {} 에서 마무리해 주세요.",
            s.store.display()
        ));
    }
    for k in s.keys.iter().filter(|k| !k.conflicts.is_empty()) {
        out.push(format!(
            "{}: 다른 장비와 내용이 달라 따로 남긴 파일 {} — 합친 뒤 지우세요.",
            k.key,
            k.conflicts.join(", ")
        ));
    }
    out
}

/// 설치된 하네스 bin 폴더 옆의 scripts/memory_sync.py
pub fn sync_script(harness_bin: &Path) -> Option<PathBuf> {
    let script = harness_bin.parent()?.join("scripts/memory_sync.py");
    script.is_file().then_some(script)
}

/// `memory_sync.py session-end` 를 실행한다. 돌려주는 값은 (경고 여부, 문구).
/// 스크립트는 실패도 0 으로 끝내고 systemMessage 로 알린다. 다른 세션이 동기화 중이면 조용히 끝난다(알려진 한계).
/// stderr 는 인증 정보가 섞일 수 있어 보여 주지 않는다(harness::run 정책).
pub fn run_sync(script: &Path, store: &Path, home: &Path) -> Result<(bool, String), String> {
    let mut command = Command::new("python3");
    command
        .arg(script)
        .arg("session-end")
        .env("BOO_MEMORY_DIR", store)
        .env("HOME", home);
    crate::harness::cli_path(&mut command);
    let (code, stdout) =
        crate::harness::run(command, Some(b"{}"), SYNC_SECONDS).map_err(|e| e.to_string())?;
    if code != 0 {
        return Err(format!("동기화 실패 (종료 코드 {code})"));
    }
    let message = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find_map(|v| v.get("systemMessage")?.as_str().map(str::to_string));
    Ok(match message {
        Some(m) => (true, m),
        None => (false, "동기화를 마쳤어요".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// 원격(bare)과 그 clone 인 저장소를 만든다.
    fn store(root: &Path) -> PathBuf {
        let remote = root.join("remote.git");
        git(
            root,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                remote.to_str().unwrap(),
            ],
        );
        let store = root.join("store");
        git(
            root,
            &[
                "clone",
                "-q",
                remote.to_str().unwrap(),
                store.to_str().unwrap(),
            ],
        );
        git(&store, &["config", "user.name", "t"]);
        git(&store, &["config", "user.email", "t@example.com"]);
        git(&store, &["checkout", "-q", "-b", "main"]);
        store
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn memory_summary_and_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = read_status(&tmp.path().join("none"), &tmp.path().join("projects"));
        assert!(!missing.exists);
        assert!(
            notices(&missing)
                .iter()
                .any(|n| n.contains("make link-profile"))
        );

        let s = store(tmp.path());
        let status = read_status(&s, &tmp.path().join("projects"));
        let rows = summary_rows(&status);
        let get = |k: &str| rows.iter().find(|(l, _)| *l == k).map(|(_, v)| v.clone());
        assert_eq!(get("저장소"), Some(s.display().to_string()));
        assert!(get("원격").unwrap().ends_with("remote.git"));
        assert_eq!(get("브랜치"), Some("main".into()));
    }

    #[test]
    fn memory_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let s = store(tmp.path());
        write(&s.join("o/r/a.md"), "1");
        git(&s, &["add", "-A"]);
        git(&s, &["commit", "-q", "-m", "memory: mac2"]);
        git(&s, &["push", "-q", "-u", "origin", "main"]);
        write(&s.join("o/r/b.md"), "2");
        git(&s, &["add", "-A"]);
        git(&s, &["commit", "-q", "-m", "memory: mac3"]);
        write(&s.join("o/r/c.md"), "3");
        write(&s.join("o/r/a.md"), "changed");
        write(&s.join("o/new/d.md"), "4"); // 새 키 폴더의 파일도 하나씩 센다
        write(&s.join("o/new/e.md"), "5");
        let status = read_status(&s, &tmp.path().join("projects"));
        let (time, host) = status.last_sync.clone().unwrap();
        assert_eq!(host, "mac3");
        assert!(time.len() >= 16, "{time}");
        assert_eq!(status.dirty, 4);
        assert_eq!(status.unpushed, Some(1));
        let rows = summary_rows(&status);
        assert!(
            rows.iter()
                .any(|(l, v)| *l == "마지막 동기화" && v.contains("mac3"))
        );
        assert!(
            rows.iter()
                .any(|(l, v)| *l == "커밋 안 된 변경" && v == "4")
        );
        assert!(
            rows.iter()
                .any(|(l, v)| *l == "push 안 된 커밋" && v == "1")
        );
    }

    #[test]
    fn memory_keys_table() {
        let tmp = tempfile::tempdir().unwrap();
        let s = store(tmp.path());
        write(&s.join("acme/web/a.md"), "1");
        write(&s.join("acme/web/b.md"), "1");
        write(&s.join("acme/.github/MEMORY.md"), "1");
        write(&s.join("_path/Documents-sample/MEMORY.md"), "1");
        write(&s.join(".gitattributes"), "MEMORY.md merge=union\n");
        let projects = tmp.path().join("projects");
        for name in ["-a-web", "-b-web-worktree"] {
            fs::create_dir_all(projects.join(name)).unwrap();
            std::os::unix::fs::symlink(s.join("acme/web"), projects.join(name).join("memory"))
                .unwrap();
        }
        fs::create_dir_all(projects.join("-other/memory")).unwrap();
        let status = read_status(&s, &projects);
        let keys: Vec<_> = status
            .keys
            .iter()
            .map(|k| (k.key.as_str(), k.files, k.linked))
            .collect();
        assert_eq!(
            keys,
            vec![
                ("_path/Documents-sample", 1, 0),
                ("acme/.github", 1, 0),
                ("acme/web", 2, 2)
            ]
        );
    }

    #[test]
    fn memory_conflict_files() {
        let tmp = tempfile::tempdir().unwrap();
        let s = store(tmp.path());
        write(&s.join("o/r/status.md"), "a");
        write(&s.join("o/r/status.mac2.md"), "b");
        write(&s.join("o/r/v1.2.md"), "dotted name, no sibling");
        write(&s.join("o/r/a.md"), "a");
        write(&s.join("o/r/a.b.c.md"), "normal dotted name next to a.md");
        write(&s.join("o/q/MEMORY.md"), "a");
        let status = read_status(&s, &tmp.path().join("projects"));
        let r = status.keys.iter().find(|k| k.key == "o/r").unwrap();
        assert_eq!(r.conflicts, vec!["status.mac2.md".to_string()]);
        let q = status.keys.iter().find(|k| k.key == "o/q").unwrap();
        assert!(q.conflicts.is_empty());
        assert!(
            notices(&status)
                .iter()
                .any(|n| n.contains("o/r") && n.contains("status.mac2.md"))
        );
    }

    #[test]
    fn memory_rebase_warning() {
        let tmp = tempfile::tempdir().unwrap();
        let s = store(tmp.path());
        let projects = tmp.path().join("p");
        assert!(!read_status(&s, &projects).in_progress);
        for marker in ["rebase-merge", "rebase-apply", "MERGE_HEAD"] {
            let path = s.join(".git").join(marker);
            fs::create_dir_all(&path).unwrap();
            let status = read_status(&s, &projects);
            assert!(status.in_progress, "{marker}");
            assert!(
                notices(&status)
                    .iter()
                    .any(|n| n.contains("rebase") && n.contains("멈")),
                "{marker}"
            );
            fs::remove_dir(&path).unwrap();
        }
    }

    #[test]
    fn memory_sync_runs_script() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("harness-core/1.35.0/bin");
        fs::create_dir_all(&bin).unwrap();
        assert_eq!(sync_script(&bin), None);
        let script = tmp
            .path()
            .join("harness-core/1.35.0/scripts/memory_sync.py");
        write(
            &script,
            "import json, os, sys\n\
             assert sys.argv[1] == 'session-end'\n\
             assert json.load(sys.stdin) == {}\n\
             msg = os.environ.get('BOO_MEMORY_DIR', '') + '|' + os.environ.get('HOME', '')\n\
             print(json.dumps({'systemMessage': msg}) if 'warn' in msg else '')\n",
        );
        assert_eq!(sync_script(&bin), Some(script.clone()));
        let home = tmp.path().join("h");
        let (warning, message) = run_sync(&script, &tmp.path().join("warn-store"), &home).unwrap();
        assert!(warning, "{message}");
        assert!(
            message.contains("warn-store") && message.contains("/h"),
            "{message}"
        );
        assert_eq!(
            run_sync(&script, &tmp.path().join("ok"), &home).unwrap(),
            (false, "동기화를 마쳤어요".to_string())
        );
        write(
            &script,
            "import sys\nsys.stderr.write('secret')\nsys.exit(3)\n",
        );
        let err = run_sync(&script, &tmp.path().join("ok"), &home).unwrap_err();
        assert!(err.contains('3') && !err.contains("secret"), "{err}");
    }
}
