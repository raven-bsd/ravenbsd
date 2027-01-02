// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Persistent system logger: drain `log:` into `/var/log/messages` and `/var/log/auth.log`.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(any(target_os = "none", test))]
extern crate alloc;

/// Each destination and the input recover independently. Never report a
/// failure to the native ring: this daemon would read its own diagnostic.
#[cfg(any(target_os = "none", test))]
#[derive(Default)]
struct FailureLatch(bool);

#[cfg(any(target_os = "none", test))]
impl FailureLatch {
    fn observe(
        &mut self,
        operation: &str,
        result: Result<(), raven_abi::errno::Errno>,
        emergency: impl FnOnce(&[u8]),
    ) {
        match result {
            Ok(()) => self.0 = false,
            Err(error) if !self.0 => {
                self.0 = true;
                let message = alloc::format!("syslogd: {operation}: {}\r\n", error.description());
                emergency(message.as_bytes());
            }
            Err(_) => {}
        }
    }
}

#[cfg(target_os = "none")]
mod program {
    use super::FailureLatch;
    use alloc::vec::Vec;

    use raven_abi::errno::Errno;
    use raven_proto_fs::{O_APPEND, O_CREAT, O_RDONLY, O_WRONLY};
    use raven_rt::entry;
    use raven_rt::fs;
    use raven_syslogd::{
        Destination, MAX_PRUNE_INDEX, RotationConfig, destination, rotation_needed, take_line,
    };

    entry!(main);

    fn emergency(bytes: &[u8]) {
        // console_eprintln! uses log_write, including after console handoff.
        let _ = raven_rt::sys::debug_write(bytes);
    }

    struct BytesFile {
        destination: Destination,
        bytes: u64,
        config: RotationConfig,
        failure: FailureLatch,
    }

    impl BytesFile {
        fn open(destination: Destination, config: RotationConfig) -> Result<Self, Errno> {
            let path = destination.path();
            let _ = fs::mkdir("/var/log", 0o755);
            let size = fs::stat(path).map(|stat| stat.size).unwrap_or(0);
            let _ = fs::open(path, O_WRONLY | O_CREAT | O_APPEND)?;
            Ok(Self {
                destination,
                bytes: size,
                config,
                failure: FailureLatch::default(),
            })
        }

        fn persist(&mut self, line: &[u8]) {
            let result = self.append(line);
            self.failure
                .observe(self.destination.path(), result, emergency);
        }

        fn append(&mut self, line: &[u8]) -> Result<(), Errno> {
            if rotation_needed(self.bytes, line.len(), self.config.max_bytes()) {
                self.rotate()?;
            }
            let mut file = fs::open(self.destination.path(), O_WRONLY | O_CREAT | O_APPEND)?;
            let result = write_all(&mut file, line);
            let _ = file.close();
            result?;
            self.bytes = self.bytes.saturating_add(line.len() as u64);
            Ok(())
        }

        fn rotate(&mut self) -> Result<(), Errno> {
            let path = self.destination.path();
            let keep = self.config.keep_copies;
            let _ = fs::unlink(&self.destination.backup_index(keep));
            let mut index = keep.saturating_sub(1);
            while index >= 1 {
                let from = self.destination.backup_index(index);
                let to = self.destination.backup_index(index + 1);
                let _ = fs::rename(&from, &to);
                index -= 1;
            }
            let _ = fs::rename(path, &self.destination.backup_index(1));
            let file = fs::open(path, O_WRONLY | O_CREAT | O_APPEND)?;
            let _ = file.close();
            self.bytes = 0;
            Ok(())
        }
    }

    fn load_config() -> RotationConfig {
        match fs::read_to_vec(RotationConfig::PATH) {
            Ok(bytes) => match core::str::from_utf8(&bytes)
                .map_err(|_| alloc::string::String::from("file is not UTF-8"))
                .and_then(RotationConfig::parse)
            {
                Ok(config) => config,
                Err(error) => {
                    raven_rt::console_eprintln!(
                        "syslogd: {}: {}; using defaults",
                        RotationConfig::PATH,
                        error
                    );
                    RotationConfig::default()
                }
            },
            Err(Errno::ENOENT) => RotationConfig::default(),
            Err(error) => {
                raven_rt::console_eprintln!(
                    "syslogd: cannot read {}: {}; using defaults",
                    RotationConfig::PATH,
                    error.description()
                );
                RotationConfig::default()
            }
        }
    }

    fn prune_backups(destination: Destination, keep: u32) {
        for index in (keep + 1)..=MAX_PRUNE_INDEX {
            let _ = fs::unlink(&destination.backup_index(index));
        }
    }

    fn write_all(file: &mut fs::File, bytes: &[u8]) -> Result<(), Errno> {
        let mut offset = 0usize;
        while offset < bytes.len() {
            let remaining = bytes.get(offset..).unwrap_or(&[]);
            let written = file.write(remaining)?;
            if written == 0 {
                return Err(Errno::EIO);
            }
            offset = offset.saturating_add(written);
        }
        Ok(())
    }

    fn main(_args: raven_rt::Args) -> i32 {
        let config = load_config();
        prune_backups(Destination::Messages, config.keep_copies);
        prune_backups(Destination::Auth, config.keep_copies);
        let mut messages = match BytesFile::open(Destination::Messages, config) {
            Ok(file) => file,
            Err(error) => {
                raven_rt::console_eprintln!(
                    "syslogd: cannot open {}: {}",
                    Destination::Messages.path(),
                    error.description()
                );
                return 1;
            }
        };
        let mut auth = BytesFile::open(Destination::Auth, config).ok();
        if auth.is_none() {
            raven_rt::console_eprintln!("syslogd: cannot open /var/log/auth.log");
        }
        let mut input = match fs::open("log:", O_RDONLY) {
            Ok(file) => file,
            Err(error) => {
                raven_rt::console_eprintln!("syslogd: cannot open log: {}", error.description());
                return 1;
            }
        };
        let mut pending: Vec<u8> = Vec::new();
        let mut buffer = [0u8; 4096];
        let mut generation = 0;
        let mut read_failure = FailureLatch::default();
        loop {
            match input.read(&mut buffer) {
                Ok(0) | Err(Errno::EAGAIN) => {
                    read_failure.observe("log read", Ok(()), emergency);
                    // Both kernel diagnostics and log: writes enter the
                    // native ring. Keep the generation from *before* this
                    // drain so an append racing EOF cannot be missed.
                    match raven_rt::sys::log_wait(generation) {
                        Ok(next) => generation = next,
                        Err(Errno::EINTR) => {}
                        Err(_) => {
                            // Compatibility with kernels predating op 3.
                            let _ = raven_rt::nanosleep(100_000_000);
                        }
                    }
                }
                Ok(count) => {
                    read_failure.observe("log read", Ok(()), emergency);
                    pending.extend_from_slice(buffer.get(..count).unwrap_or(&[]));
                    while let Some(line) = take_line(&mut pending, 4096) {
                        match destination(&line) {
                            Destination::Messages => messages.persist(&line),
                            Destination::Auth => {
                                auth.as_mut().unwrap_or(&mut messages).persist(&line)
                            }
                        }
                    }
                }
                Err(Errno::EINTR) => {}
                Err(error) => {
                    read_failure.observe("log read", Err(error), emergency);
                    let _ = raven_rt::nanosleep(100_000_000);
                }
            }
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}

#[cfg(test)]
mod tests {
    use super::FailureLatch;
    use raven_abi::errno::Errno;

    #[test]
    fn persistent_errors_report_once_per_stream_until_recovery() {
        let mut messages = FailureLatch::default();
        let mut auth = FailureLatch::default();
        let mut diagnostics = Vec::new();
        let mut emit = |bytes: &[u8]| diagnostics.push(bytes.to_vec());
        for _ in 0..10_000 {
            messages.observe("messages", Err(Errno::EIO), &mut emit);
            auth.observe("auth", Err(Errno::EROFS), &mut emit);
        }
        messages.observe("messages", Ok(()), &mut emit);
        messages.observe("messages", Err(Errno::EROFS), &mut emit);
        auth.observe("auth", Err(Errno::EIO), &mut emit);
        assert_eq!(diagnostics.len(), 3);
        assert!(diagnostics[0].starts_with(b"syslogd: messages:"));
        assert!(diagnostics[1].starts_with(b"syslogd: auth:"));
        assert!(diagnostics[2].starts_with(b"syslogd: messages:"));
    }
}
