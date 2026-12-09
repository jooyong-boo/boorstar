//! Explicit, opt-in local verification. Never run in CI or copy credentials.
use boorstar::installer;
use std::{env, fs, path::PathBuf};

#[test]
#[ignore = "requires explicitly authorized private repository access"]
fn live_remote_without_manifest_preserves_state() {
    let base = PathBuf::from(env::var_os("BOORSTAR_LIVE_BASE").expect("isolated base required"));
    let source = env::var("BOORSTAR_LIVE_SOURCE").expect("private source required");
    fs::create_dir_all(&base).unwrap();
    let before = fs::read(base.join("installation.json")).ok();
    let error = installer::install(&base, &source, &|s| println!("{s}")).unwrap_err();
    assert!(
        error.to_string().contains("boorstar-install.json"),
        "unexpected stage: {error}"
    );
    assert_eq!(fs::read(base.join("installation.json")).ok(), before);
    println!("missing manifest rejected; previous installation preserved");
}

#[test]
#[ignore = "requires explicit isolated CLI config directories and staged private candidate"]
fn live_candidate_cli_connections() {
    let base = PathBuf::from(env::var_os("BOORSTAR_LIVE_BASE").expect("isolated base required"));
    let home = PathBuf::from(env::var_os("BOORSTAR_LIVE_HOME").expect("isolated home required"));
    // Configuration overrides must already point inside this isolated home.
    for name in ["CLAUDE_CONFIG_DIR", "CODEX_HOME"] {
        let path = PathBuf::from(env::var_os(name).expect("CLI isolation required"));
        assert!(path.starts_with(&home));
    }
    installer::connect(&base, &home, &|s| println!("{s}")).unwrap();
    installer::connect(&base, &home, &|s| println!("repeat: {s}")).unwrap();
    assert!(home.join(".codex/config.toml").is_file());
    println!("two real CLI connection passes completed");
}

#[test]
#[ignore = "requires explicit isolated CLI config directories and staged private candidate"]
fn live_candidate_rollback_connections() {
    let base = PathBuf::from(env::var_os("BOORSTAR_LIVE_BASE").expect("isolated base required"));
    let home = PathBuf::from(env::var_os("BOORSTAR_LIVE_HOME").expect("isolated home required"));
    for name in ["CLAUDE_CONFIG_DIR", "CODEX_HOME"] {
        assert!(
            PathBuf::from(env::var_os(name).expect("CLI isolation required")).starts_with(&home)
        );
    }
    let before = installer::load(&base).unwrap();
    assert!(!before.previous.is_empty());
    let bin = installer::rollback(&base).unwrap();
    assert!(bin.join("dispatch.py").is_file());
    assert_eq!(installer::load(&base).unwrap().current, before.previous);
    installer::connect(&base, &home, &|s| println!("rollback: {s}")).unwrap();
    installer::connect(&base, &home, &|s| println!("repeat: {s}")).unwrap();
}
