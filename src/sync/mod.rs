//! 선택한 하네스 기록만 담는 장비별 암호화 보관소.
mod archives;
mod collect;
mod git;
mod keys;
mod usage;

use crate::AppConfig;
use age::x25519::Identity;
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Local, NaiveDate, Utc};
use fs2::FileExt;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub use archives::discover_archives;
pub use git::Github;
pub use keys::ConnectionMode;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Mapping {
    pub root: PathBuf,
    pub project: Uuid,
    pub alias: String,
}
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Scope {
    pub mappings: Vec<Mapping>,
    pub archives: Vec<PathBuf>,
    pub merge_overlaps: bool,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Preview {
    pub id: String,
    pub counts: BTreeMap<String, usize>,
    pub excluded: usize,
    pub ambiguous: usize,
    pub duplicates: usize,
    pub first: Option<DateTime<Utc>>,
    pub last: Option<DateTime<Utc>>,
    pub sample: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Agent {
    Claude,
    Codex,
    Unknown,
}
impl Agent {
    fn from_metric(v: Option<&str>) -> Self {
        match v {
            Some("claude") => Self::Claude,
            Some("codex") => Self::Codex,
            _ => Self::Unknown,
        }
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum LoopPhase {
    Started,
    Blocked,
    Review,
    Completed,
    Stopped,
    Limit,
    Stalled,
    Changed,
    Error,
}
impl LoopPhase {
    fn label(self) -> &'static str {
        match self {
            Self::Started => "시작",
            Self::Blocked => "기준 미충족",
            Self::Review => "리뷰",
            Self::Completed => "완료",
            Self::Stopped => "종료",
            Self::Limit => "라운드 상한",
            Self::Stalled => "진전 없음",
            Self::Changed => "기준 변경",
            Self::Error => "판정 오류",
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
enum Outcome {
    Pass,
    Fail,
    Started,
    Fallback,
    Uncertain,
    Verified,
    VerificationFailed,
    Loop {
        phase: LoopPhase,
        round: Option<u64>,
        remaining: Option<u64>,
    },
}
impl Outcome {
    fn label(&self) -> String {
        match self {
            Self::Pass => "검증 통과",
            Self::Fail => "검증 실패",
            Self::Started => "위임 시작",
            Self::Fallback => "위임 복귀",
            Self::Uncertain => "결과 미확인",
            Self::Verified => "위임 검증 성공",
            Self::VerificationFailed => "위임 검증 실패",
            Self::Loop {
                phase,
                round,
                remaining,
            } => {
                return format!(
                    "루프 {} · {}라운드 · 남은 항목 {}",
                    phase.label(),
                    number(*round),
                    number(*remaining)
                );
            }
        }
        .into()
    }
}
fn number(n: Option<u64>) -> String {
    n.map(|v| v.to_string()).unwrap_or_else(|| "—".into())
}
#[derive(Clone, Debug, Serialize, Deserialize)]
enum Detail {
    Event {
        outcome: Outcome,
        agent: Agent,
        duration_ms: Option<u64>,
    },
    Usage {
        models: Option<BTreeMap<String, u64>>,
    },
    Removed,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Item {
    id: Uuid,
    project: Uuid,
    ts: DateTime<Utc>,
    detail: Detail,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    version: u8,
    archive: Uuid,
    device: Uuid,
    alias: String,
    projects: BTreeMap<Uuid, String>,
    posted: DateTime<Utc>,
    #[serde(default)]
    part: u32,
    items: Vec<Item>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Link {
    source: String,
    repo_id: String,
    archive: Uuid,
    marker: String,
    recipient: String,
    device: Uuid,
    alias: String,
}
#[derive(Default, Clone, Debug)]
pub struct Totals {
    pub passed: usize,
    pub failed: usize,
    pub started: usize,
    pub verified: usize,
    pub fallback: usize,
    pub uncertain: usize,
    pub verification_failed: usize,
    pub tokens: BTreeMap<String, u64>,
    pub missing: usize,
    pub recent: Vec<String>,
    pub loops: BTreeMap<(Uuid, Uuid), String>,
}
#[derive(Default, Clone)]
pub struct Status {
    pub source: String,
    pub device: Option<Uuid>,
    pub alias: String,
    pub enabled: bool,
    pub pending: u64,
    pub local: Option<DateTime<Utc>>,
    pub fetched: Option<DateTime<Utc>>,
    pub devices: BTreeMap<Uuid, String>,
    pub projects: BTreeMap<Uuid, String>,
    pub posts: BTreeMap<Uuid, DateTime<Utc>>,
    pub scope: Option<Scope>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveChoice {
    pub slug: String,
    repo_id: String,
    archive: Uuid,
}
pub(crate) struct RepoInfo {
    id: String,
    visibility: String,
    empty: bool,
}
pub(crate) trait Repository {
    fn url(&self) -> String;
    fn info(&self) -> Result<RepoInfo>;
    fn source(&self) -> String {
        self.url()
    }
}
pub struct History {
    db: Connection,
    root: PathBuf,
    lock: fs::File,
}
impl Drop for History {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.lock);
    }
}
fn get<T: DeserializeOwned>(db: &Connection, k: &str) -> Result<Option<T>> {
    let v: Option<String> = db
        .query_row("SELECT v FROM kv WHERE k=?", [k], |r| r.get(0))
        .optional()?;
    v.map(|s| serde_json::from_str(&s).map_err(Into::into))
        .transpose()
}
fn set(db: &Connection, k: &str, v: &impl Serialize) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO kv(k,v) VALUES(?,?)",
        params![k, serde_json::to_string(v)?],
    )?;
    Ok(())
}
fn update_item(db: &Connection, device: Uuid, item: &Item, publish: bool) -> Result<()> {
    let body = serde_json::to_string(item)?;
    let n=db.execute("INSERT INTO items(device,id,project,time,body) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(device,id) DO UPDATE SET project=?3,time=?4,body=?5 WHERE body<>?5",
        params![device.to_string(),item.id.to_string(),item.project.to_string(),item.ts.timestamp_millis(),body])?;
    if publish && n > 0 {
        db.execute(
            "INSERT INTO outbox(id,body) VALUES(?,?)",
            params![item.id.to_string(), body],
        )?;
    }
    Ok(())
}
fn aliases(db: &Connection, table: &str) -> Result<BTreeMap<Uuid, String>> {
    let mut q = db.prepare(&format!("SELECT id,alias FROM {table}"))?;
    let mut out = BTreeMap::new();
    for row in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (k, v) = row?;
        out.insert(k.parse()?, v);
    }
    Ok(out)
}
fn valid_alias(s: &str) -> bool {
    !s.trim().is_empty() && s.chars().count() <= 64 && !s.chars().any(char::is_control)
}
impl History {
    pub fn open(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        }
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("worker.lock"))?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(750);
        loop {
            match FileExt::try_lock_exclusive(&lock) {
                Ok(()) => break,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(e) => return Err(e).context("다른 Boorstar 창에서 동기화 중입니다"),
            }
        }
        let db = Connection::open(root.join("history.sqlite3"))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
         CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY,v TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS items(device TEXT,id TEXT,project TEXT,time INTEGER,body TEXT,PRIMARY KEY(device,id));
         CREATE INDEX IF NOT EXISTS timeline ON items(time DESC);
         CREATE TABLE IF NOT EXISTS outbox(seq INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT,body TEXT);
         CREATE TABLE IF NOT EXISTS projects(id TEXT PRIMARY KEY,alias TEXT);
         CREATE TABLE IF NOT EXISTS devices(id TEXT PRIMARY KEY,alias TEXT,posted TEXT);
         CREATE TABLE IF NOT EXISTS heads(id TEXT PRIMARY KEY,sha TEXT);
         CREATE TABLE IF NOT EXISTS ids(fingerprint BLOB,n INTEGER,id TEXT UNIQUE,PRIMARY KEY(fingerprint,n));
         CREATE TABLE IF NOT EXISTS sources(generation TEXT,path TEXT,stamp TEXT,pos INTEGER,anchor BLOB,digest BLOB,PRIMARY KEY(generation,path));
         CREATE TABLE IF NOT EXISTS occurrence(generation TEXT,path TEXT,fp BLOB,n INTEGER,PRIMARY KEY(generation,path,fp));
         CREATE TABLE IF NOT EXISTS observed(generation TEXT,id TEXT,project TEXT,dispatch TEXT,session TEXT,agent TEXT,ts TEXT,detail TEXT,PRIMARY KEY(generation,id));
         CREATE INDEX IF NOT EXISTS dispatch_lookup ON observed(generation,dispatch);
         CREATE TABLE IF NOT EXISTS eligible_sessions(session TEXT PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS held(id TEXT PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS sessions(session TEXT PRIMARY KEY,id TEXT,project TEXT,time TEXT,agent TEXT,checked INTEGER DEFAULT 0);
        ")?;
        Ok(Self {
            root: root.canonicalize()?,
            db,
            lock,
        })
    }
    fn link(&self) -> Result<Link> {
        get(&self.db, "link")?.context("기록 보관소를 먼저 연결하세요")
    }
    pub fn device(&self) -> Result<Uuid> {
        Ok(self.link()?.device)
    }
    pub fn pending(&self) -> Result<u64> {
        Ok(self
            .db
            .query_row("SELECT count(DISTINCT id) FROM outbox", [], |r| r.get(0))?)
    }
    pub fn pause(&self, paused: bool) -> Result<()> {
        set(&self.db, "paused", &paused)
    }
    pub fn status(&self) -> Result<Status> {
        let Some(link) = get::<Link>(&self.db, "link")? else {
            return Ok(Status::default());
        };
        let mut s = Status {
            source: link.source,
            device: Some(link.device),
            alias: link.alias,
            enabled: !get(&self.db, "paused")?.unwrap_or(false),
            pending: self.pending()?,
            local: get(&self.db, "local")?,
            fetched: get(&self.db, "fetched")?,
            devices: aliases(&self.db, "devices")?,
            projects: aliases(&self.db, "projects")?,
            scope: get(&self.db, "scope")?,
            ..Default::default()
        };
        let mut q = self
            .db
            .prepare("SELECT id,posted FROM devices WHERE posted IS NOT NULL")?;
        for row in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (k, v) = row?;
            s.posts.insert(k.parse()?, v.parse()?);
        }
        Ok(s)
    }
    pub fn totals(
        &self,
        device: Option<Uuid>,
        project: Option<Uuid>,
        since: Option<NaiveDate>,
    ) -> Result<Totals> {
        let mut out = Totals::default();
        let mut q=self.db.prepare("SELECT device,body FROM items WHERE (?1 IS NULL OR device=?1) AND (?2 IS NULL OR project=?2) AND id NOT IN (SELECT id FROM held) ORDER BY time DESC,rowid DESC")?;
        let devices = aliases(&self.db, "devices")?;
        let projects = aliases(&self.db, "projects")?;
        let rows = q.query_map(
            params![
                device.map(|v| v.to_string()),
                project.map(|v| v.to_string())
            ],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )?;
        for r in rows {
            let (d, v) = r?;
            let item: Item = serde_json::from_str(&v)?;
            if since.is_some_and(|s| item.ts.with_timezone(&Local).date_naive() < s) {
                break;
            }
            match item.detail {
                Detail::Removed => (),
                Detail::Usage { models: None } => out.missing += 1,
                Detail::Usage { models: Some(m) } => {
                    for (k, n) in m {
                        let t = out.tokens.entry(k).or_default();
                        *t = t.saturating_add(n);
                    }
                }
                Detail::Event { outcome, .. } => {
                    let id = d.parse()?;
                    let line = || {
                        format!(
                            "{}  ·  {} / {}  ·  {}",
                            time_text(item.ts),
                            devices.get(&id).map(String::as_str).unwrap_or("장비"),
                            projects
                                .get(&item.project)
                                .map(String::as_str)
                                .unwrap_or("프로젝트"),
                            outcome.label()
                        )
                    };
                    if out.recent.len() < 32 {
                        out.recent.push(line());
                    }
                    match outcome {
                        Outcome::Pass => out.passed += 1,
                        Outcome::Fail => out.failed += 1,
                        Outcome::Started => out.started += 1,
                        Outcome::Fallback => out.fallback += 1,
                        Outcome::Uncertain => out.uncertain += 1,
                        Outcome::Verified => out.verified += 1,
                        Outcome::VerificationFailed => out.verification_failed += 1,
                        Outcome::Loop { .. } => {
                            out.loops.entry((id, item.project)).or_insert_with(line);
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}
pub fn time_text(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}
#[cfg(test)]
mod tests;
