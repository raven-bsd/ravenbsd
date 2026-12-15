// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use std::collections::VecDeque;

#[test]
fn only_bsd_job_control_stops_restart_password_input_after_signal_replay() {
    for number in SIGNALS {
        assert_eq!(
            restart_needed(1 << (number - 1)),
            [18, 21, 22].contains(&number)
        );
    }
}

struct Io {
    saved: Termios,
    current: Termios,
    input: VecDeque<Result<u8, Errno>>,
    output: Vec<u8>,
    settings: Vec<Termios>,
    fail_write: bool,
    fail_get: bool,
    fail_set: bool,
    fail_after_apply: bool,
}

impl Io {
    fn new(input: &[u8]) -> Self {
        let saved = Termios::default();
        Self {
            saved,
            current: saved,
            input: input.iter().copied().map(Ok).collect(),
            output: Vec::new(),
            settings: Vec::new(),
            fail_write: false,
            fail_get: false,
            fail_set: false,
            fail_after_apply: false,
        }
    }
}

impl PromptIo for Io {
    fn read(&mut self, byte: &mut [u8]) -> Result<usize, Errno> {
        assert_eq!(
            self.current.lflag & (0x8 | 0x10),
            0,
            "password echo enabled"
        );
        match self.input.pop_front() {
            Some(Ok(value)) => {
                byte[0] = value;
                Ok(1)
            }
            Some(Err(error)) => Err(error),
            None => Ok(0),
        }
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), Errno> {
        if self.fail_write {
            return Err(Errno::EPIPE);
        }
        self.output.extend_from_slice(bytes);
        Ok(())
    }
    fn termios(&mut self) -> Result<Termios, Errno> {
        if self.fail_get {
            Err(Errno::ENOTTY)
        } else {
            Ok(self.current)
        }
    }
    fn set_termios(&mut self, value: &Termios) -> Result<(), Errno> {
        if self.fail_set {
            return Err(Errno::EIO);
        }
        self.current = *value;
        self.settings.push(*value);
        if self.fail_after_apply {
            self.fail_after_apply = false;
            return Err(Errno::EPROTO);
        }
        Ok(())
    }
}

#[test]
fn password_disables_both_echo_flags_and_restores_the_complete_record() {
    let mut io = Io::new(b"secret\nnext\n");
    io.saved.lflag |= 0x10;
    io.saved.oflag = 0x1234;
    io.saved.cc[5] = 17;
    io.current = io.saved;
    assert_eq!(password_with(&mut io, "Password: "), Ok("secret".into()));
    assert_eq!(io.output, b"Password: \n");
    assert_eq!(io.current, io.saved);
    assert_eq!(
        io.input.len(),
        5,
        "must not consume the next prompt's input"
    );
    assert_eq!(io.settings.len(), 2);
}

#[test]
fn password_restores_on_eof_interruption_and_prompt_failure() {
    for error in [None, Some(Errno::EINTR), Some(Errno::EIO)] {
        let mut io = Io::new(b"partial");
        if let Some(error) = error {
            io.input.push_back(Err(error));
        }
        assert_eq!(
            password_with(&mut io, "Password: "),
            Err(error.unwrap_or(Errno::EIO))
        );
        assert_eq!(io.current, io.saved);
        assert_eq!(io.settings.len(), 2);
    }
    let mut io = Io::new(b"secret\n");
    io.fail_write = true;
    assert_eq!(password_with(&mut io, "Password: "), Err(Errno::EPIPE));
    assert_eq!(io.current, io.saved);
}

#[test]
fn password_fails_closed_before_prompt_or_read_if_terminal_control_fails() {
    for get in [true, false] {
        let mut io = Io::new(b"secret\n");
        io.fail_get = get;
        io.fail_set = !get;
        assert!(password_with(&mut io, "Password: ").is_err());
        assert!(io.output.is_empty());
        assert_eq!(io.input.len(), 7);
    }
    let mut io = Io::new(b"secret\n");
    io.fail_after_apply = true;
    assert_eq!(password_with(&mut io, "Password: "), Err(Errno::EPROTO));
    assert_eq!(io.current, io.saved);
    assert_eq!(io.settings.len(), 2);
    assert!(io.output.is_empty());
}

#[test]
fn password_rejects_oversize_and_invalid_utf8_without_truncating_to_a_valid_secret() {
    for (input, expected) in [
        (vec![b'x'; 1025], Errno::E2BIG),
        (vec![0xff], Errno::EILSEQ),
    ] {
        let mut input = input;
        input.push(b'\n');
        let mut io = Io::new(&input);
        assert_eq!(password_with(&mut io, "Password: "), Err(expected));
        assert_eq!(io.current, io.saved);
    }
}
