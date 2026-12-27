// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! RavenBSD console server (`tty:` scheme).
//!
//! `tty:console` is served from a [`Multiplexer`]: UART is the default input/output, a keyboard
//! source (`kbd:console`) is added when present, and output is fanned out to UART plus an optional
//! framebuffer text sink (`fb:console`). The line discipline and the scheme contract are
//! unchanged; getty/login still open `tty:console`.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::boxed::Box;
    use alloc::collections::BTreeMap;
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use raven_abi::errno::Errno;
    use raven_consd::{
        ConsoleInput, ConsoleOutput, InputError, Multiplexer, OutputError, attach_uart_fallback,
        initial_output_plan,
    };
    use raven_proto_fs::{O_RDONLY, O_WRONLY, S_IFCHR, Stat};
    use raven_proto_tty::{
        CALL_LEN, OP_GET_TERMIOS, OP_GET_WRITE, OP_SET_TERMIOS, OP_SET_WRITE, Request, Response,
        TERMIOS_LEN, TermiosRequest, WriteRequest, decode_request, decode_termios_request,
        decode_write_request, encode_response, encode_termios_response, encode_write_response,
    };
    use raven_rt::entry;
    use raven_rt::fs;
    use raven_rt::input::{INPUT_EVENT, InputEvents};
    use raven_rt::sync::Mutex;
    use raven_scheme::{CallReply, Client, Ctx, Handler, HandlerError, HandlerResult, Opened, Server};
    use raven_tty_core::TerminalModes;

    entry!(main);

    /// Console path accepted by `OPEN`.
    const CONSOLE_PATH: &str = "console";
    /// Bytes read from a backend per call.
    const READ_CHUNK: usize = 256;
    /// Consecutive UART backend I/O errors tolerated before the console is closed.
    const IO_RETRY_LIMIT: u32 = 50;
    /// Backoff between UART backend I/O retries.
    const IO_RETRY_DELAY_NS: u64 = 10_000_000;
    /// Reader thread stack.
    const READER_STACK: usize = 32 * 1024;
    /// Bytes the asynchronous flusher writes to the sinks per lock hold. A scheme `WRITE`
    /// drains its own burst under the console lock; this bounds leftovers a full sink rejected
    /// or a burst above the kernel `DEBUG_WRITE` cap.
    const FLUSH_BUDGET: usize = 64;
    /// Retry delay only while a sink with pending output is backpressured.
    const FLUSH_RETRY_NS: u64 = 1_000_000;

    const OPEN_READ: u32 = 1;
    const OPEN_WRITE: u32 = 2;

    static READERS: InputEvents = InputEvents::empty();

    /// Wakes the flusher when a writer leaves a backlog or loses the framebuffer sink.
    static OUTPUT_SEQ: AtomicU32 = AtomicU32::new(0);

    static CONSOLE: Mutex<Multiplexer> = Mutex::new(Multiplexer::new());

    /// Set once the direct UART sink is attached.
    static UART_OUTPUT: AtomicBool = AtomicBool::new(false);

    /// Wake subscribed readers without blocking the scheme dispatch thread.
    fn publish() {
        READERS.notify();
    }

    fn needs_uart_fallback(console: &Multiplexer) -> bool {
        attach_uart_fallback(console.output_count(), UART_OUTPUT.load(Ordering::Acquire))
    }

    /// Publish the terminal's cursor/keypad mode state to the keyboard providers.
    ///
    /// The `usb-hid` console provider keeps the latest byte for the USB key encoders, and the
    /// optional Bluetooth keyboard service stores the same byte for its encoder. A provider that
    /// is absent is ignored; the next mode change retries the write.
    fn write_terminal_modes(path: &str, modes: TerminalModes) {
        let client = Client::new();
        let Ok(handle) = client.open(path, OPEN_WRITE) else {
            return;
        };
        let _ = client.write(handle, 0, &[modes.encode()]);
        let _ = client.close(handle);
    }

    fn publish_terminal_modes(modes: TerminalModes) {
        write_terminal_modes("kbd:modes", modes);
        write_terminal_modes("btkbd:modes", modes);
    }

    fn with_output<R>(action: impl FnOnce(&mut Multiplexer) -> R) -> R {
        let (result, needs_flush, modes_changed) = {
            let mut console = CONSOLE.lock();
            let result = action(&mut console);
            let modes_changed = console.take_terminal_modes_changed();
            let needs_flush = console.pending_len() != 0 || needs_uart_fallback(&console);
            (result, needs_flush, modes_changed)
        };
        if let Some(modes) = modes_changed {
            publish_terminal_modes(modes);
        }
        if needs_flush {
            OUTPUT_SEQ.fetch_add(1, Ordering::Release);
            let _ = raven_rt::futex_wake(&OUTPUT_SEQ, 1);
        }
        result
    }

    fn feed_input(bytes: &[u8]) {
        if with_output(|console| console.feed(bytes)) {
            publish();
        }
    }

    /// UART debug input.
    struct UartInput;

    impl ConsoleInput for UartInput {
        fn read(&mut self, out: &mut [u8]) -> Result<usize, InputError> {
            match raven_rt::debug_read(out, 0) {
                Ok(count) => Ok(count),
                Err(Errno::EINTR) => Err(InputError::WouldBlock),
                Err(_) => Err(InputError::Io),
            }
        }
    }

    /// UART debug output.
    struct UartOutput;

    impl ConsoleOutput for UartOutput {
        fn write(&mut self, bytes: &[u8]) -> Result<usize, OutputError> {
            match raven_rt::debug_write(bytes) {
                // A cancelled queue admission consumed no bytes. Preserve
                // this sink and its pending bytes for the normal flusher.
                Ok(0) | Err(Errno::EINTR | Errno::EAGAIN | Errno::ETIMEDOUT | Errno::ENOMEM) => {
                    Err(OutputError::Full)
                }
                Ok(count) => Ok(count),
                Err(_) => Err(OutputError::Closed),
            }
        }
    }

    /// A byte sink backed by a scheme (`fb:console`), owned by HDMI1/UI1.
    struct SchemeOutput {
        file: fs::File,
    }

    impl ConsoleOutput for SchemeOutput {
        fn write(&mut self, bytes: &[u8]) -> Result<usize, OutputError> {
            match self.file.write(bytes) {
                Ok(0) => Err(OutputError::Full),
                Ok(count) => Ok(count),
                Err(_) => Err(OutputError::Closed),
            }
        }
    }

    /// A byte source backed by an independent keyboard scheme.
    struct SchemeInput {
        file: fs::File,
    }

    impl ConsoleInput for SchemeInput {
        fn read(&mut self, out: &mut [u8]) -> Result<usize, InputError> {
            match self.file.read(out) {
                Ok(0) => Err(InputError::EndOfFile),
                Ok(count) => Ok(count),
                Err(Errno::EINTR | Errno::EAGAIN) => Err(InputError::WouldBlock),
                Err(_) => Err(InputError::Io),
            }
        }
    }

    /// UART reader thread: pull bytes and feed the multiplexer forever.
    fn uart_reader(_argument: usize) {
        let mut input = UartInput;
        let mut buffer = [0u8; READ_CHUNK];
        let mut io_retries = 0u32;
        loop {
            match input.read(&mut buffer) {
                Ok(0) => {
                    io_retries = 0;
                }
                Ok(count) => {
                    io_retries = 0;
                    let count = count.min(buffer.len());
                    feed_input(&buffer[..count]);
                }
                Err(InputError::WouldBlock) => {
                    io_retries = 0;
                }
                // A real EOF or closed backend ends the console.
                Err(InputError::EndOfFile | InputError::Closed) => {
                    CONSOLE.lock().mark_eof();
                    publish();
                    break;
                }
                // A transient backend error must not look like a live console forever: retry
                // briefly, then report the persistent failure and close the console.
                Err(InputError::Io) => {
                    io_retries = io_retries.saturating_add(1);
                    if io_retries > IO_RETRY_LIMIT {
                        raven_rt::console_eprintln!(
                            "consd: uart input: {io_retries} consecutive I/O errors; closing console"
                        );
                        CONSOLE.lock().mark_eof();
                        publish();
                        break;
                    }
                    let _ = raven_rt::nanosleep(IO_RETRY_DELAY_NS);
                }
            }
        }
    }

    /// USB retains its optional startup behavior. Explicitly enabled
    /// Bluetooth may appear after the console has already become ready.
    fn keyboard_reader(bluetooth: usize) {
        let path = if bluetooth == 0 {
            "kbd:console"
        } else {
            "btkbd:console"
        };
        let mut attached = false;
        loop {
            match fs::open(path, O_RDONLY) {
                Ok(file) => {
                    attached = true;
                    let modes = CONSOLE.lock().terminal_modes();
                    write_terminal_modes(
                        if bluetooth == 0 {
                            "kbd:modes"
                        } else {
                            "btkbd:modes"
                        },
                        modes,
                    );
                    if read_keyboard(SchemeInput { file }) {
                        continue;
                    }
                }
                Err(Errno::EACCES | Errno::EPERM) => return,
                Err(_) if !attached && bluetooth == 0 => return,
                Err(_) => {}
            }
            // Drop both the stale file and its event before retrying.
            // Bound retries even if a legacy provider repeatedly returns EOF.
            let _ = raven_rt::nanosleep(500_000_000);
        }
    }

    /// Retry immediately after losing a working keyboard. A fresh open
    /// that fails on its first read must instead use the retry delay.
    fn read_keyboard(mut input: SchemeInput) -> bool {
        let Ok(wait) = input.file.input_wait() else {
            return false;
        };
        let mut buffer = [0u8; READ_CHUNK];
        let mut working = false;
        loop {
            match input.read(&mut buffer) {
                Ok(count) => feed_input(&buffer[..count]),
                Err(InputError::WouldBlock) => {
                    wait.wait();
                }
                Err(InputError::EndOfFile | InputError::Closed | InputError::Io) => return working,
            }
            working = true;
        }
    }

    /// Output flusher thread: drain any bytes a scheme `WRITE` left in the per-sink queues
    /// (a full sink, a burst above the kernel `DEBUG_WRITE` cap, or echo backlog), independent
    /// of the scheme `WRITE` round trip.
    ///
    /// The userspace `fb:console` provider is the normal sink. When a write detects its loss, the
    /// flusher attaches the UART sink, so recovery output continues without a reboot.
    fn output_flusher(_argument: usize) {
        loop {
            // Read the sequence before checking the queue. A concurrent writer either
            // leaves visible work or changes the word so FUTEX_WAIT cannot miss its wake.
            let seq = OUTPUT_SEQ.load(Ordering::Acquire);
            let outcome = {
                let mut console = CONSOLE.lock();
                if needs_uart_fallback(&console) {
                    console.add_output(Box::new(UartOutput));
                    UART_OUTPUT.store(true, Ordering::Release);
                }
                console.flush_outputs_budget(FLUSH_BUDGET)
            };
            match outcome {
                Ok(false) => {
                    let _ = raven_rt::futex_wait(&OUTPUT_SEQ, seq, None);
                }
                Err(OutputError::Full) => {
                    let _ = raven_rt::nanosleep(FLUSH_RETRY_NS);
                }
                Ok(true) | Err(OutputError::Closed | OutputError::Io) => {}
            }
        }
    }

    struct OpenFile {
        readable: bool,
        writable: bool,
    }

    struct ConsoleHandler {
        files: BTreeMap<u64, OpenFile>,
        next: u64,
    }

    impl ConsoleHandler {
        fn new() -> Self {
            Self {
                files: BTreeMap::new(),
                next: 1,
            }
        }

        fn file(&self, file: u64) -> Result<&OpenFile, Errno> {
            self.files.get(&file).ok_or(Errno::EBADF)
        }
    }

    impl Handler for ConsoleHandler {
        fn open(
            &mut self,
            path: &str,
            flags: u32,
            _mode: u32,
            _ctx: &Ctx,
        ) -> HandlerResult<Opened> {
            // The scheme root (`tty:` or `tty:/`) is the console: readiness probes open it.
            let path = path.strip_prefix('/').unwrap_or(path);
            if !path.is_empty() && path != CONSOLE_PATH {
                return Err(Errno::ENOENT.into());
            }
            let readable = flags & OPEN_READ != 0;
            let writable = flags & OPEN_WRITE != 0;
            if !readable && !writable {
                return Err(Errno::EACCES.into());
            }
            let file = self.next;
            self.next = self.next.wrapping_add(1);
            self.files.insert(file, OpenFile { readable, writable });
            Ok(Opened::File(file))
        }

        fn read(&mut self, file: u64, _offset: u64, buffer: &mut [u8]) -> HandlerResult<usize> {
            if !self.file(file)?.readable {
                return Err(Errno::EACCES.into());
            }
            if buffer.is_empty() {
                return Ok(0);
            }
            // Never sleep inside the single-threaded scheme server: a blocked `read` keeps the
            // server from dispatching queued `write` requests (the console submit queue fills and
            // the session output stalls). A caller that wants blocking semantics retries on
            // `EAGAIN`; the input thread publishes every state change.
            {
                let mut console = CONSOLE.lock();
                if console.take_interrupt() {
                    return Err(Errno::EINTR.into());
                }
                if console.has_ready() {
                    return Ok(console.take(buffer));
                }
                if console.eof() {
                    return Ok(0);
                }
            }
            Err(Errno::EAGAIN.into())
        }

        fn write(&mut self, file: u64, _offset: u64, buffer: &[u8]) -> HandlerResult<usize> {
            if !self.file(file)?.writable {
                return Err(Errno::EACCES.into());
            }
            match with_output(|console| console.write_output(buffer)) {
                Ok(count) => Ok(count),
                Err(OutputError::Full) => Err(Errno::EAGAIN.into()),
                Err(OutputError::Closed | OutputError::Io) => Err(Errno::EIO.into()),
            }
        }

        fn close(&mut self, file: u64) -> HandlerResult<()> {
            READERS.remove(file);
            self.files
                .remove(&file)
                .map(|_| ())
                .ok_or(Errno::EBADF.into())
        }

        fn dup(&mut self, file: u64) -> HandlerResult<u64> {
            let (readable, writable) = {
                let open = self.file(file)?;
                (open.readable, open.writable)
            };
            let duplicate = self.next;
            self.next = self.next.wrapping_add(1);
            self.files
                .insert(duplicate, OpenFile { readable, writable });
            Ok(duplicate)
        }

        fn fstat(&mut self, file: u64) -> HandlerResult<Stat> {
            self.file(file)?;
            let allowed = CONSOLE.lock().write_allowed();
            let mode = if allowed { 0o620 } else { 0o600 };
            Ok(Stat {
                ino: file,
                mode: S_IFCHR | mode,
                nlink: 1,
                ..Stat::default()
            })
        }

        fn call(&mut self, file: u64, request: &[u8], response: &mut [u8]) -> HandlerResult<usize> {
            self.file(file)?;
            if response.len() < CALL_LEN {
                return Err(Errno::EINVAL.into());
            }
            if request.len() >= CALL_LEN {
                let op = u16::from_le_bytes([request[2], request[3]]);
                if matches!(op, OP_GET_TERMIOS | OP_SET_TERMIOS) {
                    if request.len() < TERMIOS_LEN || response.len() < TERMIOS_LEN {
                        return Err(Errno::EINVAL.into());
                    }
                    let request = decode_termios_request(request)
                        .map_err(|_| HandlerError::from(Errno::EINVAL))?;
                    let (termios, changed) = match request {
                        TermiosRequest::Get => (CONSOLE.lock().termios(), false),
                        TermiosRequest::Set { termios } => {
                            let mut console = CONSOLE.lock();
                            let _ = console.set_termios(termios);
                            (console.termios(), true)
                        }
                    };
                    if changed {
                        publish();
                    }
                    let mut encoded = [0u8; TERMIOS_LEN];
                    encode_termios_response(&termios, &mut encoded);
                    response[..TERMIOS_LEN].copy_from_slice(&encoded);
                    return Ok(TERMIOS_LEN);
                }
                if op == OP_GET_WRITE || op == OP_SET_WRITE {
                    let allowed = match decode_write_request(request)
                        .map_err(|_| HandlerError::from(Errno::EINVAL))?
                    {
                        WriteRequest::Get => CONSOLE.lock().write_allowed(),
                        WriteRequest::Set { allowed } => {
                            CONSOLE.lock().set_write_allowed(allowed);
                            allowed
                        }
                    };
                    let mut encoded = [0u8; CALL_LEN];
                    encode_write_response(allowed, &mut encoded);
                    response[..CALL_LEN].copy_from_slice(&encoded);
                    return Ok(CALL_LEN);
                }
            }
            let request = decode_request(request).map_err(|_| HandlerError::from(Errno::ENOSYS))?;
            let reply = match request {
                Request::GetMode => Response::Mode(CONSOLE.lock().settings()),
                Request::SetMode { settings } => {
                    let applied = {
                        let mut console = CONSOLE.lock();
                        let _ = console.set_settings(settings);
                        console.settings()
                    };
                    publish();
                    Response::Mode(applied)
                }
                Request::Flush => {
                    let bytes = CONSOLE.lock().flush();
                    publish();
                    Response::Flushed { bytes }
                }
            };
            let mut encoded = [0u8; CALL_LEN];
            encode_response(reply, &mut encoded);
            response[..CALL_LEN].copy_from_slice(&encoded);
            Ok(CALL_LEN)
        }

        fn call_with(
            &mut self,
            file: u64,
            request: &[u8],
            response: &mut [u8],
            ctx: &Ctx,
        ) -> HandlerResult<CallReply> {
            if request == INPUT_EVENT {
                return READERS.subscribe(file, self.file(file)?.readable, response.len());
            }
            if request.len() >= 4 {
                let op = u16::from_le_bytes([request[2], request[3]]);
                if op == OP_SET_WRITE && ctx.credentials.euid != 0 {
                    return Err(Errno::EPERM.into());
                }
            }
            Ok(CallReply::new(self.call(file, request, response)?))
        }

        fn write_with(
            &mut self,
            file: u64,
            offset: u64,
            buffer: &[u8],
            ctx: &Ctx,
        ) -> HandlerResult<usize> {
            if !CONSOLE.lock().write_allowed() && ctx.credentials.euid != 0 {
                return Err(Errno::EACCES.into());
            }
            self.write(file, offset, buffer)
        }
    }

    fn main(args: raven_rt::Args) -> i32 {
        let mut server = match Server::register("tty") {
            Ok(server) => server,
            Err(error) => {
                raven_rt::console_eprintln!("consd: {}", error.description());
                return 1;
            }
        };
        {
            // HDMI1/UI1 may publish a text framebuffer sink; absence keeps UART-only behaviour.
            // One sink is live at a time: the provider re-emits through DEBUG_WRITE, so adding
            // UART beside it would duplicate every console byte on the UART.
            let framebuffer = fs::open("fb:console", O_WRONLY).ok();
            let plan = initial_output_plan(framebuffer.is_some());
            let mut console = CONSOLE.lock();
            if let Some(file) = framebuffer {
                if plan.framebuffer {
                    console.add_output(Box::new(SchemeOutput { file }));
                }
            } else if plan.uart {
                console.add_output(Box::new(UartOutput));
                UART_OUTPUT.store(true, Ordering::Release);
            }
        }
        let initial_modes = CONSOLE.lock().terminal_modes();
        publish_terminal_modes(initial_modes);
        if let Err(error) = raven_rt::thread::spawn(output_flusher, 0, READER_STACK) {
            raven_rt::console_eprintln!("consd: output flusher thread: {}", error.description());
            return 1;
        }
        if let Err(error) = raven_rt::thread::spawn(uart_reader, 0, READER_STACK) {
            raven_rt::console_eprintln!("consd: uart reader thread: {}", error.description());
            return 1;
        }
        // USB1 may publish kbd:console; the thread exits immediately when it is absent.
        let _ = raven_rt::thread::spawn(keyboard_reader, 0, READER_STACK);
        if raven_consd::bluetooth_input(args.iter())
            && let Err(error) = raven_rt::thread::spawn(keyboard_reader, 1, READER_STACK)
        {
            raven_rt::console_eprintln!("consd: Bluetooth reader thread: {}", error.description());
        }
        let mut handler = ConsoleHandler::new();
        loop {
            let Some(packet) = server.poll(None) else {
                continue;
            };
            let _ = server.dispatch(packet, &mut handler);
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
