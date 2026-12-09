use boorstar::installer::*;
use std::fs;
#[test]
fn rejects_unsafe_sources() {
    assert!(validate_source("owner/private-repo").is_ok());
    for source in ["https://token@github.com/a/b", "../secret", "a/b/c", "-x/y"] {
        assert!(validate_source(source).is_err());
    }
}
#[test]
fn preserves_conflicting_links() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("release");
    let home = t.path().join("home");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(root.join("instructions.md"), "private fixture").unwrap();
    fs::write(home.join(".codex/AGENTS.md"), "existing").unwrap();
    assert!(connect_link(&root, &home, "instructions.md", ".codex/AGENTS.md").is_err());
    assert_eq!(
        fs::read_to_string(home.join(".codex/AGENTS.md")).unwrap(),
        "existing"
    );
    assert!(connect_link(&root, &home, "../outside", ".codex/AGENTS.md").is_err());
}
#[test]
fn repeats_owned_link_safely() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("release");
    let home = t.path().join("home");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(root.join("instructions.md"), "fixture").unwrap();
    connect_link(&root, &home, "instructions.md", ".codex/AGENTS.md").unwrap();
    connect_link(&root, &home, "instructions.md", ".codex/AGENTS.md").unwrap();
    assert_eq!(
        fs::read_to_string(home.join(".codex/AGENTS.md")).unwrap(),
        "fixture"
    );
}
#[test]
fn codex_settings_survive_repeated_connection() {
    let t = tempfile::tempdir().unwrap();
    fs::create_dir_all(t.path().join(".codex")).unwrap();
    let path = t.path().join(".codex/config.toml");
    fs::write(
        &path,
        "# keep\nmodel = 'existing'\n[sandbox_workspace_write]\nwritable_roots = ['/existing']\n",
    )
    .unwrap();
    connect_codex_state(t.path()).unwrap();
    connect_codex_state(t.path()).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("# keep"));
    assert!(text.contains("existing"));
    assert_eq!(text.matches("harness-state").count(), 1);
    fs::write(&path, "invalid [").unwrap();
    assert!(connect_codex_state(t.path()).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "invalid [");
}
#[test]
fn failed_rollback_keeps_active_installation() {
    let t = tempfile::tempdir().unwrap();
    let original = r#"{"source":"owner/private","current":"active","previous":"missing"}"#;
    fs::write(t.path().join("installation.json"), original).unwrap();
    assert!(rollback(t.path()).is_err());
    assert_eq!(
        fs::read_to_string(t.path().join("installation.json")).unwrap(),
        original
    );
}
#[test]
fn rejects_manifest_escape() {
    let t = tempfile::tempdir().unwrap();
    fs::write(
        t.path().join("boorstar-install.json"),
        r#"{"schema":1,"bin":"../outside","links":[]}"#,
    )
    .unwrap();
    assert!(validate_release_path(t.path()).is_err());
}
#[test]
fn authenticated_install_update_and_failure() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    let t = tempfile::tempdir().unwrap();
    let repo = t.path().join("repo");
    let fake = t.path().join("tools");
    let base = t.path().join("managed");
    fs::create_dir_all(repo.join("bin")).unwrap();
    fs::create_dir_all(&fake).unwrap();
    for f in ["doctor.py", "dispatch.py", "report.py", "spec_trace.py"] {
        fs::write(repo.join("bin").join(f), "# fixture").unwrap();
    }
    fs::write(
        repo.join("boorstar-install.json"),
        r#"{"schema":1,"bin":"bin","links":[]}"#,
    )
    .unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "fixture",
    ]);
    fs::create_dir_all(repo.join(".claude-plugin")).unwrap();
    fs::write(
        repo.join(".claude-plugin/marketplace.json"),
        r#"{"name":"fixture-market"}"#,
    )
    .unwrap();
    fs::write(repo.join("guide.md"), "private fixture guide").unwrap();
    fs::write(
        repo.join("boorstar-install.json"),
        r#"{"schema":1,"bin":"bin","links":[{"source":"guide.md","target":".codex/AGENTS.md"}]}"#,
    )
    .unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "manifest",
    ]);
    let first = git(&["rev-parse", "HEAD"]);
    let script = format!(
        r#"#!/usr/bin/env python3
import sys,subprocess,json
from pathlib import Path
repo=Path({repo:?})
a=sys.argv[1:]
if (repo/'fail').exists(): sys.exit(1)
if a[:2]==['auth','status']: sys.exit(0)
if a[0]=='api':
 if '/commits/' in a[1]: print(subprocess.check_output(['git','-C',str(repo),'rev-parse','HEAD'],text=True).strip())
 else: print(json.dumps(dict(private=True,default_branch='main')))
elif a[:2]==['repo','clone']: subprocess.run(['git','clone','--no-checkout',str(repo),a[3]],check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
else: sys.exit(1)
"#,
        repo = repo.to_str().unwrap()
    );
    fs::write(fake.join("gh"), script).unwrap();
    fs::set_permissions(fake.join("gh"), fs::Permissions::from_mode(0o700)).unwrap();
    for tool in ["claude", "codex"] {
        let script = format!(
            r#"#!/usr/bin/env python3
import sys,json
from pathlib import Path
state=Path({state:?})
a=sys.argv[1:]
if a[:3]==['plugin','marketplace','list']:
 entries=[] if not state.exists() else [dict(name='fixture-market',path=state.read_text(),marketplaceSource=dict(source=state.read_text()))]
 print(json.dumps(entries if {tool:?}=='claude' else dict(marketplaces=entries)))
elif a[:3]==['plugin','marketplace','add']: state.write_text(str(Path(a[3]).resolve()) if {tool:?}=='codex' else a[3])
elif a[:3]==['plugin','marketplace','remove']: state.unlink()
elif a[:2] in [['plugin','install'],['plugin','add'],['plugin','update']]: pass
else: sys.exit(1)
"#,
            state = t.path().join(format!("{tool}-state")).to_str().unwrap(),
            tool = tool
        );
        fs::write(fake.join(tool), script).unwrap();
        fs::set_permissions(fake.join(tool), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let home = t.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let old = std::env::var_os("PATH").unwrap();
    // This test binary must run with --test-threads=1; no other test uses gh.
    unsafe {
        std::env::set_var(
            "PATH",
            format!("{}:{}", fake.display(), old.to_string_lossy()),
        );
    }
    let result = std::panic::catch_unwind(|| {
        let bin = install(&base, "fixture/private", &|_| {}).unwrap();
        assert!(bin.join("doctor.py").is_file());
        assert_eq!(load(&base).unwrap().current, first);
        connect(&base, &home, &|_| {}).unwrap();
        connect(&base, &home, &|_| {}).unwrap();
        assert_eq!(
            fs::read_to_string(home.join(".codex/AGENTS.md")).unwrap(),
            "private fixture guide"
        );
        install(&base, "fixture/private", &|_| {}).unwrap();
        assert_eq!(fs::read_dir(base.join("releases")).unwrap().count(), 1);
        fs::write(repo.join("bin/doctor.py"), "# second").unwrap();
        git(&["add", "."]);
        git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "second",
        ]);
        let second = git(&["rev-parse", "HEAD"]);
        install(&base, "fixture/private", &|_| {}).unwrap();
        assert_eq!(load(&base).unwrap().previous, first);
        connect(&base, &home, &|_| {}).unwrap();
        assert!(
            fs::read_link(home.join(".codex/AGENTS.md"))
                .unwrap()
                .starts_with(base.join("releases").join(&second).canonicalize().unwrap())
        );
        fs::write(repo.join("fail"), "").unwrap();
        assert!(install(&base, "fixture/private", &|_| {}).is_err());
        assert_eq!(load(&base).unwrap().current, second);
        rollback(&base).unwrap();
        assert_eq!(load(&base).unwrap().current, first);
    });
    unsafe {
        std::env::set_var("PATH", old);
    }
    assert!(result.is_ok());
}
