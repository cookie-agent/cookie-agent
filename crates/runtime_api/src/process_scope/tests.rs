use super::*;

#[test]
fn a_unit_name_carries_its_runtime_pid() {
    let unit = unit_name(ScopeKind::Acp, 4242, "a1b2c3d4");
    assert_eq!(unit, "cookie-acp-4242-a1b2c3d4.scope");
    assert_eq!(unit_pid(&unit), Some(4242));
    for kind in [ScopeKind::Bash, ScopeKind::Mcp] {
        assert_eq!(unit_pid(&unit_name(kind, 7, "ff")), Some(7));
    }
}

#[test]
fn names_cookie_did_not_make_have_no_runtime_pid() {
    for unit in [
        "cookie-daemon.service",
        "cookie-bash-12.scope",
        "cookie-bash-12-.scope",
        "cookie-shell-12-ab.scope",
        "cookie-bash-x-ab.scope",
        "cookie-bash-12-ab-cd.scope",
        "run-r3a07e76f0b23486ea27ee80cef21cc9f.scope",
    ] {
        assert_eq!(unit_pid(unit), None, "{unit}");
    }
}

#[test]
fn scope_arguments_leave_out_what_older_systemd_refuses() {
    let all = Flags {
        no_expand: true,
        oom_continue: true,
    };
    let args = scope_args(&all, "cookie-bash-1-ab.scope");
    let text: Vec<_> = args.iter().map(|arg| arg.to_string_lossy()).collect();
    assert!(text.contains(&"--expand-environment=no".into()));
    assert!(text.contains(&"OOMPolicy=continue".into()));
    assert_eq!(text.last().map(AsRef::as_ref), Some("--"));
    let slice = text.iter().position(|arg| arg == "--slice").expect("slice");
    assert_eq!(text[slice + 1], JOBS_SLICE);
    let unit = text.iter().position(|arg| arg == "--unit").expect("unit");
    assert_eq!(text[unit + 1], "cookie-bash-1-ab.scope");

    let none = Flags {
        no_expand: false,
        oom_continue: false,
    };
    let text: Vec<_> = scope_args(&none, "u.scope")
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert!(
        !text
            .iter()
            .any(|arg| arg.starts_with("--expand-environment"))
    );
    assert!(!text.iter().any(|arg| arg.starts_with("OOMPolicy")));
}

#[test]
fn the_journal_tells_who_killed_a_scope() {
    assert_eq!(
        reason_in_journal(
            "Started cookie-bash-1-ab.scope.\nsystemd-oomd killed some process(es) in this unit.\n"
        ),
        Some(KillReason::Oomd)
    );
    assert_eq!(
        reason_in_journal("A process of this unit has been killed by the OOM killer.\n"),
        Some(KillReason::KernelOom)
    );
    assert_eq!(
        reason_in_journal(
            "cookie-bash-1-ab.scope: The kernel OOM killer killed some processes in this unit.\n"
        ),
        Some(KillReason::KernelOom)
    );
    assert_eq!(reason_in_journal("Started cookie-bash-1-ab.scope.\n"), None);
}

#[test]
fn the_process_group_is_read_after_the_command_name() {
    assert_eq!(
        stat_process_group("123 (bash) S 100 123 99 0 -1"),
        Some(123)
    );
    // A command name may hold spaces and parentheses.
    assert_eq!(
        stat_process_group("456 (my (odd) prog) R 1 450 450 0 -1"),
        Some(450)
    );
    assert_eq!(stat_process_group("garbage"), None);
}

/// `systemd-run` itself always starts, so a scoped launch looks for the
/// command first and fails as a plain spawn would.
#[cfg(unix)]
#[test]
fn a_command_is_looked_up_as_exec_would() {
    use std::os::unix::fs::PermissionsExt;
    let folder = tempfile::tempdir().expect("folder");
    let tool = folder.path().join("tool");
    std::fs::write(&tool, "#!/bin/sh\n").expect("tool");
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).expect("mode");
    let data = folder.path().join("data");
    std::fs::write(&data, "").expect("data");
    let path = std::env::join_paths(["/nonexistent", folder.path().to_str().expect("utf-8")])
        .expect("PATH");
    let found = |program: &str, cwd: Option<&Path>| runnable(OsStr::new(program), Some(&path), cwd);
    assert!(found("tool", None));
    assert!(found(tool.to_str().expect("utf-8"), None));
    assert!(found("./tool", Some(folder.path())));
    assert!(!found("./tool", Some(Path::new("/"))));
    assert!(!found("data", None));
    assert!(!found("missing", None));
    assert!(!runnable(OsStr::new("tool"), None, None));
}

#[test]
fn an_unconfigured_process_starts_programs_plainly() {
    let launch = launch(ScopeKind::Bash, "/bin/sh", ["-c", "exit 0"]);
    assert!(launch.scope().is_none());
    assert_eq!(launch.program(), "/bin/sh");
    assert_eq!(launch.args(), ["-c", "exit 0"]);
}

#[test]
fn scopes_turned_off_start_programs_plainly() {
    configure(Some(&ProcessSettings {
        systemd_scopes: crate::protocol::SystemdScopes::Off,
        jobs_memory_high: String::new(),
    }));
    let launch = launch(ScopeKind::Mcp, "server", ["--stdio"]);
    assert!(launch.scope().is_none());
    assert_eq!(launch.program(), "server");
}

/// Where a systemd user manager answers, a launch runs in its own scope
/// under the jobs slice, with the command's PID, environment, and working
/// directory. Elsewhere (CI containers) there is nothing to check.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_scoped_launch_runs_in_its_own_scope_under_the_jobs_slice() {
    configure(Some(&ProcessSettings::default()));
    let launch = launch(
        ScopeKind::Bash,
        "/bin/sh",
        [
            "-c",
            "cat /proc/self/cgroup; echo \"pid=$$ var=$SCOPE_TEST_VAR\"; pwd",
        ],
    );
    let Some(scope) = launch.scope().cloned() else {
        eprintln!("systemd-run --user --scope does not work here; skipping");
        return;
    };
    let directory = tempfile::tempdir().expect("directory");
    let mut command = launch.command();
    command
        .env("SCOPE_TEST_VAR", "kept")
        .current_dir(directory.path())
        .stdout(std::process::Stdio::piped());
    launch.finish(&mut command).expect("/bin/sh is found");
    let child = command.spawn().expect("spawn");
    let pid = child.id().expect("pid");
    let output = child.wait_with_output().await.expect("output");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains(&format!("/cookie.slice/{JOBS_SLICE}/{}", scope.unit())),
        "{text}"
    );
    assert!(text.contains(&format!("pid={pid} var=kept")), "{text}");
    assert!(
        text.contains(
            &directory
                .path()
                .canonicalize()
                .expect("path")
                .display()
                .to_string()
        ),
        "{text}"
    );
}

/// A scope recorded by a runtime process that is gone loses its process
/// group to the next runtime's sweep, and keeps what it detached with
/// `setsid` (job scopes spec, D1).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_sweep_kills_a_gone_runtimes_group_and_keeps_its_detached_job() {
    configure(Some(&ProcessSettings::default()));
    let Some(flags) = imp::flags() else {
        eprintln!("systemd-run --user --scope does not work here; skipping");
        return;
    };
    // A runtime PID that is gone.
    let mut gone = std::process::Command::new("true").spawn().expect("true");
    let gone_pid = gone.id();
    gone.wait().expect("reaped");
    let unit = unit_name(ScopeKind::Bash, gone_pid, &random_suffix());
    let directory = tempfile::tempdir().expect("directory");
    let mut args = scope_args(&flags, &unit);
    args.extend(
        [
            "/bin/sh",
            "-c",
            "setsid sleep 30 & echo $! > detached; sleep 30 & echo $! > grouped; exec sleep 30",
        ]
        .into_iter()
        .map(Into::into),
    );
    let mut command = tokio::process::Command::new("systemd-run");
    command
        .args(&args)
        .current_dir(directory.path())
        .process_group(0)
        .kill_on_drop(true);
    let mut leader = command.spawn().expect("scope");
    let group = leader.id().expect("pid");
    let read_pid = |name: &str| -> Option<i32> {
        std::fs::read_to_string(directory.path().join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    let mut pids = None;
    for _ in 0..200 {
        // The detached job's PID is written before `setsid` moves it out of
        // the group the sweep kills.
        if let (Some(detached), Some(grouped)) = (read_pid("detached"), read_pid("grouped"))
            && unsafe { libc::getpgid(detached) } == detached
        {
            pids = Some((detached, grouped));
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let (detached, grouped) = pids.expect("the scope's shell wrote its children");
    let record = imp::records_dir().expect("XDG_RUNTIME_DIR").join(&unit);
    std::fs::create_dir_all(record.parent().expect("dir")).expect("records");
    std::fs::write(&record, group.to_string()).expect("record");

    imp::sweep_leftovers();

    let status = tokio::time::timeout(std::time::Duration::from_secs(5), leader.wait())
        .await
        .expect("the group's leader died")
        .expect("status");
    assert!(!status.success());
    let alive = |pid: i32| unsafe { libc::kill(pid, 0) == 0 };
    for _ in 0..100 {
        if !alive(grouped) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let survived = alive(detached);
    let grouped_alive = alive(grouped);
    unsafe {
        libc::kill(detached, libc::SIGKILL);
        libc::kill(grouped, libc::SIGKILL);
    }
    assert!(!grouped_alive, "the gone runtime's process group survived");
    assert!(survived, "the detached job died in the sweep");
    // The record goes once the grace for the group's SIGKILL is over.
    let deadline = std::time::Instant::now() + STOP_GRACE + std::time::Duration::from_secs(2);
    while record.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!record.exists(), "the record stayed");
}

/// A process the kernel kills for memory in a scope is told apart by the
/// unit's journal, and the rest of the scope runs on (`OOMPolicy=continue`).
/// The scope here gets a small `MemoryMax`, so only it runs out.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_kernel_oom_kill_in_a_scope_is_found_in_its_journal() {
    configure(Some(&ProcessSettings::default()));
    let Some(flags) = imp::flags() else {
        eprintln!("systemd-run --user --scope does not work here; skipping");
        return;
    };
    if !flags.oom_continue {
        eprintln!("this systemd stops a scope on OOM; skipping");
        return;
    }
    let scope = Scope {
        unit: unit_name(ScopeKind::Bash, std::process::id(), &random_suffix()),
    };
    let mut args = scope_args(&flags, scope.unit());
    let separator = args.len() - 1;
    args.splice(
        separator..separator,
        [
            "--property",
            "MemoryMax=64M",
            "--property",
            "MemorySwapMax=0",
        ]
        .into_iter()
        .map(Into::into),
    );
    // `tail` keeps a line without newlines whole: 512 MiB of zeros.
    args.extend(
        [
            "/bin/sh",
            "-c",
            "head -c 536870912 /dev/zero | tail -n 1 >/dev/null; echo after=$?",
        ]
        .into_iter()
        .map(Into::into),
    );
    let output = tokio::process::Command::new("systemd-run")
        .args(&args)
        .stdout(std::process::Stdio::piped())
        .output()
        .await
        .expect("scope");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("after=137"), "the shell lived on: {text}");
    let reason = scope.kill_reason().await;
    if reason.is_none() {
        // A runner without a user journal (GitHub's) logs nothing to tell.
        let journal = std::process::Command::new("journalctl")
            .args([
                "--user",
                "--unit",
                scope.unit(),
                "--output=cat",
                "--no-pager",
            ])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
        if journal.trim().is_empty() || journal.contains("No entries") {
            eprintln!("the user journal has nothing for the scope; skipping");
            return;
        }
        panic!("the journal names no OOM kill:\n{journal}");
    }
    assert_eq!(reason, Some(KillReason::KernelOom));

    let quiet = Scope {
        unit: unit_name(ScopeKind::Bash, std::process::id(), &random_suffix()),
    };
    assert_eq!(quiet.kill_reason().await, None);
}

/// A cgroup holds what only swap or a kill frees: its file cache is
/// dropped under pressure, its tmpfs files are not.
#[cfg(target_os = "linux")]
#[test]
fn a_cgroup_holds_its_memory_less_the_file_cache_but_not_tmpfs() {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::write(dir.path().join("memory.current"), "1000\n").expect("current");
    std::fs::write(
        dir.path().join("memory.stat"),
        "anon 150\nfile 800\nfile_mapped 40\nfile_dirty 3\nshmem 50\n",
    )
    .expect("stat");
    assert_eq!(cgroup_memory_held(dir.path()), Some(250));
    std::fs::remove_file(dir.path().join("memory.stat")).expect("no stat");
    assert_eq!(cgroup_memory_held(dir.path()), Some(1000));
}
