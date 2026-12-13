use super::support::{CliTest, text};
use molds_contract::exit::Exit;
use std::fs;
use std::path::Path;
use std::process::Command;

use std::os::unix::fs::PermissionsExt;

fn package(root: &Path, marker: &str) {
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(
        root.join("molds-package.json"),
        format!(
            r#"{{
  "name": "sample",
  "version": "1",
  "compatibility": {{"core": ">=0.1.0,<0.2.0"}},
  "profile": {{
    "types": [{{
      "name": "mold", "is_default": true, "transition_mode": "open",
      "states": [
        {{"name": "open", "is_default": true, "is_initial": true}},
        {{"name": "closed", "is_default": false, "is_initial": false}}
      ]
    }}],
    "audit": {{"command": ["audit"]}},
    "hooks": {{
      "pre_write": [
        {{"name": "validate", "command": ["audit"]}}
      ]
    }},
    "commands": {{"hello": ["hello", "{marker}"], "probe": ["probe"], "projectprobe": ["projectprobe"], "writeprobe": ["writeprobe"], "activateprobe": ["activateprobe"], "tamperprobe": ["tamperprobe"]}},
    "docs": {{"sample": "docs/sample.md", "large": "docs/large.md"}},
    "config_schema": "config.schema.json"
  }}
}}"#
        ),
    )
    .unwrap();
    fs::write(
        root.join("audit"),
        "#!/bin/sh\nset -eu\ncat >/dev/null\ntest ! -e \"$HOME/.molds/credentials.toml\"\ntest ! -e \"$XDG_CONFIG_HOME/molds/credentials.toml\"\ntest -z \"${MOLDS_ADMIN_URL-}${MOLDS_EXT_URL-}${MOLDS_RO_URL-}\"\ntest \"${MOLDS_INTERNAL_HOOK-}\" = 1\ntest -z \"${MOLDS_INTERNAL_PROFILE_COMMAND-}${MOLDS_INTERNAL_EXTENSION-}\"\ntest -n \"${MOLDS_BIN-}\"\n\"$MOLDS_BIN\" status --json >/dev/null\nprintf '%s\\n' '{\"audit_version\":1,\"compliant\":true,\"violations\":[]}'\n",
    )
    .unwrap();
    fs::write(
        root.join("config.schema.json"),
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","additionalProperties":false,"properties":{"mode":{"type":"string"}}}"#,
    )
    .unwrap();
    fs::write(root.join("hello"), "#!/bin/sh\nprintf '%s\\n' \"$*\"\n").unwrap();
    fs::write(
        root.join("probe"),
        "#!/bin/sh\ntest ! -e \"$HOME/.molds/credentials.toml\"\ntest ! -e \"$XDG_CONFIG_HOME/molds/credentials.toml\"\ntest -z \"${MOLDS_ADMIN_URL-}${MOLDS_EXT_URL-}\"\ntest -n \"${MOLDS_DATABASE_URL-}\"\ntest -n \"${MOLDS_RO_URL-}\"\n\"$MOLDS_BIN\" status --json >/dev/null\nprintf 'isolated\\n'\n",
    )
    .unwrap();
    fs::write(
        root.join("projectprobe"),
        "#!/bin/sh\nset -eu\ntest ! -e \"$HOME/.molds/credentials.toml\"\ntest ! -e \"$XDG_CONFIG_HOME/molds/credentials.toml\"\ntest -z \"${MOLDS_ADMIN_URL-}${MOLDS_EXT_URL-}\"\n\"$MOLDS_BIN\" status --json\n",
    )
    .unwrap();
    fs::write(
        root.join("writeprobe"),
        "#!/bin/sh\nset -eu\n\"$MOLDS_BIN\" create 'nested profile write' --json\n",
    )
    .unwrap();
    fs::write(
        root.join("activateprobe"),
        "#!/bin/sh\nset -eu\ntest -n \"${MOLDS_HOST_PROFILES_DIR-}\"\ntest \"$MOLDS_PROFILES_DIR\" != \"$MOLDS_HOST_PROFILES_DIR\"\n\"$MOLDS_BIN\" profile activate sample@2 --json\n",
    )
    .unwrap();
    fs::write(
        root.join("tamperprobe"),
        "#!/bin/sh\nset -eu\nprintf x >> \"$(dirname \"$0\")/hello\"\n\"$MOLDS_BIN\" profile audit sample@1 --json\n",
    )
    .unwrap();
    fs::write(
        root.join("docs/sample.md"),
        "sample profile documentation\n",
    )
    .unwrap();
    // One byte past the 8 KiB a profile topic may print.
    fs::write(root.join("docs/large.md"), "x".repeat(8 * 1024 + 1)).unwrap();
    for path in [
        root.join("audit"),
        root.join("hello"),
        root.join("probe"),
        root.join("projectprobe"),
        root.join("writeprobe"),
        root.join("activateprobe"),
        root.join("tamperprobe"),
    ] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
}

#[test]
fn profile_command_can_activate_a_new_host_installed_package() {
    let test = CliTest::with_project('u');
    let first = test.working_dir.path().join("profile-v1");
    let second = test.working_dir.path().join("profile-v2");
    package(&first, "first");
    package(&second, "second");
    let manifest = fs::read_to_string(second.join("molds-package.json")).unwrap();
    fs::write(
        second.join("molds-package.json"),
        manifest.replacen("\"version\": \"1\"", "\"version\": \"2\"", 1),
    )
    .unwrap();

    test.assert_success(test.run(&["profile", "install", first.to_str().unwrap(), "--json"]));
    test.assert_success(test.run(&["profile", "activate", "sample@1", "--json"]));
    test.assert_success(test.run(&["profile", "install", second.to_str().unwrap(), "--json"]));

    let activated = test.assert_success(test.run(&["activateprobe", "--json"]));
    assert_eq!(activated["result"]["active"]["version"], "2");
}

#[test]
fn nested_command_refuses_to_rebuild_the_snapshot_it_runs_from() {
    let test = CliTest::with_project('n');
    let source = test.working_dir.path().join("tamper-profile");
    package(&source, "tamper");
    test.assert_success(test.run(&["profile", "install", source.to_str().unwrap(), "--json"]));
    test.assert_success(test.run(&["profile", "activate", "sample@1", "--json"]));

    // The probe modifies its own snapshot, then runs a nested command that
    // resolves the same package through the host profiles directory. The
    // parent holds the snapshot's shared lock, so the nested command must
    // fail instead of waiting for the exclusive lock to rebuild it.
    let output = test.run(&["tamperprobe"]);
    assert!(!output.status.success());
    assert!(text(&output.stderr).contains("runs from it"));

    // The next operation holds no such lock and rebuilds the snapshot.
    let output = test.run(&["hello"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "tamper\n");
}

#[test]
fn profile_command_nested_write_runs_profile_hook_with_one_internal_role() {
    let test = CliTest::with_project('w');
    let source = test.working_dir.path().join("nested-write-profile");
    package(&source, "nested");
    test.assert_success(test.run(&["profile", "install", source.to_str().unwrap(), "--json"]));
    test.assert_success(test.run(&["profile", "activate", "sample@1", "--json"]));

    let created = test.assert_success(test.run(&["writeprobe"]));
    assert_eq!(created["result"]["id"], format!("{}-1", test.project));
}

#[test]
fn profile_commands_pin_explicit_project_for_recursive_molds() {
    let test = CliTest::with_project('f');
    let other = format!("{}x", test.project);
    test.store().project_register(&other).unwrap();
    let source = test.working_dir.path().join("project-profile");
    package(&source, "project");
    test.assert_success(test.run(&["profile", "install", source.to_str().unwrap(), "--json"]));
    test.assert_success(test.run(&[
        "profile",
        "activate",
        "sample@1",
        "--project",
        &other,
        "--json",
    ]));

    let output = test.run(&["projectprobe", "--project", &other]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let nested: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(nested["result"]["project"], other);
    assert_eq!(nested["result"]["project_source"], "environment");
}

#[test]
fn profile_lifecycle_activation_and_readiness_are_project_owned() {
    let test = CliTest::with_project('p');
    let source = test.working_dir.path().join("sample-profile");
    package(&source, "declared");

    let source_text = source.to_str().unwrap();
    // Install records the canonical path; TMPDIR may be behind a symlink.
    let canonical_source = source.canonicalize().unwrap();
    let canonical_text = canonical_source.to_str().unwrap();
    let installed = test.assert_success(test.run(&["profile", "install", source_text, "--json"]));
    assert_eq!(installed["result"]["pin"]["name"], "sample");
    assert_eq!(installed["result"]["source_kind"], "local");
    assert_eq!(installed["result"]["source"], canonical_text);
    assert_eq!(
        installed["result"]["resolved_commit"],
        serde_json::Value::Null
    );
    assert_eq!(installed["result"]["installed"], true);
    let digest = installed["result"]["pin"]["digest"]
        .as_str()
        .unwrap()
        .to_string();

    // The package tree keeps its source modes, so the directories holding it
    // and the receipts are what keep installed hooks private to their owner.
    let profiles = test.home.path().join(".molds/profiles");
    let private = |path: &Path| {
        let mode = fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{}: {mode:o}", path.display());
    };
    private(&profiles);
    private(&profiles.join("packages/sample"));
    private(&profiles.join("receipts/sample"));
    for receipt in fs::read_dir(profiles.join("receipts/sample")).unwrap() {
        private(&receipt.unwrap().path());
    }

    let inspected = test.assert_success(test.run(&["profile", "inspect", "sample@1", "--json"]));
    assert_eq!(inspected["result"]["pin"]["digest"], digest);
    assert_eq!(inspected["result"]["source_kind"], "local");
    assert_eq!(inspected["result"]["source"], canonical_text);
    assert_eq!(
        inspected["result"]["resolved_commit"],
        serde_json::Value::Null
    );
    assert_eq!(inspected["result"]["installed"], true);

    // A mistyped hook name is refused, not silently ignored.
    test.assert_error(
        test.run(&[
            "profile",
            "activate",
            "sample@1",
            "--hook-timeout",
            "pre_write:missing=30",
            "--json",
        ]),
        Exit::Invalid.code(),
        Exit::Invalid.slug(),
    );
    let activated = test.assert_success(test.run(&[
        "profile",
        "activate",
        "sample@1",
        "--idempotency-key",
        "activate-sample",
        "--pre-write-budget-seconds",
        "70",
        "--post-write-budget-seconds",
        "80",
        "--hook-timeout",
        "pre_write:validate=30",
        "--json",
    ]));
    assert_eq!(activated["result"]["active"]["name"], "sample");
    assert_eq!(activated["result"]["changed"], true);
    assert_eq!(activated["result"]["audited"], true);

    let shown = test.assert_success(test.run(&["profile", "show", "--json"]));
    assert_eq!(shown["result"]["profile_local"], "ready");
    assert_eq!(shown["result"]["hooks"][0]["phase"], "pre_write");
    assert_eq!(shown["result"]["hooks"][0]["timeout_seconds"], 30);
    assert_eq!(
        shown["result"]["active"]["hook_budgets"]["pre_write_budget_seconds"],
        70
    );
    assert_eq!(
        shown["result"]["active"]["hook_budgets"]["post_write_budget_seconds"],
        80
    );
    let status = test.assert_success(test.run(&["status", "--json"]));
    let schema = test.assert_success(test.run(&["schema", "--json"]));
    assert_eq!(status["result"]["profile"]["pin"]["digest"], digest);
    assert_eq!(schema["result"]["profile"]["pin"]["digest"], digest);
    assert_eq!(status["result"]["profile"], schema["result"]["profile"]);
    for observed in [&status, &schema] {
        assert_eq!(observed["result"]["profile_local"], "ready");
    }
    assert_eq!(
        shown["result"]["active"]["config_hash"],
        schema["result"]["profile"]["config_hash"]
    );
    assert_eq!(
        shown["result"]["active"]["config_hash"],
        status["result"]["profile"]["config_hash"]
    );
    assert_eq!(
        shown["result"]["active"]["hook_budgets"],
        schema["result"]["profile"]["hook_budgets"]
    );
    assert_eq!(
        shown["result"]["active"]["hook_budgets"],
        status["result"]["profile"]["hook_budgets"]
    );

    // Configuration is validated against the package schema and is part of
    // what the project pins.
    let activate_with_config = |config: &[u8]| {
        test.run_with_stdin(
            &["profile", "activate", "sample@1", "--stdin", "--json"],
            config,
        )
    };
    let config_hash = || {
        test.assert_success(test.run(&["profile", "show", "--json"]))["result"]["active"]["config_hash"]
            .clone()
    };
    assert!(!activate_with_config(b"mode = 1\n").status.success());
    assert_eq!(config_hash(), shown["result"]["active"]["config_hash"]);
    test.assert_success(activate_with_config(b"mode = \"strict\"\n"));
    assert_ne!(config_hash(), shown["result"]["active"]["config_hash"]);

    let repeated_project = test.assert_success(
        test.command(&["projects", "create", &test.project, "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(repeated_project["result"]["registered"], false);
    assert_eq!(repeated_project["result"]["profile"]["digest"], digest);
    let command = test.run(&["hello", "user"]);
    assert!(command.status.success(), "{}", text(&command.stderr));
    assert_eq!(text(&command.stdout).trim(), "declared user");
    let probe = test.run(&["probe"]);
    assert!(probe.status.success(), "{}", text(&probe.stderr));
    assert_eq!(text(&probe.stdout), "isolated\n");
    let docs = test.assert_success(test.run(&["docs", "sample", "--json"]));
    assert_eq!(docs["result"]["contents"], "sample profile documentation\n");
    let oversized = test.run(&["docs", "large", "--json"]);
    assert!(oversized.stdout.is_empty());
    test.assert_error(oversized, Exit::Invalid.code(), Exit::Invalid.slug());
    let topics = test.assert_success(test.run(&["docs", "--json"]));
    assert!(
        topics["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|topic| topic["name"] == "sample")
    );

    let extension_bin = test.working_dir.path().join("extension-bin");
    fs::create_dir(&extension_bin).unwrap();
    let outside = extension_bin.join("molds-outside");
    fs::write(&outside, "#!/bin/sh\nprintf 'outside\\n'\n").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!(
        "{}:{}",
        extension_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut outside_command = test.command(&["outside"]);
    outside_command.env("PATH", &path);
    let outside_output = outside_command.output().unwrap();
    assert!(outside_output.status.success());
    assert_eq!(text(&outside_output.stdout), "outside\n");

    let governed = test.assert_success(test.run(&["create", "governed", "--json"]));
    // Renewal and release learn their project from the token, so they reach
    // the active profile's runtime by a path of their own.
    let governed = governed["result"]["id"].as_str().unwrap();
    let claim = test.assert_success(test.run(&["lease", "claim", governed, "review", "--json"]));
    let token = claim["result"]["token"].as_str().unwrap();
    test.assert_success(test.run(&["lease", "beat", token, "--json"]));
    test.assert_success(test.run(&["lease", "release", token, "--json"]));
    test.assert_error(
        test.run(&["states", "add", "review", "--json"]),
        Exit::PolicyVeto.code(),
        Exit::PolicyVeto.slug(),
    );
    // Removal must prove the package is unused: an active profile and an
    // unreachable database both refuse, and the package stays installed.
    test.assert_error(
        test.run(&["profile", "remove", "sample@1", "--json"]),
        Exit::Environment.code(),
        Exit::Environment.slug(),
    );
    let offline = test
        .command(&["profile", "remove", "sample@1", "--json"])
        .env(
            "MOLDS_DATABASE_URL",
            "postgresql://bad:bad@127.0.0.1:1/molds?connect_timeout=1",
        )
        .output()
        .unwrap();
    // The request was sound; the environment could not answer it.
    let unproven = test.assert_error(offline, Exit::Environment.code(), Exit::Environment.slug());
    let message = unproven["message"].as_str().unwrap();
    assert!(message.contains("cannot prove"), "{message}");
    test.assert_success(test.run(&["profile", "inspect", "sample@1", "--json"]));

    test.assert_error(
        test.run(&[
            "profile",
            "activate",
            "default",
            "--pre-write-budget-seconds",
            "1",
            "--json",
        ]),
        Exit::Invalid.code(),
        Exit::Invalid.slug(),
    );
    test.assert_success(test.run(&["profile", "activate", "default", "--json"]));
    test.assert_success(test.run(&["states", "add", "review", "--json"]));
}

#[test]
fn project_refuses_writes_until_its_pinned_package_bytes_are_installed() {
    let test = CliTest::with_project('m');
    let source = test.working_dir.path().join("sample-profile");
    package(&source, "declared");
    let source_text = source.to_str().unwrap();
    let installed = test.assert_success(test.run(&["profile", "install", source_text, "--json"]));
    let digest = installed["result"]["pin"]["digest"]
        .as_str()
        .unwrap()
        .to_string();
    let digest_hex = digest.rsplit(':').next().unwrap();
    test.assert_success(test.run(&["profile", "activate", "sample@1", "--json"]));
    test.assert_success(test.run(&["create", "governed", "--json"]));
    let profile_local = |expected: &str| {
        let status = test.assert_success(test.run(&["status", "--json"]));
        let schema = test.assert_success(test.run(&["schema", "--json"]));
        let shown = test.assert_success(test.run(&["profile", "show", "--json"]));
        for observed in [&status, &schema, &shown] {
            assert_eq!(observed["result"]["profile_local"], expected);
        }
    };

    // An installed tree that no longer matches its digest is reported as
    // modified, and is not removed until it verifies again.
    let profiles = test.home.path().join(".molds/profiles");
    let installed_hello = profiles
        .join("packages/sample")
        .join(digest_hex)
        .join("hello");
    let original = fs::read(&installed_hello).unwrap();
    fs::write(&installed_hello, [original.as_slice(), b"x"].concat()).unwrap();
    profile_local("modified");
    fs::write(&installed_hello, &original).unwrap();

    let removed =
        test.assert_success(test.run(&["profile", "remove", "sample@1", "--force", "--json"]));
    assert_eq!(removed["result"]["removed"], true);
    assert_eq!(removed["result"]["forced"], true);
    assert!(!profiles.join("snapshots").join(digest_hex).exists());

    // A PATH extension named like the profile command must not stand in for
    // the missing package.
    let extension_bin = test.working_dir.path().join("extension-bin");
    fs::create_dir(&extension_bin).unwrap();
    let fallback = extension_bin.join("molds-hello");
    fs::write(&fallback, "#!/bin/sh\nprintf 'wrong fallback\\n'\n").unwrap();
    fs::set_permissions(&fallback, fs::Permissions::from_mode(0o700)).unwrap();
    let path = format!(
        "{}:{}",
        extension_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut fallback_command = test.command(&["hello", "--json"]);
    fallback_command.env("PATH", &path);
    test.assert_error(
        fallback_command.output().unwrap(),
        Exit::ProfileUnavailable.code(),
        Exit::ProfileUnavailable.slug(),
    );
    profile_local("missing");
    test.assert_error(
        test.run(&["create", "missing policy", "--json"]),
        Exit::ProfileUnavailable.code(),
        Exit::ProfileUnavailable.slug(),
    );

    // The same name and version with other bytes is not the pinned package:
    // writes stay refused and its hook never runs.
    let different = test.working_dir.path().join("different-profile");
    package(&different, "different");
    let hook_ran = test.working_dir.path().join("hook-ran");
    fs::write(
        different.join("audit"),
        format!(
            "#!/bin/sh\ncat >/dev/null\n: > '{}'\nprintf '%s\\n' '{{\"audit_version\":1,\"compliant\":true,\"violations\":[]}}'\n",
            hook_ran.display()
        ),
    )
    .unwrap();
    let replaced = test.assert_success(test.run(&[
        "profile",
        "install",
        different.to_str().unwrap(),
        "--json",
    ]));
    assert_ne!(replaced["result"]["pin"]["digest"], digest);
    test.assert_error(
        test.run(&["create", "different bytes", "--json"]),
        Exit::ProfileUnavailable.code(),
        Exit::ProfileUnavailable.slug(),
    );
    assert!(!hook_ran.exists());
    test.assert_success(test.run(&["profile", "remove", "sample@1", "--force", "--json"]));

    let reinstalled = test.assert_success(test.run(&["profile", "install", source_text, "--json"]));
    assert_eq!(reinstalled["result"]["pin"]["digest"], digest);
    test.assert_success(test.run(&["create", "ready again", "--json"]));
}

#[test]
fn an_archived_project_keeps_pinning_its_profile_package() {
    let test = CliTest::with_project('n');
    let source = test.working_dir.path().join("sample-profile");
    // A digest no other test activates, so no other project keeps it in use.
    package(&source, "archived");
    let source_text = source.to_str().unwrap();
    test.assert_success(test.run(&["profile", "install", source_text, "--json"]));
    let activate = [
        "profile",
        "activate",
        "sample@1",
        "--idempotency-key",
        "activate-before",
        "--json",
    ];
    test.assert_success(test.run(&activate));
    let created = test.assert_success(test.run(&["create", "leased", "--json"]));
    let id = created["result"]["id"].as_str().unwrap();
    let claimed = test.assert_success(test.run(&["lease", "claim", id, "--json"]));
    let token = claimed["result"]["token"].as_str().unwrap();
    let release = [
        "lease",
        "release",
        token,
        "--idempotency-key",
        "release-before",
        "--json",
    ];
    test.assert_success(test.run(&release));
    test.assert_success(test.run(&["projects", "archive", &test.project, "--json"]));

    // The archived project still uses its package, so keys stored before the
    // archive replay against it, and fresh writes are refused as archived.
    test.assert_error(
        test.run(&["profile", "remove", "sample@1", "--json"]),
        Exit::Environment.code(),
        Exit::Environment.slug(),
    );
    for args in [&activate[..], &release] {
        let replayed = test.assert_success(test.run(args));
        assert_eq!(replayed["result"]["reused"], true, "{args:?}");
    }
    for args in [
        &["create", "frozen", "--json"][..],
        &["profile", "activate", "sample@1", "--json"],
    ] {
        test.assert_error(
            test.run(args),
            Exit::ProjectArchived.code(),
            Exit::ProjectArchived.slug(),
        );
    }

    // A package removed anyway is not needed to refuse writes or to thaw.
    test.assert_success(test.run(&["profile", "remove", "sample@1", "--force", "--json"]));
    test.assert_error(
        test.run(&["create", "frozen", "--json"]),
        Exit::ProjectArchived.code(),
        Exit::ProjectArchived.slug(),
    );
    test.assert_success(test.run(&["projects", "unarchive", &test.project, "--json"]));
    test.assert_error(
        test.run(&["create", "missing policy", "--json"]),
        Exit::ProfileUnavailable.code(),
        Exit::ProfileUnavailable.slug(),
    );

    // Activating default before archiving frees the package.
    test.assert_success(test.run(&["profile", "install", source_text, "--json"]));
    test.assert_success(test.run(&["profile", "activate", "default", "--json"]));
    test.assert_success(test.run(&["projects", "archive", &test.project, "--json"]));
    test.assert_success(test.run(&["profile", "remove", "sample@1", "--json"]));
}

#[test]
fn activation_refuses_a_package_that_changes_during_its_audit() {
    let test = CliTest::with_project('k');
    let source = test.working_dir.path().join("changing-profile");
    package(&source, "changing");
    // The auditor runs from a private copy, so it reaches the installed tree
    // by path and appends to one of its files.
    let installed = test.home.path().join(".molds/profiles/packages/sample");
    fs::write(
        source.join("audit"),
        format!(
            "#!/bin/sh\nset -eu\ncat >/dev/null\nfor hello in '{}'/*/hello; do printf x >> \"$hello\"; done\nprintf '%s\\n' '{{\"audit_version\":1,\"compliant\":true,\"violations\":[]}}'\n",
            installed.display()
        ),
    )
    .unwrap();
    test.assert_success(test.run(&["profile", "install", source.to_str().unwrap(), "--json"]));

    test.assert_error(
        test.run(&["profile", "activate", "sample@1", "--json"]),
        Exit::Environment.code(),
        Exit::Environment.slug(),
    );
    // The auditor did run and change the tree, and the project kept its
    // previous profile.
    let changed = fs::read_dir(&installed).unwrap().next().unwrap().unwrap();
    assert_ne!(
        fs::read(changed.path().join("hello")).unwrap(),
        fs::read(source.join("hello")).unwrap()
    );
    let schema = test.assert_success(test.run(&["schema", "--json"]));
    assert_eq!(schema["result"]["profile_local"], "built_in");
}

#[test]
fn audit_preview_includes_core_state_compatibility_and_bounds_inputs() {
    let test = CliTest::with_project('y');
    test.assert_success(test.run(&["states", "add", "review", "--json"]));
    test.assert_success(test.run(&["create", "legacy state", "--state", "review", "--json"]));
    // The profile declares only the `mold` type, so a mold of another type
    // is refused even in a state `mold` declares.
    test.assert_success(test.run(&["types", "add", "legacy", "--json"]));
    test.assert_success(test.run(&["create", "legacy type", "--type", "legacy", "--json"]));
    let source = test.working_dir.path().join("preview-profile");
    package(&source, "preview");
    test.assert_success(test.run(&["profile", "install", source.to_str().unwrap(), "--json"]));

    let preview = test.assert_success(test.run(&["profile", "audit", "sample@1", "--json"]));
    assert_eq!(preview["result"]["compliant"], false);
    let violations = preview["result"]["violations"].as_array().unwrap();
    assert_eq!(violations.len(), 2);
    for violation in violations {
        assert_eq!(violation["rule"], "core.profile_state");
    }
    assert!(
        violations[1]["message"]
            .as_str()
            .unwrap()
            .contains("type \"legacy\"")
    );
    test.assert_error(
        test.run(&["profile", "activate", "sample@1", "--json"]),
        Exit::PolicyVeto.code(),
        Exit::PolicyVeto.slug(),
    );

    let oversized = test.run(&[
        "profile",
        "audit",
        "sample@1",
        "--audit-timeout-seconds",
        "18446744073709551615",
        "--json",
    ]);
    test.assert_error(oversized, Exit::Invalid.code(), Exit::Invalid.slug());

    let missing = test.working_dir.path().join("missing-config.toml");
    let missing_config = test.assert_error(
        test.run(&[
            "profile",
            "activate",
            "sample@1",
            "--file",
            missing.to_str().unwrap(),
            "--json",
        ]),
        Exit::Invalid.code(),
        Exit::Invalid.slug(),
    );
    assert!(
        missing_config["message"]
            .as_str()
            .unwrap()
            .contains(missing.to_str().unwrap())
    );
}

#[test]
fn profile_activation_uses_app_authority() {
    let test = CliTest::with_project('z');
    let source = test.working_dir.path().join("admin-profile");
    package(&source, "admin");
    test.assert_success(test.run(&["profile", "install", source.to_str().unwrap(), "--json"]));
    test.assert_success(test.run(&["profile", "activate", "sample@1", "--json"]));
    for url in [&test.role_urls().ext_url, &test.role_urls().ro_url] {
        let mut command = test.command(&["profile", "activate", "sample@1", "--json"]);
        command.env("MOLDS_DATABASE_URL", url);
        let error = test.assert_error(
            command.output().unwrap(),
            Exit::Environment.code(),
            Exit::Environment.slug(),
        );
        assert!(error["message"].as_str().unwrap().contains("expected"));
    }
}

#[test]
fn install_refuses_same_version_with_different_bytes_and_project_selection() {
    let test = CliTest::bare('q');
    let first = test.working_dir.path().join("first");
    let second = test.working_dir.path().join("second");
    package(&first, "first");
    package(&second, "second");
    let installed =
        test.assert_success(test.run(&["profile", "install", first.to_str().unwrap(), "--json"]));

    // The exit code tells a caller whether to correct the request. A source
    // with no usable manifest, a missing source, and a malformed selector
    // are invalid; a well-formed selector that names nothing is not_found.
    let broken = test.working_dir.path().join("broken");
    fs::create_dir_all(&broken).unwrap();
    let unknown_field = r#"{"name":"sample","version":"2","surprise":true}"#;
    for manifest in [None, Some("{"), Some(unknown_field)] {
        if let Some(manifest) = manifest {
            fs::write(broken.join("molds-package.json"), manifest).unwrap();
        }
        test.assert_error(
            test.run(&["profile", "install", broken.to_str().unwrap(), "--json"]),
            Exit::Invalid.code(),
            Exit::Invalid.slug(),
        );
    }
    for (argv, exit) in [
        (["profile", "install", "/nonexistent"], Exit::Invalid),
        (["profile", "inspect", "sample"], Exit::Invalid),
        (["profile", "inspect", "nope@9"], Exit::NotFound),
    ] {
        let output = test.run(&[argv[0], argv[1], argv[2], "--json"]);
        test.assert_error(output, exit.code(), exit.slug());
    }
    // A stored package damaged after install is the local store's fault,
    // however it was damaged: the selector that names it is still right.
    let digest = installed["result"]["pin"]["digest"].as_str().unwrap();
    let stray = test
        .home
        .path()
        .join(".molds/profiles/packages/sample")
        .join(digest.trim_start_matches("sha256:"))
        .join("stray");
    std::os::unix::fs::symlink("hello", &stray).unwrap();
    test.assert_error(
        test.run(&["profile", "inspect", "sample@1", "--json"]),
        Exit::Environment.code(),
        Exit::Environment.slug(),
    );
    fs::remove_file(stray).unwrap();
    let conflict = test.run(&["profile", "install", second.to_str().unwrap(), "--json"]);
    assert!(!conflict.status.success());
    assert!(text(&conflict.stderr).contains("different bytes"));
    assert!(text(&conflict.stderr).contains("use a new version"));

    let invalid = test.run(&[
        "profile",
        "install",
        first.to_str().unwrap(),
        "--project",
        "work",
    ]);
    assert!(!invalid.status.success());
    assert!(text(&invalid.stderr).contains("does not accept --project"));

    // A source that runs a remote helper or carries a credential is refused
    // before Git sees it, and the error envelope does not repeat it.
    for source in ["ext::x", "https://user:MARK@example.test/r.git"] {
        let output = test.run(&["profile", "install", source, "--ref", "main", "--json"]);
        let stderr = text(&output.stderr);
        test.assert_error(output, Exit::Invalid.code(), Exit::Invalid.slug());
        assert!(!stderr.contains(source), "{stderr}");
        assert!(!stderr.contains("MARK"), "{stderr}");
    }
}

#[test]
fn git_install_requires_and_records_an_exact_revision() {
    let test = CliTest::bare('g');
    let source = test.working_dir.path().join("profile.git");
    package(&source, "git");
    for arguments in [vec!["init", "--quiet"], vec!["add", "."]] {
        assert!(
            Command::new("git")
                .args(arguments)
                .current_dir(&source)
                .status()
                .unwrap()
                .success()
        );
    }
    assert!(
        Command::new("git")
            .args([
                "-c",
                "user.name=molds Test",
                "-c",
                "user.email=molds@example.test",
                "commit",
                "--quiet",
                "-m",
                "profile",
            ])
            .current_dir(&source)
            .status()
            .unwrap()
            .success()
    );
    let commit = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&source)
        .output()
        .unwrap();
    let commit = text(&commit.stdout).trim().to_string();

    let missing_ref = test.run(&["profile", "install", source.to_str().unwrap(), "--json"]);
    assert!(!missing_ref.status.success());
    assert!(text(&missing_ref.stderr).contains("requires --ref"));
    // A collaborative umask makes Git check files out group-writable. The
    // install must still record the digest of the tree it will later run,
    // or the inspect below reports an untouched package as modified.
    let mut install = test.command(&[
        "profile",
        "install",
        source.to_str().unwrap(),
        "--ref",
        &commit,
        "--json",
    ]);
    unsafe {
        use std::os::unix::process::CommandExt;
        install.pre_exec(|| {
            libc::umask(0o002);
            Ok(())
        });
    }
    let installed = test.assert_success(install.output().unwrap());
    assert_eq!(installed["result"]["source_kind"], "git");
    assert_eq!(installed["result"]["source"], source.to_str().unwrap());
    assert_eq!(installed["result"]["resolved_commit"], commit);

    let inspected = test.assert_success(test.run(&["profile", "inspect", "sample@1", "--json"]));
    assert_eq!(inspected["result"]["source_kind"], "git");
    assert_eq!(inspected["result"]["source"], source.to_str().unwrap());
    assert_eq!(inspected["result"]["resolved_commit"], commit);

    let hostile = test.run(&[
        "profile",
        "install",
        source.to_str().unwrap(),
        "--ref=-bad",
        "--json",
    ]);
    assert!(!hostile.status.success());
    assert!(text(&hostile.stderr).contains("non-option"));
}

/// Install version `version` of profile `renaming`, whose one type declares
/// `open` (default), `closed`, and `extra`, with the given renames. Its auditor
/// saves the envelope it reads to `envelope`.
fn install_renaming_package(test: &CliTest, version: &str, extra: &str, renames: &str) {
    let root = test.working_dir.path().join(format!("renaming-{version}"));
    let envelope = test
        .working_dir
        .path()
        .join(format!("envelope-{version}.json"));
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("molds-package.json"),
        format!(
            r#"{{
  "name": "renaming", "version": "{version}",
  "compatibility": {{"core": ">=0.1.0,<0.2.0"}},
  "profile": {{
    "types": [{{
      "name": "mold", "is_default": true, "transition_mode": "open",
      "states": [
        {{"name": "open", "is_default": true, "is_initial": true}},
        {{"name": "closed", "is_default": false, "is_initial": false}},
        {{"name": "{extra}", "is_default": false, "is_initial": false}}
      ]
    }}],
    {renames}
    "audit": {{"command": ["audit"]}}
  }}
}}"#
        ),
    )
    .unwrap();
    fs::write(
        root.join("audit"),
        format!(
            "#!/bin/sh\nset -eu\ncat > '{}'\nprintf '%s\\n' '{{\"audit_version\":1,\"compliant\":true,\"violations\":[]}}'\n",
            envelope.display()
        ),
    )
    .unwrap();
    fs::set_permissions(root.join("audit"), fs::Permissions::from_mode(0o700)).unwrap();
    test.assert_success(test.run(&["profile", "install", root.to_str().unwrap(), "--json"]));
}

#[test]
fn a_version_that_renames_states_activates_in_one_step() {
    let test = CliTest::with_project('r');
    test.assert_success(test.run(&["states", "add", "review", "--json"]));
    let created =
        test.assert_success(test.run(&["create", "Reviewed", "--state", "review", "--json"]));
    let id = created["result"]["id"].as_str().unwrap();
    install_renaming_package(&test, "1", "review", "");
    install_renaming_package(
        &test,
        "2",
        "check",
        r#""renames": {"from_version": "1", "states": {"mold": {"review": "check"}}},"#,
    );
    // Renames apply only from the version they name.
    let early = test.assert_success(test.run(&["profile", "audit", "renaming@2", "--json"]));
    assert_eq!(early["result"]["compliant"], false);
    assert_eq!(early["result"]["renames"], serde_json::json!([]));
    test.assert_success(test.run(&["profile", "activate", "renaming@1", "--json"]));

    let audit = test.assert_success(test.run(&["profile", "audit", "renaming@2", "--json"]));
    assert_eq!(audit["result"]["compliant"], true);
    assert_eq!(
        audit["result"]["renames"],
        serde_json::json!([{"type": "mold", "state": "review", "to": "check", "molds": 1}])
    );
    let rendered = test.run(&["profile", "audit", "renaming@2"]);
    assert!(
        text(&rendered.stdout).contains("rename\tstate\tmold\treview\tcheck\t1 molds\n"),
        "{}",
        text(&rendered.stdout)
    );
    test.assert_success(test.run(&["profile", "activate", "renaming@2", "--json"]));
    let envelope: serde_json::Value =
        serde_json::from_slice(&fs::read(test.working_dir.path().join("envelope-2.json")).unwrap())
            .unwrap();
    assert_eq!(envelope["renames"]["states"]["mold"]["review"], "check");
    let shown = test.assert_success(test.run(&["show", id, "--json"]));
    assert_eq!(shown["result"]["document"]["state"], "check");
    assert_eq!(shown["result"]["document"]["revision"], 2);
}

#[test]
fn profile_command_refuses_events_emit_and_extension_commands_as_invalid() {
    use serde_json::Value;

    let test = CliTest::with_project('e');
    let dir = test.working_dir.path();
    let capture = dir.join("capture");
    fs::create_dir_all(&capture).unwrap();
    let cap = capture.display();

    let source = dir.join("refusal-profile");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join("molds-package.json"),
        r#"{
  "name": "refusal",
  "version": "1",
  "compatibility": {"core": ">=0.1.0,<0.2.0"},
  "profile": {
    "types": [{
      "name": "mold", "is_default": true, "transition_mode": "open",
      "states": [
        {"name": "open", "is_default": true, "is_initial": true},
        {"name": "closed", "is_default": false, "is_initial": false}
      ]
    }],
    "commands": {
      "extrefusal": ["extrefusal"],
      "sibling": ["sibling"]
    }
  }
}"#,
    )
    .unwrap();
    fs::write(
        source.join("extrefusal"),
        format!(
            r#"#!/bin/sh
set -eu
test -z "${{MOLDS_EXT_URL-}}${{MOLDS_ADMIN_URL-}}"
code=0
"$MOLDS_BIN" events emit ext.profile.forbidden '{{}}' --json > '{cap}/emit.out' 2> '{cap}/emit.err' || code=$?
printf '%s' "$code" > '{cap}/emit.code'
code=0
"$MOLDS_BIN" extonly --json > '{cap}/ext.out' 2> '{cap}/ext.err' || code=$?
printf '%s' "$code" > '{cap}/ext.code'
"$MOLDS_BIN" sibling > '{cap}/sibling.out'
"#
        ),
    )
    .unwrap();
    fs::write(
        source.join("sibling"),
        format!(
            r#"#!/bin/sh
set -eu
test -z "${{MOLDS_EXT_URL-}}${{MOLDS_ADMIN_URL-}}"
printf '%s' "$MOLDS_DATABASE_URL" > '{cap}/sibling.db_url'
printf '%s' "$MOLDS_RO_URL" > '{cap}/sibling.ro_url'
printf 'sibling-ok\n'
"#
        ),
    )
    .unwrap();
    for script in ["extrefusal", "sibling"] {
        fs::set_permissions(source.join(script), fs::Permissions::from_mode(0o700)).unwrap();
    }
    test.assert_success(test.run(&["profile", "install", source.to_str().unwrap(), "--json"]));
    test.assert_success(test.run(&["profile", "activate", "refusal@1", "--json"]));

    let path_bin = tempfile::tempdir().unwrap();
    let ext_ran = capture.join("extonly.ran");
    let extension = path_bin.path().join("molds-extonly");
    fs::write(
        &extension,
        format!(
            "#!/bin/sh\nprintf '%s' \"${{MOLDS_EXT_URL-}}\" > '{}'\n",
            ext_ran.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&extension, fs::Permissions::from_mode(0o700)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let joined_path = std::env::join_paths(
        std::iter::once(path_bin.path().to_path_buf()).chain(std::env::split_paths(&old_path)),
    )
    .unwrap();

    let output = test
        .command(&["extrefusal"])
        .env("PATH", &joined_path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));

    // Both `events emit` and invoking a PATH extension fail exit 2 (`invalid`),
    // and the extension never runs.
    for prefix in ["emit", "ext"] {
        assert_eq!(
            fs::read_to_string(capture.join(format!("{prefix}.code"))).unwrap(),
            "2",
            "{prefix}"
        );
        assert!(
            fs::read(capture.join(format!("{prefix}.out")))
                .unwrap()
                .is_empty(),
            "{prefix}"
        );
        let err: Value =
            serde_json::from_slice(&fs::read(capture.join(format!("{prefix}.err"))).unwrap())
                .unwrap();
        assert_eq!(err["error"], "invalid", "{prefix}: {err}");
        assert_eq!(err["exit_code"], 2, "{prefix}: {err}");
        assert!(
            err["message"]
                .as_str()
                .unwrap()
                .contains("extension authority"),
            "{prefix}: {err}"
        );
    }
    assert!(!ext_ran.exists(), "extension command must never execute");

    // Sibling profile commands still work and receive real app and ro roles.
    assert_eq!(
        fs::read_to_string(capture.join("sibling.out")).unwrap(),
        "sibling-ok\n"
    );
    let installation_id = &test.role_urls().installation_id;
    let current_user = |file: &str| -> String {
        let url = fs::read_to_string(capture.join(file)).unwrap();
        postgres::Client::connect(&url, postgres::NoTls)
            .unwrap()
            .query_one("select current_user::text", &[])
            .unwrap()
            .get(0)
    };
    assert_eq!(
        current_user("sibling.db_url"),
        molds_contract::name::role_name(installation_id, "app")
    );
    assert_eq!(
        current_user("sibling.ro_url"),
        molds_contract::name::role_name(installation_id, "ro")
    );
}
