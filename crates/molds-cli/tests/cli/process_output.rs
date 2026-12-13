//! Process-level output behavior that no single verb owns: a closed stdout
//! pipe, and connection failures that must not print credentials.

use crate::support::{CliTest, mold_title, revision, section_name, text};
use molds_contract::mold_id::MoldId;
use std::io::Read;
use std::process::Stdio;

#[test]
fn connection_failures_preserve_causes_without_credentials() {
    let test = CliTest::with_project('d');
    let output = test
        .command(&["show", "probe-1", "--json"])
        .env(
            "MOLDS_DATABASE_URL",
            "postgresql://probe:do-not-print@127.0.0.1:1/molds?sslmode=disable&connect_timeout=1",
        )
        .env("MOLDS_PROJECT", "probe")
        .output()
        .unwrap();
    let error = test.assert_error(output, 1, "environment");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("error connecting to server"), "{message}");
    assert!(!message.contains("do-not-print"), "{message}");
}

#[test]
fn broken_stdout_pipe_is_a_successful_cli_termination() {
    let test = CliTest::with_project('b');
    let mut store = test.store();
    let created = store
        .mold_create(&test.project, &mold_title("Large output"), None, None, None)
        .unwrap();
    store
        .section_set(
            &MoldId::parse(&created.id).unwrap(),
            &section_name("body"),
            &"x".repeat(1_048_576),
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();

    let mut child = test
        .command(&["show", &created.id])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut byte = [0_u8];
    stdout.read_exact(&mut byte).unwrap();
    drop(stdout);
    let status = child.wait().unwrap();
    let mut stderr = Vec::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut stderr)
        .unwrap();
    assert!(status.success(), "{}", text(&stderr));
}
