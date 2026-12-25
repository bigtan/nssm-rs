#![cfg(windows)]

use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use nssm_rs::cmdline::{join_arguments, parse_command_line};
use nssm_rs::config::ServiceConfig;
use nssm_rs::service_runner::{finalize_child, launch_child, stop_and_finalize_child};

fn temp_test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nssm_rs_it_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

#[test]
fn grandchild_inheriting_pipes_does_not_deadlock_on_stop() {
    let dir = temp_test_dir("grandchild_deadlock");
    let out_log = dir.join("piped_out.log");
    let err_log = dir.join("piped_err.log");

    // `start /b ping -n 60 127.0.0.1` spawns a long-lived grandchild process
    // that inherits stdout/stderr pipe write handles while `cmd.exe` itself
    // stays alive waiting on another `ping`. With online rotation enabled,
    // `nssm-rs` attaches anonymous pipes and background pump threads.
    let config = ServiceConfig {
        application: PathBuf::from(r"C:\Windows\System32\cmd.exe"),
        app_parameters: Some(
            "/c \"echo parent_started & start /b C:\\Windows\\System32\\ping.exe -n 60 127.0.0.1 & C:\\Windows\\System32\\ping.exe -n 60 127.0.0.1\""
                .to_string(),
        ),
        app_no_console: true,
        // Skip Ctrl-C/WM_CLOSE/WM_QUIT waits so stop escalates directly to Job termination.
        app_stop_method_skip: 1 | 2 | 4,
        app_stdout: Some(out_log.clone()),
        app_stderr: Some(err_log),
        app_rotate_files: true,
        app_rotate_online: true,
        app_rotate_bytes: 1_048_576,
        ..Default::default()
    };

    let running = launch_child(&config).expect("launch child tree");
    // Give cmd.exe a brief moment to emit `parent_started` and spawn grandchild ping.exe.
    thread::sleep(Duration::from_millis(300));

    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        stop_and_finalize_child(running, &config);
        let _ = done_tx.send(());
    });

    assert!(
        done_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "stop_and_finalize_child deadlocked waiting on grandchild inherited pipe handles"
    );

    let raw_bytes = std::fs::read(&out_log).expect("read piped stdout log");
    let output = String::from_utf8_lossy(&raw_bytes);
    assert!(
        output.contains("parent_started"),
        "expected stdout output to be flushed before teardown, got stdout={output:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn direct_shared_file_redirection_captures_both_stdout_and_stderr() {
    let dir = temp_test_dir("shared_stdio");
    let shared_log = dir.join("combined.log");

    let config = ServiceConfig {
        application: PathBuf::from(r"C:\Windows\System32\cmd.exe"),
        app_parameters: Some("/c \"echo out_marker & echo err_marker 1>&2\"".to_string()),
        app_no_console: true,
        app_stdout: Some(shared_log.clone()),
        app_stderr: Some(shared_log.clone()),
        ..Default::default()
    };

    let mut running = launch_child(&config).expect("launch child");
    let status = running.child.wait().expect("wait child");
    assert!(status.success());
    finalize_child(running);

    let content = std::fs::read_to_string(&shared_log).expect("read combined log");
    assert!(content.contains("out_marker"), "missing stdout: {content}");
    assert!(content.contains("err_marker"), "missing stderr: {content}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pre_launch_log_rotation_archives_oversized_file() {
    let dir = temp_test_dir("pre_launch_rotate");
    let out_log = dir.join("service.log");
    std::fs::write(&out_log, "0123456789ABCDEF").expect("seed oversized log");

    let config = ServiceConfig {
        application: PathBuf::from(r"C:\Windows\System32\cmd.exe"),
        app_parameters: Some("/c \"echo fresh_run\"".to_string()),
        app_no_console: true,
        app_stdout: Some(out_log.clone()),
        app_rotate_files: true,
        app_rotate_online: false,
        app_rotate_bytes: 8,
        app_rotate_seconds: 0,
        ..Default::default()
    };

    let mut running = launch_child(&config).expect("launch child");
    let _ = running.child.wait();
    finalize_child(running);

    let entries: Vec<_> = std::fs::read_dir(&dir)
        .expect("read_dir")
        .filter_map(Result::ok)
        .collect();
    assert_eq!(entries.len(), 2, "expected rotated archive + fresh log");

    let active_content = std::fs::read_to_string(&out_log).expect("read active log");
    assert!(
        active_content.contains("fresh_run") && !active_content.contains("0123456789ABCDEF"),
        "active log should only contain fresh output, got: {active_content:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn app_environment_replaces_and_extra_overrides_variables() {
    let dir = temp_test_dir("env_override");
    let out_log = dir.join("env.log");
    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());

    // Set a known host variable so we can verify `app_environment` clears it.
    let config = ServiceConfig {
        application: PathBuf::from(r"C:\Windows\System32\cmd.exe"),
        app_parameters: Some(
            "/c \"echo BASE=%ONLY_BASE% OVER=%SHARED_KEY% PATH_EXISTS=%PATH%\"".to_string(),
        ),
        app_no_console: true,
        app_stdout: Some(out_log.clone()),
        app_environment: vec![
            format!("SystemRoot={sys_root}"),
            "ONLY_BASE=from_base".to_string(),
            "SHARED_KEY=initial".to_string(),
        ],
        app_environment_extra: vec!["SHARED_KEY=overridden".to_string()],
        ..Default::default()
    };

    let mut running = launch_child(&config).expect("launch child");
    let _ = running.child.wait();
    finalize_child(running);

    let content = std::fs::read_to_string(&out_log).expect("read env log");
    assert!(content.contains("BASE=from_base"), "got: {content}");
    assert!(content.contains("OVER=overridden"), "got: {content}");
    assert!(
        content.contains("PATH_EXISTS=%PATH%"),
        "expected inherited PATH to be cleared by AppEnvironment, got: {content}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fast_child_exit_is_observed_without_polling_delay() {
    let config = ServiceConfig {
        application: PathBuf::from(r"C:\Windows\System32\cmd.exe"),
        app_parameters: Some("/c exit 7".to_string()),
        app_no_console: true,
        ..Default::default()
    };

    let start = Instant::now();
    let mut running = launch_child(&config).expect("launch fast-exiting child");
    let status = running.child.wait().expect("wait child");
    let elapsed = start.elapsed();
    finalize_child(running);

    assert_eq!(status.code(), Some(7));
    assert!(
        elapsed < Duration::from_millis(800),
        "fast child exit took unexpectedly long: {elapsed:?}"
    );
}

#[test]
fn cmdline_adversarial_combinations_round_trip_losslessly() {
    let atoms = [
        "",
        " ",
        "\t",
        r"\",
        r"\\",
        r"\\\",
        "\"",
        "\"\"",
        r#"\""#,
        r#"\\""#,
        r"C:\Program Files\",
        r"D:\My Path With Spaces\\",
        "--flag",
        "-d",
        r#"--json={"a":"b\c\"d\\"}"#,
    ];

    for a in &atoms {
        for b in &atoms {
            let args = vec![(*a).to_string(), (*b).to_string(), "tail".to_string()];
            let joined = join_arguments(&args);
            let parsed = parse_command_line(&joined);
            assert_eq!(
                parsed, args,
                "round-trip failed for {args:?} (joined as {joined:?})"
            );
        }
    }
}

#[test]
fn open_append_no_reparse_rejects_ntfs_directory_junctions() {
    let dir = temp_test_dir("reparse_guard");
    let real_target = dir.join("real_dir");
    let junction_dir = dir.join("junction_dir");
    std::fs::create_dir_all(&real_target).expect("create target dir");

    // Creating an NTFS directory junction (`mklink /J`) works without elevation on Windows.
    let status = std::process::Command::new(r"C:\Windows\System32\cmd.exe")
        .args([
            "/c",
            "mklink",
            "/J",
            &junction_dir.to_string_lossy(),
            &real_target.to_string_lossy(),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run mklink /J");
    assert!(status.success(), "mklink /J failed");

    let attacked_log = junction_dir.join("hijack.log");
    let res = nssm_rs::security::open_append_no_reparse(&attacked_log);
    assert!(
        res.is_err(),
        "expected open_append_no_reparse to reject parent NTFS junction"
    );
    assert!(
        !real_target.join("hijack.log").exists(),
        "file should not have been created through junction"
    );

    let _ = std::fs::remove_dir(&junction_dir);
    let _ = std::fs::remove_dir_all(&dir);
}
