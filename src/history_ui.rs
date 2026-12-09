use super::{ACCENT, GREEN, MUTED, RED, card};
use age::secrecy::{ExposeSecret, SecretString};
use anyhow::Result;
use boorstar::{AppConfig, sync::*};
use chrono::NaiveDate;
use eframe::egui::{self, RichText};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Default, Clone, PartialEq)]
struct Filter {
    device: Option<Uuid>,
    project: Option<Uuid>,
    since: Option<NaiveDate>,
}
enum Action {
    Load,
    Query,
    Discover,
    Join(ArchiveChoice, String, SecretString),
    Connect(ConnectionMode, String, String, SecretString),
    Preview(Scope),
    Approve(Preview),
    Sync,
    Pause(bool),
    Backup,
}
impl Action {
    fn label(&self) -> &'static str {
        match self {
            Self::Load | Self::Query => "기록 조회 중",
            Self::Discover => "GitHub에서 비공개 보관소를 찾는 중",
            Self::Connect(..) | Self::Join(..) => "비공개 보관소 연결 중",
            Self::Preview(_) => "전체 기간 미리보기 만드는 중",
            Self::Approve(_) => "선택한 범위 저장 중",
            Self::Sync => "새 기록 수집 및 보관소 동기화 중",
            Self::Pause(_) => "동기화 설정 저장 중",
            Self::Backup => "키체인 조회 중",
        }
    }
}
enum Content {
    None,
    Choices(Result<Vec<ArchiveChoice>, String>),
    Preview(Preview, Scope),
    Key(SecretString),
    Connected,
    Approved,
}
struct Update {
    status: Status,
    totals: Totals,
    filter: Filter,
    result: Result<Content, String>,
}
struct Row {
    enabled: bool,
    mapping: Mapping,
}
struct Job {
    config: AppConfig,
    filter: Filter,
    action: Action,
}
struct Completed {
    manual: bool,
    query: bool,
    update: Result<Update, String>,
}
#[derive(Default)]
struct Mailbox {
    running: &'static str,
    results: Vec<Completed>,
}
fn execute(root: &Path, c: &AppConfig, filter: &Filter, action: Action) -> Result<Update> {
    let mut h = History::open(root)?;
    let evaluate = || -> Result<Content> {
        match action {
            Action::Load | Action::Query => Ok(Content::None),
            Action::Discover => Ok(Content::Choices(
                discover_archives().map_err(|e| e.to_string()),
            )),
            Action::Join(choice, name, key) => {
                h.join_selected(&choice, &name, key)?;
                Ok(Content::Connected)
            }
            Action::Connect(mode, slug, name, key) => {
                h.connect(&slug, &name, mode, key)?;
                Ok(Content::Connected)
            }
            Action::Preview(scope) => Ok(Content::Preview(h.preview(c, scope.clone())?, scope)),
            Action::Approve(p) => {
                h.approve(&p)?;
                Ok(Content::Approved)
            }
            Action::Sync => {
                h.synchronize(c)?;
                Ok(Content::None)
            }
            Action::Pause(paused) => {
                h.pause(paused)?;
                Ok(Content::None)
            }
            Action::Backup => Ok(Content::Key(h.recovery()?)),
        }
    };
    let result = evaluate().map_err(|e| e.to_string());
    Ok(Update {
        status: h.status()?,
        totals: h.totals(filter.device, filter.project, filter.since)?,
        filter: filter.clone(),
        result,
    })
}
// 창을 그리는 주기와 독립적으로 실행한다. 창이 가려져도 수집하며 앱 종료 시 채널이 닫힌다.
fn worker(root: PathBuf, commands: Receiver<Job>, out: Arc<Mutex<Mailbox>>, ctx: egui::Context) {
    let mut config = AppConfig::default();
    let mut filter = Filter::default();
    let mut enabled = false;
    let mut due = Instant::now();
    loop {
        let request = if enabled {
            match commands.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(j) => Some(j),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match commands.recv() {
                Ok(j) => Some(j),
                Err(_) => return,
            }
        };
        let manual = request.is_some();
        let action = if let Some(job) = request {
            config = job.config;
            filter = job.filter;
            job.action
        } else {
            Action::Sync
        };
        let query = matches!(action, Action::Query | Action::Load);
        let wake = matches!(
            action,
            Action::Approve(_) | Action::Connect(..) | Action::Join(..) | Action::Pause(false)
        );
        if matches!(action, Action::Sync) {
            due = Instant::now() + Duration::from_secs(20);
        }
        out.lock().expect("worker mailbox").running = action.label();
        ctx.request_repaint();
        let update = execute(&root, &config, &filter, action).map_err(|e| e.to_string());
        if let Ok(v) = &update {
            if v.status.enabled && (!enabled || wake) && v.result.is_ok() {
                due = Instant::now();
            }
            enabled = v.status.enabled;
        }
        let mut m = out.lock().expect("worker mailbox");
        m.running = "";
        // 가려진 창에는 최신 자동 조회 한 건과 명시적 작업 결과만 남긴다.
        if !manual {
            m.results.retain(|r| r.manual);
        }
        m.results.push(Completed {
            manual,
            query,
            update,
        });
        drop(m);
        ctx.request_repaint();
    }
}
pub struct HistoryUi {
    commands: Sender<Job>,
    mailbox: Arc<Mutex<Mailbox>>,
    config: Option<AppConfig>,
    loaded: bool,
    queued: bool,
    busy: &'static str,
    status: Status,
    error: Option<String>,
    info: String,
    mode: ConnectionMode,
    choices: Option<Result<Vec<ArchiveChoice>, String>>,
    requested_choices: bool,
    chosen: Option<ArchiveChoice>,
    direct_join: bool,
    slug: String,
    alias: String,
    input: String,
    recovery: Option<(SecretString, Instant)>,
    rows: BTreeMap<PathBuf, Row>,
    archives: String,
    merge: bool,
    preview: Option<(Preview, Scope)>,
    pub shared: bool,
    filter: Filter,
    applied: Option<Filter>,
    date: String,
    totals: Totals,
}
impl HistoryUi {
    pub fn new(root: PathBuf, ctx: egui::Context) -> Self {
        let (commands, rx) = mpsc::channel();
        let mailbox = Arc::new(Mutex::new(Mailbox::default()));
        let out = mailbox.clone();
        thread::spawn(move || worker(root, rx, out, ctx));
        Self {
            commands,
            mailbox,
            config: None,
            loaded: false,
            queued: false,
            busy: "",
            status: Status::default(),
            error: None,
            info: String::new(),
            mode: ConnectionMode::Join,
            choices: None,
            requested_choices: false,
            chosen: None,
            direct_join: false,
            slug: String::new(),
            alias: "내 Mac".into(),
            input: String::new(),
            recovery: None,
            rows: BTreeMap::new(),
            archives: String::new(),
            merge: false,
            preview: None,
            shared: false,
            filter: Filter::default(),
            applied: None,
            date: String::new(),
            totals: Totals::default(),
        }
    }
    fn run(&mut self, c: &AppConfig, action: Action) {
        if self.queued {
            return;
        }
        self.busy = action.label();
        self.config = Some(c.clone());
        self.queued = self
            .commands
            .send(Job {
                config: c.clone(),
                filter: self.filter.clone(),
                action,
            })
            .is_ok();
        if !self.queued {
            self.busy = "";
            self.loaded = true;
            self.error = Some("동기화 작업을 다시 열려면 앱을 재실행하세요".into());
        }
    }
    fn load_scope(&mut self, scope: &Scope) {
        self.rows = scope
            .mappings
            .iter()
            .map(|m| {
                (
                    m.root.clone(),
                    Row {
                        enabled: true,
                        mapping: m.clone(),
                    },
                )
            })
            .collect();
        self.archives = scope
            .archives
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join("\n");
        self.merge = scope.merge_overlaps;
    }
    fn selection(&self, c: &AppConfig) -> Scope {
        Scope {
            mappings: c
                .repos
                .iter()
                .filter_map(|p| self.rows.get(p))
                .filter(|r| r.enabled)
                .map(|r| r.mapping.clone())
                .collect(),
            archives: self
                .archives
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect(),
            merge_overlaps: self.merge,
        }
    }
    pub fn poll(&mut self, c: &AppConfig) {
        if self
            .recovery
            .as_ref()
            .is_some_and(|(_, when)| when.elapsed() > Duration::from_secs(60))
        {
            self.recovery = None;
        }
        let (running, results) = {
            let mut m = self.mailbox.lock().expect("worker mailbox");
            (m.running, std::mem::take(&mut m.results))
        };
        for done in results {
            if done.manual {
                self.queued = false;
            }
            let first = !self.loaded;
            self.loaded = true;
            match done.update {
                Ok(v) => {
                    if first {
                        if let Some(s) = &v.status.scope {
                            self.load_scope(s);
                        }
                        self.shared = v.status.device.is_some();
                    }
                    self.status = v.status;
                    self.totals = v.totals;
                    self.applied = Some(v.filter);
                    match v.result {
                        Ok(content) => {
                            if !done.query {
                                self.error = None;
                            }
                            match content {
                                Content::Preview(p, scope) => {
                                    self.preview =
                                        (scope == self.selection(c)).then_some((p, scope));
                                    self.info.clear();
                                }
                                Content::Key(s) => self.recovery = Some((s, Instant::now())),
                                Content::Connected => {
                                    self.shared = true;
                                    self.info="보관소에 연결했습니다. 이 장비의 기록은 아래에서 미리보기를 확인한 뒤 시작하세요.".into();
                                }
                                Content::Approved => {
                                    self.preview = None;
                                    self.info = "미리본 기록을 대기열에 저장했습니다.".into();
                                }
                                Content::Choices(choices) => {
                                    self.choices = Some(choices);
                                }
                                Content::None => (),
                            }
                        }
                        Err(e) => {
                            self.error = Some(e);
                        }
                    }
                }
                Err(e) => {
                    self.error = Some(e);
                    self.applied = Some(self.filter.clone());
                }
            }
        }
        if !self.queued {
            self.busy = running;
        }
        if self
            .preview
            .as_ref()
            .is_some_and(|(_, s)| s != &self.selection(c))
        {
            self.preview = None;
        }
        if !self.loaded || self.config.as_ref() != Some(c) {
            self.run(c, Action::Load);
        } else if !self.queued && self.applied.as_ref() != Some(&self.filter) {
            self.run(c, Action::Query);
        }
    }
    pub fn header(&mut self, ui: &mut egui::Ui, c: &AppConfig) {
        if self.status.device.is_some() {
            if self.status.enabled {
                if ui
                    .add_enabled(self.activity().is_none(), egui::Button::new("지금 동기화"))
                    .clicked()
                {
                    self.run(c, Action::Sync);
                }
                ui.label("20초마다 확인");
            } else {
                ui.label("공유 일시 정지");
            }
        }
    }
    pub fn activity(&self) -> Option<&str> {
        (!self.busy.is_empty()).then_some(self.busy)
    }
    fn feedback(&self, ui: &mut egui::Ui) {
        if let Some(e) = &self.error {
            ui.colored_label(RED, e);
        }
        if let Some(b) = self.activity() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(b);
            });
        }
    }
    fn observations(&self, ui: &mut egui::Ui) {
        let s = &self.status;
        let label = |t: Option<chrono::DateTime<chrono::Utc>>| {
            t.map(time_text).unwrap_or_else(|| "아직 없음".into())
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("미전송 {}건", s.pending));
            ui.small(format!("이 Mac 수집  {}", label(s.local)));
            ui.small(format!("원격 조회  {}", label(s.fetched)));
        });
        for (id, name) in &s.devices {
            ui.small(format!(
                "{}{}  ·  마지막 게시 {}",
                name,
                if Some(*id) == s.device {
                    " (이 Mac)"
                } else {
                    ""
                },
                label(s.posts.get(id).copied())
            ));
        }
    }
    fn request_choices(&mut self, c: &AppConfig) {
        self.requested_choices = true;
        self.chosen = None;
        self.choices = None;
        self.run(c, Action::Discover);
    }
    fn archive_picker(&mut self, ui: &mut egui::Ui, c: &AppConfig, ready: bool) {
        if !self.requested_choices && ready {
            self.request_choices(c);
        }
        ui.horizontal_wrapped(|ui| {
            ui.strong("내 GitHub 보관소");
            if ui
                .add_enabled(
                    ready && self.activity().is_none(),
                    egui::Button::new("보관소 목록 새로고침"),
                )
                .clicked()
            {
                self.request_choices(c);
            }
        });
        match &self.choices {
            Some(Ok(rows)) if rows.is_empty() => {
                ui.label("연결 가능한 비공개 Boorstar 보관소가 없습니다.");
            }
            Some(Ok(rows)) => {
                for row in rows {
                    if ui
                        .radio(self.chosen.as_ref() == Some(row), &row.slug)
                        .clicked()
                    {
                        self.chosen = Some(row.clone());
                    }
                }
            }
            Some(Err(e)) => {
                ui.colored_label(RED, e);
            }
            None => (),
        }
    }
    pub fn settings(&mut self, ui: &mut egui::Ui, c: &AppConfig) {
        self.feedback(ui);
        let ready = self.loaded && self.activity().is_none();
        if self.status.device.is_none() {
            card(ui, |ui| {
                ui.heading("비공개 기록 보관소");
                if self.error.is_some() && ui.small_button("연결 상태 다시 읽기").clicked()
                {
                    self.loaded = false;
                    self.error = None;
                    self.run(c, Action::Load);
                }
                ui.label("GitHub에 로그인한 gh 계정을 사용합니다. 장비를 처음 연결할 때 방식을 선택하세요.");
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut self.mode, ConnectionMode::Join, "기존 보관소 연결");
                    ui.selectable_value(
                        &mut self.mode,
                        ConnectionMode::Create,
                        "새 비공개 레포 만들기",
                    );
                    ui.selectable_value(
                        &mut self.mode,
                        ConnectionMode::Initialize,
                        "기존 빈 레포 초기화",
                    );
                });
                if self.mode == ConnectionMode::Join {
                    ui.checkbox(&mut self.direct_join, "보관소 주소 직접 입력");
                }
                let from_list = self.mode == ConnectionMode::Join && !self.direct_join;
                if from_list {
                    self.archive_picker(ui, c, ready);
                } else {
                    ui.label("데이터 레포");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.slug)
                            .hint_text("owner/repository")
                            .desired_width(330.0),
                    );
                }
                ui.label("이 장비의 공유 별칭");
                ui.add(
                    egui::TextEdit::singleline(&mut self.alias)
                        .hint_text("작업용 Mac")
                        .desired_width(330.0),
                );
                if self.mode == ConnectionMode::Join {
                    ui.label("첫 장비에서 백업한 age 복구키");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.input)
                            .password(true)
                            .desired_width(410.0),
                    );
                }
                let label = match self.mode {
                    ConnectionMode::Create => "비공개 레포 생성 및 연결",
                    ConnectionMode::Initialize => "빈 비공개 레포 초기화",
                    ConnectionMode::Join => "기존 기록 보관소 연결",
                };
                if ui
                    .add_enabled(
                        ready
                            && self.activity().is_none()
                            && (if from_list {
                                self.chosen.is_some()
                            } else {
                                !self.slug.trim().is_empty()
                            })
                            && !self.alias.trim().is_empty()
                            && (self.mode != ConnectionMode::Join || !self.input.trim().is_empty()),
                        egui::Button::new(label),
                    )
                    .clicked()
                {
                    let key = std::mem::take(&mut self.input).into();
                    let name = self.alias.trim().to_owned();
                    let action = if from_list {
                        let Some(selection) = self.chosen.clone() else {
                            return;
                        };
                        Action::Join(selection, name, key)
                    } else {
                        Action::Connect(self.mode, self.slug.trim().to_owned(), name, key)
                    };
                    self.run(c, action);
                }
            });
            return;
        }
        if !self.info.is_empty() {
            ui.label(&self.info);
        }
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.heading(&self.status.source);
                ui.colored_label(
                    if self.status.enabled { GREEN } else { MUTED },
                    if self.status.enabled {
                        "연결됨"
                    } else {
                        "일시 정지"
                    },
                );
            });
            self.observations(ui);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        ready,
                        egui::Button::new(if self.status.enabled {
                            "일시 정지"
                        } else {
                            "동기화 재개"
                        }),
                    )
                    .clicked()
                {
                    self.run(c, Action::Pause(self.status.enabled));
                }
                if ui
                    .add_enabled(ready, egui::Button::new("복구키 확인"))
                    .clicked()
                {
                    self.run(c, Action::Backup);
                }
            });
            if let Some((key, _)) = &self.recovery {
                ui.label("다른 Mac을 연결할 때 사용할 키입니다. 안전한 곳에 백업하세요. 60초 뒤 가려집니다.");
                ui.monospace(key.expose_secret());
                if ui.small_button("지금 가리기").clicked() {
                    self.recovery = None;
                }
            }
        });
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.heading("이 Mac에서 공유할 프로젝트");
            if c.repos.is_empty() {
                ui.label("레포 연결 화면에서 로컬 작업 폴더를 추가하면 이 Mac의 기록도 공유할 수 있습니다.");
                if self.status.scope.is_none() {
                    return;
                }
            }
            let mut changed = false;
            for path in &c.repos {
                let row = self.rows.entry(path.clone()).or_insert_with(|| Row {
                    enabled: false,
                    mapping: Mapping {
                        root: path.clone(),
                        project: Uuid::new_v4(),
                        alias: String::new(),
                    },
                });
                ui.horizontal_wrapped(|ui| {
                    changed |= ui
                        .checkbox(
                            &mut row.enabled,
                            path.file_name().unwrap_or_default().to_string_lossy(),
                        )
                        .on_hover_text(path.display().to_string())
                        .changed();
                    if row.enabled {
                        egui::ComboBox::from_id_salt(("project", path))
                            .selected_text(
                                self.status
                                    .projects
                                    .get(&row.mapping.project)
                                    .map(String::as_str)
                                    .unwrap_or("새 프로젝트"),
                            )
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        !self.status.projects.contains_key(&row.mapping.project),
                                        "새 프로젝트",
                                    )
                                    .clicked()
                                {
                                    row.mapping.project = Uuid::new_v4();
                                    row.mapping.alias.clear();
                                    changed = true;
                                }
                                for (id, name) in &self.status.projects {
                                    if ui
                                        .selectable_label(id == &row.mapping.project, name)
                                        .clicked()
                                    {
                                        row.mapping.project = *id;
                                        row.mapping.alias = name.clone();
                                        changed = true;
                                    }
                                }
                            });
                        if !self.status.projects.contains_key(&row.mapping.project) {
                            changed |= ui
                                .add(
                                    egui::TextEdit::singleline(&mut row.mapping.alias)
                                        .desired_width(170.0)
                                        .hint_text("공유용 별칭"),
                                )
                                .changed();
                        }
                    }
                });
            }
            ui.collapsing("추가로 가져올 보관 파일", |ui| {
                ui.small("추가 JSONL 파일의 절대 경로를 한 줄씩 입력하세요.");
                changed |= ui
                    .add(egui::TextEdit::multiline(&mut self.archives).desired_rows(2))
                    .changed();
                changed |= ui
                    .checkbox(&mut self.merge, "일부 겹치는 보관 파일을 같은 출처로 처리")
                    .changed();
            });
            if changed {
                self.preview = None;
            }
            let scope = self.selection(c);
            if ui
                .add_enabled(
                    ready
                        && (!scope.mappings.is_empty()
                            || self
                                .status
                                .scope
                                .as_ref()
                                .is_some_and(|old| !old.mappings.is_empty()))
                        && scope.mappings.iter().all(|m| !m.alias.trim().is_empty()),
                    egui::Button::new(if scope.mappings.is_empty() {
                        "받기 전용으로 전환 미리보기"
                    } else {
                        "전체 기간 미리보기"
                    }),
                )
                .clicked()
            {
                self.preview = None;
                self.run(c, Action::Preview(scope));
            }
        });
        if let Some((p, _)) = self.preview.clone() {
            card(ui, |ui| {
                ui.heading("전송 전 미리보기");
                ui.label(format!(
                    "{}  ~  {}",
                    p.first.map(time_text).unwrap_or_else(|| "—".into()),
                    p.last.map(time_text).unwrap_or_else(|| "—".into())
                ));
                for (a, n) in &p.counts {
                    ui.label(format!("{a}  ·  {n}건"));
                }
                ui.label(format!(
                    "제외 {}줄  ·  귀속 모호 {}건  ·  중복 {}줄",
                    p.excluded, p.ambiguous, p.duplicates
                ));
                if !p.sample.is_empty() {
                    ui.collapsing("실제 공유 필드 예시", |ui| {
                        ui.monospace(&p.sample);
                    });
                }
                if p.counts.is_empty() {
                    ui.label("승인하면 이 장비는 다른 장비의 기록만 받습니다. 이전에 게시한 기록은 계속 조회할 수 있습니다.");
                } else {
                    ui.small("선택한 프로젝트의 모델별 세션 토큰 요약도 수집합니다.");
                }
                if ui
                    .add_enabled(
                        ready && self.status.enabled,
                        egui::Button::new("이 범위로 동기화 시작"),
                    )
                    .clicked()
                {
                    self.run(c, Action::Approve(p));
                }
            });
        }
    }
    pub fn dashboard(&mut self, ui: &mut egui::Ui, analysis: bool) -> bool {
        if self.status.device.is_none() {
            return false;
        }
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.shared, false, "로컬 작업 레포");
            ui.selectable_value(&mut self.shared, true, "장비 간 공유 기록");
        });
        if !self.shared {
            return false;
        }
        self.feedback(ui);
        ui.horizontal_wrapped(|ui| {
            choose(
                ui,
                "history-device",
                "전체 장비",
                &mut self.filter.device,
                &self.status.devices,
            );
            choose(
                ui,
                "history-project",
                "전체 프로젝트",
                &mut self.filter.project,
                &self.status.projects,
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.date)
                    .hint_text("시작일 YYYY-MM-DD")
                    .desired_width(160.0),
            );
            if ui.button("기간 적용").clicked() {
                if self.date.trim().is_empty() {
                    self.filter.since = None;
                } else {
                    match NaiveDate::parse_from_str(self.date.trim(), "%Y-%m-%d") {
                        Ok(d) => self.filter.since = Some(d),
                        Err(_) => self.error = Some("시작일은 YYYY-MM-DD 형식입니다".into()),
                    }
                }
            }
        });
        self.observations(ui);
        ui.separator();
        if self.applied.as_ref() != Some(&self.filter) {
            ui.spinner();
            return true;
        }
        let t = &self.totals;
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("검증 통과  {}", t.passed))
                    .color(GREEN)
                    .size(20.0),
            );
            ui.label(
                RichText::new(format!("실패  {}", t.failed))
                    .color(RED)
                    .size(20.0),
            );
            ui.label(
                RichText::new(format!("위임 시작  {}", t.started))
                    .color(ACCENT)
                    .size(20.0),
            );
        });
        ui.label(format!(
            "위임 검증 성공 {}  ·  실패 {}  ·  복귀 {}  ·  결과 미확인 {}",
            t.verified, t.verification_failed, t.fallback, t.uncertain
        ));
        if analysis {
            card(ui, |ui| {
                ui.heading("기간에 연결된 세션 전체 사용량");
                ui.small("모델별 입력·출력 토큰 합계 · 캐시 제외");
                for (name, n) in &t.tokens {
                    ui.label(format!("{name}  ·  {n} 토큰"));
                }
                if t.tokens.is_empty() && t.missing == 0 {
                    ui.label("이 기간에는 사용량을 연결할 세션 기록이 없습니다.");
                } else {
                    ui.label(format!("미수집 {}세션", t.missing));
                }
            });
        } else {
            card(ui, |ui| {
                ui.heading("마지막으로 관측한 루프");
                if t.loops.is_empty() {
                    ui.small("이 범위에 루프 관측 기록이 없습니다.");
                }
                for line in t.loops.values() {
                    ui.label(line);
                }
            });
        }
        card(ui, |ui| {
            ui.heading("최근 공유 기록");
            if t.recent.is_empty() {
                ui.label("이 범위에 공유된 기록이 없습니다.");
            }
            for line in &t.recent {
                ui.label(line);
            }
        });
        true
    }
}
fn choose(
    ui: &mut egui::Ui,
    id: &str,
    all: &str,
    value: &mut Option<Uuid>,
    names: &BTreeMap<Uuid, String>,
) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(
            value
                .and_then(|v| names.get(&v))
                .map(String::as_str)
                .unwrap_or(all),
        )
        .show_ui(ui, |ui| {
            ui.selectable_value(value, None, all);
            for (id, name) in names {
                ui.selectable_value(value, Some(*id), name);
            }
        });
}
