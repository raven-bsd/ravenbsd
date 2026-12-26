// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Persistent system logger: drain `log:` into `/var/log/messages` and `/var/log/auth.log`.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::vec::Vec;

    use raven_abi::errno::Errno;
    use raven_proto_fs::{O_APPEND, O_CREAT, O_RDONLY, O_WRONLY};
    use raven_rt::entry;
    use raven_rt::fs;
    use raven_syslogd::{
        Destination, MAX_PRUNE_INDEX, RotationConfig, destination, rotation_needed, take_line,
    };

    entry!(main);

    struct BytesFile {
        destination: Destination,
        bytes: u64,
        config: RotationConfig,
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
            })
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
        loop {
            match input.read(&mut buffer) {
                Ok(0) | Err(Errno::EAGAIN) => {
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
                    pending.extend_from_slice(buffer.get(..count).unwrap_or(&[]));
                    while let Some(line) = take_line(&mut pending, 4096) {
                        let target = destination(&line);
                        match target {
                            Destination::Messages => {
                                if let Err(error) = messages.append(&line) {
                                    raven_rt::console_eprintln!(
                                        "syslogd: write messages: {}",
                                        error.description()
                                    );
                                }
                            }
                            Destination::Auth => {
                                if let Some(file) = auth.as_mut() {
                                    if let Err(error) = file.append(&line) {
                                        raven_rt::console_eprintln!(
                                            "syslogd: write auth: {}",
                                            error.description()
                                        );
                                    }
                                } else {
                                    let _ = messages.append(&line);
                                }
                            }
                        }
                    }
                }
                Err(Errno::EINTR) => {}
                Err(error) => {
                    raven_rt::console_eprintln!("syslogd: log read: {}", error.description());
                    let _ = raven_rt::nanosleep(100_000_000);
                }
            }
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
