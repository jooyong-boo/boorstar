//! 메모리 동기화 페이지: ~/.boo-memory 상태를 보여 주고, 설치된 하네스로 지금 동기화한다.
use super::{ACCENT, GREEN, MUTED, RED, card};
use boorstar::memory::{self, MemoryStatus};
use eframe::egui::{self, RichText};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    thread,
};

pub struct MemoryUi {
    home: PathBuf,
    status: Option<MemoryStatus>,
    pending: Option<Receiver<Result<(bool, String), String>>>,
    result: Option<Result<(bool, String), String>>,
    ctx: egui::Context,
}

impl MemoryUi {
    pub fn new(ctx: egui::Context) -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        Self {
            home,
            status: None,
            pending: None,
            result: None,
            ctx,
        }
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn refresh(&mut self) {
        let store = memory::default_store(&self.home);
        self.status = Some(memory::read_status(
            &store,
            &self.home.join(".claude/projects"),
        ));
    }
    fn poll(&mut self) {
        let received = match self.pending.as_ref().map(Receiver::try_recv) {
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                Err("동기화 작업이 결과 없이 끝났어요".into())
            }
            _ => return,
        };
        self.pending = None;
        self.result = Some(received);
        self.refresh();
    }
    fn start_sync(&mut self, script: PathBuf) {
        let (tx, rx) = mpsc::channel();
        let (store, home, ctx) = (
            memory::default_store(&self.home),
            self.home.clone(),
            self.ctx.clone(),
        );
        thread::spawn(move || {
            let _ = tx.send(memory::run_sync(&script, &store, &home));
            ctx.request_repaint();
        });
        self.pending = Some(rx);
        self.result = None;
    }
    pub fn show(&mut self, ui: &mut egui::Ui, harness_bin: &Path) {
        self.poll();
        if self.status.is_none() {
            self.refresh();
        }
        let Some(status) = self.status.clone() else {
            return;
        };
        let script = memory::sync_script(harness_bin);
        ui.horizontal(|ui| {
            let can_sync = status.exists && script.is_some() && !self.busy();
            if ui
                .add_enabled(can_sync, egui::Button::new("지금 동기화"))
                .clicked()
                && let Some(script) = script.clone()
            {
                self.start_sync(script);
            }
            if ui
                .add_enabled(!self.busy(), egui::Button::new("다시 읽기"))
                .clicked()
            {
                self.refresh();
            }
            if self.busy() {
                ui.spinner();
                ui.label(RichText::new("동기화 중…").color(MUTED));
            }
            if script.is_none() {
                ui.label(
                    RichText::new(
                        "설치된 하네스에 memory_sync.py 가 없어요 (harness-core 1.35.0 이상)",
                    )
                    .color(MUTED),
                );
            }
        });
        match &self.result {
            Some(Ok((warning, msg))) => {
                ui.label(RichText::new(msg).color(if *warning { ACCENT } else { GREEN }));
            }
            Some(Err(err)) => {
                ui.label(RichText::new(err).color(RED));
            }
            None => {}
        }
        ui.add_space(10.0);
        for notice in memory::notices(&status) {
            card(ui, |ui| {
                ui.label(RichText::new(format!("⚠ {notice}")).color(ACCENT));
            });
        }
        card(ui, |ui| {
            egui::Grid::new("memory-summary")
                .num_columns(2)
                .spacing([24.0, 6.0])
                .show(ui, |ui| {
                    for (label, value) in memory::summary_rows(&status) {
                        ui.label(RichText::new(label).color(MUTED));
                        ui.label(value);
                        ui.end_row();
                    }
                });
        });
        if status.keys.is_empty() {
            return;
        }
        card(ui, |ui| {
            egui::Grid::new("memory-keys")
                .num_columns(4)
                .striped(true)
                .spacing([24.0, 6.0])
                .show(ui, |ui| {
                    for head in ["키", "파일", "이 Mac 링크", "따로 남긴 파일"] {
                        ui.label(RichText::new(head).color(MUTED));
                    }
                    ui.end_row();
                    for k in &status.keys {
                        ui.label(&k.key);
                        ui.label(k.files.to_string());
                        ui.label(k.linked.to_string());
                        ui.label(if k.conflicts.is_empty() {
                            RichText::new("—").color(MUTED)
                        } else {
                            RichText::new(k.conflicts.len().to_string()).color(ACCENT)
                        });
                        ui.end_row();
                    }
                });
        });
    }
}
