// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for the `ps` pure logic.

use super::*;
use std::string::String;

#[test]
fn empty_args_lists_processes() {
    assert_eq!(parse_args([].into_iter()), Ok(Action::Process));
}

#[test]
fn bsd_and_sysv_aux_forms_select_processes() {
    for form in ["aux", "uax", "-aux", "-uax"] {
        assert_eq!(parse_args([form].into_iter()), Ok(Action::Aux));
    }
    assert_eq!(parse_args(["-ef"].into_iter()), Ok(Action::Process));
    assert_eq!(parse_args(["--processes"].into_iter()), Ok(Action::Process));
}

#[test]
fn aux_columns_use_lifetime_cpu_and_resident_memory() {
    #[derive(Default)]
    struct Output {
        text: String,
        writes: usize,
    }

    impl fmt::Write for Output {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            self.writes += 1;
            self.text.push_str(text);
            Ok(())
        }
    }

    let mut out = Output::default();
    format_aux_header(&mut out).unwrap();
    let header_writes = out.writes;
    format_aux_row(
        &AuxRow {
            user: "root",
            pid: 42,
            uptime_ns: 201_000_000_000,
            start_ns: 1_000_000_000,
            cpu_ns: 125_500_000_000,
            resident_bytes: 32 * 1024,
            virtual_bytes: 96 * 1024,
            total_memory_bytes: 256 * 1024,
            tty: "pts/0",
            state: "Ssl+",
            start: "12:04",
            command: "/usr/bin/worker --foreground",
        },
        &mut out,
    )
    .unwrap();
    assert_eq!(out.writes - header_writes, 1, "emit one complete row");
    let fields: Vec<Vec<_>> = out
        .text
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert_eq!(
        fields[0],
        [
            "USER", "PID", "%CPU", "%MEM", "VSZ", "RSS", "TTY", "STAT", "START", "TIME", "COMMAND"
        ]
    );
    assert_eq!(
        fields[1][..10],
        [
            "root", "42", "62.7", "12.5", "96", "32", "pts/0", "Ssl+", "12:04", "2:05"
        ]
    );
    assert_eq!(fields[1][10..], ["/usr/bin/worker", "--foreground"]);
}

#[test]
fn extended_rows_and_state_format() {
    let row = ExtendedRow {
        user: "raven".to_string(),
        pid: 7,
        ppid: 1,
        pgid: 7,
        sid: 7,
        state: 'R',
        cmd: "ps".to_string(),
    };
    let mut out = String::new();
    format_extended_header(&mut out).unwrap();
    format_extended_row(&row, &mut out).unwrap();
    assert_eq!(
        out,
        "USER PID PPID PGID SID STAT COMMAND\nraven 7 1 7 7 R ps\n"
    );
    assert_eq!(process_state(0, false, 0), 'I');
    assert_eq!(process_state(1, true, 0), 'R');
    assert_eq!(process_state(1, true, 1), 'S');
    assert_eq!(process_state(2, false, 0), 'Z');
}

#[test]
fn selftest_is_recognised() {
    assert_eq!(parse_args(["--selftest"].into_iter()), Ok(Action::Selftest));
}

#[test]
fn wait_view_labels_only_sampled_sleeping_syscalls() {
    use raven_abi::syscall::Syscall;
    assert_eq!(parse_args(["--wait"].into_iter()), Ok(Action::Wait));
    assert_eq!(wait_label('S', Some(Syscall::NANOSLEEP as u64)), "sleep");
    assert_eq!(wait_label('S', Some(Syscall::FUTEX as u64)), "futex");
    assert_eq!(wait_label('R', Some(Syscall::FUTEX as u64)), "-");
    assert_eq!(wait_label('S', None), "unknown");
}

#[test]
fn json_is_recognised() {
    assert_eq!(parse_args(["--json"].into_iter()), Ok(Action::ListJson));
    assert_eq!(
        parse_args(["--json", "--"].into_iter()),
        Ok(Action::ListJson)
    );
}

#[test]
fn conflicting_or_repeated_flags_are_rejected() {
    assert_eq!(
        parse_args(["--json", "--selftest"].into_iter()),
        Err(UsageError)
    );
    assert_eq!(
        parse_args(["--selftest", "--json"].into_iter()),
        Err(UsageError)
    );
    assert_eq!(
        parse_args(["--json", "--json"].into_iter()),
        Err(UsageError)
    );
    assert_eq!(
        parse_args(["--selftest", "--selftest"].into_iter()),
        Err(UsageError)
    );
}

#[test]
fn extra_or_unknown_arguments_are_rejected() {
    assert_eq!(parse_args(["x"].into_iter()), Err(UsageError));
    assert_eq!(parse_args(["--", "x"].into_iter()), Err(UsageError));
    assert_eq!(parse_args(["--selftest", "x"].into_iter()), Err(UsageError));
    assert_eq!(parse_args(["--bogus"].into_iter()), Err(UsageError));
}

#[test]
fn every_state_formats() {
    for state in STATES {
        let line = format!("logd {state} 12 3\n");
        let mut out = String::new();
        format_status(&line, &mut out).unwrap();
        assert_eq!(out, format!("logd {state} 3\n"));
    }
}

#[test]
fn malformed_status_lines_are_rejected() {
    assert_eq!(format_status("", &mut String::new()), Err(StatusError));
    assert_eq!(
        format_status("logd running 1", &mut String::new()),
        Err(StatusError)
    );
    assert_eq!(
        format_status("logd dancing 1 2", &mut String::new()),
        Err(StatusError)
    );
    assert_eq!(
        format_status("logd running x 2", &mut String::new()),
        Err(StatusError)
    );
    assert_eq!(
        format_status("logd running 1 two", &mut String::new()),
        Err(StatusError)
    );
    assert_eq!(
        format_status("logd running 1 2 extra", &mut String::new()),
        Err(StatusError)
    );
}

#[test]
fn whitespace_is_tolerated() {
    let mut out = String::new();
    format_status("  ps   running   7   0  \n", &mut out).unwrap();
    assert_eq!(out, "ps running 0\n");
}

#[test]
fn json_record_has_the_process_envelope_and_null_unknowns() {
    let mut out = String::new();
    format_json_status("logd running 12 3\n", &mut out).unwrap();
    assert_eq!(
        out,
        "{\"schema\":1,\"kind\":\"process\",\"pid\":null,\"ppid\":null,\"uid\":null,\
         \"gid\":null,\"state\":\"running\",\"name\":\"logd\",\"command\":null,\
         \"threads\":null,\"rss_bytes\":null}\n"
    );
}

#[test]
fn json_rejects_malformed_status() {
    assert_eq!(
        format_json_status("logd dancing 1 2\n", &mut String::new()),
        Err(StatusError)
    );
    assert_eq!(
        format_json_status("logd running x 2\n", &mut String::new()),
        Err(StatusError)
    );
}

#[test]
fn parsed_status_exposes_name_state_handle_and_restarts() {
    let status = parse_status("vfsd running 5 9\n").unwrap();
    assert_eq!(status.name, "vfsd");
    assert_eq!(status.state, "running");
    assert_eq!(status.handle, 5);
    assert_eq!(status.restarts, 9);
}

#[test]
fn posix_view_is_recognised() {
    assert_eq!(parse_args(["-e"].into_iter()), Ok(Action::Posix));
    assert_eq!(parse_args(["--all"].into_iter()), Ok(Action::Posix));
    assert_eq!(parse_args(["--posix"].into_iter()), Ok(Action::Posix));
    assert_eq!(parse_args(["--services"].into_iter()), Ok(Action::List));
}

#[test]
fn posix_conflicts_with_other_modes() {
    assert_eq!(parse_args(["-e", "--json"].into_iter()), Err(UsageError));
    assert_eq!(
        parse_args(["-e", "--selftest"].into_iter()),
        Err(UsageError)
    );
    assert_eq!(
        parse_args(["-e", "--services"].into_iter()),
        Err(UsageError)
    );
}

#[test]
fn posix_rows_format_as_space_separated_fields() {
    let row = ProcessRow {
        pid: 7,
        ppid: 1,
        uid: 0,
        gid: 0,
        cmd: "rsh".to_string(),
    };
    let mut out = String::new();
    format_posix_row(&row, &mut out).unwrap();
    assert_eq!(out, "7 1 0 0 rsh\n");
    let mut header = String::new();
    format_posix_header(&mut header).unwrap();
    assert_eq!(header, "PID PPID UID GID CMD\n");
}

#[test]
fn diag_selects_the_diagnostic_table() {
    assert_eq!(parse_args(["--diag"].into_iter()), Ok(Action::PosixDiag));
    assert_eq!(
        parse_args(["-e", "--diag"].into_iter()),
        Ok(Action::PosixDiag)
    );
    assert_eq!(
        parse_args(["--diag", "--json"].into_iter()),
        Err(UsageError)
    );
}
