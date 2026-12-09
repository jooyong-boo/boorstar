use super::*;
use rusqlite::Transaction;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    process::Command,
};

const UNKNOWN: &str = "";
const AMBIGUOUS: &str = "!";
const UNNAMED: &str = "?";
type Names = HashMap<String, BTreeSet<String>>;
struct Repos {
    roots: HashMap<PathBuf, String>,
    names: Names,
}
fn normal(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.into())
}
fn remote(p: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(p)
        .args(["config", "--get", "remote.origin.url"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let url = String::from_utf8(output.stdout).ok()?;
    Some(
        url.trim()
            .trim_end_matches('/')
            .trim_end_matches(".git")
            .into(),
    )
}
impl Repos {
    fn new(c: &AppConfig, m: &[Mapping]) -> Result<Self> {
        let selected: HashMap<_, _> = m.iter().map(|m| (normal(&m.root), m)).collect();
        let mut roots = HashMap::new();
        let mut names = Names::new();
        let mut origins = HashMap::<String, BTreeSet<String>>::new();
        let mut paths = Vec::new();
        for path in &c.repos {
            let root = normal(path);
            let origin = remote(&root);
            let project = selected.get(&root).map(|m| m.project.to_string());
            if let (Some(o), Some(p)) = (&origin, &project) {
                origins.entry(o.clone()).or_default().insert(p.clone());
            }
            paths.push((root, origin, project));
        }
        for (root, origin, p) in paths {
            let key = p
                .or_else(|| {
                    let ids = origins.get(origin.as_ref()?)?;
                    if ids.len() == 1 {
                        ids.first().cloned()
                    } else {
                        None
                    }
                })
                .unwrap_or_default();
            let name = origin
                .as_ref()
                .and_then(|v| v.rsplit(['/', ':']).next())
                .or_else(|| root.file_name()?.to_str())
                .unwrap_or("");
            names.entry(name.into()).or_default().insert(key.clone());
            roots.insert(root, key);
        }
        Ok(Self { roots, names })
    }
    fn lookup(&self, repo: Option<&str>) -> &str {
        let Some(r) = repo else { return UNNAMED };
        if Path::new(r).is_absolute() {
            return self
                .roots
                .get(&normal(Path::new(r)))
                .map(String::as_str)
                .unwrap_or(UNKNOWN);
        }
        match self.names.get(r) {
            Some(s) if s.len() == 1 => s.first().unwrap(),
            Some(_) => AMBIGUOUS,
            None => UNKNOWN,
        }
    }
}
fn loop_phase(s: &str) -> Option<LoopPhase> {
    Some(match s {
        "start" | "started" => LoopPhase::Started,
        "block" => LoopPhase::Blocked,
        "review" => LoopPhase::Review,
        "done" => LoopPhase::Completed,
        "stopped" => LoopPhase::Stopped,
        "cap" => LoopPhase::Limit,
        "stall" => LoopPhase::Stalled,
        "changed" => LoopPhase::Changed,
        "error" => LoopPhase::Error,
        _ => return None,
    })
}
fn detail(v: &Value, agent: Agent) -> Option<Detail> {
    let decision = v["decision"].as_str()?;
    let outcome = match v["hook"].as_str()? {
        "stop_verify" => match decision {
            "pass" if !(v["steps_run"] == 0 && v.get("files").is_some()) => Outcome::Pass,
            "block" => Outcome::Fail,
            _ => return None,
        },
        "dispatch" => match decision {
            "started" => Outcome::Started,
            "fallback" => Outcome::Fallback,
            "reconcile" => Outcome::Uncertain,
            "verified" => match v["outcome"].as_str()? {
                "passed" => Outcome::Verified,
                "failed" => Outcome::VerificationFailed,
                _ => return None,
            },
            _ => return None,
        },
        "loop" => Outcome::Loop {
            phase: loop_phase(decision)?,
            round: v["round"].as_u64(),
            remaining: v["remaining"].as_u64(),
        },
        _ => return None,
    };
    Some(Detail::Event {
        outcome,
        agent,
        duration_ms: v["duration_ms"]
            .as_u64()
            .or_else(|| v["elapsed_ms"].as_u64()),
    })
}
fn timestamp(v: &Value) -> Option<DateTime<Utc>> {
    let s = v["ts"].as_str()?;
    DateTime::parse_from_rfc3339(s)
        .or_else(|_| DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%z"))
        .ok()
        .map(|x| x.with_timezone(&Utc))
}
// 원본 행 대신 지문과 정규화한 필드를 저장한다. 세션 조회용 UUID는 장비 안에서만 사용한다.
fn observe(
    db: &Connection,
    generation: &str,
    path: &str,
    fp: &[u8],
    v: &Value,
    names: &Repos,
) -> Result<bool> {
    let n:i64=db.query_row("INSERT INTO occurrence VALUES(?1,?2,?3,1) ON CONFLICT(generation,path,fp) DO UPDATE SET n=n+1 RETURNING n",params![generation,path,fp],|r|r.get(0))?;
    let id:String=db.query_row("INSERT INTO ids VALUES(?1,?2,?3) ON CONFLICT(fingerprint,n) DO UPDATE SET n=excluded.n RETURNING id",params![fp,n,Uuid::new_v4().to_string()],|r|r.get(0))?;
    let agent = Agent::from_metric(v["agent"].as_str());
    let dispatch = if v["hook"] == "dispatch" {
        v["dispatch_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| format!("{:x}", Sha256::digest(s.as_bytes())))
    } else {
        None
    };
    let session = v["session"]
        .as_str()
        .and_then(|v| v.parse::<Uuid>().ok())
        .map(|v| v.to_string());
    let d = detail(v, agent)
        .map(|d| serde_json::to_string(&d))
        .transpose()?;
    let n = db.execute(
        "INSERT OR IGNORE INTO observed VALUES(?,?,?,?,?,?,?,?)",
        params![
            generation,
            id,
            names.lookup(v["repo"].as_str()),
            dispatch,
            session,
            serde_json::to_string(&agent)?,
            timestamp(v).map(|t| t.to_rfc3339()),
            d
        ],
    )?;
    Ok(n == 0)
}
#[derive(Serialize, Deserialize, Default)]
struct Position {
    stamp: String,
    pos: u64,
    anchor: Vec<u8>,
}
#[cfg(unix)]
fn stamp(f: &File) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata()?;
    Ok(format!("{}:{}", m.dev(), m.ino()))
}
#[cfg(not(unix))]
fn stamp(_: &File) -> Result<String> {
    Ok(String::new())
}
fn anchor(f: &mut File, pos: u64) -> Result<Vec<u8>> {
    let mut hash = Sha256::new();
    for start in [0, pos.saturating_sub(256)] {
        f.seek(SeekFrom::Start(start))?;
        let mut buf = vec![0; 256.min((pos - start) as usize)];
        f.read_exact(&mut buf)?;
        hash.update(buf);
    }
    Ok(hash.finalize().to_vec())
}
struct Source {
    file: File,
    path: String,
    end: u64,
}
fn inputs(c: &AppConfig, s: &Scope) -> Result<Vec<Source>> {
    let mut files = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, path) in std::iter::once(&c.metrics).chain(&s.archives).enumerate() {
        let p = normal(path);
        if !seen.insert(p.clone()) {
            continue;
        }
        let file = match File::open(&p) {
            Ok(f) => f,
            Err(e) if index == 0 && e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => anyhow::bail!("선택한 계측 파일을 열 수 없습니다"),
        };
        let m = file.metadata()?;
        ensure!(m.is_file(), "계측 파일 경로에는 일반 파일을 지정하세요");
        files.push(Source {
            path: p.to_str().context("계측 경로 형식 오류")?.into(),
            file,
            end: m.len(),
        });
    }
    Ok(files)
}
// 한 줄이 지나치게 길어도 메모리는 일정하게 유지한다. 마지막 개행 전까지만 처리한다.
fn line(r: &mut impl BufRead, buf: &mut Vec<u8>) -> Result<Option<(usize, Vec<u8>)>> {
    buf.clear();
    let mut hash = Sha256::new();
    let mut len = 0;
    loop {
        let part = r.fill_buf()?;
        if part.is_empty() {
            return Ok(None);
        }
        let e = part.iter().position(|b| *b == b'\n');
        let n = e.map_or(part.len(), |i| i + 1);
        hash.update(&part[..n]);
        len += n;
        if len <= 1024 * 1024 {
            buf.extend(&part[..n]);
        } else {
            buf.clear();
        }
        r.consume(n);
        if e.is_some() {
            return Ok(Some((len, hash.finalize().to_vec())));
        }
    }
}
struct Scanned {
    changed: bool,
    overlap: usize,
    duplicate: bool,
    from_zero: bool,
}
fn scan(db: &Connection, generation: &str, mut src: Source, names: &Repos) -> Result<Scanned> {
    let (path, end) = (&src.path, src.end);
    let previous = db
        .query_row(
            "SELECT stamp,pos,anchor FROM sources WHERE generation=? AND path=?",
            params![generation, path],
            |r| {
                Ok(Position {
                    stamp: r.get(0)?,
                    pos: r.get(1)?,
                    anchor: r.get(2)?,
                })
            },
        )
        .optional()?;
    let stamp = stamp(&src.file)?;
    let start = if let Some(p) = previous
        && p.stamp == stamp
        && p.pos <= end
        && anchor(&mut src.file, p.pos)? == p.anchor
    {
        p.pos
    } else {
        db.execute(
            "DELETE FROM occurrence WHERE generation=? AND path=?",
            params![generation, path],
        )?;
        0
    };
    let mut pos = start;
    let mut overlap = 0;
    let mut digest = Sha256::new();
    src.file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new((&mut src.file).take(end - start));
    let mut buf = Vec::new();
    while let Some((len, fp)) = line(&mut reader, &mut buf)? {
        let v = serde_json::from_slice(&buf).unwrap_or(Value::Null);
        if observe(db, generation, path, &fp, &v, names)? {
            overlap += 1;
        }
        pos += len as u64;
        digest.update(fp);
    }
    let digest = if start == 0 {
        Some(digest.finalize().to_vec())
    } else {
        None
    };
    let duplicate = if let Some(d) = &digest {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sources WHERE generation=? AND path<>? AND digest=?)",
            params![generation, path, d],
            |r| r.get(0),
        )?
    } else {
        false
    };
    db.execute("INSERT INTO sources VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(generation,path) DO UPDATE SET stamp=?3,pos=?4,anchor=?5,digest=CASE WHEN ?7 THEN ?6 ELSE sources.digest END",
        params![generation,path,stamp,pos,anchor(&mut src.file,pos)?,digest,start==0||pos!=start])?;
    Ok(Scanned {
        changed: pos > start,
        overlap,
        duplicate,
        from_zero: start == 0,
    })
}
fn resolve(db: &Connection, generation: &str) -> Result<()> {
    // 프로젝트명이 없는 위임은 같은 장비의 유일한 시작 기록으로만 귀속한다.
    db.execute_batch("DROP TABLE IF EXISTS temp.resolved; DROP TABLE IF EXISTS temp.starts;")?;
    db.execute("CREATE TEMP TABLE starts AS SELECT dispatch,CASE WHEN count(DISTINCT project)=1 THEN min(project) ELSE '!' END AS p FROM observed WHERE generation=? AND dispatch IS NOT NULL AND project<>'?' AND json_extract(detail,'$.Event.outcome')='Started' GROUP BY dispatch",[generation])?;
    db.execute_batch("CREATE INDEX temp.start_key ON starts(dispatch)")?;
    db.execute("CREATE TEMP TABLE resolved AS SELECT o.rowid AS observed_order, o.id, CASE WHEN project='?' THEN coalesce(starts.p,'') ELSE project END AS p,session,agent,ts,detail FROM observed o LEFT JOIN starts ON starts.dispatch=o.dispatch WHERE generation=?",[generation])?;
    Ok(())
}
fn materialize(tx: &Transaction, device: Uuid) -> Result<()> {
    let mut q=tx.prepare("SELECT id,p,ts,detail FROM resolved WHERE length(p)=36 AND ts IS NOT NULL AND detail IS NOT NULL ORDER BY observed_order")?;
    let rows = q.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    for row in rows {
        let (id, p, t, d) = row?;
        update_item(
            tx,
            device,
            &Item {
                id: id.parse()?,
                project: p.parse()?,
                ts: t.parse()?,
                detail: serde_json::from_str(&d)?,
            },
            true,
        )?;
    }
    // 이전에는 유일하던 위임 ID가 다른 프로젝트에서도 발견될 수 있다.
    let mut q = tx.prepare(
        "SELECT i.body FROM resolved r JOIN items i ON i.id=r.id WHERE r.p='!' AND i.device=?",
    )?;
    for row in q.query_map([device.to_string()], |r| r.get::<_, String>(0))? {
        let mut i: Item = serde_json::from_str(&row?)?;
        i.detail = Detail::Removed;
        update_item(tx, device, &i, true)?;
    }
    super::usage::reconcile(tx, device)?;
    set(tx, "local", &Utc::now())
}
fn validate(c: &AppConfig, s: &Scope) -> Result<()> {
    let roots: BTreeSet<_> = c.repos.iter().map(|p| normal(p)).collect();
    let mut seen = BTreeSet::new();
    let mut labels = BTreeMap::new();
    let mut by_name = BTreeMap::new();
    for m in &s.mappings {
        let p = normal(&m.root);
        ensure!(
            roots.contains(&p) && seen.insert(p),
            "등록된 작업 레포를 한 번씩 선택하세요"
        );
        ensure!(
            valid_alias(&m.alias),
            "공유 프로젝트 별칭을 1~64자로 입력하세요"
        );
        ensure!(
            labels
                .insert(m.project, &m.alias)
                .is_none_or(|v| v == &m.alias)
                && by_name
                    .insert(&m.alias, m.project)
                    .is_none_or(|v| v == m.project),
            "프로젝트 ID와 별칭의 연결이 서로 다릅니다"
        );
    }
    Ok(())
}
impl History {
    pub fn preview(&mut self, c: &AppConfig, scope: Scope) -> Result<Preview> {
        self.link()?;
        validate(c, &scope)?;
        let files = if scope.mappings.is_empty() {
            Vec::new()
        } else {
            inputs(c, &scope)?
        };
        let names = Repos::new(c, &scope.mappings)?;
        let generation = Uuid::new_v4().to_string();
        let mut p = Preview {
            id: generation.clone(),
            ..Default::default()
        };
        let tx = self.db.transaction()?;
        if let Some(old) = get::<String>(&tx, "draft")? {
            clean(&tx, &old)?;
        }
        for file in files {
            let scanned = scan(&tx, &generation, file, &names)?;
            ensure!(
                scanned.overlap == 0 || scanned.duplicate || scope.merge_overlaps,
                "일부 줄이 겹치는 보관 파일이 있습니다. 파일을 빼거나 겹친 줄을 한 번만 가져오도록 선택하세요"
            );
            p.duplicates += scanned.overlap;
        }
        resolve(&tx, &generation)?;
        for m in &scope.mappings {
            p.counts.entry(m.alias.clone()).or_default();
        }
        let names: BTreeMap<_, _> = scope
            .mappings
            .iter()
            .map(|m| (m.project.to_string(), m.alias.clone()))
            .collect();
        {
            let mut q = tx.prepare("SELECT id,p,ts,detail FROM resolved")?;
            let rows = q.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                ))
            })?;
            for row in rows {
                let (id, project, ts, detail) = row?;
                let (Some(alias), Some(ts), Some(detail)) = (names.get(&project), ts, detail)
                else {
                    p.excluded += 1;
                    if project == AMBIGUOUS {
                        p.ambiguous += 1;
                    }
                    continue;
                };
                let t = ts.parse::<DateTime<Utc>>()?;
                *p.counts.entry(alias.clone()).or_default() += 1;
                p.first = Some(p.first.map_or(t, |old| old.min(t)));
                p.last = Some(p.last.map_or(t, |old| old.max(t)));
                if p.sample.is_empty() {
                    p.sample = serde_json::to_string_pretty(&Item {
                        id: id.parse()?,
                        project: project.parse()?,
                        ts: t,
                        detail: serde_json::from_str(&detail)?,
                    })?;
                }
            }
        }
        p.ambiguous += super::usage::ambiguous(&tx)?;
        set(&tx, "draft", &generation)?;
        set(&tx, "draft_scope", &scope)?;
        tx.commit()?;
        Ok(p)
    }
    pub fn approve(&mut self, p: &Preview) -> Result<()> {
        let device = self.device()?;
        let tx = self.db.transaction()?;
        ensure!(
            get::<String>(&tx, "draft")?.as_deref() == Some(&p.id),
            "최신 미리보기를 다시 확인하세요"
        );
        let scope: Scope = get(&tx, "draft_scope")?.context("미리보기 범위가 없습니다")?;
        // 이전 범위에서 준비한 미게시 묶음은 다시 push하지 않는다.
        // 로컬 ID는 보존해 나중에 다시 선택할 때 같은 기록을 이어받는다.
        tx.execute_batch(
            "INSERT OR IGNORE INTO held SELECT id FROM outbox;
            DELETE FROM outbox;
            INSERT OR REPLACE INTO kv(k,v) SELECT 'superseded',v FROM kv WHERE k='staged';
            DELETE FROM kv WHERE k='staged';",
        )?;
        resolve(&tx, &p.id)?;
        materialize(&tx, device)?;
        tx.execute("INSERT INTO outbox(id,body)
            SELECT i.id,i.body FROM items i JOIN held h ON h.id=i.id
            WHERE i.device=? AND i.id NOT IN (SELECT id FROM outbox)
            AND (i.id IN (SELECT id FROM resolved WHERE length(p)=36 AND ts IS NOT NULL AND detail IS NOT NULL)
               OR i.id IN (SELECT s.id FROM sessions s JOIN eligible_sessions e USING(session)))",
            [device.to_string()])?;
        tx.execute("DELETE FROM held WHERE id IN (SELECT id FROM outbox)", [])?;
        for m in &scope.mappings {
            tx.execute(
                "INSERT OR REPLACE INTO projects VALUES(?,?)",
                params![m.project.to_string(), m.alias],
            )?;
        }
        if let Some(old) = get::<String>(&tx, "active")? {
            clean(&tx, &old)?;
        }
        let limit: i64 =
            tx.query_row("SELECT coalesce(max(seq),0) FROM outbox", [], |r| r.get(0))?;
        if limit > 0 {
            set(&tx, "preview_limit", &limit)?;
        } else {
            tx.execute("DELETE FROM kv WHERE k='preview_limit'", [])?;
        }
        set(&tx, "active", &p.id)?;
        set(&tx, "scope", &scope)?;
        set(&tx, "metadata", &Uuid::new_v4())?;
        tx.execute("DELETE FROM kv WHERE k IN ('draft','draft_scope')", [])?;
        tx.commit()?;
        Ok(())
    }
    pub fn collect(&mut self, c: &AppConfig) -> Result<()> {
        let Some(scope) = get::<Scope>(&self.db, "scope")? else {
            return Ok(());
        };
        if scope.mappings.is_empty() {
            return Ok(());
        }
        let generation: String = get(&self.db, "active")?.context("확정된 범위가 없습니다")?;
        // 연결 목록이 변경된 경우 새 범위를 미리보기할 때까지 이전 경계를 지킨다.
        validate(c, &scope)?;
        let device = self.device()?;
        let files = inputs(c, &scope)?;
        let names = Repos::new(c, &scope.mappings)?;
        let tx = self.db.transaction()?;
        let mut changed = false;
        for file in files {
            let archive = normal(&c.metrics) != Path::new(&file.path);
            let s = scan(&tx, &generation, file, &names)?;
            ensure!(
                !archive || !s.from_zero || s.overlap == 0 || s.duplicate || scope.merge_overlaps,
                "교체된 보관 파일의 범위가 겹칩니다. 미리보기를 다시 진행하세요"
            );
            changed |= s.changed;
        }
        if changed {
            resolve(&tx, &generation)?;
            materialize(&tx, device)?;
        } else {
            set(&tx, "local", &Utc::now())?;
        }
        tx.commit()?;
        Ok(())
    }
}
fn clean(db: &Connection, generation: &str) -> Result<()> {
    for table in ["sources", "occurrence", "observed"] {
        db.execute(
            &format!("DELETE FROM {table} WHERE generation=?"),
            [generation],
        )?;
    }
    Ok(())
}
