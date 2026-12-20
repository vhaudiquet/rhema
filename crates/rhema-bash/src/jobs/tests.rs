use super::*;

#[test]
fn a_shell_line_wrapped_for_the_backend_comes_back_as_written() {
    let wrapped = vec!["bash".to_owned(), "-c".to_owned(), "npm run dev".to_owned()];
    assert_eq!(unwrap_command(&wrapped), "npm run dev");
}

#[test]
fn a_command_started_outside_the_shim_shows_its_argv() {
    let bare = vec!["npm".to_owned(), "run".to_owned(), "dev".to_owned()];
    assert_eq!(unwrap_command(&bare), "npm run dev");
}

#[test]
fn the_session_is_read_from_the_tag() {
    assert_eq!(
        owner_of(Some("[s7f2] npm run dev")),
        Some("s7f2".to_owned())
    );
    assert_eq!(owner_of(Some("a note with no tag")), None);
    assert_eq!(owner_of(Some("[unclosed")), None);
    assert_eq!(owner_of(Some("[] empty")), None);
    assert_eq!(owner_of(None), None);
}

#[test]
fn a_tag_longer_than_an_id_is_not_a_session() {
    let long = format!("[{}] cmd", "s".repeat(MAX_ID_CHARS + 1));
    assert_eq!(owner_of(Some(&long)), None);
}

#[test]
fn an_event_line_parses_into_its_row() {
    let added = r#"{"type":"job_added","job_id":"K62","job":{"id":"K62","pid":1916773,"status":"running","command":["bash","-c","echo hi; sleep 1"],"workdir":"/tmp","description":"[probe] sleep demo","created_at":"2026-11-21T18:58:31+01:00","started_at":"2026-11-21T18:58:31+01:00"}}"#;
    let event = parse_event_line(added).expect("an added line parses");
    assert_eq!(event.kind, EventKind::Added);
    assert_eq!(event.row.id, "K62");
    assert_eq!(event.row.command, "echo hi; sleep 1");
    assert_eq!(event.row.session.as_deref(), Some("probe"));
    assert_eq!(event.row.exit_code, None, "nothing has ended yet");
}

#[test]
fn a_stop_event_carries_the_exit_code() {
    let stopped = r#"{"type":"job_stopped","job_id":"K62","job":{"id":"K62","pid":1916773,"status":"stopped","command":["bash","-c","echo hi"],"workdir":"/tmp","description":"[probe] sleep demo","exit_code":0,"started_at":"2026-11-21T18:58:31+01:00","stopped_at":"2026-11-21T18:58:32+01:00"}}"#;
    let event = parse_event_line(stopped).expect("a stopped line parses");
    assert_eq!(event.kind, EventKind::Stopped);
    assert_eq!(event.row.exit_code, Some(0));
}

#[test]
fn the_run_level_twins_and_unknown_lines_are_ignored() {
    let run = r#"{"type":"run_started","job_id":"K62","run":{"id":"K62-1","status":"running"}}"#;
    assert_eq!(parse_event_line(run), None, "the job-level line follows");
    assert_eq!(parse_event_line("not json at all"), None);
    assert_eq!(
        parse_event_line(r#"{"type":"daemon_started"}"#),
        None,
        "an unknown type is skipped, not a fault"
    );
    assert_eq!(
        parse_event_line(r#"{"type":"job_added"}"#),
        None,
        "an event with no job payload carries nothing this module reads"
    );
}

#[test]
fn every_job_level_event_kind_parses() {
    for (kind, text) in [
        (EventKind::Added, "job_added"),
        (EventKind::Started, "job_started"),
        (EventKind::Stopped, "job_stopped"),
        (EventKind::Removed, "job_removed"),
    ] {
        let line = format!(
            r#"{{"type":"{text}","job":{{"id":"abc","status":"running","command":["bash","-c","x"]}}}}"#
        );
        let event = parse_event_line(&line).expect("the kind parses");
        assert_eq!(event.kind, kind);
        assert_eq!(event.row.id, "abc");
    }
}

#[test]
fn a_stop_record_matches_only_its_own_run() {
    let line = r#"{"type":"job_stopped","job":{"id":"abc","status":"stopped","command":["bash","-c","x"],"stdout_path":"/tmp/abc-2.stdout.log","started_at":"2026-11-11T11:20:38+01:00"}}"#;
    let row = parse_event_line(line).expect("the event parses").row;
    assert_eq!(row.run_key.as_deref(), Some("abc-2"));
    assert!(
        StopRecord::parse("abc\tabc-2")
            .expect("a run-scoped record")
            .matches(&row)
    );
    assert!(
        !StopRecord::parse("abc\tabc-1")
            .expect("an older run record")
            .matches(&row)
    );
    let legacy = StopRecord::parse("abc").expect("a legacy record");
    assert!(!legacy.matches(&row), "an ambiguous record fails open");
    let mut without_key = row.clone();
    without_key.run_key = None;
    without_key.started_at = None;
    assert!(legacy.matches(&without_key));

    let mut timestamp_only = row.clone();
    timestamp_only.run_key = None;
    assert!(!legacy.matches(&timestamp_only));
    assert!(
        StopRecord::parse("abc\t2026-11-11T11:20:38+01:00")
            .expect("a timestamp-scoped record")
            .matches(&timestamp_only)
    );
}

/// The shell macro's own body, run in a fresh bash with the fake backend
/// on PATH. `None` when jq is absent: the macro needs it, and a test host
/// without it cannot answer the question.
#[cfg(unix)]
fn shell_output(fake: &Fake, body: &str) -> Option<std::process::Output> {
    shell_output_after(fake, "", body)
}

/// [`shell_output`] with exports layered over the base wiring, for the
/// tests that need a shell provisioned one way and used another.
#[cfg(unix)]
fn shell_output_after(fake: &Fake, exports: &str, body: &str) -> Option<std::process::Output> {
    if std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_err()
    {
        return None;
    }
    let script = format!(
        "{}\nunset RHEMA_SESSION RHEMA_JOBS_SESSION\nexport PATH=\"{}:$PATH\"\nexport RHEMA_SESSION=s1\nexport TMPDIR=\"{}\"\n{exports}\n{body}\n",
        shell().line(),
        fake.dir.path().display(),
        fake.dir.path().display()
    );
    Some(
        std::process::Command::new("bash")
            .arg("-c")
            .arg(script)
            .current_dir(fake.dir.path())
            .output()
            .expect("bash"),
    )
}

/// A workspace with a fake backend: a shell script that logs every argv it
/// gets and answers `list` from a state file. The paths are baked into the
/// script, so no test mutates process-wide environment or cwd.
#[cfg(unix)]
struct Fake {
    dir: tempfile::TempDir,
    backend: PathBuf,
    log: PathBuf,
    state: PathBuf,
}

/// A backend script, settled: a parallel test can fork while this file's
/// write descriptor is still open, and the child's inherited copy keeps
/// the inode unexecutable until it execs (`ETXTBSY`). One successful
/// exec here proves the window has closed for every later one.
#[cfg(unix)]
fn script(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let path = dir.join(name);
    std::fs::write(&path, body).expect("script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    for _ in 0..100 {
        if std::process::Command::new(&path)
            .arg("--version")
            .output()
            .is_ok()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    path
}

#[cfg(unix)]
impl Fake {
    fn new(listing: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("calls.log");
        let state = dir.path().join("state.json");
        std::fs::write(&state, listing).expect("state");
        let backend = script(
            dir.path(),
            "gob",
            &format!(
                "#!/bin/sh\n\
                 case \"$1\" in\n\
                   --version) echo 'gob version 0.0.0'; exit 0;;\n\
                 esac\n\
                 echo \"$@\" >> '{}'\n\
                 case \"$1\" in\n\
                   list) cat '{}'; exit 0;;\n\
                   add) echo 'Added job new running: bash -c x'; exit 0;;\n\
                   stop) echo 'Stopped '$2; exit 0;;\n\
                   *) exit 0;;\n\
                 esac\n",
                log.display(),
                state.display()
            ),
        );
        Self {
            dir,
            backend,
            log,
            state,
        }
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn set_listing(&self, listing: &str) {
        std::fs::write(&self.state, listing).expect("state");
    }
}

/// `run_cli`, retried while the freshly written script is still
/// `ETXTBSY`: a test running in parallel can fork while this one holds an
/// open write descriptor on the script, and the child's inherited copy
/// keeps the inode unexecutable until it execs. The window is a few
/// milliseconds; the retry closes it without serializing the suite.
#[cfg(unix)]
fn listing(entries: &str) -> String {
    format!("[{entries}]")
}

#[cfg(unix)]
fn entry(id: &str, status: &str, description: &str, exit_code: Option<i32>) -> String {
    entry_in(id, status, description, exit_code, None)
}

#[cfg(unix)]
fn entry_in(
    id: &str,
    status: &str,
    description: &str,
    exit_code: Option<i32>,
    workdir: Option<&str>,
) -> String {
    let exit = exit_code.map_or_else(|| "null".to_owned(), |code| code.to_string());
    let workdir = workdir.map_or_else(|| "null".to_owned(), |dir| format!("\"{dir}\""));
    format!(
        "{{\"id\":\"{id}\",\"status\":\"{status}\",\"command\":[\"bash\",\"-c\",\"npm run dev\"],\
         \"description\":\"{description}\",\"exit_code\":{exit},\
         \"stdout_path\":\"/tmp/{id}-1.stdout.log\",\
         \"workdir\":{workdir},\
         \"started_at\":\"2026-11-11T11:20:38+01:00\"}}"
    )
}

#[cfg(unix)]
#[test]
fn a_job_started_elsewhere_in_the_session_still_belongs_to_it() {
    // The tag is the ownership record, not the directory: a server a
    // `cd` started belongs to the strip that started it.
    let fake = Fake::new("[]");
    let elsewhere = fake.dir.path().join("sub");
    std::fs::create_dir_all(&elsewhere).expect("sub");
    fake.set_listing(&listing(&entry_in(
        "abc",
        "running",
        "[s1] npm run dev",
        None,
        Some(elsewhere.to_str().expect("utf8 path")),
    )));
    let mine = rows_for(&fake.backend, fake.dir.path(), "s1").expect("a listing");
    assert_eq!(
        mine.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        ["abc"]
    );
}

#[cfg(unix)]
#[test]
fn an_absent_backend_is_not_a_fault() {
    // Nobody installing the backend gets a session without `job` and no
    // warning: the feature was never asked for.
    assert!(matches!(
        probe(Path::new("/nonexistent/gob")),
        Installed::Absent
    ));
}

#[cfg(unix)]
#[test]
fn a_backend_without_the_flag_is_installed_but_unusable() {
    // gob 1.2.3, which `go install ...@latest` fetches: it runs, it
    // starts jobs, and it cannot carry the owner tag.
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = script(
        dir.path(),
        "gob",
        "#!/bin/sh\necho 'Usage: gob add <command> [flags]'\necho '  -f, --follow   Follow output'\n",
    );
    match probe(&bin) {
        Installed::TooOld(reason) => {
            assert!(reason.contains("--description"), "{reason}");
            assert!(reason.contains("Homebrew"), "{reason}");
        }
        Installed::Absent | Installed::Ready => panic!("an old backend did not read as old"),
    }
}

#[cfg(unix)]
#[test]
fn a_backend_with_the_flag_is_ready() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = script(
        dir.path(),
        "gob",
        "#!/bin/sh\necho 'Usage: gob add <command> [flags]'\necho '      --description string   A note'\n",
    );
    assert!(matches!(probe(&bin), Installed::Ready));
}

/// A record carrying a job payload, the shape `reconcile` hands a kind.
#[cfg(unix)]
fn job_record(tag: &str, id: &str, command: &str) -> rhema_submissions::Record {
    rhema_submissions::Record {
        id: rhema_submissions::SubmissionId::new("0000000000000001-00").unwrap(),
        kind: rhema_submissions::KindName::new(kind::NAME).unwrap(),
        payload: serde_json::json!({ "tag": tag, "id": id, "command": command }),
        status: rhema_submissions::Status::Running,
        created_at: 1,
        started_at: Some(2),
        settled_at: None,
        owner: None,
        outcome: None,
        attempts: 1,
    }
}

/// A listing entry carrying an explicit tag and command.
#[cfg(unix)]
fn tagged_entry(id: &str, status: &str, tag: &str, exit_code: Option<i32>) -> String {
    let exit = exit_code.map_or_else(|| "null".to_owned(), |code| code.to_string());
    format!(
        "{{\"id\":\"{id}\",\"status\":\"{status}\",\"command\":[\"bash\",\"-c\",\"npm run dev\"],\
         \"description\":\"[{tag}] npm run dev\",\"exit_code\":{exit},\
         \"workdir\":null,\"started_at\":\"2026-11-11T11:20:38+01:00\"}}"
    )
}

#[cfg(unix)]
#[test]
fn a_job_row_becomes_a_verdict() {
    use rhema_submissions::{Kind, RecoverCtx, Recovery};

    let fake = Fake::new(&listing(&tagged_entry("abc", "running", "s1", None)));
    let kind = kind::JobKind::at("s1", fake.backend.clone(), fake.dir.path().to_path_buf());
    let session = rhema_core::Session::default();
    let record = job_record("s1", "abc", "npm run dev");
    assert_eq!(
        kind.recover(&RecoverCtx {
            session: &session,
            record: &record,
        }),
        Recovery::Interrupted
    );

    fake.set_listing(&listing(&tagged_entry("abc", "stopped", "s1", Some(0))));
    assert_eq!(
        kind.recover(&RecoverCtx {
            session: &session,
            record: &record,
        }),
        Recovery::Done
    );

    // A reaped row is a finish, the live feed's own reading of an
    // absence.
    fake.set_listing("[]");
    assert_eq!(
        kind.recover(&RecoverCtx {
            session: &session,
            record: &record,
        }),
        Recovery::Done
    );
}

#[cfg(unix)]
#[test]
fn a_missing_backend_settles_the_record_failed() {
    use rhema_submissions::{Kind, RecoverCtx, Recovery};

    let dir = tempfile::tempdir().unwrap();
    let kind = kind::JobKind::at(
        "s1",
        dir.path().join("no-such-backend"),
        dir.path().to_path_buf(),
    );
    let session = rhema_core::Session::default();
    let record = job_record("s1", "abc", "npm run dev");
    assert_eq!(
        kind.recover(&RecoverCtx {
            session: &session,
            record: &record,
        }),
        Recovery::Failed {
            error: "no job backend".to_owned(),
        }
    );
}

#[cfg(unix)]
#[test]
fn adopt_rebuilds_the_running_records_that_are_missing() {
    use rhema_submissions::{Kinds, Status, reconcile, snapshot};

    let fake = Fake::new(&listing(&format!(
        "{},{},{}",
        tagged_entry("abc", "stopped", "s1", Some(0)),
        tagged_entry("def", "running", "s1", None),
        tagged_entry("xyz", "running", "s2", None)
    )));
    let kind = kind::JobKind::at("s1", fake.backend.clone(), fake.dir.path().to_path_buf());
    let mut session = rhema_core::Session::default();
    let kinds = Kinds::new().with(std::sync::Arc::new(kind));

    // The running row nobody tracks is adopted; the stopped row and
    // the other session's job are not. A stopped row is history the
    // live feed's rule mints nothing for, and a fresh `Running`
    // record of it would only settle into a phantom finish announced
    // at resume, the bug this pins down.
    let changed = reconcile(&mut session, &kinds, 10).unwrap();
    // The adopted record's own settle stays `Interrupted` (re-attached,
    // unannounced), never `Done`: only the fresh running row adopted.
    assert!(
        !changed.iter().any(|change| matches!(
            change,
            rhema_submissions::Change::Recovered {
                to: Status::Done,
                ..
            }
        )),
        "history minted a phantom finish: {changed:?}"
    );
    let after = snapshot(&session).unwrap();
    assert_eq!(after.len(), 1);
    let record = after.newest().unwrap();
    assert_eq!(record.status, Status::Interrupted);
    let payload: kind::Payload = serde_json::from_value(record.payload.clone()).unwrap();
    assert_eq!(payload.tag, "s1");
    assert_eq!(payload.id, "def");
    assert_eq!(payload.command, "npm run dev");

    // A second pass adopts nothing.
    assert!(reconcile(&mut session, &kinds, 11).unwrap().is_empty());
    assert_eq!(snapshot(&session).unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn a_stopped_row_nobody_tracked_is_not_adopted() {
    use rhema_submissions::{Kinds, reconcile, snapshot};

    let fake = Fake::new(&listing(&format!(
        "{},{}",
        tagged_entry("abc", "stopped", "s1", Some(1)),
        tagged_entry("def", "stopped", "s1", Some(0))
    )));
    let kind = kind::JobKind::at("s1", fake.backend.clone(), fake.dir.path().to_path_buf());
    let mut session = rhema_core::Session::default();
    let kinds = Kinds::new().with(std::sync::Arc::new(kind));

    // Both rows ended while nobody watched: history, not work to
    // index, and nothing recovers into an announced finish.
    let changed = reconcile(&mut session, &kinds, 10).unwrap();
    assert!(changed.is_empty(), "history minted a change: {changed:?}");
    assert!(snapshot(&session).unwrap().is_empty());
}

#[test]
fn a_retag_moves_the_tag_the_wired_shell_reads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = dir.path().join("state");
    let wiring = provision_shared(state.clone(), "0001794000000000-00").expect("wiring");
    let file = state.join("session");
    // The first shell reads the tag the process provisioned.
    assert_eq!(
        std::fs::read_to_string(&file).expect("the tag file"),
        "0001794000000000-00"
    );
    // A frontend that attaches another conversation rewrites the file,
    // and the shell's env map, frozen at provisioning time, follows.
    wiring.set_session("0001794000000001-00").expect("retag");
    assert_eq!(
        wiring.shell_env[VAR_SESSION], "0001794000000000-00",
        "the env map is the shell's, not the frontend's"
    );
    assert_eq!(
        std::fs::read_to_string(&file).expect("the tag file"),
        "0001794000000001-00"
    );
}

#[cfg(unix)]
#[test]
fn the_tag_file_outranks_the_env_map_the_shell_was_wired_with() {
    // A frontend that attaches another conversation cannot rebuild this
    // shell's env map, so it rewrites the tag file instead (see
    // `retag`). The file has to win: with the env in front, every job
    // lands under the tag the process provisioned, the subscription
    // watching the conversation never matches its tag, and the finish
    // neither shows in the strip nor announces.
    let fake = Fake::new("[]");
    let file = fake.dir.path().join("session");
    std::fs::write(&file, "0001794000000001-00").expect("the tag file");
    let exports = format!("export RHEMA_JOBS_SESSION=\"{}\"", file.display());
    let Some(out) = shell_output_after(&fake, &exports, "job run 'npm run dev'") else {
        return;
    };
    assert!(out.status.success(), "{out:?}");
    let calls = fake.calls();
    assert!(
        calls.contains("[0001794000000001-00]"),
        "the file's tag did not win: {calls}"
    );
    assert!(
        !calls.contains("[s1]"),
        "the wired env tag leaked through: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn a_shell_with_no_tag_file_still_reads_the_env_map() {
    // The fallback: a placement that wrote no file (or wrote one this
    // shell cannot read) keeps the tag it was wired with.
    let fake = Fake::new("[]");
    let missing = fake.dir.path().join("no-such-session");
    let exports = format!("export RHEMA_JOBS_SESSION=\"{}\"", missing.display());
    let Some(out) = shell_output_after(&fake, &exports, "job run 'npm run dev'") else {
        return;
    };
    assert!(out.status.success(), "{out:?}");
    let calls = fake.calls();
    assert!(
        calls.contains("[s1]"),
        "the env tag is the fallback: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn the_shell_macro_starts_a_line_without_the_helper() {
    let fake = Fake::new("[]");
    let Some(out) = shell_output(&fake, "job run npm run dev\njob ls --json") else {
        return;
    };
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("started new: npm run dev"), "{text}");
    let calls = fake.calls();
    assert!(
        calls.contains("add --description [s1] npm run dev -- bash -c npm run dev"),
        "{calls}"
    );
    let rows = text.lines().last().expect("the listing line");
    let rows: Vec<JobRow> = serde_json::from_str(rows).expect("the listing parses");
    assert!(rows.is_empty(), "{rows:?}");
}

#[cfg(unix)]
#[test]
fn the_shell_macro_lists_the_shims_rows_as_json() {
    let fake = Fake::new(&listing(&entry("abc", "running", "[s1] npm run dev", None)));
    let Some(out) = shell_output(&fake, "job ls --json") else {
        return;
    };
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    let rows: Vec<JobRow> = serde_json::from_str(text.trim()).expect("the listing parses");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "abc");
    assert_eq!(rows[0].status, "running");
    assert_eq!(rows[0].command, "npm run dev");
    assert_eq!(rows[0].session.as_deref(), Some("s1"));
    assert_eq!(rows[0].run_key.as_deref(), Some("abc-1"));
}

#[cfg(unix)]
#[test]
fn the_shell_macro_records_a_self_stop() {
    let fake = Fake::new("[]");
    let Some(out) = shell_output(&fake, "job stop abc") else {
        return;
    };
    assert!(out.status.success(), "{out:?}");
    let record = fake.dir.path().join("rhema-jobs-s1-stopped");
    let text = std::fs::read_to_string(record).expect("the stop record");
    assert_eq!(text.trim(), "abc");
}

#[cfg(unix)]
#[test]
fn the_shell_macro_records_the_run_key_for_ending_verbs() {
    for body in ["job stop abc", "job rm abc", "job shutdown"] {
        let fake = Fake::new(&listing(&entry("abc", "running", "[s1] npm run dev", None)));
        let Some(out) = shell_output(&fake, body) else {
            return;
        };
        assert!(out.status.success(), "{body}: {out:?}");
        let record = fake.dir.path().join("rhema-jobs-s1-stopped");
        let text = std::fs::read_to_string(record).expect("the stop record");
        assert_eq!(text.trim(), "abc\tabc-1", "{body}");
    }
}

#[cfg(unix)]
#[test]
fn a_missing_keeper_socket_refuses_the_macro() {
    let fake = Fake::new("[]");
    let missing = fake.dir.path().join("no-keeper.sock");
    let Some(out) = shell_output(
        &fake,
        &format!(
            "export RHEMA_JOBS_SOCKET={}\njob run 'echo hi'",
            missing.display()
        ),
    ) else {
        return;
    };
    assert!(!out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("supervisor"), "{stderr}");
}
