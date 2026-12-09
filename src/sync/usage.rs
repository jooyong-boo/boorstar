use super::*;
use crate::harness::{python, run};
use rusqlite::Transaction;

// 모델 조회는 설치된 하네스의 판독기를 사용한다. 하위 에이전트 설명 등 자유 텍스트는 반환하지 않는다.
const QUERY: &str = r#"
import json,sys
sys.path.insert(0,sys.argv[1])
from model_usage import usage
out=[]
for agent,sid in json.load(sys.stdin):
    snapshot=usage(agent,sid)
    models={}
    if snapshot:
        for part in [snapshot]+(snapshot.get("subagents") or []):
            tokens=part.get("tokens") or {}
            model=part.get("model") or "미상"
            if not isinstance(model,str) or len(model)>80 or model.lower().startswith(("sk-","ghp_","gho_","github_pat_","age-secret-key-")) or not all(c.isalnum() or c in "-_." for c in model):
                model="미상"
            n=int(tokens.get("input") or 0)+int(tokens.get("output") or 0)
            models[model]=models.get(model,0)+max(n,0)
    out.append(models or None)
print(json.dumps(out))
"#;
pub(super) fn ambiguous(db: &Connection) -> Result<usize> {
    Ok(db.query_row("SELECT count(*) FROM (SELECT session FROM resolved WHERE session IS NOT NULL GROUP BY session HAVING max(length(p)=36) AND (count(DISTINCT p)>1 OR min(p)='!'))",[],|r|r.get(0))?)
}
pub(super) fn reconcile(tx: &Transaction, device: Uuid) -> Result<()> {
    tx.execute("DELETE FROM eligible_sessions", [])?;
    let mut q=tx.prepare("SELECT session,min(p),max(ts),min(agent),count(DISTINCT p) FROM resolved WHERE session IS NOT NULL GROUP BY session")?;
    let rows = q.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, usize>(4)?,
        ))
    })?;
    for row in rows {
        let (sid, p, ts, agent, groups) = row?;
        let prev: Option<(String, String, String)> = tx
            .query_row(
                "SELECT id,project,time FROM sessions WHERE session=?",
                [&sid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((project, time)) = p.parse::<Uuid>().ok().zip(ts).filter(|_| groups == 1) else {
            if (groups > 1 || p == "!")
                && let Some((id, old, t)) = prev
            {
                update_item(
                    tx,
                    device,
                    &Item {
                        id: id.parse()?,
                        project: old.parse()?,
                        ts: t.parse()?,
                        detail: Detail::Removed,
                    },
                    true,
                )?;
                tx.execute("DELETE FROM sessions WHERE session=?", [sid])?;
            }
            continue;
        };
        tx.execute("INSERT INTO eligible_sessions(session) VALUES(?)", [&sid])?;
        let id = prev
            .as_ref()
            .map(|v| v.0.parse::<Uuid>())
            .transpose()?
            .unwrap_or_else(Uuid::new_v4);
        if let Some((_, old, t)) = &prev
            && old == &p
            && t == &time
        {
            continue;
        }
        let body: Option<String> = tx
            .query_row(
                "SELECT body FROM items WHERE id=? AND device=?",
                params![id.to_string(), device.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        let detail = body
            .map(|s| serde_json::from_str::<Item>(&s).map(|i| i.detail))
            .transpose()?
            .unwrap_or(Detail::Usage { models: None });
        let agent: Agent = serde_json::from_str(&agent)?;
        let agent = match agent {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Unknown => "unknown",
        };
        tx.execute("INSERT OR REPLACE INTO sessions(session,id,project,time,agent,checked) VALUES(?,?,?,?,?,0)",params![sid,id.to_string(),p,time,agent])?;
        update_item(
            tx,
            device,
            &Item {
                id,
                project,
                ts: time.parse()?,
                detail,
            },
            true,
        )?;
    }
    Ok(())
}
impl History {
    pub fn refresh_usage(&mut self, c: &AppConfig, force: bool) -> Result<()> {
        let device = self.device()?;
        let now = Utc::now();
        if !c.harness_bin.join("model_usage.py").is_file() {
            return Ok(());
        }
        let jobs = {
            let mut q=self.db.prepare("SELECT agent,session,id,project,time FROM sessions JOIN eligible_sessions USING(session) WHERE ?1 OR checked=0 OR checked<(?2-CASE WHEN unixepoch(time)>?2-86400 THEN 60 ELSE 86400 END) ORDER BY checked,time DESC LIMIT ?3")?;
            q.query_map(
                params![force, now.timestamp(), if force { -1 } else { 12 }],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if jobs.is_empty() {
            return Ok(());
        }
        let mut cmd = python(c);
        cmd.args(["-c", QUERY]).arg(&c.harness_bin);
        let input = jobs.iter().map(|(a, s, ..)| (a, s)).collect::<Vec<_>>();
        let (code, json) = run(cmd, Some(&serde_json::to_vec(&input)?), 15)?;
        ensure!(
            code == 0,
            "모델 사용량을 읽지 못했습니다. 다음 조회에서 재시도합니다"
        );
        let models: Vec<Option<BTreeMap<String, u64>>> =
            serde_json::from_str(&json).context("모델 요약 형식 오류")?;
        ensure!(
            models.len() == jobs.len(),
            "세션 요약 건수가 일치하지 않습니다"
        );
        let tx = self.db.transaction()?;
        for ((_, sid, id, project, time), models) in jobs.into_iter().zip(models) {
            if models.is_some() {
                update_item(
                    &tx,
                    device,
                    &Item {
                        id: id.parse()?,
                        project: project.parse()?,
                        ts: time.parse()?,
                        detail: Detail::Usage { models },
                    },
                    true,
                )?;
            }
            tx.execute(
                "UPDATE sessions SET checked=? WHERE session=?",
                params![now.timestamp(), sid],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
