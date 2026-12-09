use boorstar::{
    AppConfig,
    repositories::{FolderImport, RepoCandidate, discover_orca},
};
use eframe::egui;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
};

fn take_folder_drop(ctx: &egui::Context) -> Vec<PathBuf> {
    ctx.input_mut(|i| std::mem::take(&mut i.raw.dropped_files))
        .into_iter()
        .filter_map(|f| f.path)
        .collect()
}

#[derive(Default)]
pub(super) struct RepositoryUi {
    path: String,
    inventory: Option<Result<Vec<RepoCandidate>, String>>,
    listing: Option<Receiver<Result<Vec<RepoCandidate>, String>>>,
    pending: Option<Receiver<FolderImport>>,
    queued: Vec<PathBuf>,
    notice: String,
}
impl RepositoryUi {
    pub fn busy(&self) -> bool {
        self.listing.is_some() || self.pending.is_some() || !self.queued.is_empty()
    }
    pub fn drop_paths(&mut self, ctx: &egui::Context) -> bool {
        let paths = take_folder_drop(ctx);
        if paths.is_empty() {
            return false;
        }
        self.queued.extend(paths);
        true
    }
    fn load(&mut self, repos: Vec<PathBuf>, ctx: &egui::Context) {
        if self.listing.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.listing = Some(rx);
        self.inventory = None;
        let ctx = ctx.clone();
        thread::spawn(move || {
            let _ = tx.send(discover_orca(&repos).map_err(|e| e.to_string()));
            ctx.request_repaint();
        });
    }
    pub fn invalidate(&mut self) {
        self.listing = None;
        self.inventory = None;
    }
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<FolderImport> {
        if let Some(rx) = &self.listing {
            match rx.try_recv() {
                Ok(v) => {
                    self.inventory = Some(v);
                    self.listing = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.inventory = Some(Err("Orca 조회가 중단됐습니다. 다시 불러오세요.".into()));
                    self.listing = None;
                }
                Err(TryRecvError::Empty) => (),
            }
        }
        let mut finished = None;
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(v) => {
                    finished = Some(v);
                    self.pending = None;
                }
                Err(TryRecvError::Disconnected) => {
                    self.notice = "폴더 확인이 중단됐습니다. 다시 연결하세요.".into();
                    self.pending = None;
                }
                Err(TryRecvError::Empty) => (),
            }
        }
        if self.pending.is_none() && !self.queued.is_empty() {
            let paths = std::mem::take(&mut self.queued);
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            let ctx = ctx.clone();
            thread::spawn(move || {
                let _ = tx.send(FolderImport::resolve(&paths));
                ctx.request_repaint();
            });
        }
        finished
    }
    pub fn report(&mut self, batch: &FolderImport, added: usize) {
        self.notice = format!(
            "{}개 연결 · 이미 연결되거나 겹친 폴더 {}개 · Git 작업 폴더가 아닌 항목 {}개",
            added,
            batch.total - added - batch.invalid,
            batch.invalid
        );
    }
    pub fn show(&mut self, ui: &mut egui::Ui, config: &AppConfig) {
        if self.listing.is_none() && self.inventory.is_none() {
            self.load(config.repos.clone(), ui.ctx());
        }
        ui.horizontal_wrapped(|ui| {
            ui.heading("작업 레포 연결");
            if ui
                .add_enabled(
                    self.listing.is_none(),
                    egui::Button::new("Orca 목록 새로고침"),
                )
                .clicked()
            {
                self.load(config.repos.clone(), ui.ctx());
            }
        });
        if self.listing.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Orca에서 작업 레포를 찾는 중");
            });
        }
        match &self.inventory {
            Some(Ok(rows)) => {
                let mut available = rows
                    .iter()
                    .filter(|r| !config.repos.contains(&r.path))
                    .peekable();
                if available.peek().is_none() {
                    ui.label("Orca에서 새로 연결할 레포가 없습니다.");
                }
                for row in available {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&row.name);
                        ui.weak(row.path.display().to_string());
                        if ui
                            .button("연결")
                            .on_hover_text(format!("{} 연결", row.name))
                            .clicked()
                        {
                            self.queued.push(row.path.clone());
                        }
                    });
                }
            }
            Some(Err(e)) => {
                ui.colored_label(super::MUTED, e);
            }
            None => (),
        }
        ui.separator();
        ui.label("Finder에서 Git 폴더를 이 창에 끌어놓으세요. 여러 개를 함께 연결할 수 있습니다.");
        ui.collapsing("경로 직접 입력", |ui| {
            ui.horizontal(|ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.path)
                        .hint_text("로컬 Git 폴더 경로")
                        .desired_width(350.0),
                );
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui
                    .add_enabled(!self.path.trim().is_empty(), egui::Button::new("경로 연결"))
                    .clicked()
                    || enter)
                    && !self.path.trim().is_empty()
                {
                    self.queued.push(PathBuf::from(self.path.trim()));
                }
            });
        });
        if self.pending.is_some() || !self.queued.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Git 작업 폴더 확인 중");
            });
        }
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use std::{
        fs,
        process::Command,
        time::{Duration, Instant},
    };
    #[test]
    fn connection_finder_drop() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let one = tmp.path().join("one");
        let two = tmp.path().join("two words");
        let bad = tmp.path().join("document");
        for p in [&one, &two] {
            assert!(
                Command::new("git")
                    .args(["init", "-q"])
                    .arg(p)
                    .status()?
                    .success()
            );
        }
        fs::write(&bad, b"fixture")?;
        fs::create_dir(one.join("sub"))?;
        let raw = egui::RawInput {
            dropped_files: [&one, &two, &one.join("sub"), &bad]
                .into_iter()
                .map(|p| egui::DroppedFile {
                    path: Some(p.to_owned()),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut picker = RepositoryUi::default();
        let _ = ctx.run(raw, |c| {
            picker.drop_paths(c);
            assert!(!picker.drop_paths(c));
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let batch = loop {
            if let Some(done) = picker.poll(&ctx) {
                break done;
            }
            assert!(Instant::now() < deadline, "폴더 확인 시간 초과");
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!((batch.total, batch.invalid), (4, 1));
        let before = AppConfig::default();
        let mut app = before.clone();
        let file = tmp.path().join("home/config.json");
        assert_eq!(batch.apply(&mut app), 2);
        let saved = before.save_changes(&app, &file)?;
        let mut reopen = AppConfig::load(&file)?;
        assert_eq!(saved.repos, vec![one.canonicalize()?, two.canonicalize()?]);
        assert_eq!(batch.apply(&mut reopen), 0);
        assert_eq!(reopen, app);
        #[cfg(unix)]
        {
            let alias = tmp.path().join("alias");
            std::os::unix::fs::symlink(&one, &alias)?;
            reopen.repos[0] = alias;
            assert_eq!(batch.apply(&mut reopen), 0);
        }
        Ok(())
    }
}
