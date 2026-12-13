// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Reproduce the release console's queued-background-task starvation using the
//! actual unmodified VT reader and the current-thread runtime selected on Raven.
use std::io;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use brush_interactive::{InputBackend, InteractivePrompt, VtInputBackend, vt::Terminal};

struct ControlledInput {
    entered: mpsc::Sender<()>,
    input: mpsc::Receiver<()>,
}

impl Terminal for ControlledInput {
    fn enable_raw_mode(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn disable_raw_mode(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn columns(&self) -> Option<usize> {
        Some(80)
    }

    fn is_terminal(&self) -> bool {
        true
    }

    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        self.entered.send(()).map_err(io::Error::other)?;
        self.input.recv().map_err(io::Error::other)?;
        out[0] = b'\n';
        Ok(1)
    }
}

fn background_progresses_without_new_input(drive_once: bool) -> bool {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        let shell = brush_core::Shell::builder()
            .profile(brush_core::ProfileLoadBehavior::Skip)
            .rc(brush_core::RcLoadBehavior::Skip)
            .build()
            .await
            .unwrap();
        let shell = Arc::new(tokio::sync::Mutex::new(shell));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (input_tx, input_rx) = mpsc::channel();
        let (ran_tx, ran_rx) = mpsc::channel();
        let control = std::thread::spawn(move || {
            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let progressed = ran_rx.recv_timeout(Duration::from_millis(100)).is_ok();
            input_tx.send(()).unwrap();
            progressed
        });
        let job = tokio::spawn(async move {
            let _ = ran_tx.send(());
        });
        if drive_once {
            tokio::task::yield_now().await;
        }
        let mut reader = VtInputBackend::new(ControlledInput {
            entered: entered_tx,
            input: input_rx,
        })
        .with_basic_style();
        reader
            .read_line(&shell, InteractivePrompt::default())
            .await
            .unwrap();
        job.await.unwrap();
        control.join().unwrap()
    })
}

#[test]
fn background_job_must_start_while_the_release_console_waits_for_input() {
    assert!(
        background_progresses_without_new_input(false),
        "VT input blocked the current-thread runtime before the queued background job ran"
    );
}

#[test]
fn control_proves_the_queued_job_itself_is_runnable() {
    assert!(background_progresses_without_new_input(true));
}
