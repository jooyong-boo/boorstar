use super::*;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{cell::RefCell, fs, io::Write, process::Command};
use tempfile::TempDir;

struct Local {
    path: PathBuf,
    policy: RefCell<(String, String)>,
}
impl Repository for Local {
    fn url(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
    fn info(&self) -> Result<RepoInfo> {
        let (id, vis) = self.policy.borrow().clone();
        ensure!(vis != "ERROR", "조회 실패");
        Ok(RepoInfo {
            id,
            visibility: vis,
            empty: self.refs()?.is_empty(),
        })
    }
}
impl Local {
    fn git(&self, args: &[&str]) -> Result<Vec<u8>> {
        let out = Command::new("git")
            .arg("--git-dir")
            .arg(&self.path)
            .args(args)
            .output()?;
        ensure!(out.status.success(), "검증용 Git 명령 실패");
        Ok(out.stdout)
    }
    fn refs(&self) -> Result<Vec<u8>> {
        self.git(&["for-each-ref", "--format=%(refname) %(objectname)"])
    }
}
// 조회와 실제 게시 사이의 권한 변경을 재현한다.
struct Revoked<'a> {
    base: &'a Local,
    calls: std::cell::Cell<usize>,
    transfers: std::cell::Cell<usize>,
}
impl<'a> Revoked<'a> {
    fn new(base: &'a Local) -> Self {
        Self {
            base,
            calls: 0.into(),
            transfers: 0.into(),
        }
    }
}
impl Repository for Revoked<'_> {
    fn source(&self) -> String {
        self.base.url()
    }
    fn url(&self) -> String {
        self.transfers.set(self.transfers.get() + 1);
        self.base.url()
    }
    fn info(&self) -> Result<RepoInfo> {
        let n = self.calls.get();
        self.calls.set(n + 1);
        let mut i = self.base.info()?;
        if n > 0 {
            i.visibility = "PUBLIC".into();
        }
        Ok(i)
    }
}
struct Fixture {
    tmp: TempDir,
    remote: Local,
    key: Identity,
    project: Uuid,
    app: AppConfig,
    scope: Scope,
}
impl Fixture {
    fn new() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let remote = Local {
            path: tmp.path().join("archive.git"),
            policy: RefCell::new(("R_test".into(), "PRIVATE".into())),
        };
        ensure!(
            Command::new("git")
                .args(["init", "--bare", "-q"])
                .arg(&remote.path)
                .status()?
                .success()
        );
        let root = tmp.path().join("private-source-canary");
        ensure!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()?
                .success()
        );
        let project = Uuid::new_v4();
        let scope = Scope {
            mappings: vec![Mapping {
                root: root.canonicalize()?,
                project,
                alias: "project-alias-canary".into(),
            }],
            ..Default::default()
        };
        let app = AppConfig {
            repos: vec![root.clone()],
            metrics: tmp.path().join("metrics.jsonl"),
            harness_bin: tmp.path().join("test-bin"),
            ..Default::default()
        };
        fs::create_dir(&app.harness_bin)?;
        fs::write(
            app.harness_bin.join("model_usage.py"),
            "def usage(agent,sid): return None\n",
        )?;
        fs::write(&app.metrics, "")?;
        Ok(Self {
            tmp,
            remote,
            key: Identity::generate(),
            project,
            app,
            scope,
        })
    }
    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }
    fn device(&self, name: &str, first: bool) -> Result<History> {
        let mut h = History::open(&self.path(name))?;
        h.bind(&self.remote, name, &self.key, first)?;
        Ok(h)
    }
    fn append(&self, row: Value) -> Result<()> {
        writeln!(
            fs::OpenOptions::new()
                .append(true)
                .open(&self.app.metrics)?,
            "{row}"
        )?;
        Ok(())
    }
    fn row(&self, when: &str) -> Value {
        json!({"repo":"private-source-canary","hook":"stop_verify","decision":"pass","ts":when,"steps_run":1,"agent":"codex","duration_ms":20,"prompt":"private-prompt-canary","stderr":"error-canary"})
    }
    fn approve(&self, h: &mut History) -> Result<()> {
        let p = h.preview(&self.app, self.scope.clone())?;
        h.approve(&p)
    }
}
const OLD: &str = "2019-01-01T12:00:00Z";
const NEW: &str = "2026-11-18T12:00:00Z";

#[test]
fn history_preview_and_tail() -> Result<()> {
    let f = Fixture::new()?;
    let mut a = f.device("A", true)?;
    let mut b = f.device("B", false)?;
    f.append(f.row(OLD))?;
    f.append(f.row(NEW))?;
    let archive = f.path("copy.jsonl");
    fs::copy(&f.app.metrics, &archive)?;
    let mut scope = f.scope.clone();
    scope.archives.push(archive);
    let p = a.preview(&f.app, scope)?;
    assert_eq!(p.counts.values().sum::<usize>(), 2);
    assert!(p.first.unwrap() < p.last.unwrap());
    assert_eq!(a.pending()?, 0);
    f.append(f.row(NEW))?;
    a.approve(&p)?;
    a.collect(&f.app)?;
    a.exchange(&f.remote, &f.key)?;
    b.exchange(&f.remote, &f.key)?;
    assert_eq!(b.totals(None, None, None)?.passed, 2);
    a.collect(&f.app)?;
    a.exchange(&f.remote, &f.key)?;
    b.exchange(&f.remote, &f.key)?;
    assert_eq!(b.totals(None, None, None)?.passed, 3);
    // 개행 없는 꼬리는 다음 읽기까지 보류한다.
    let tail = serde_json::to_vec(&f.row(NEW))?;
    fs::OpenOptions::new()
        .append(true)
        .open(&f.app.metrics)?
        .write_all(&tail)?;
    a.collect(&f.app)?;
    assert_eq!(a.pending()?, 0);
    fs::OpenOptions::new()
        .append(true)
        .open(&f.app.metrics)?
        .write_all(b"\n")?;
    a.collect(&f.app)?;
    assert_eq!(a.pending()?, 1);
    let partial = f.path("overlap.jsonl");
    fs::write(
        &partial,
        format!("{}\n{}\n", f.row(OLD), f.row("2020-08-02T10:00:00Z")),
    )?;
    let mut overlap = f.scope.clone();
    overlap.archives.push(partial);
    assert!(a.preview(&f.app, overlap.clone()).is_err());
    overlap.merge_overlaps = true;
    let merged = a.preview(&f.app, overlap)?;
    assert_eq!(merged.counts.values().sum::<usize>(), 5);
    assert_eq!(merged.duplicates, 1);
    Ok(())
}

#[test]
fn history_private_destination() -> Result<()> {
    let f = Fixture::new()?;
    let mut a = f.device("A", true)?;
    f.append(f.row(OLD))?;
    f.approve(&mut a)?;
    let before = f.remote.refs()?;
    for (id, vis) in [
        ("R_test", "PUBLIC"),
        ("R_test", "INTERNAL"),
        ("different", "PRIVATE"),
        ("R_test", "ERROR"),
    ] {
        *f.remote.policy.borrow_mut() = (id.into(), vis.into());
        assert!(a.exchange(&f.remote, &f.key).is_err());
        assert_eq!(f.remote.refs()?, before);
        assert!(a.pending()? > 0);
    }
    *f.remote.policy.borrow_mut() = ("R_test".into(), "PRIVATE".into());
    let revoked = Revoked::new(&f.remote);
    assert!(a.exchange(&revoked, &f.key).is_err());
    assert_eq!(revoked.transfers.get(), 1, "fetch 한 번, push 호출 0건");
    assert_eq!(f.remote.refs()?, before);
    a.exchange(&f.remote, &f.key)?;
    assert_eq!(a.pending()?, 0);
    // 공개 여부가 바뀌어 아직 보내지 못한 프로젝트를 선택 해제한다.
    f.append(f.row(NEW))?;
    a.collect(&f.app)?;
    assert!(a.exchange(&Revoked::new(&f.remote), &f.key).is_err());
    let muted = a.preview(&f.app, Scope::default())?;
    a.approve(&muted)?;
    let mut b = f.device("B", false)?;
    a.exchange(&f.remote, &f.key)?;
    b.exchange(&f.remote, &f.key)?;
    assert_eq!(b.totals(None, None, None)?.passed, 1);
    assert_eq!(a.pending()?, 0);
    f.approve(&mut a)?;
    a.exchange(&f.remote, &f.key)?;
    b.exchange(&f.remote, &f.key)?;
    assert_eq!(b.totals(None, None, None)?.passed, 2);
    Ok(())
}
#[test]
fn history_ciphertext_only() -> Result<()> {
    use age::secrecy::ExposeSecret;
    let f = Fixture::new()?;
    let mut a = f.device("device-alias-canary", true)?;
    let sid = Uuid::new_v4().to_string();
    let mut event = f.row(NEW);
    event["session"] = json!(&sid);
    f.append(event)?;
    f.approve(&mut a)?;
    a.exchange(&f.remote, &f.key)?;
    let mut wrong = History::open(&f.path("wrong"))?;
    assert!(
        wrong
            .bind(&f.remote, "wrong", &Identity::generate(), false)
            .is_err()
    );
    let mut b = f.device("B", false)?;
    b.exchange(&f.remote, &f.key)?;
    assert_eq!(b.totals(None, Some(f.project), None)?.passed, 1);
    let mut bytes = f.remote.refs()?;
    for line in String::from_utf8(f.remote.git(&["rev-list", "--objects", "--all"])?)?.lines() {
        bytes.extend(
            f.remote
                .git(&["cat-file", "-p", line.split_whitespace().next().unwrap()])?,
        );
    }
    let names = String::from_utf8(f.remote.git(&[
        "ls-tree",
        "--name-only",
        &format!("refs/heads/devices/{}", a.device()?),
    ])?)?;
    for name in names.lines() {
        let cipher = f.remote.git(&[
            "show",
            &format!("refs/heads/devices/{}:{name}", a.device()?),
        ])?;
        assert!(age::decrypt(&Identity::generate(), &cipher).is_err());
        let plain = String::from_utf8(age::decrypt(&f.key, &cipher)?)?;
        for private in [
            &sid[..],
            "private-source-canary",
            "private-prompt-canary",
            "error-canary",
        ] {
            assert!(!plain.contains(private));
        }
        assert!(plain.contains("project-alias-canary"));
    }
    let text = String::from_utf8_lossy(&bytes);
    let key = f.key.to_string();
    for secret in [
        "device-alias-canary",
        "project-alias-canary",
        "private-source-canary",
        "private-prompt-canary",
        "error-canary",
        key.expose_secret(),
    ] {
        assert!(!text.contains(secret));
    }
    Ok(())
}
#[test]
fn history_concurrent_retry() -> Result<()> {
    let f = Fixture::new()?;
    let mut a = f.device("A", true)?;
    let mut b = f.device("B", false)?;
    f.append(f.row(OLD))?;
    f.append(f.row(OLD))?;
    f.approve(&mut a)?;
    f.approve(&mut b)?;
    let other_remote = Local {
        path: f.remote.path.clone(),
        policy: RefCell::new(("R_test".into(), "PRIVATE".into())),
    };
    let gate = std::sync::Barrier::new(2);
    let key = &f.key;
    std::thread::scope(|threads| -> Result<()> {
        let g = &gate;
        let second = threads.spawn(move || {
            g.wait();
            b.exchange(&other_remote, key)
        });
        gate.wait();
        a.exchange(&f.remote, key)?;
        second.join().expect("두 번째 장비")?;
        Ok(())
    })?;
    drop(a);
    let mut a = History::open(&f.path("A"))?;
    a.exchange(&f.remote, &f.key)?;
    let refs = f.remote.refs()?;
    a.exchange(&f.remote, &f.key)?;
    assert_eq!(refs, f.remote.refs()?);
    assert_eq!(a.totals(None, None, None)?.passed, 4);
    // 원격에서 push를 받았지만 로컬 ACK 트랜잭션 전에 프로세스가 종료된 상태.
    f.append(f.row(NEW))?;
    a.collect(&f.app)?;
    let revoked = Revoked::new(&f.remote);
    assert!(a.exchange(&revoked, &f.key).is_err());
    let staged = get::<Value>(&a.db, "staged")?.unwrap();
    let target = format!(
        "{}:refs/heads/devices/{}",
        staged["tip"].as_str().unwrap(),
        a.device()?
    );
    ensure!(
        Command::new("git")
            .arg("--git-dir")
            .arg(f.path("A/transport.git"))
            .args(["push", "--quiet", &f.remote.url(), &target])
            .status()?
            .success()
    );
    drop(a);
    let refs = f.remote.refs()?;
    let mut a = History::open(&f.path("A"))?;
    a.exchange(&f.remote, &f.key)?;
    assert_eq!(a.pending()?, 0);
    assert_eq!(refs, f.remote.refs()?);
    assert_eq!(a.totals(None, None, None)?.passed, 5);
    Ok(())
}
#[test]
fn history_scoped_totals() -> Result<()> {
    let mut f = Fixture::new()?;
    let mut a = f.device("A", true)?;
    let mut b = f.device("B", false)?;
    f.append(f.row(OLD))?;
    f.append(f.row(NEW))?;
    f.approve(&mut b)?;
    fs::write(&f.app.metrics, "")?;
    let other = f.path("other/private-source-canary");
    fs::create_dir_all(&other)?;
    f.app.repos.push(other);
    f.append(f.row(NEW))?;
    let mut row = f.row(NEW);
    row["repo"] = json!(f.app.repos[0]);
    for _ in 0..3 {
        f.append(row.clone())?;
    }
    row["steps_run"] = json!(0);
    row["files"] = json!(1);
    f.append(row)?;
    f.append(json!({"hook":"dispatch","decision":"started","repo":f.app.repos[0],"dispatch_id":"dispatch-private","ts":NEW}))?;
    f.append(json!({"hook":"dispatch","decision":"verified","dispatch_id":"dispatch-private","outcome":"passed","ts":NEW}))?;
    for phase in ["review", "done"] {
        f.append(json!({"hook":"loop","decision":phase,"repo":f.app.repos[0],"ts":NEW,"round":2,"remaining":0}))?;
    }
    let p = a.preview(&f.app, f.scope.clone())?;
    assert!(p.ambiguous > 0);
    a.approve(&p)?;
    a.exchange(&f.remote, &f.key)?;
    b.exchange(&f.remote, &f.key)?;
    let total = b.totals(None, Some(f.project), None)?;
    assert!(total.loops.values().any(|s| s.contains("루프 완료")));
    assert_eq!((total.passed, total.started, total.verified), (5, 1, 1));
    assert_eq!(b.totals(Some(a.device()?), None, None)?.passed, 3);
    assert_eq!(b.totals(Some(b.device()?), None, None)?.passed, 2);
    assert_eq!(
        b.totals(None, Some(f.project), Some("2020-01-01".parse()?))?
            .passed,
        4
    );
    Ok(())
}
#[test]
fn history_usage_replacement() -> Result<()> {
    let f = Fixture::new()?;
    let mut a = f.device("A", true)?;
    let mut b = f.device("B", false)?;
    let mut row = f.row(NEW);
    row["session"] = json!(Uuid::new_v4());
    let sid = row["session"].as_str().unwrap().to_owned();
    f.append(row.clone())?;
    row["session"] = json!(Uuid::new_v4());
    f.append(row)?;
    for (i, tokens) in [100u64, 130].into_iter().enumerate() {
        fs::write(
            f.app.harness_bin.join("model_usage.py"),
            format!(
                "def usage(agent,sid):\n if sid=='{sid}': return dict(model='fixture-model',tokens=dict(input={tokens},output=0,cached=9999),subagents=[])\n"
            ),
        )?;
        if i == 0 {
            f.approve(&mut a)?;
        }
        a.refresh_usage(&f.app, true)?;
        a.exchange(&f.remote, &f.key)?;
        b.exchange(&f.remote, &f.key)?;
        let t = b.totals(None, None, None)?;
        assert_eq!(t.tokens.get("fixture-model"), Some(&tokens));
        assert_eq!(t.missing, 1);
    }
    Ok(())
}
#[test]
fn history_offline_reopen() -> Result<()> {
    let f = Fixture::new()?;
    let mut a = f.device("A", true)?;
    let mut b = f.device("B", false)?;
    f.approve(&mut a)?;
    drop(a);
    for _ in 0..10 {
        f.append(f.row(NEW))?;
    }
    let mut a = History::open(&f.path("A"))?;
    a.collect(&f.app)?;
    *f.remote.policy.borrow_mut() = ("R_test".into(), "ERROR".into());
    assert!(a.exchange(&f.remote, &f.key).is_err());
    assert!(a.pending()? >= 10);
    assert_eq!(
        crate::snapshot(&f.app, &f.app.repos[0], "")?.summary.passed,
        10
    );
    drop(a);
    let mut a = History::open(&f.path("A"))?;
    *f.remote.policy.borrow_mut() = ("R_test".into(), "PRIVATE".into());
    a.exchange(&f.remote, &f.key)?;
    b.exchange(&f.remote, &f.key)?;
    assert_eq!(b.totals(None, None, None)?.passed, 10);
    Ok(())
}

#[test]
fn connection_archive_listing() -> Result<()> {
    let key = Identity::generate();
    let archive = Uuid::new_v4();
    let marker = json!({"version":1,"archive":archive,"recipient":key.to_public().to_string()});
    let node = |slug: &str, visibility: &str, doc: Option<Value>| {
        let blob = doc.map(|v| {
            let text = v.to_string();
            json!({"__typename":"Blob","byteSize":text.len(),"isBinary":false,"text":text})
        });
        json!({"nameWithOwner":slug,"id":format!("id-{slug}"),"visibility":visibility,"marker":blob})
    };
    let page = |nodes: Vec<Value>, next: bool| json!({"data":{"viewer":{"repositories":{"nodes":nodes,"pageInfo":{"hasNextPage":next,"endCursor":"fixture"}}}}});
    let valid = node("owner/z", "PRIVATE", Some(marker.clone()));
    let mut bad = marker.clone();
    bad["recipient"] = json!("invalid");
    let pages = json!([
        page(
            vec![
                valid.clone(),
                node("owner/public", "PUBLIC", Some(marker.clone())),
                node("org/internal", "INTERNAL", Some(marker.clone())),
                node("owner/work", "PRIVATE", None),
                node("owner/damaged", "PRIVATE", Some(bad)),
                node("not a repo", "PRIVATE", Some(marker.clone()))
            ],
            true
        ),
        page(vec![valid, node("org/a", "PRIVATE", Some(marker))], false)
    ]);
    let rows = super::archives::archive_choices(&pages.to_string())?;
    assert_eq!(
        rows.iter().map(|r| r.slug.as_str()).collect::<Vec<_>>(),
        ["org/a", "owner/z"]
    );
    assert_eq!(rows[0].archive, archive);
    assert!(
        super::archives::archive_choices(&json!([page(vec![], false)]).to_string())?.is_empty()
    );
    assert!(super::archives::archive_choices(&json!([page(vec![], true)]).to_string()).is_err());
    assert!(
        super::archives::archive_choices(r#"[{"errors":[{"message":"denied"}],"data":null}]"#)
            .is_err()
    );
    Ok(())
}
#[test]
fn connection_selected_archive() -> Result<()> {
    let f = Fixture::new()?;
    let mut a = f.device("A", true)?;
    f.append(f.row(OLD))?;
    f.approve(&mut a)?;
    a.exchange(&f.remote, &f.key)?;
    let l = a.link()?;
    let chosen = ArchiveChoice {
        slug: f.remote.source(),
        repo_id: l.repo_id,
        archive: l.archive,
    };
    let stale_id = ArchiveChoice {
        repo_id: "changed".into(),
        ..chosen.clone()
    };
    let replaced = ArchiveChoice {
        archive: Uuid::new_v4(),
        ..chosen.clone()
    };
    let mut b = History::open(&f.path("B"))?;
    let saved = std::cell::Cell::new(0);
    let save = || {
        saved.set(saved.get() + 1);
        Ok(())
    };
    for selection in [&stale_id, &replaced] {
        assert!(
            b.bind_storing(&f.remote, "B", &f.key, false, Some(selection), save)
                .is_err()
        );
    }
    assert!(
        b.bind_storing(
            &f.remote,
            "B",
            &Identity::generate(),
            false,
            Some(&chosen),
            save
        )
        .is_err()
    );
    f.remote.policy.borrow_mut().1 = "PUBLIC".into();
    assert!(
        b.bind_storing(&f.remote, "B", &f.key, false, Some(&chosen), save)
            .is_err()
    );
    assert_eq!(saved.get(), 0);
    f.remote.policy.borrow_mut().1 = "PRIVATE".into();
    let before = f.remote.refs()?;
    b.bind_storing(&f.remote, "B", &f.key, false, Some(&chosen), save)?;
    assert_eq!(saved.get(), 1);
    assert!(b.status()?.scope.is_none());
    f.append(f.row(NEW))?;
    b.collect(&f.app)?;
    b.exchange(&f.remote, &f.key)?;
    assert_eq!(b.totals(None, None, None)?.passed, 1);
    assert_eq!(b.pending()?, 0);
    assert_eq!(before, f.remote.refs()?);
    Ok(())
}
