use super::*;
use crate::{
    harness::{cli_path, run},
    installer::validate_source,
};
use std::process::Command;

pub struct Github(String);
impl Github {
    pub fn new(slug: &str) -> Result<Self> {
        validate_source(slug)?;
        Ok(Self(slug.to_owned()))
    }
    pub(super) fn gh() -> Command {
        let mut c = Command::new("gh");
        cli_path(&mut c);
        c.env("GH_HOST", "github.com")
            .env("GH_PROMPT_DISABLED", "1")
            .env_remove("GH_DEBUG");
        c
    }
    pub(crate) fn create(&self) -> Result<()> {
        let mut c = Self::gh();
        c.args(["repo", "create", &self.0, "--private"]);
        let (code, _) = run(c, None, 45)?;
        ensure!(
            code == 0,
            "비공개 레포를 만들지 못했습니다. 같은 이름의 빈 레포가 있으면 기존 레포 초기화를 선택하세요"
        );
        Ok(())
    }
}
impl Repository for Github {
    fn url(&self) -> String {
        format!("https://github.com/{}.git", self.0)
    }
    fn source(&self) -> String {
        self.0.clone()
    }
    fn info(&self) -> Result<RepoInfo> {
        #[derive(Deserialize)]
        struct Info {
            id: String,
            visibility: String,
            #[serde(rename = "isEmpty")]
            empty: bool,
        }
        let mut c = Self::gh();
        c.args([
            "repo",
            "view",
            &format!("github.com/{}", self.0),
            "--json",
            "id,visibility,isEmpty",
        ]);
        let (code, v) = run(c, None, 25)?;
        ensure!(
            code == 0,
            "GitHub에서 비공개 여부를 조회하지 못했습니다. 네트워크와 gh 로그인을 확인하세요"
        );
        let i: Info = serde_json::from_str(&v).context("GitHub 레포 정보가 불완전합니다")?;
        Ok(RepoInfo {
            id: i.id,
            visibility: i.visibility,
            empty: i.empty,
        })
    }
}
fn private(repo: &impl Repository, pin: Option<&str>) -> Result<RepoInfo> {
    let info = repo.info()?;
    ensure!(
        info.visibility == "PRIVATE" && !info.id.is_empty(),
        "비공개 레포만 기록을 받을 수 있습니다"
    );
    ensure!(
        pin.is_none_or(|id| id == info.id),
        "등록한 레포와 GitHub 레포 ID가 다릅니다"
    );
    Ok(info)
}
#[derive(Serialize, Deserialize)]
pub(super) struct Marker {
    version: u8,
    pub(super) archive: Uuid,
    recipient: String,
}
impl Marker {
    pub(super) fn parse(text: &str) -> Result<Self> {
        let marker: Self =
            serde_json::from_str(text).context("Boorstar 기록 보관소 표식이 없습니다")?;
        ensure!(
            marker.version == 1
                && !marker.archive.is_nil()
                && marker.recipient.parse::<age::x25519::Recipient>().is_ok(),
            "지원하는 기록 보관소 표식이 아닙니다"
        );
        Ok(marker)
    }
}
#[derive(Serialize, Deserialize)]
struct Staged {
    parent: String,
    tip: String,
    through: i64,
    meta: Option<Uuid>,
    posted: DateTime<Utc>,
}
const MARK: &str = "refs/boorstar/format";
const DEVICES: &str = "refs/boorstar/devices/";
const FORMAT: &str = "refs/heads/archive-format";
impl History {
    fn git(&self, args: &[&str], input: Option<&[u8]>) -> Result<String> {
        let mut c = Command::new("git");
        cli_path(&mut c);
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("GIT_") {
                c.env_remove(k);
            }
        }
        c.envs([
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GH_HOST", "github.com"),
            ("GH_PROMPT_DISABLED", "1"),
            ("GIT_AUTHOR_NAME", "Boorstar Sync"),
            ("GIT_COMMITTER_NAME", "Boorstar Sync"),
            ("GIT_AUTHOR_EMAIL", "sync@boorstar.invalid"),
            ("GIT_COMMITTER_EMAIL", "sync@boorstar.invalid"),
        ])
        .env_remove("GH_DEBUG");
        c.current_dir(&self.root)
            .arg("--git-dir")
            .arg(self.root.join("transport.git"))
            .args([
                "-c",
                "credential.helper=",
                "-c",
                "credential.https://github.com.helper=!gh auth git-credential",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "http.followRedirects=false",
                "-c",
                "gc.auto=0",
            ])
            .args(args);
        let (code, text) = run(c, input, 45)?;
        ensure!(
            code == 0,
            "기록 보관소 Git 작업 실패 ({})",
            args.first().unwrap_or(&"")
        );
        Ok(text.trim_end().into())
    }
    fn init_git(&self) -> Result<()> {
        self.git(&["init", "--bare", "--template="], None)?;
        Ok(())
    }
    fn tree_commit(&self, files: &[(String, String)], parent: Option<&str>) -> Result<String> {
        let mut tree = String::new();
        for (name, body) in files {
            let blob = self.git(&["hash-object", "-w", "--stdin"], Some(body.as_bytes()))?;
            tree.push_str(&format!("100644 blob {blob}\t{name}\n"));
        }
        let oid = self.git(&["mktree"], Some(tree.as_bytes()))?;
        let mut args = vec!["commit-tree", &oid, "-m", "Sync"];
        if let Some(parent) = parent {
            args.extend(["-p", parent]);
        }
        self.git(&args, None)
    }
    fn fetch(&self, repo: &impl Repository) -> Result<String> {
        self.git(
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--prune",
                &repo.url(),
                &format!("+{FORMAT}:{MARK}"),
                &format!("+refs/heads/devices/*:{DEVICES}*"),
            ],
            None,
        )?;
        self.git(&["rev-parse", "--verify", MARK], None)
    }
    fn read_marker(&self, sha: &str, key: &Identity) -> Result<Marker> {
        let text = self.git(&["show", &format!("{sha}:format.json")], None)?;
        let m = Marker::parse(&text)?;
        ensure!(
            m.recipient == key.to_public().to_string(),
            "보관소의 형식 또는 복구키가 일치하지 않습니다"
        );
        Ok(m)
    }
    #[cfg(test)]
    pub(super) fn bind(
        &mut self,
        repo: &impl Repository,
        name: &str,
        key: &Identity,
        initialize: bool,
    ) -> Result<()> {
        self.bind_storing(repo, name, key, initialize, None, || Ok(()))
    }
    pub(super) fn bind_storing(
        &mut self,
        repo: &impl Repository,
        name: &str,
        key: &Identity,
        initialize: bool,
        chosen: Option<&ArchiveChoice>,
        store_key: impl Fn() -> Result<()>,
    ) -> Result<()> {
        ensure!(valid_alias(name), "장비 별칭을 1~64자로 입력하세요");
        ensure!(
            get::<Link>(&self.db, "link")?.is_none(),
            "이미 기록 보관소가 연결되어 있습니다"
        );
        if let Some(chosen) = chosen {
            ensure!(
                !initialize && repo.source() == chosen.slug,
                "목록에서 선택한 보관소와 연결 주소가 다릅니다"
            );
        }
        let info = private(repo, chosen.map(|c| c.repo_id.as_str()))?;
        self.init_git()?;
        let creating = initialize && info.empty;
        let sha = if creating {
            store_key()?;
            let marker = Marker {
                version: 1,
                archive: Uuid::new_v4(),
                recipient: key.to_public().to_string(),
            };
            let sha = self.tree_commit(
                &[("format.json".into(), serde_json::to_string(&marker)?)],
                None,
            )?;
            ensure!(
                private(repo, Some(&info.id))?.empty,
                "빈 레포에서만 기록 보관소를 만들 수 있습니다"
            );
            self.git(
                &["push", "--quiet", &repo.url(), &format!("{sha}:{FORMAT}")],
                None,
            )?;
            sha
        } else {
            ensure!(
                !info.empty,
                "빈 레포입니다. 첫 장비에서 보관소를 초기화하세요"
            );
            self.fetch(repo)?
        };
        let marker = self.read_marker(&sha, key)?;
        ensure!(
            chosen.is_none_or(|c| c.archive == marker.archive),
            "조회한 뒤 보관소가 교체됐습니다. 목록을 새로고침하세요"
        );
        if !creating {
            store_key()?;
        }
        let l = Link {
            source: repo.source(),
            repo_id: info.id,
            archive: marker.archive,
            recipient: marker.recipient,
            marker: sha,
            device: Uuid::new_v4(),
            alias: name.trim().into(),
        };
        let tx = self.db.transaction()?;
        set(&tx, "link", &l)?;
        tx.execute(
            "INSERT INTO devices(id,alias) VALUES(?,?)",
            params![l.device.to_string(), l.alias],
        )?;
        tx.commit()?;
        Ok(())
    }
    fn known(&self, id: Uuid) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT sha FROM heads WHERE id=?", [id.to_string()], |r| {
                r.get(0)
            })
            .optional()?)
    }
    fn accept_head(db: &Connection, id: Uuid, tip: &str) -> Result<()> {
        db.execute(
            "INSERT OR REPLACE INTO heads(id,sha) VALUES(?,?)",
            params![id.to_string(), tip],
        )?;
        Ok(())
    }
    fn receive(&mut self, id: Uuid, tip: &str, l: &Link, key: &Identity) -> Result<()> {
        let known = self.known(id)?.unwrap_or_else(|| l.marker.clone());
        if known == tip {
            return Ok(());
        }
        self.git(&["merge-base", "--is-ancestor", &known, tip], None)
            .context("장비 기록의 이전 커밋이 달라졌습니다")?;
        let revs = self.git(
            &[
                "rev-list",
                "--first-parent",
                "--reverse",
                &format!("{known}..{tip}"),
            ],
            None,
        )?;
        for commit in revs.lines() {
            let files = self.git(&["ls-tree", "--name-only", commit], None)?;
            ensure!(!files.is_empty(), "빈 장비 묶음입니다");
            let mut batches = Vec::new();
            for name in files.lines() {
                let stem = name
                    .strip_suffix(".age")
                    .context("알 수 없는 보관 파일 형식입니다")?;
                ensure!(
                    Uuid::parse_str(stem).is_ok(),
                    "잘못된 보관 파일 식별자입니다"
                );
                let cipher = self.git(&["show", &format!("{commit}:{name}")], None)?;
                let plain = age::decrypt(key, cipher.as_bytes()).context("기록 복호화 실패")?;
                let batch: Batch = serde_json::from_slice(&plain).context("기록 형식 오류")?;
                ensure!(
                    batch.version == 1
                        && batch.archive == l.archive
                        && batch.device == id
                        && valid_alias(&batch.alias)
                        && batch.projects.values().all(|v| valid_alias(v)),
                    "묶음이 장비 또는 보관소와 일치하지 않습니다"
                );
                batches.push(batch);
            }
            batches.sort_by_key(|b| b.part);
            let tx = self.db.transaction()?;
            for b in batches {
                tx.execute(
                    "INSERT OR REPLACE INTO devices(id,alias,posted) VALUES(?,?,?)",
                    params![id.to_string(), b.alias, b.posted.to_rfc3339()],
                )?;
                for (p, a) in b.projects {
                    tx.execute(
                        "INSERT OR IGNORE INTO projects(id,alias) VALUES(?,?)",
                        params![p.to_string(), a],
                    )?;
                }
                for item in &b.items {
                    update_item(&tx, id, item, false)?;
                }
            }
            Self::accept_head(&tx, id, commit)?;
            tx.commit()?;
        }
        Ok(())
    }
    fn stage(&self, l: &Link, parent: &str) -> Result<Option<Staged>> {
        let through: i64 = match get(&self.db, "preview_limit")? {
            Some(n) => n,
            None => self
                .db
                .query_row("SELECT coalesce(max(seq),0) FROM outbox", [], |r| r.get(0))?,
        };
        let meta = get::<Uuid>(&self.db, "metadata")?;
        if through == 0 && meta.is_none() {
            return Ok(None);
        }
        let scope: Scope = get(&self.db, "scope")?.unwrap_or_default();
        let projects = scope
            .mappings
            .into_iter()
            .map(|m| (m.project, m.alias))
            .collect();
        let posted = Utc::now();
        let mut batch = Batch {
            version: 1,
            archive: l.archive,
            device: l.device,
            alias: l.alias.clone(),
            projects,
            posted,
            part: 0,
            items: vec![],
        };
        let recipient = l
            .recipient
            .parse::<age::x25519::Recipient>()
            .map_err(|_| anyhow::anyhow!("잘못된 공개키입니다"))?;
        let mut files = Vec::new();
        let mut seal = |b: &mut Batch| -> Result<()> {
            let cipher = age::encrypt_and_armor(&recipient, &serde_json::to_vec(b)?)?;
            files.push((format!("{}.age", Uuid::new_v4()), cipher));
            b.part += 1;
            b.items.clear();
            Ok(())
        };
        let mut q=self.db.prepare("SELECT i.body FROM items i JOIN (SELECT DISTINCT id FROM outbox WHERE seq<=?) o ON o.id=i.id WHERE i.device=? ORDER BY i.time,i.rowid")?;
        for row in q.query_map(params![through, l.device.to_string()], |r| {
            r.get::<_, String>(0)
        })? {
            batch.items.push(serde_json::from_str(&row?)?);
            if batch.items.len() == 256 {
                seal(&mut batch)?;
            }
        }
        if !batch.items.is_empty() || files.is_empty() {
            let cipher = age::encrypt_and_armor(&recipient, &serde_json::to_vec(&batch)?)?;
            files.push((format!("{}.age", Uuid::new_v4()), cipher));
        }
        let tip = self.tree_commit(&files, Some(parent))?;
        self.git(&["update-ref", "refs/boorstar/pending", &tip], None)?;
        let s = Staged {
            parent: parent.into(),
            tip,
            through,
            meta,
            posted,
        };
        set(&self.db, "staged", &s)?;
        Ok(Some(s))
    }
    fn ack(&mut self, l: &Link, s: &Staged) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM outbox WHERE seq<=?", [s.through])?;
        if get::<Uuid>(&tx, "metadata")? == s.meta {
            tx.execute("DELETE FROM kv WHERE k IN ('metadata','preview_limit')", [])?;
        }
        tx.execute("DELETE FROM kv WHERE k='staged'", [])?;
        tx.execute(
            "UPDATE devices SET posted=? WHERE id=?",
            params![s.posted.to_rfc3339(), l.device.to_string()],
        )?;
        Self::accept_head(&tx, l.device, &s.tip)?;
        tx.commit()?;
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn exchange(&mut self, repo: &impl Repository, key: &Identity) -> Result<()> {
        self.exchange_allowed(repo, key, true)
    }
    pub(super) fn exchange_allowed(
        &mut self,
        repo: &impl Repository,
        key: &Identity,
        publish: bool,
    ) -> Result<()> {
        let l = self.link()?;
        ensure!(repo.source() == l.source, "등록한 보관소와 주소가 다릅니다");
        ensure!(
            !get(&self.db, "paused")?.unwrap_or(false),
            "동기화가 일시 정지되어 있습니다"
        );
        private(repo, Some(&l.repo_id))?;
        let marker = self.fetch(repo)?;
        ensure!(marker == l.marker, "보관소 형식 표식이 변경됐습니다");
        self.read_marker(&marker, key)?;
        let refs = self.git(
            &["for-each-ref", "--format=%(refname) %(objectname)", DEVICES],
            None,
        )?;
        let mut own = l.marker.clone();
        for row in refs.lines() {
            let (r, tip) = row.split_once(' ').context("Git 브랜치 조회 실패")?;
            let id = r
                .strip_prefix(DEVICES)
                .context("장비 브랜치 오류")?
                .parse::<Uuid>()?;
            if id == l.device {
                own = tip.to_owned();
            } else {
                self.receive(id, tip, &l, key)?;
            }
        }
        set(&self.db, "fetched", &Utc::now())?;
        // 범위 변경 전에 응답이 유실된 게시가 있었으면 이미 도착한 커밋만 인정한다.
        if let Some(old) = get::<Staged>(&self.db, "superseded")? {
            let tx = self.db.transaction()?;
            if old.tip == own {
                Self::accept_head(&tx, l.device, &own)?;
                tx.execute(
                    "UPDATE devices SET posted=? WHERE id=?",
                    params![old.posted.to_rfc3339(), l.device.to_string()],
                )?;
            }
            tx.execute("DELETE FROM kv WHERE k='superseded'", [])?;
            tx.commit()?;
        }
        let staged = get::<Staged>(&self.db, "staged")?;
        if let Some(s) = &staged
            && s.tip == own
        {
            return self.ack(&l, s);
        }
        let known = self.known(l.device)?.unwrap_or_else(|| l.marker.clone());
        ensure!(
            known == own,
            "이 장비 브랜치가 다른 위치에서 변경됐습니다. 전송을 대기합니다"
        );
        if !publish {
            return Ok(());
        }
        let s = match staged {
            Some(s) => s,
            None => match self.stage(&l, &own)? {
                Some(s) => s,
                None => return Ok(()),
            },
        };
        ensure!(s.parent == own, "대기 중인 묶음의 이전 커밋이 다릅니다");
        private(repo, Some(&l.repo_id))?;
        self.git(
            &[
                "push",
                "--quiet",
                &repo.url(),
                &format!("{}:refs/heads/devices/{}", s.tip, l.device),
            ],
            None,
        )?;
        self.ack(&l, &s)
    }
}
