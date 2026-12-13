use super::*;
use molds_contract::git_commit::GitCommit;
use molds_contract::sha256::Sha256Digest;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

fn package(root: &Path) {
    fs::create_dir_all(root).unwrap();
    fs::write(
        root.join(PACKAGE_MANIFEST_FILE),
        r#"{
  "name": "sample",
  "version": "1",
  "compatibility": {"core": ">=0.1.0,<0.2.0"},
  "profile": {
    "types": [{
      "name": "mold", "is_default": true, "transition_mode": "open",
      "states": [{"name": "open", "is_default": true, "is_initial": true}]
    }],
    "audit": {"command": ["audit"]}
  }
}"#,
    )
    .unwrap();
    fs::write(root.join("audit"), "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(root.join("audit"), fs::Permissions::from_mode(0o700)).unwrap();
}

fn receipt(source: ProfilePackageSource) -> ProfileReceipt {
    ProfileReceipt {
        name: "sample".to_string(),
        version: "1".to_string(),
        digest: Sha256Digest::parse(&format!("sha256:{}", "a".repeat(64))).unwrap(),
        source,
    }
}

#[test]
fn profile_receipts_round_trip_local_and_git_provenance() {
    for receipt in [
        receipt(ProfilePackageSource::local("/profiles/sample".to_string()).unwrap()),
        receipt(
            ProfilePackageSource::git(
                "https://example.test/sample.git".to_string(),
                GitCommit::parse(&"b".repeat(40)).unwrap(),
            )
            .unwrap(),
        ),
    ] {
        let encoded = serde_json::to_value(&receipt).unwrap();
        let decoded: ProfileReceipt = serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(decoded, receipt);
        assert!(encoded.get("source_kind").is_some());
        assert!(encoded.get("source").is_some());
        assert!(encoded.get("resolved_commit").is_some());
    }
}

#[test]
fn profile_receipts_reject_invalid_provenance() {
    let base = serde_json::json!({
        "name": "sample",
        "version": "1",
        "digest": Sha256Digest::parse(&format!("sha256:{}", "a".repeat(64))).unwrap(),
        "source": "/profiles/sample",
    });
    let mut invalid = Vec::new();
    for (source_kind, resolved_commit) in [
        ("archive", serde_json::Value::Null),
        ("local", serde_json::json!("b".repeat(40))),
        ("git", serde_json::Value::Null),
        ("git", serde_json::json!("b".repeat(39))),
        ("git", serde_json::json!("B".repeat(40))),
        ("git", serde_json::json!("g".repeat(40))),
    ] {
        let mut value = base.clone();
        value["source_kind"] = serde_json::json!(source_kind);
        value["resolved_commit"] = resolved_commit;
        invalid.push(value);
    }
    let mut missing_commit = base.clone();
    missing_commit["source_kind"] = serde_json::json!("git");
    invalid.push(missing_commit);
    let mut missing_local_commit = base.clone();
    missing_local_commit["source_kind"] = serde_json::json!("local");
    invalid.push(missing_local_commit);
    for (source_kind, source, resolved_commit) in [
        ("local", "".to_string(), serde_json::Value::Null),
        (
            "git",
            "bad\nsource".to_string(),
            serde_json::json!("b".repeat(40)),
        ),
        ("local", "x".repeat(8 * 1024 + 1), serde_json::Value::Null),
    ] {
        let mut value = base.clone();
        value["source_kind"] = serde_json::json!(source_kind);
        value["source"] = serde_json::json!(source);
        value["resolved_commit"] = resolved_commit;
        invalid.push(value);
    }
    let mut unknown_field = base;
    unknown_field["source_kind"] = serde_json::json!("local");
    unknown_field["resolved_commit"] = serde_json::Value::Null;
    unknown_field["unexpected"] = serde_json::json!(true);
    invalid.push(unknown_field);

    for value in invalid {
        assert!(
            serde_json::from_value::<ProfileReceipt>(value.clone()).is_err(),
            "{value}"
        );
    }
}

#[test]
fn installed_trees_are_immutable_and_rehashed_before_use() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("source");
    package(&source);
    // Installed code runs as the installing user: privileged and
    // shared-write bits on a source file do not reach the store.
    fs::set_permissions(source.join("audit"), fs::Permissions::from_mode(0o4777)).unwrap();
    let packages = ProfilePackages::new(temporary.path().join("home"));
    let outcome = packages.install(source.to_str().unwrap(), None).unwrap();
    // What an install killed mid-copy leaves in the store: the next install
    // reclaims it, or every killed attempt would keep a full package copy.
    let stale = temporary.path().join("home/.install-killed/package");
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("audit"), "partial").unwrap();
    assert!(
        !packages
            .install(source.to_str().unwrap(), None)
            .unwrap()
            .installed
    );
    assert!(!temporary.path().join("home/.install-killed").exists());
    let installed_mode = fs::metadata(packages.package_root(&outcome.receipt).join("audit"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(installed_mode & 0o7777, 0o755);
    let resolved = packages.inspect("sample@1").unwrap();
    let root = resolved.root.clone();

    // Repeated use runs the same snapshot file. A tampered snapshot is rebuilt
    // from the installed tree, but only after the operation running from it
    // finishes: a rebuild never changes files under an in-flight exec.
    let snapshot = root.join("audit");
    assert_eq!(packages.inspect("sample@1").unwrap().root, root);
    fs::write(&snapshot, "tampered\n").unwrap();
    let rebuilder = packages.clone();
    let rebuild = std::thread::spawn(move || rebuilder.inspect("sample@1").unwrap().root);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(fs::read_to_string(&snapshot).unwrap(), "tampered\n");
    drop(resolved);
    assert_eq!(rebuild.join().unwrap(), root);
    assert_eq!(
        fs::read_to_string(&snapshot).unwrap(),
        "#!/bin/sh\nexit 0\n"
    );

    let installed = packages.package_root(&outcome.receipt).join("audit");
    fs::write(installed, "modified\n").unwrap();
    assert_eq!(
        fs::read_to_string(&snapshot).unwrap(),
        "#!/bin/sh\nexit 0\n"
    );
    assert!(
        packages
            .inspect("sample@1")
            .err()
            .unwrap()
            .to_string()
            .contains("modified")
    );
}

#[test]
fn install_refuses_symlinks_anywhere_in_a_package() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("source");
    package(&source);
    symlink(source.join("audit"), source.join("alias")).unwrap();
    let packages = ProfilePackages::new(temporary.path().join("home"));
    assert!(
        packages
            .install(source.to_str().unwrap(), None)
            .unwrap_err()
            .to_string()
            .contains("symlink")
    );
}

#[test]
fn config_object_schemas_must_reject_unknown_properties() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("source");
    package(&source);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(source.join(PACKAGE_MANIFEST_FILE)).unwrap()).unwrap();
    manifest["profile"]["config_schema"] = serde_json::json!("config.schema.json");
    fs::write(
        source.join(PACKAGE_MANIFEST_FILE),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    fs::write(
        source.join("config.schema.json"),
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object"}"#,
    )
    .unwrap();
    let packages = ProfilePackages::new(temporary.path().join("home"));
    assert!(
        packages
            .install(source.to_str().unwrap(), None)
            .unwrap_err()
            .to_string()
            .contains("additionalProperties=false")
    );
}

#[test]
fn profile_commands_and_docs_cannot_shadow_builtins() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("source");
    let packages = ProfilePackages::new(temporary.path().join("home"));
    // Built-ins win at dispatch, so either entry would install and then be
    // unreachable.
    for (kind, entry) in [
        ("commands", serde_json::json!({"create": ["audit"]})),
        ("docs", serde_json::json!({"agent": "audit"})),
    ] {
        package(&source);
        edit_manifest(&source, |manifest| manifest["profile"][kind] = entry);
        assert!(
            packages
                .install(source.to_str().unwrap(), None)
                .unwrap_err()
                .to_string()
                .contains("collides with a built-in"),
            "{kind}"
        );
    }
}

#[test]
fn storage_molds_did_not_create_is_refused_without_being_touched() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("source");
    package(&source);
    let home = temporary.path().join("home");
    fs::create_dir_all(&home).unwrap();
    // `MOLDS_PROFILES_DIR` can name any directory: one that other users can
    // reach is refused, and its permissions are not molds's to change.
    fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
    let packages = ProfilePackages::new(home.clone());
    assert!(packages.install(source.to_str().unwrap(), None).is_err());
    assert_eq!(
        fs::metadata(&home).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(fs::read_dir(&home).unwrap().count(), 0);

    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let victim = temporary.path().join("victim");
    fs::write(&victim, "keep\n").unwrap();
    symlink(&victim, home.join(".lock")).unwrap();
    let packages = ProfilePackages::new(home);
    assert!(packages.install(source.to_str().unwrap(), None).is_err());
    assert_eq!(fs::read_to_string(victim).unwrap(), "keep\n");
}

#[test]
fn sources_that_could_carry_a_secret_are_refused_unseen() {
    // A source is echoed in errors and stored in the receipt, and Git prints
    // it in forms molds cannot predict, so one that may hold a credential or
    // run a helper command is refused through the real entry point, with and
    // without `--ref`, before any of that can happen.
    let temporary = tempfile::tempdir().unwrap();
    let packages = ProfilePackages::new(temporary.path().join("home"));
    let git_ref = GitRef::parse("main").unwrap();
    for source in [
        "https://user:MARK@example.test/r.git",
        "https://MARK@example.test/r.git",
        "https://example.test/r.git?token=MARK",
        "https://example.test/r.git#MARK",
        "ssh://git:MARK@example.test/r.git",
        "ssh://M%41RK@example.test/r.git",
        "https://user:MARK@[fe80::1%lo0]/r.git",
        "https://user:MA/RK@example.test/r.git",
        "ext://usr/bin/sshpass -p MARK ssh user@example.test git-upload-pack /r",
        "ext::sshpass -p MARK ssh user@example.test git-upload-pack /r",
        "ext::git -c remote.origin.url=https://user:MARK@example.test/r.git upload-pack /r",
        "http::https://user:MARK@example.test/r.git",
        "fd::7/MARK",
        "user:MARK@example.test:team/r.git",
        // Extra slashes: the parser finds userinfo that a split at the first
        // slash does not, and Git's HTTP transport accepts them too.
        "https:///user:MARK@example.test/r.git",
        "https:////user:MARK@example.test/r.git",
        "https:///MARK@example.test/r.git",
        "https:////MARK@example.test/r.git",
        // Git percent-decodes before it splits the authority.
        "ssh://git%3AMARK%40example.test/r.git",
        "ssh://git@user:MARK@example.test/r.git",
        "ssh://git@user:M%41RK@example.test/r.git",
        "git@MARK@example.test:team/r.git",
        "git%3AMARK@example.test:team/r.git",
        // Git matches its built-in schemes case-sensitively and hands any
        // other spelling to a remote helper of that name.
        "SSH://git@example.test/MARK.git",
        "GIT://example.test/MARK.git",
        "FILE:///srv/git/MARK.git",
    ] {
        for git_ref in [Some(&git_ref), None] {
            let error = packages.install(source, git_ref).unwrap_err();
            assert!(matches!(error, PackageError::UnsafeSource), "{source}");
            assert!(!error.to_string().contains("MARK"), "{error}");
            assert_eq!(
                crate::cli_error::CliError::from(error).exit,
                molds_contract::exit::Exit::Invalid
            );
        }
    }
    // Nothing was staged, locked, or stored for a refused source.
    assert!(!temporary.path().join("home").exists());

    for source in [
        "https://example.test/team/r.git",
        "http://example.test:8080/r.git",
        "ssh://git@example.test:2222/team/r.git",
        "ssh://git@example.test:22/x.git",
        "ssh://example.test/~/r.git",
        "http://[::1]:8080/r.git",
        "git://example.test/r.git",
        "git://example.test/x",
        "file:///srv/git/r.git",
        "git@example.test:team/r.git",
        "example.test:team/r.git",
        "/srv/git/r.git",
        "../profiles/sample",
    ] {
        assert!(git::check_source(source).is_ok(), "{source}");
    }
}

fn edit_manifest(root: &Path, edit: impl FnOnce(&mut serde_json::Value)) {
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(PACKAGE_MANIFEST_FILE)).unwrap()).unwrap();
    edit(&mut manifest);
    fs::write(
        root.join(PACKAGE_MANIFEST_FILE),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}

#[test]
fn install_refuses_programs_outside_the_package_or_not_executable() {
    // A profile program runs with molds' runtime credentials, so it must be
    // a file inside the digest-verified tree. Each escape below names a real
    // executable, so only the path check stands between it and an exec.
    for program in ["/bin/sh", "../../../source/audit", "./audit", "plain"] {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("source");
        package(&source);
        // Present and in the tree, but without an executable bit: installed
        // as is, every write it hooks would fail at spawn time.
        fs::write(source.join("plain"), "#!/bin/sh\nexit 0\n").unwrap();
        edit_manifest(&source, |manifest| {
            manifest["profile"]["audit"]["command"] = serde_json::json!([program]);
        });
        // Install validates a copy staged two levels below the home, which
        // is where a relative escape has to resolve from.
        if program.starts_with("..") {
            let staged = temporary.path().join("home/.install-probe/package");
            fs::create_dir_all(&staged).unwrap();
            assert!(staged.join(program).is_file());
            // The store must be private, or install refuses it before it
            // ever looks at the program.
            let home = temporary.path().join("home");
            fs::set_permissions(home, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let packages = ProfilePackages::new(temporary.path().join("home"));
        assert!(
            matches!(
                packages.install(source.to_str().unwrap(), None),
                Err(PackageError::Invalid(_))
            ),
            "{program}"
        );
    }
}

#[test]
fn configuration_is_validated_against_the_package_schema() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("source");
    package(&source);
    let packages = ProfilePackages::new(temporary.path().join("home"));
    packages.install(source.to_str().unwrap(), None).unwrap();
    {
        let unconfigurable = packages.inspect("sample@1").unwrap();
        let profile = unconfigurable.manifest.profile.as_ref().unwrap();
        let config = serde_json::json!({"retries": 2});
        assert!(validate_profile_config(&unconfigurable.root, profile, &config).is_err());
    }

    edit_manifest(&source, |manifest| {
        manifest["version"] = serde_json::json!("2");
        manifest["profile"]["config_schema"] = serde_json::json!("config.schema.json");
        manifest["profile"]["default_config"] = serde_json::json!({"retries": 1});
    });
    fs::write(
        source.join("config.schema.json"),
        r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "type": "object",
  "additionalProperties": false,
  "properties": {"retries": {"type": "integer"}}
}"#,
    )
    .unwrap();
    packages.install(source.to_str().unwrap(), None).unwrap();
    let installed = packages.inspect("sample@2").unwrap();
    let profile = installed.manifest.profile.as_ref().unwrap();
    let valid = |config| validate_profile_config(&installed.root, profile, &config).is_ok();
    assert!(valid(serde_json::json!({"retries": 2})));
    assert!(!valid(serde_json::json!({"retries": "two"})));
    assert!(!valid(serde_json::json!({"unknown": 1})));
    assert!(!valid(serde_json::json!([])));
}

#[test]
fn a_damaged_receipt_store_fails_closed() {
    let temporary = tempfile::tempdir().unwrap();
    let source = temporary.path().join("source");
    package(&source);
    let home = temporary.path().join("home");
    let packages = ProfilePackages::new(home.clone());
    let receipt = packages
        .install(source.to_str().unwrap(), None)
        .unwrap()
        .receipt;
    let refused = || matches!(packages.inspect("sample@1"), Err(PackageError::Store(_)));

    // A receipt decides which tree a selector runs, so anything in the
    // receipt directory that is not exactly one matching receipt is refused.
    let receipts = home.join("receipts").join("sample");
    let stray = receipts.join("note.txt");
    fs::write(&stray, "residue\n").unwrap();
    assert!(refused());
    fs::remove_file(stray).unwrap();

    let other = Sha256Digest::parse(&format!("sha256:{}", "b".repeat(64))).unwrap();
    let second = receipts.join(format!("{}.json", other.hex()));
    // Alone in the directory, so only the digest in its name can refuse it.
    let original = packages.receipt_path(&receipt);
    fs::rename(&original, &second).unwrap();
    assert!(refused(), "receipt stored under another digest");
    fs::rename(&second, &original).unwrap();
    let duplicate = ProfileReceipt {
        digest: other,
        ..receipt.clone()
    };
    write_receipt(&second, &duplicate).unwrap();
    assert!(refused(), "two receipts for one version");
    fs::remove_file(second).unwrap();

    let moved = temporary.path().join("moved");
    fs::rename(&receipts, &moved).unwrap();
    symlink(&moved, &receipts).unwrap();
    assert!(refused(), "symlinked receipt directory");
    fs::remove_file(&receipts).unwrap();
    fs::rename(&moved, &receipts).unwrap();
    assert!(packages.inspect("sample@1").is_ok());

    // An install interrupted after the tree is renamed into place leaves a
    // tree without a receipt. A retry must report it, not adopt or replace it.
    fs::remove_file(packages.receipt_path(&receipt)).unwrap();
    assert!(matches!(
        packages.install(source.to_str().unwrap(), None),
        Err(PackageError::Store(_))
    ));
    assert!(packages.package_root(&receipt).join("audit").is_file());
}

#[test]
fn git_ref_is_refused_for_plain_local_directories_and_required_for_scp_sources() {
    let temporary = tempfile::tempdir().unwrap();
    let plain = temporary.path().join("plain-dir");
    package(&plain);
    let packages = ProfilePackages::new(temporary.path().join("home"));
    let git_ref = GitRef::parse("main").unwrap();

    let error = packages
        .install(plain.to_str().unwrap(), Some(&git_ref))
        .unwrap_err();
    assert!(
        matches!(error, PackageError::Invalid(ref message) if message.contains("--ref is accepted only for a Git source")),
        "{error}"
    );

    let error = packages
        .install("alice@example.test:team/profile", None)
        .unwrap_err();
    assert!(
        matches!(error, PackageError::Invalid(ref message) if message.contains("requires --ref")),
        "{error}"
    );
}

#[test]
fn local_git_repository_without_dot_git_suffix_installs_with_ref() {
    let temporary = tempfile::tempdir().unwrap();
    let repo = temporary.path().join("repo");
    package(&repo);
    for args in [
        &["init", "--quiet"][..],
        &["add", "."],
        &[
            "-c",
            "user.name=molds Test",
            "-c",
            "user.email=molds@example.test",
            "commit",
            "--quiet",
            "-m",
            "profile",
        ],
    ] {
        assert!(
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
    }
    let commit = String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let git_ref = GitRef::parse(commit.trim()).unwrap();
    let packages = ProfilePackages::new(temporary.path().join("home"));
    let outcome = packages
        .install(repo.to_str().unwrap(), Some(&git_ref))
        .unwrap();
    assert_eq!(outcome.receipt.name, "sample");
    assert_eq!(outcome.receipt.version, "1");

    // Leading `-` in Git-like sources must never reach `git remote add` as an option.
    for hostile in ["-f:repo", "--tags.git", "ssh://-bad@example.test/repo"] {
        assert!(
            matches!(
                packages.install(hostile, Some(&git_ref)),
                Err(PackageError::UnsafeSource)
            ),
            "{hostile:?} must be refused as unsafe"
        );
    }
}
