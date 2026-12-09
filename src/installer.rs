//! Authenticated resources are stored outside the application bundle.
use crate::config::{patch_json, read_object};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Installation {
    pub source: String,
    pub current: String,
    pub previous: String,
}
#[derive(Deserialize)]
struct Manifest {
    schema: u32,
    bin: String,
    links: Vec<Link>,
}
#[derive(Deserialize)]
struct Link {
    source: String,
    target: String,
}

pub fn validate_source(source: &str) -> Result<()> {
    let parts: Vec<_> = source.split('/').collect();
    ensure!(
        parts.len() == 2
            && parts.iter().all(|p| !p.is_empty()
                && !p.starts_with(['-', '.'])
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))),
        "비공개 GitHub 레포를 owner/repo 형식으로 입력하세요"
    );
    Ok(())
}
fn safe_relative(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && Path::new(value)
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
        "허용되지 않은 상대 경로입니다"
    );
    Ok(())
}
pub fn connect_link(root: &Path, home: &Path, source: &str, target: &str) -> Result<()> {
    safe_relative(source)?;
    safe_relative(target)?;
    ensure!(
        target.starts_with(".claude/") || target.starts_with(".codex/"),
        "지원하지 않는 설정 위치입니다"
    );
    let root = root.canonicalize()?;
    let source = root.join(source).canonicalize()?;
    ensure!(
        source.starts_with(&root) && source.is_file(),
        "설치 폴더 밖의 파일은 연결하지 않습니다"
    );
    let target = home.join(target);
    if fs::symlink_metadata(&target).is_ok() {
        ensure!(
            fs::read_link(&target).ok().as_ref() == Some(&source),
            "기존 설정과 충돌합니다. 파일을 보존했습니다"
        );
        return Ok(());
    }
    let parent = target.parent().context("잘못된 설정 경로")?;
    fs::create_dir_all(parent)?;
    ensure!(
        parent.canonicalize()?.starts_with(home.canonicalize()?),
        "설정 폴더가 홈 밖을 가리킵니다"
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(source, target)?;
    #[cfg(not(unix))]
    anyhow::bail!("macOS에서 지원합니다");
    Ok(())
}
fn command(program: &str, args: &[&str], stage: &str) -> Result<String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    let (code, text) = crate::harness::run(cmd, None, 180).map_err(|_| {
        anyhow::anyhow!("{stage}: 실행 실패 또는 시간 초과. 도구 설치 상태를 확인하세요")
    })?;
    ensure!(
        code == 0,
        "{stage}: 실패했습니다. 인증·접근 권한·도구 상태를 확인하세요"
    );
    Ok(text)
}
pub fn inspect() -> String {
    let mut lines = Vec::new();
    for tool in ["git", "python3", "gh", "claude", "codex", "orca"] {
        let ok = command(tool, &["--version"], "도구 점검").is_ok();
        lines.push(format!(
            "{tool}: {}",
            if ok {
                "준비됨"
            } else {
                "설치 또는 PATH 확인 필요"
            }
        ));
    }
    lines.push(
        if command(
            "gh",
            &["auth", "status", "--hostname", "github.com"],
            "인증 점검",
        )
        .is_ok()
        {
            "GitHub 인증: 준비됨"
        } else {
            "GitHub 인증 필요: 터미널에서 gh auth login 실행"
        }
        .into(),
    );
    lines.join("\n")
}
pub fn load(base: &Path) -> Result<Installation> {
    let state: Installation =
        serde_json::from_value(read_object(&base.join("installation.json"))?)?;
    for sha in [&state.current, &state.previous] {
        ensure!(
            sha.is_empty() || (sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit())),
            "설치 기록의 커밋 형식이 잘못되었습니다"
        );
    }
    Ok(state)
}
fn save(base: &Path, state: &Installation) -> Result<()> {
    patch_json(
        &base.join("installation.json"),
        serde_json::to_value(state)?,
    )
}
pub fn validate_release_path(root: &Path) -> Result<PathBuf> {
    Ok(root.join(validate_release(root)?.bin))
}
fn validate_release(root: &Path) -> Result<Manifest> {
    let manifest: Manifest = serde_json::from_slice(
        &fs::read(root.join("boorstar-install.json"))
            .context("비공개 레포에 boorstar-install.json이 필요합니다")?,
    )?;
    ensure!(manifest.schema == 1, "지원하지 않는 설치 manifest입니다");
    safe_relative(&manifest.bin)?;
    for link in &manifest.links {
        safe_relative(&link.source)?;
        safe_relative(&link.target)?;
        ensure!(
            link.target.starts_with(".claude/") || link.target.starts_with(".codex/"),
            "지원하지 않는 설정 위치입니다"
        );
    }
    let canonical = root.canonicalize()?;
    let bin = root.join(&manifest.bin).canonicalize()?;
    ensure!(
        bin.starts_with(&canonical),
        "엔진 경로가 설치 폴더 밖을 가리킵니다"
    );
    for file in ["doctor.py", "dispatch.py", "report.py", "spec_trace.py"] {
        ensure!(
            bin.join(file).is_file(),
            "필수 엔진 파일 {file}이 없습니다. 하네스 원격 버전을 확인하세요"
        );
    }
    command(
        "python3",
        &[
            "-I",
            "-B",
            "-c",
            "import sys; assert sys.version_info >= (3,9)",
        ],
        "Python 3.9+ 점검",
    )?;
    Ok(manifest)
}
/// Download a pinned commit, validate before changing the active engine.
pub fn install(base: &Path, source: &str, notify: &dyn Fn(String)) -> Result<PathBuf> {
    validate_source(source)?;
    notify("GitHub 인증 확인 중".into());
    command(
        "gh",
        &["auth", "status", "--hostname", "github.com"],
        "GitHub 로그인 필요 (gh auth login)",
    )?;
    notify("비공개 레포 접근 확인 중".into());
    let info = command(
        "gh",
        &["api", &format!("repos/{source}")],
        "레포 접근 권한 확인",
    )?;
    let info: serde_json::Value = serde_json::from_str(&info)?;
    ensure!(info["private"] == true, "비공개 레포만 설치할 수 있습니다");
    let branch = info["default_branch"]
        .as_str()
        .context("기본 브랜치가 없습니다")?;
    let sha = command(
        "gh",
        &[
            "api",
            &format!("repos/{source}/commits/{branch}"),
            "--jq",
            ".sha",
        ],
        "설치 커밋 조회",
    )?;
    let sha = sha.trim();
    ensure!(
        sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()),
        "잘못된 커밋 응답"
    );
    let releases = base.join("releases");
    fs::create_dir_all(&releases)?;
    let release = releases.join(sha);
    if !release.exists() {
        notify("비공개 소스 다운로드 중".into());
        let staging = tempfile::tempdir_in(&releases)?;
        let checkout = staging.path().join("source");
        command(
            "gh",
            &[
                "repo",
                "clone",
                source,
                checkout.to_str().context("경로 오류")?,
                "--",
                "--no-checkout",
            ],
            "비공개 다운로드",
        )?;
        command(
            "git",
            &[
                "-C",
                checkout.to_str().unwrap(),
                "checkout",
                "--detach",
                sha,
            ],
            "고정 커밋 체크아웃",
        )?;
        validate_release(&checkout)?;
        fs::rename(checkout, &release)?;
    }
    notify("엔진 검사 중".into());
    let manifest = validate_release(&release)?;
    let mut state = load(base)?;
    if state.current != sha {
        state.previous = state.current;
        state.current = sha.into();
    }
    state.source = source.into();
    save(base, &state)?;
    notify("엔진 준비 완료 · 작업 환경 연결을 실행하세요".into());
    Ok(release.join(manifest.bin))
}
pub fn rollback(base: &Path) -> Result<PathBuf> {
    let mut state = load(base)?;
    ensure!(!state.previous.is_empty(), "이전 설치가 없습니다");
    let root = base.join("releases").join(&state.previous);
    let manifest = validate_release(&root)?;
    std::mem::swap(&mut state.current, &mut state.previous);
    save(base, &state)?;
    Ok(root.join(manifest.bin))
}
pub fn connect(base: &Path, home: &Path, notify: &dyn Fn(String)) -> Result<()> {
    let state = load(base)?;
    ensure!(!state.current.is_empty(), "엔진을 먼저 설치하세요");
    let root = base.join("releases").join(state.current);
    let manifest = validate_release(&root)?;
    let ledger_path = base.join("links.json");
    let mut ledger = read_object(&ledger_path)?;
    for link in &manifest.links {
        safe_relative(&link.target)?;
        let target = home.join(&link.target);
        if let Some(parent) = target.parent().filter(|p| p.exists()) {
            ensure!(
                parent.canonicalize()?.starts_with(home.canonicalize()?),
                "설정 폴더가 홈 밖을 가리킵니다"
            );
        }
        if let Some(old) = ledger[&link.target].as_str()
            && fs::read_link(&target).ok().as_ref() == Some(&PathBuf::from(old))
        {
            let new = root.join(&link.source).canonicalize()?;
            ensure!(
                new.starts_with(root.canonicalize()?) && new.is_file(),
                "설치 폴더 밖의 링크입니다"
            );
            if new != Path::new(old) {
                let temp = tempfile::tempdir_in(target.parent().context("링크 경로 오류")?)?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(&new, temp.path().join("link"))?;
                fs::rename(temp.path().join("link"), &target)?;
            }
        }
        notify(format!("개인 설정 연결: {}", link.target));
        connect_link(&root, home, &link.source, &link.target)?;
        ledger[&link.target] = serde_json::json!(root.join(&link.source).canonicalize()?);
        patch_json(&ledger_path, ledger.clone())?;
    }
    connect_codex_state(home)?;
    let marketplace: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(".claude-plugin/marketplace.json"))?)?;
    let name = marketplace["name"]
        .as_str()
        .context("마켓플레이스 이름이 없습니다")?;
    let stable = base.join("marketplace");
    if fs::symlink_metadata(&stable).is_ok() {
        ensure!(
            fs::read_link(&stable)?.starts_with(base.join("releases")),
            "관리 대상이 아닌 마켓플레이스 경로입니다"
        );
        let tmp = tempfile::tempdir_in(base)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&root, tmp.path().join("link"))?;
        fs::rename(tmp.path().join("link"), &stable)?;
    } else {
        #[cfg(unix)]
        std::os::unix::fs::symlink(&root, &stable)?;
    }
    let registrations_path = base.join("registrations.json");
    let mut registrations = read_object(&registrations_path)?;
    let canonical_root = root.canonicalize()?;
    for tool in ["claude", "codex"] {
        notify(format!("{tool} 플러그인 연결 중"));
        let listed = command(
            tool,
            &["plugin", "marketplace", "list", "--json"],
            "마켓플레이스 조회",
        )?;
        let listed: serde_json::Value = serde_json::from_str(&listed)?;
        let entries = if tool == "claude" {
            listed.as_array()
        } else {
            listed["marketplaces"].as_array()
        }
        .context("마켓플레이스 응답 형식 오류")?;
        let existing = entries.iter().find(|e| e["name"] == name);
        let mut register = existing.is_none();
        if let Some(existing) = existing {
            let source = if tool == "claude" {
                existing["path"].as_str()
            } else {
                existing["marketplaceSource"]["source"].as_str()
            };
            let canonical_source = source.and_then(|p| Path::new(p).canonicalize().ok());
            let current = canonical_source.as_ref() == Some(&canonical_root);
            let owned = canonical_source.as_ref().is_some_and(|p| {
                registrations[tool]
                    .as_str()
                    .is_some_and(|old| p == Path::new(old))
            });
            ensure!(
                current || owned,
                "{tool}: 기존 마켓플레이스와 충돌합니다. 기존 연결을 보존했습니다"
            );
            if !current {
                command(
                    tool,
                    &["plugin", "marketplace", "remove", name],
                    "이전 관리 마켓플레이스 연결 해제",
                )?;
                register = true;
            }
        }
        if register {
            let result = command(
                tool,
                &[
                    "plugin",
                    "marketplace",
                    "add",
                    stable.to_str().context("경로 오류")?,
                ],
                "마켓플레이스 등록",
            );
            if let Err(error) = result {
                if let Some(old) = registrations[tool].as_str() {
                    let restored = command(
                        tool,
                        &["plugin", "marketplace", "add", old],
                        "이전 마켓플레이스 복구",
                    )
                    .is_ok();
                    notify(
                        if restored {
                            "이전 마켓플레이스 연결을 복구했습니다"
                        } else {
                            "마켓플레이스 연결 복구가 필요합니다"
                        }
                        .into(),
                    );
                }
                return Err(error);
            }
        }
        registrations[tool] = serde_json::json!(canonical_root);
        patch_json(&registrations_path, registrations.clone())?;
        let plugin = format!("harness-core@{name}");
        command(
            tool,
            &[
                "plugin",
                if tool == "claude" { "install" } else { "add" },
                &plugin,
            ],
            "플러그인 설치",
        )?;
        if tool == "claude" {
            command(tool, &["plugin", "update", &plugin], "플러그인 업데이트")?;
        }
    }
    notify("연결 완료 · Claude/Codex 재시작과 훅 신뢰 승인이 필요합니다".into());
    Ok(())
}

/// Preserve comments and unrelated Codex settings; reject malformed documents.
pub fn connect_codex_state(home: &Path) -> Result<()> {
    use std::io::Write;
    let path = home.join(".codex/config.toml");
    let before = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let mut document = before
        .parse::<toml_edit::DocumentMut>()
        .context("Codex 설정이 손상되어 보존했습니다")?;
    if document.get("sandbox_workspace_write").is_none() {
        document["sandbox_workspace_write"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    if document["sandbox_workspace_write"]
        .get("writable_roots")
        .is_none()
    {
        document["sandbox_workspace_write"]["writable_roots"] =
            toml_edit::value(toml_edit::Array::new());
    }
    let roots = document["sandbox_workspace_write"]["writable_roots"]
        .as_array_mut()
        .context("writable_roots 형식을 확인하세요")?;
    let state = home.join(".claude/harness-state").display().to_string();
    if !roots.iter().any(|v| v.as_str() == Some(&state)) {
        roots.push(state);
    }
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    if let Ok(meta) = fs::metadata(&path) {
        temp.as_file().set_permissions(meta.permissions())?;
    }
    temp.write_all(document.to_string().as_bytes())?;
    ensure!(
        fs::read_to_string(&path).unwrap_or_default() == before,
        "다른 프로그램이 Codex 설정을 변경했습니다"
    );
    temp.persist(path)?;
    Ok(())
}
