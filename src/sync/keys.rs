use super::*;
use age::secrecy::{ExposeSecret, SecretString};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ConnectionMode {
    Create,
    Initialize,
    Join,
}
#[cfg(target_os = "macos")]
const SERVICE: &str = "app.boorstar.history.age.v1";
#[cfg(target_os = "macos")]
fn read(slot: Uuid) -> Result<Option<SecretString>> {
    use security_framework::passwords::get_generic_password;
    match get_generic_password(SERVICE, &slot.to_string()) {
        Ok(key) => Ok(Some(
            String::from_utf8(key)
                .map_err(|_| anyhow::anyhow!("키체인 값 형식 오류"))?
                .into(),
        )),
        Err(e) if e.code() == -25300 => Ok(None),
        Err(_) => anyhow::bail!("macOS 키체인에서 복구키를 읽지 못했습니다"),
    }
}
#[cfg(target_os = "macos")]
fn write(slot: Uuid, key: &SecretString) -> Result<()> {
    security_framework::passwords::set_generic_password(
        SERVICE,
        &slot.to_string(),
        key.expose_secret().as_bytes(),
    )
    .map_err(|_| anyhow::anyhow!("macOS 키체인에 복구키를 저장하지 못했습니다"))
}
#[cfg(not(target_os = "macos"))]
fn read(_: Uuid) -> Result<Option<SecretString>> {
    anyhow::bail!("기록 동기화에는 macOS 키체인이 필요합니다")
}
#[cfg(not(target_os = "macos"))]
fn write(_: Uuid, _: &SecretString) -> Result<()> {
    anyhow::bail!("기록 동기화에는 macOS 키체인이 필요합니다")
}
fn identity(key: &SecretString) -> Result<Identity> {
    key.expose_secret()
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("age 복구키 형식을 확인하세요"))
}
impl History {
    fn slot(&self) -> Result<Uuid> {
        if let Some(id) = get(&self.db, "keyslot")? {
            return Ok(id);
        }
        let id = Uuid::new_v4();
        set(&self.db, "keyslot", &id)?;
        Ok(id)
    }
    pub fn recovery(&self) -> Result<SecretString> {
        read(self.slot()?)?.context("이 장비의 키체인에 복구키가 없습니다")
    }
    pub fn connect(
        &mut self,
        slug: &str,
        name: &str,
        mode: ConnectionMode,
        input: SecretString,
    ) -> Result<()> {
        let repo = Github::new(slug)?;
        ensure!(
            get::<Link>(&self.db, "link")?.is_none(),
            "이미 기록 보관소가 연결되어 있습니다"
        );
        ensure!(valid_alias(name), "장비 별칭을 입력하세요");
        let slot = self.slot()?;
        let key = if mode == ConnectionMode::Join {
            identity(&input)?
        } else {
            match read(slot)? {
                Some(s) => identity(&s)?,
                None => Identity::generate(),
            }
        };
        if mode == ConnectionMode::Create {
            repo.create()?;
        }
        self.bind_storing(
            &repo,
            name,
            &key,
            mode != ConnectionMode::Join,
            None,
            || write(slot, &key.to_string()),
        )
    }
    pub fn join_selected(
        &mut self,
        choice: &ArchiveChoice,
        name: &str,
        input: SecretString,
    ) -> Result<()> {
        let repo = Github::new(&choice.slug)?;
        let key = identity(&input)?;
        let slot = self.slot()?;
        self.bind_storing(&repo, name, &key, false, Some(choice), || {
            write(slot, &key.to_string())
        })
    }
    pub fn synchronize(&mut self, config: &AppConfig) -> Result<()> {
        if self.status()?.device.is_none() || get(&self.db, "paused")?.unwrap_or(false) {
            return Ok(());
        }
        let collected = self.collect(config);
        let link = self.link()?;
        let key = identity(&self.recovery()?)?;
        self.exchange_allowed(&Github::new(&link.source)?, &key, collected.is_ok())?;
        collected?;
        self.refresh_usage(config, false)
    }
}
