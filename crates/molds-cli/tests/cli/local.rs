use crate::support::molds_command;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn local(home: &std::path::Path, arguments: &[&str]) -> Output {
    molds_command()
        .args(arguments)
        .env("HOME", home)
        .env("MOLDS_DATABASE_URL", "postgres://injected.invalid/molds")
        .output()
        .unwrap()
}

// Loading runtime configuration here would connect or start a server before
// stop/backup, and missing local state must never become an implicit init.
#[test]
fn local_commands_reject_missing_clusters_and_invalid_grammar_without_side_effects() {
    let home = tempfile::tempdir().unwrap();
    let archive = home.path().join("backup.tar");
    for arguments in [
        vec!["local", "stop", "--json"],
        vec!["local", "backup", archive.to_str().unwrap(), "--json"],
    ] {
        let output = local(home.path(), &arguments);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"], "environment");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("no local cluster")
        );
    }
    for arguments in [
        vec!["local", "backup", "--json"],
        vec!["local", "stop", "--project", "work", "--json"],
    ] {
        let output = local(home.path(), &arguments);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"], "invalid");
    }
    assert!(!home.path().join(".molds").exists());
    assert!(!archive.exists());
}

// A stopped cluster must stay stopped, its secret must be included privately,
// and backup must never overwrite an existing file or follow a destination link.
#[test]
fn stopped_cluster_backup_is_private_complete_and_refuses_overwrites() {
    let home = tempfile::tempdir().unwrap();
    let cluster = home.path().join(".molds/postgres");
    fs::create_dir_all(cluster.join("data")).unwrap();
    fs::write(cluster.join("data/PG_VERSION"), "16\n").unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    fs::write(
        cluster.join("admin-url"),
        format!(
            "postgres://postgres:secret@{}/molds\n",
            listener.local_addr().unwrap()
        ),
    )
    .unwrap();
    fs::set_permissions(cluster.join("admin-url"), fs::Permissions::from_mode(0o600)).unwrap();
    let archive = home.path().join("backup.tar");
    // A stale PID reused by another process plus an unrelated listener must
    // not be mistaken for a running postmaster or cause that process to stop.
    let mut unrelated = Command::new("sleep").arg("60").spawn().unwrap();
    fs::write(
        cluster.join("data/postmaster.pid"),
        format!("{}\n", unrelated.id()),
    )
    .unwrap();
    let output = local(
        home.path(),
        &["local", "backup", archive.to_str().unwrap(), "--json"],
    );
    let unrelated_alive = unrelated.try_wait().unwrap().is_none();
    if unrelated_alive {
        unrelated.kill().unwrap();
    }
    unrelated.wait().unwrap();
    assert!(unrelated_alive);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["result"]["server_running"], false);
    assert_eq!(
        fs::metadata(&archive).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let restored = tempfile::tempdir().unwrap();
    tar::Archive::new(fs::File::open(&archive).unwrap())
        .unpack(restored.path())
        .unwrap();
    assert_eq!(
        fs::read(restored.path().join("data/PG_VERSION")).unwrap(),
        b"16\n"
    );
    assert_eq!(
        fs::read(restored.path().join("admin-url")).unwrap(),
        fs::read(cluster.join("admin-url")).unwrap()
    );

    let saved = fs::read(&archive).unwrap();
    let link = home.path().join("link.tar");
    symlink(&archive, &link).unwrap();
    for destination in [&archive, &link] {
        let output = local(
            home.path(),
            &["local", "backup", destination.to_str().unwrap(), "--json"],
        );
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(fs::read(&archive).unwrap(), saved);
    }
    let inside = cluster.join("data/backup.tar");
    let output = local(
        home.path(),
        &["local", "backup", inside.to_str().unwrap(), "--json"],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(!inside.exists());
    for _ in 0..2 {
        let output = local(home.path(), &["local", "stop", "--json"]);
        assert!(output.status.success());
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["result"]["stopped"], true);
    }
    assert!(!cluster.join("data/postmaster.pid").exists());
}

/// A backup file as local `init` leaves it: the archive plus its receipt.
fn upgrade_backup(directory: &Path, stem: &str, created_at: &str, contents: &[u8]) -> PathBuf {
    let archive = directory.join(format!("{stem}.tar"));
    fs::write(&archive, contents).unwrap();
    let receipt = serde_json::json!({
        "created_at": created_at,
        "source_digest": format!("sha256:{}", "a".repeat(64)),
        "sha256": format!("sha256:{:x}", Sha256::digest(contents)),
        "bytes": contents.len(),
    });
    fs::write(
        directory.join(format!("{stem}.receipt.json")),
        receipt.to_string(),
    )
    .unwrap();
    archive
}

// Pruning must reach only the archives `init` wrote, which carry its receipt:
// never an operator's file, even one named like a backup, a link, or an
// archive whose content changed after `init` wrote it.
#[test]
fn backups_prune_lists_and_deletes_only_older_receipted_upgrade_backups() {
    let home = tempfile::tempdir().unwrap();
    let listed = local(home.path(), &["local", "backups", "list", "--json"]);
    assert!(listed.status.success());
    let result: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(result["result"]["backups"], serde_json::json!([]));

    let backups = home.path().join(".molds/backups");
    fs::create_dir_all(&backups).unwrap();
    let hex = "a".repeat(64);
    let newest = upgrade_backup(
        &backups,
        &format!("20261112T101500Z-{hex}"),
        "2026-11-12T10:15:00.123456Z",
        b"new",
    );
    let oldest = upgrade_backup(
        &backups,
        &format!("20261101T090000Z-{hex}"),
        "2026-11-01T09:00:00.000001Z",
        b"old",
    );
    let middle = upgrade_backup(
        &backups,
        &format!("20261105T120000Z-{hex}"),
        "2026-11-05T12:00:00.000000Z",
        b"mid",
    );
    // Named like backups but not written by init, or no longer as it wrote them.
    let foreign = backups.join(format!("20261110T120000Z-{}.tar", "c".repeat(64)));
    fs::write(&foreign, "operator").unwrap();
    fs::write(backups.join("mine.tar"), "operator").unwrap();
    let resized = upgrade_backup(
        &backups,
        &format!("20261111T120000Z-{hex}"),
        "2026-11-11T12:00:00.000000Z",
        b"init",
    );
    fs::write(&resized, "operator").unwrap();
    let malformed = backups.join(format!("20261113T120000Z-{hex}.tar"));
    fs::write(&malformed, "operator").unwrap();
    fs::write(
        backups.join(format!("20261113T120000Z-{hex}.receipt.json")),
        "{}",
    )
    .unwrap();
    let target = home.path().join("elsewhere.tar");
    let linked = upgrade_backup(
        &backups,
        &format!("20261001T000000Z-{hex}"),
        "2026-10-01T00:00:00.000000Z",
        b"linked",
    );
    fs::rename(&linked, &target).unwrap();
    symlink(&target, &linked).unwrap();
    let untouched = [&foreign, &backups.join("mine.tar"), &resized, &malformed];

    let paths = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|backup| backup["path"].as_str().unwrap().to_string())
            .collect()
    };
    let display = |files: &[&PathBuf]| -> Vec<String> {
        files
            .iter()
            .map(|file| file.display().to_string())
            .collect()
    };
    let listed = local(home.path(), &["local", "backups", "list", "--json"]);
    assert!(listed.status.success());
    let result: Value = serde_json::from_slice(&listed.stdout).unwrap();
    let all = &result["result"]["backups"];
    assert_eq!(paths(all), display(&[&oldest, &middle, &newest]));
    assert_eq!(all[0]["created_at"], "2026-11-01T09:00:00.000001Z");
    assert_eq!(all[0]["source_digest"], format!("sha256:{hex}"));
    assert_eq!(all[0]["bytes"], 3);

    let prune = |extra: &[&str]| {
        let mut arguments = vec!["local", "backups", "prune", "--keep", "1", "--json"];
        arguments.extend_from_slice(extra);
        local(home.path(), &arguments)
    };
    let dry_run = prune(&["--dry-run"]);
    assert!(dry_run.status.success());
    let result: Value = serde_json::from_slice(&dry_run.stdout).unwrap();
    assert_eq!(result["result"]["dry_run"], true);
    assert_eq!(
        paths(&result["result"]["pruned"]),
        display(&[&oldest, &middle])
    );
    assert_eq!(paths(&result["result"]["kept"]), display(&[&newest]));
    assert!(oldest.exists() && middle.exists());

    // Same size, different bytes: refused before anything is deleted.
    fs::write(&middle, "MID").unwrap();
    for extra in [&["--dry-run"][..], &[]] {
        let refused = prune(extra);
        assert_eq!(refused.status.code(), Some(1));
        assert!(refused.stdout.is_empty());
        let error: Value = serde_json::from_slice(&refused.stderr).unwrap();
        assert_eq!(error["error"], "environment");
        assert!(oldest.exists());
    }
    fs::write(&middle, "mid").unwrap();

    let pruned = prune(&[]);
    assert!(pruned.status.success());
    let result: Value = serde_json::from_slice(&pruned.stdout).unwrap();
    assert_eq!(result["result"]["dry_run"], false);
    assert_eq!(
        paths(&result["result"]["pruned"]),
        display(&[&oldest, &middle])
    );
    for archive in [&oldest, &middle] {
        assert!(!archive.exists());
        assert!(!archive.with_extension("receipt.json").exists());
    }
    assert_eq!(fs::read(&newest).unwrap(), b"new");
    for file in untouched {
        assert_eq!(fs::read(file).unwrap(), b"operator");
    }
    assert_eq!(fs::read(&target).unwrap(), b"linked");

    for arguments in [
        vec!["local", "backups", "prune", "--json"],
        vec!["local", "backups", "prune", "--keep", "-1", "--json"],
        vec!["local", "backups", "list", "--project", "work", "--json"],
    ] {
        let output = local(home.path(), &arguments);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"], "invalid");
    }
    assert!(newest.exists());
}
