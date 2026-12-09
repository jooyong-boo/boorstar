//! macOS의 키체인과 GitHub를 실제 사용하는 수동 검증. 기본 테스트에서는 실행하지 않는다.
#![cfg(target_os = "macos")]
use anyhow::{Context, Result, ensure};
use boorstar::{AppConfig, sync::*};
use chrono::Utc;
use serde_json::json;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use uuid::Uuid;

fn append(path: &Path, hook: &str, decision: &str) -> Result<()> {
    let row = json!({"ts":Utc::now(),"hook":hook,"decision":decision,"repo":"fixture-checkout","agent":"codex","steps_run":1,"round":2,"remaining":0,"prompt":"synthetic-text-must-stay-local"});
    writeln!(fs::OpenOptions::new().append(true).open(path)?, "{row}")?;
    Ok(())
}
#[test]
#[ignore = "명시한 QA 폴더와 gh 로그인으로 전용 비공개 레포를 검증한다"]
fn github_keychain_two_local_profiles() -> Result<()> {
    let base = PathBuf::from(
        std::env::var_os("BOORSTAR_SYNC_QA_HOME").context("별도 QA 임시 폴더가 필요합니다")?,
    )
    .canonicalize()?;
    ensure!(
        base.starts_with(std::env::temp_dir().canonicalize()?),
        "QA 전용 임시 폴더를 지정하세요"
    );
    let owner = std::env::var("BOORSTAR_SYNC_QA_OWNER")?;
    let slug = format!("{owner}/boorstar-sync-test");
    let marker = base.join("qa-repository");
    if base.read_dir()?.next().is_none() {
        fs::write(&marker, &slug)?;
    } else {
        ensure!(
            fs::read_to_string(&marker).ok().as_deref() == Some(&slug),
            "비어 있는 임시 폴더 또는 이 검증 레포에 연결했던 QA 폴더를 지정하세요"
        );
    }
    let root = base.join("fixture-checkout");
    ensure!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()?
            .success()
    );
    let app = AppConfig {
        repos: vec![root.clone()],
        metrics: base.join("synthetic.jsonl"),
        harness_bin: base.join("empty-bin"),
        harness_home: base.join("empty-engine"),
        ..Default::default()
    };
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&app.metrics)?;
    let reader = AppConfig {
        repos: vec![],
        ..app.clone()
    };
    let first = base.join("first");
    let second = base.join("second");
    app.save(&first.join("config.json"))?;
    reader.save(&second.join("config.json"))?;
    let mut a = History::open(&first.join("history-sync"))?;
    let previous = a.status()?;
    if previous.device.is_none() {
        a.connect(
            &slug,
            "검증 Mac A",
            ConnectionMode::Create,
            String::new().into(),
        )?;
    } else {
        ensure!(previous.source == slug, "게시 장비의 QA 레포가 다릅니다");
    }
    let mut b = History::open(&second.join("history-sync"))?;
    let receiver = b.status()?;
    if receiver.device.is_none() {
        b.connect(&slug, "검증 Mac B", ConnectionMode::Join, a.recovery()?)?;
    } else {
        ensure!(receiver.source == slug, "수신 장비의 QA 레포가 다릅니다");
    }
    let project = previous
        .scope
        .and_then(|s| s.mappings.into_iter().find(|m| m.root == root))
        .map(|m| m.project)
        .unwrap_or_else(Uuid::new_v4);
    let scope = Scope {
        mappings: vec![Mapping {
            root,
            project,
            alias: "검증 프로젝트".into(),
        }],
        ..Default::default()
    };
    a.pause(false)?;
    b.pause(false)?;
    a.synchronize(&app)?;
    b.synchronize(&reader)?;
    let before = b.totals(None, Some(project), None)?;
    let prior_preview = a.preview(&app, scope.clone())?;
    let prior_count: usize = prior_preview.counts.values().sum();
    append(&app.metrics, "stop_verify", "pass")?;
    append(&app.metrics, "loop", "done")?;
    let p = a.preview(&app, scope)?;
    ensure!(p.counts.values().sum::<usize>() == prior_count + 2 && a.pending()? == 0);
    b.synchronize(&reader)?;
    ensure!(b.totals(None, Some(project), None)?.passed == before.passed);
    a.approve(&p)?;
    a.synchronize(&app)?;
    b.synchronize(&reader)?;
    ensure!(b.totals(None, Some(project), None)?.passed == before.passed + 1);
    // 게시자·수신자가 방금 직전 주기를 놓쳤을 때 각각 한 주기씩 기다린다.
    let start = Instant::now();
    append(&app.metrics, "stop_verify", "block")?;
    std::thread::sleep(Duration::from_secs(20));
    a.synchronize(&app)?;
    std::thread::sleep(Duration::from_secs(20));
    b.synchronize(&reader)?;
    let elapsed = start.elapsed();
    ensure!(b.totals(None, Some(project), None)?.failed == before.failed + 1);
    drop(a);
    for _ in 0..10 {
        append(&app.metrics, "stop_verify", "pass")?;
    }
    let mut a = History::open(&first.join("history-sync"))?;
    a.synchronize(&app)?;
    b.synchronize(&reader)?;
    ensure!(b.totals(None, Some(project), None)?.passed == before.passed + 11 && a.pending()? == 0);
    // UI 확인에 쓰는 격리 상태를 유지한다. 다른 실행 파일의 키체인 권한을 요청하지 않는다.
    a.pause(true)?;
    b.pause(true)?;
    println!(
        "합성 GitHub 왕복 {:.1}초, 재시작 후 10건, 로컬 체크아웃 없는 수신 확인",
        elapsed.as_secs_f64()
    );
    ensure!(
        elapsed < Duration::from_secs(60),
        "정상 상태의 60초 목표 초과"
    );
    Ok(())
}
