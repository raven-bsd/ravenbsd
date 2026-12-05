// SPDX-License-Identifier: MIT
// Copyright (c) 2024 reuben olinsky

//! Implements the command-line interface for the `brush` shell.

use crate::args::CommandLineArgs;
use crate::args::InputBackendType;
use crate::brushctl::ShellBuilderBrushBuiltinExt as _;
use crate::bundled;
use crate::config;
use crate::error_formatter;
use crate::events;
use crate::productinfo;
use brush_builtins::ShellBuilderExt as _;
#[cfg(feature = "experimental-builtins")]
use brush_experimental_builtins::ShellBuilderExt as _;
use std::io::IsTerminal;
use std::io::Write;
use std::sync::LazyLock;
use std::{path::Path, sync::Arc};
use tokio::sync::Mutex;
use winnow_args::Args as _;

static TRACE_EVENT_CONFIG: LazyLock<Arc<tokio::sync::Mutex<Option<events::TraceEventConfig>>>> =
    LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(None)));

/// S805 startup-stage trace, enabled by `BRUSH_STARTUP_TRACE`.
///
/// The release login qtest measures the login-to-prompt interval; this trace names the brush
/// stage that owns it without changing normal shell output. The lines go to stderr, which is the
/// same console the prompt uses.
struct StartupTrace {
    start: std::time::Instant,
    last: std::time::Instant,
}

impl StartupTrace {
    fn new() -> Self {
        let now = std::time::Instant::now();
        Self {
            start: now,
            last: now,
        }
    }

    fn stage(&mut self, name: &str) {
        if std::env::var_os("BRUSH_STARTUP_TRACE").is_none() {
            return;
        }
        let now = std::time::Instant::now();
        eprintln!(
            "brush-timing: {name} total_ms={} delta_ms={}",
            now.duration_since(self.start).as_millis(),
            now.duration_since(self.last).as_millis()
        );
        self.last = now;
    }
}

type BrushShellExtensions = brush_core::extensions::ShellExtensionsImpl<error_formatter::Formatter>;
type BrushShell = brush_core::Shell<BrushShellExtensions>;

/// A command-line failure, already rendered. Help and version requests use
/// exit code 0; every other failure uses 2.
#[derive(Debug)]
pub(crate) struct ParseError {
    pub(crate) message: String,
    pub(crate) exit_code: u8,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ParseError {}

/// Parses `args`, splitting off `--` and everything after it first.
///
/// Returns the parsed value plus the `--` separator and the words that followed
/// it, or `None` if no separator was present. The first word is the program name
/// and is not an argument.
fn try_parse_known(
    args: impl IntoIterator<Item = String>,
) -> Result<(CommandLineArgs, Option<Vec<String>>), ParseError> {
    let args: Vec<String> = args.into_iter().collect();
    let words = args.split_first().map_or(&[][..], |(_, rest)| rest);

    let mut before = Vec::new();
    let mut hyphen = None;
    let mut after = Vec::new();
    for word in words {
        if hyphen.is_none() && word == "--" {
            hyphen = Some(word.clone());
            continue;
        }
        if hyphen.is_some() {
            after.push(word.clone());
        } else {
            before.push(word.clone());
        }
    }

    let parsed = parse_words(&before)?;
    let raw = hyphen.map(|marker| {
        let mut tail = vec![marker];
        tail.extend(after);
        tail
    });
    Ok((parsed, raw))
}

fn parse_words(words: &[String]) -> Result<CommandLineArgs, ParseError> {
    CommandLineArgs::parse_words(&winnow_args::words(words)).map_err(|err| render_parse_error(&err))
}

fn render_parse_error(err: &winnow_args::Error) -> ParseError {
    // Help goes to stdout with status 0; every other failure to stderr with 2.
    // Colored when the stream each goes to is a terminal that shows color.
    use std::io::IsTerminal as _;
    use winnow_args::{color::Theme, help::Style};
    const THEME: Theme = Theme::uniform(brush_winnow_args_adapter::HELP_PALETTE);
    match err.render_help_styled(
        "brush",
        Style::themed(&THEME, std::io::stdout().is_terminal()),
    ) {
        Some(message) => ParseError {
            message,
            exit_code: 0,
        },
        None => ParseError {
            message: err.render(Style::themed(&THEME, std::io::stderr().is_terminal())),
            exit_code: 2,
        },
    }
}

impl CommandLineArgs {
    /// Parses the shell command line, including brush's `--` handling.
    pub(crate) fn parse_shell_args(
        itr: impl IntoIterator<Item = String>,
    ) -> Result<Self, ParseError> {
        let (mut this, script_args) = try_parse_known(itr)?;

        if this.version {
            return Err(ParseError {
                message: format!("{} {}", productinfo::PRODUCT_NAME, crate::args::VERSION),
                exit_code: 0,
            });
        }

        // Highlighting is always on in experimental builds.
        this.enable_highlighting |= DEFAULT_ENABLE_HIGHLIGHTING;

        // Collect any args from after `--` (handled by try_parse_known) into
        // script_args, which become positional parameters ($0, $1, ...).
        if let Some(args) = script_args {
            let mut args = args.into_iter().peekable();

            // Bash stops option parsing at the first non-option word: a script path
            // or the `-c` command string. A `--` seen before either is the option
            // terminator and is dropped (`bash -s -- a`, `bash -- script.sh`); one
            // seen after is an ordinary positional (`bash script.sh -- a`).
            if this.script_args.is_empty() {
                args.next_if(|a| a == "--");
            }
            this.script_args.extend(args);
        }

        // With `-c`, bash takes the command string from the first operand; the
        // operands after it keep their usual meaning, so the next one sets `$0`
        // and the rest become positional parameters.
        if this.command_string_mode {
            if this.script_args.is_empty() {
                return Err(ParseError {
                    message: "brush: -c: option requires an argument".to_owned(),
                    exit_code: 2,
                });
            }
            this.command = Some(this.script_args.remove(0));
        }

        Ok(this)
    }
}

/// Main entry point for the `brush` shell.
pub fn run() {
    let mut trace = StartupTrace::new();
    trace.stage("entry");

    //
    // Install the bundled-command registry so it's available both for
    // bundled dispatch (handled next) and for builtin shim registration
    // during shell construction. With no bundled-providing features enabled
    // the registry is empty and both code paths become no-ops.
    //
    bundled::install_default_providers();
    trace.stage("providers");

    //
    // If we were invoked as `brush <DISPATCH_FLAG> <name> [args...]`, run the
    // bundled command and exit before doing any shell setup. This is the
    // hot path for in-binary coreutils invocations.
    //
    if let Some(code) = bundled::maybe_dispatch() {
        std::process::exit(code);
    }
    trace.stage("dispatch");

    //
    // Install panic handlers to clean up on panic.
    //
    install_panic_handlers();
    trace.stage("panic");

    //
    // Answer a request from a generated completion script (`brush __complete_word__ ...`)
    // before parsing: it isn't part of the shell's command line.
    //
    let completion_args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(answer) = CommandLineArgs::completion_request(&completion_args) {
        let _ = write!(std::io::stdout(), "{answer}");
        std::process::exit(0);
    }

    //
    // Parse args.
    //
    let args: Vec<_> = std::env::args().collect();

    let parsed_args = match CommandLineArgs::parse_shell_args(args.iter().cloned()) {
        Ok(parsed_args) => {
            trace.stage("args");
            parsed_args
        }
        Err(error) => {
            // Help and version requests succeed, so they go to stdout like any
            // other requested output; real failures go to stderr. Help already
            // ends with a newline.
            let message = error.message.trim_end_matches('\n');
            let _ = if error.exit_code == 0 {
                writeln!(std::io::stdout(), "{message}")
            } else {
                writeln!(std::io::stderr(), "{message}")
            };
            std::process::exit(i32::from(error.exit_code));
        }
    };

    //
    // Run.
    //
    #[cfg(all(any(unix, windows), not(target_os = "ravenbsd")))]
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    #[cfg(any(not(any(unix, windows)), target_os = "ravenbsd"))]
    let mut builder = tokio::runtime::Builder::new_current_thread();

    builder.enable_all();

    trace.stage("runtime-build");
    let runtime = match builder.build() {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!("error: failed to create Tokio runtime: {error}");
            eprintln!("brush: failed to create the async runtime: {error}");
            std::process::exit(1);
        }
    };

    trace.stage("runtime");
    let result = runtime.block_on(run_async(&args, parsed_args, &mut trace));

    let exit_code = match result {
        Ok(code) => code,
        Err(err) => {
            tracing::error!("error: {err:#}");
            1
        }
    };

    std::process::exit(i32::from(exit_code));
}

/// Installs panic handlers to report our panic and cleanly exit on panic.
fn install_panic_handlers() {
    //
    // Set up panic handler. On release builds, it will capture panic details to a
    // temporary .toml file and report a human-readable message to the screen.
    //
    // RavenBSD has no issue-submission path from the image, so keep the default Rust panic
    // report on the serial console instead of writing a human-panic TOML to /tmp.
    #[cfg(not(target_os = "ravenbsd"))]
    human_panic::setup_panic!(
        human_panic::Metadata::new(productinfo::PRODUCT_NAME, productinfo::PRODUCT_VERSION)
            .homepage(env!("CARGO_PKG_HOMEPAGE"))
            .support("please post a GitHub issue at https://github.com/reubeno/brush/issues/new")
    );

    //
    // If stdout is connected to a terminal, then register a new panic handler that
    // resets the terminal and then invokes the previously registered handler. In
    // dev/debug builds, the previously registered handler will be the default
    // handler; in release builds, it will be the one registered by `human_panic`.
    //
    if std::io::stdout().is_terminal() {
        let original_panic_handler = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic_info| {
            // Best-effort attempt to reset the terminal to defaults.
            let _ = try_reset_terminal_to_defaults();

            // Invoke the original handler
            original_panic_handler(panic_info);
        }));
    }
}

#[cfg(feature = "experimental")]
pub(crate) const DEFAULT_ENABLE_HIGHLIGHTING: bool = true;
#[cfg(not(feature = "experimental"))]
pub(crate) const DEFAULT_ENABLE_HIGHLIGHTING: bool = false;

/// Run the brush shell. Returns the exit code.
///
/// # Arguments
///
/// * `cli_args` - The command-line arguments to the shell, in string form.
/// * `args` - The already-parsed command-line arguments.
#[doc(hidden)]
async fn run_async(
    cli_args: &[String],
    args: CommandLineArgs,
    trace: &mut StartupTrace,
) -> Result<u8, brush_interactive::ShellError> {
    trace.stage("run-async");
    // Initializing tracing.
    let mut event_config = TRACE_EVENT_CONFIG.lock().await;
    *event_config = Some(events::TraceEventConfig::init(
        &args.enabled_debug_events,
        &args.disabled_events,
    ));
    drop(event_config);

    // Load configuration file.
    let file_config = config::load_config(args.no_config, args.config_file.as_deref())
        .into_config_or_log()
        .map_err(|e| brush_interactive::ShellError::IoError(std::io::Error::other(e)))?;
    trace.stage("config");

    // Instantiate an appropriately configured shell and wrap it in an `Arc`. Note that we do
    // *not* run any code in the shell yet. We'll delay loading profiles and such until after
    // we've set up everything else (in `run_in_shell`).
    let shell: BrushShell = instantiate_shell(&args, cli_args).await?;
    trace.stage("shell");
    let shell = Arc::new(Mutex::new(shell));

    // Run with the selected input backend. Each branch instantiates the concrete
    // backend type and calls `run_in_shell`, preserving static dispatch.
    let default_backend = get_default_input_backend_type(&args);
    let selected_backend = args.input_backend.unwrap_or(default_backend);

    // Build UI options by merging config file with CLI args.
    #[allow(unused_variables, reason = "not used when no backend features enabled")]
    let ui_options = file_config.to_ui_options(&args);

    let result = match selected_backend {
        #[cfg(reedline_backend)]
        InputBackendType::Reedline => {
            let mut input_backend =
                brush_interactive::ReedlineInputBackend::new(&ui_options, &shell)?;
            trace.stage("backend");
            run_in_shell(&shell, args, &mut input_backend, &ui_options, trace).await
        }
        #[cfg(not(reedline_backend))]
        InputBackendType::Reedline => Err(brush_interactive::ShellError::InputBackendNotSupported),

        #[cfg(basic_backend)]
        InputBackendType::Basic => {
            let mut input_backend = brush_interactive::VtInputBackend::default().with_basic_style();
            let mut locked_shell = shell.lock().await;
            input_backend.install_key_bindings(&mut locked_shell);
            drop(locked_shell);
            trace.stage("backend");
            run_in_shell(&shell, args, &mut input_backend, &ui_options, trace).await
        }
        #[cfg(not(basic_backend))]
        InputBackendType::Basic => Err(brush_interactive::ShellError::InputBackendNotSupported),

        #[cfg(minimal_backend)]
        InputBackendType::Minimal => {
            let mut input_backend = brush_interactive::MinimalInputBackend;
            trace.stage("backend");
            run_in_shell(&shell, args, &mut input_backend, &ui_options, trace).await
        }
        #[cfg(not(minimal_backend))]
        InputBackendType::Minimal => Err(brush_interactive::ShellError::InputBackendNotSupported),

        #[cfg(vt_backend)]
        InputBackendType::Vt => {
            let mut input_backend =
                brush_interactive::VtInputBackend::default().with_ui_options(&ui_options);
            let mut locked_shell = shell.lock().await;
            input_backend.install_key_bindings(&mut locked_shell);
            drop(locked_shell);
            trace.stage("backend");
            run_in_shell(&shell, args, &mut input_backend, &ui_options, trace).await
        }
        #[cfg(not(vt_backend))]
        InputBackendType::Vt => Err(brush_interactive::ShellError::InputBackendNotSupported),
    };

    // Display any error that percolated up.
    let exit_code = match result {
        Ok(code) => code,
        Err(brush_interactive::ShellError::ShellError(e)) => {
            let shell = shell.lock().await;
            let mut stderr = shell.stderr();
            let _ = shell.display_error(&mut stderr, &e);
            drop(shell);
            1
        }
        Err(err) => {
            tracing::error!("error: {err:#}");
            1
        }
    };

    Ok(exit_code)
}

/// Runs the shell according to the provided command-line arguments.
/// Also responsible for loading profiles and rc files as appropriate.
///
/// # Arguments
///
/// * `shell_ref` - A reference to the shell to run.
/// * `args` - The parsed command-line arguments.
/// * `input_backend` - The input backend to use.
/// * `ui_options` - The user interface options to use.
async fn run_in_shell(
    shell_ref: &brush_interactive::ShellRef<impl brush_core::ShellExtensions>,
    args: CommandLineArgs,
    input_backend: &mut impl brush_interactive::InputBackend,
    ui_options: &brush_interactive::UIOptions,
    trace: &mut StartupTrace,
) -> Result<u8, brush_interactive::ShellError> {
    trace.stage("in-shell");
    let read_commands_from_stdin = args.will_read_commands_from_stdin();
    let interactive_options: brush_interactive::InteractiveOptions = ui_options.into();

    // Before config files run, so they (and what they source) observe it -- and only for a
    // shell that goes on to read commands interactively below, since only such a shell
    // dispatches hooks.
    if read_commands_from_stdin {
        brush_interactive::init_zsh_style_hooks(
            &mut *shell_ref.lock().await,
            &interactive_options,
        )?;
    }

    // Load profile and rc files as appropriate.
    initialize_shell(shell_ref, &args).await?;
    trace.stage("profile");

    // If a command was specified via -c, then run that command and then exit. Its result
    // is also the shell's last exit status, which is what's returned below for every mode.
    if let Some(command) = args.command {
        let _ = shell_ref.lock().await.run_dash_c_command(command).await?;

    // Otherwise read commands interactively: -s was given (positional args become parameters;
    // a script named among them is *not* run), or nothing to run was specified.
    } else if read_commands_from_stdin {
        let mut interactive =
            brush_interactive::InteractiveShell::new(shell_ref, input_backend, &interactive_options)?;
        trace.stage("interactive");
        trace.stage("prompt");
        interactive.run_interactively().await?;

    // Otherwise a script path was given; run it. As with -c, its status is returned below.
    } else {
        let _ = shell_ref
            .lock()
            .await
            .run_script(
                Path::new(&args.script_args[0]),
                args.script_args.iter().skip(1),
            )
            .await?;
    }

    // Make sure to return the last result observed in the shell.
    let result = shell_ref.lock().await.last_exit_status();

    Ok(result)
}

/// Initializes a shell by loading profile and rc files as appropriate.
///
/// # Arguments
///
/// * `shell_ref` - A reference to the shell to initialize.
/// * `args` - The parsed command-line arguments.
async fn initialize_shell(
    shell_ref: &brush_interactive::ShellRef<impl brush_core::ShellExtensions>,
    args: &CommandLineArgs,
) -> Result<(), brush_interactive::ShellError> {
    // Compute desired profile-loading behavior.
    let profile = if args.no_profile {
        brush_core::ProfileLoadBehavior::Skip
    } else {
        brush_core::ProfileLoadBehavior::LoadDefault
    };

    // Compute desired rc-loading behavior.
    let rc = if args.no_rc {
        brush_core::RcLoadBehavior::Skip
    } else if let Some(rc_file) = &args.rc_file {
        brush_core::RcLoadBehavior::LoadCustom(rc_file.clone())
    } else {
        brush_core::RcLoadBehavior::LoadDefault
    };

    shell_ref.lock().await.load_config(&profile, &rc).await?;

    Ok(())
}

/// Instantiates a shell from command-line arguments. Does *not* run any code in the shell.
///
/// # Arguments
///
/// * `args` - The parsed command-line arguments.
/// * `cli_args` - The raw command-line arguments.
async fn instantiate_shell(
    args: &CommandLineArgs,
    cli_args: &[String],
) -> Result<BrushShell, brush_interactive::ShellError> {
    #[cfg(feature = "experimental-load")]
    let mut shell = if let Some(load_file) = &args.load_file {
        instantiate_shell_from_file(load_file.as_path())?
    } else {
        instantiate_shell_from_args(args, cli_args).await?
    };

    #[cfg(not(feature = "experimental-load"))]
    let mut shell = instantiate_shell_from_args(args, cli_args).await?;

    // Register shims for any bundled commands in the installed registry.
    // Done here (not inside the inner instantiators) so both paths are
    // covered from a single site.
    bundled::register_shims(&mut shell);

    Ok(shell)
}

#[cfg(feature = "experimental-load")]
fn instantiate_shell_from_file(
    file_path: &Path,
) -> Result<BrushShell, brush_interactive::ShellError> {
    let mut shell: BrushShell = serde_json::from_reader(std::fs::File::open(file_path)?)
        .map_err(|e| brush_interactive::ShellError::IoError(std::io::Error::other(e)))?;

    // NOTE: We need to manually register builtins because we can't serialize/deserialize them.
    // TODO(serde): we should consider whether we could/should at least track *which* are enabled.
    let builtin_set = if shell.options().sh_mode {
        brush_builtins::BuiltinSet::ShMode
    } else {
        brush_builtins::BuiltinSet::BashMode
    };

    let builtins = brush_builtins::default_builtins(builtin_set);

    for (builtin_name, builtin) in builtins {
        shell.builtins_mut().register(builtin_name, builtin);
    }

    // Add experimental builtins (if enabled).
    #[cfg(feature = "experimental-builtins")]
    for (builtin_name, builtin) in brush_experimental_builtins::experimental_builtins() {
        shell.builtins_mut().register(builtin_name, builtin);
    }

    Ok(shell)
}

/// Instantiates a shell from command-line arguments. Does *not* run any code in the shell.
///
/// # Arguments
///
/// * `args` - The parsed command-line arguments.
/// * `cli_args` - The raw command-line arguments.
async fn instantiate_shell_from_args(
    args: &CommandLineArgs,
    cli_args: &[String],
) -> Result<BrushShell, brush_interactive::ShellError> {
    // Compute login flag.
    let login = args.login || cli_args.first().is_some_and(|argv0| argv0.starts_with('-'));

    // Compute shell name.
    let shell_name = if args.command.is_some() && !args.script_args.is_empty() {
        Some(args.script_args[0].clone())
    } else if !cli_args.is_empty() {
        Some(cli_args[0].clone())
    } else if args.sh_mode {
        // Simulate having been run as "sh".
        Some(String::from("sh"))
    } else {
        None
    };

    // Compute positional shell arguments.
    let shell_args = if args.command.is_some() {
        Some(args.script_args.iter().skip(1).cloned().collect())
    } else if args.read_commands_from_stdin {
        Some(args.script_args.clone())
    } else {
        None
    };

    // Commands are read from stdin if -s was provided, or if no command was specified (either via
    // -c or as a positional argument).
    let read_commands_from_stdin = args.will_read_commands_from_stdin();

    let builtin_set = if args.sh_mode {
        brush_builtins::BuiltinSet::ShMode
    } else {
        brush_builtins::BuiltinSet::BashMode
    };

    // Identify the file descriptors to inherit.
    let fds = args
        .inherited_fds
        .iter()
        .filter_map(|&fd| brush_core::sys::fd::try_get_file_for_open_fd(fd).map(|file| (fd, file)))
        .collect();

    // Select parser implementation to use.
    #[cfg(feature = "experimental-parser")]
    let parser_impl = if args.experimental_parser {
        brush_core::parser::ParserImpl::Winnow
    } else {
        brush_core::parser::ParserImpl::Peg
    };

    #[cfg(not(feature = "experimental-parser"))]
    let parser_impl = brush_core::parser::ParserImpl::Peg;

    // Set up the shell builder with the requested options.
    // NOTE: We skip loading profile and rc files here; that will be handled later after we've
    // fully instantiated everything we want set before running any code.
    let shell = brush_core::Shell::builder_with_extensions::<BrushShellExtensions>()
        .disable_options(args.disabled_options.clone())
        .disable_shopt_options(args.disabled_shopt_options.clone())
        .disallow_overwriting_regular_files_via_output_redirection(
            args.disallow_overwriting_regular_files_via_output_redirection,
        )
        .enable_options(args.enabled_options.clone())
        .enable_shopt_options(args.enabled_shopt_options.clone())
        .do_not_execute_commands(args.do_not_execute_commands)
        .exit_after_one_command(args.exit_after_one_command)
        .login(login)
        .interactive(args.is_interactive())
        .command_string_mode(args.command.is_some())
        .no_editing(args.no_editing)
        .profile(brush_core::ProfileLoadBehavior::Skip)
        .rc(brush_core::RcLoadBehavior::Skip)
        .do_not_inherit_env(args.do_not_inherit_env)
        .fds(fds)
        .maybe_shell_args(shell_args)
        .posix(args.posix || args.sh_mode)
        .print_commands_and_arguments(args.print_commands_and_arguments)
        .read_commands_from_stdin(read_commands_from_stdin)
        .maybe_shell_name(shell_name)
        .shell_product_display_str(productinfo::get_product_display_str())
        .sh_mode(args.sh_mode)
        .treat_unset_variables_as_error(args.treat_unset_variables_as_error)
        .exit_on_nonzero_command_exit(args.exit_on_nonzero_command_exit)
        .disable_pathname_expansion(args.disable_pathname_expansion)
        .verbose(args.verbose)
        .parser(parser_impl)
        .error_formatter(new_error_behavior(args))
        .shell_version(env!("CARGO_PKG_VERSION").to_string());

    // Add builtins.
    let shell = shell.default_builtins(builtin_set).brush_builtins();

    // Add experimental builtins (if enabled).
    #[cfg(feature = "experimental-builtins")]
    let shell = shell.experimental_builtins();

    // Build the shell.
    let mut shell = shell.build().await?;

    // Make adjustments.
    if let Some(xtrace_file_path) = &args.xtrace_file_path {
        enable_xtrace_to_file(&mut shell, xtrace_file_path)?;
    }

    Ok(shell)
}

fn enable_xtrace_to_file(
    shell: &mut brush_core::Shell<impl brush_core::ShellExtensions>,
    file_path: &Path,
) -> Result<(), brush_interactive::ShellError> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(file_path)
        .map_err(|e| {
            brush_interactive::ShellError::FailedToCreateXtraceFile(file_path.to_path_buf(), e)
        })?;

    let file = brush_core::openfiles::OpenFile::from(file);
    let file_fd = shell.open_files_mut().add(file)?;

    shell.options_mut().print_commands_and_arguments = true;
    shell.set_env_global(
        "BASH_XTRACEFD",
        brush_core::ShellVariable::new(file_fd.to_string()),
    )?;

    Ok(())
}

const fn new_error_behavior(args: &CommandLineArgs) -> error_formatter::Formatter {
    error_formatter::Formatter {
        use_color: !args.disable_color,
    }
}

// The default input backend must be one this build offers.
#[cfg(not(any(reedline_backend, vt_backend, basic_backend, minimal_backend)))]
compile_error!("no input backend is enabled that works on this target; enable `minimal`");

/// Whether this build offers the given input backend; see `build.rs`.
const fn is_input_backend_available(backend: InputBackendType) -> bool {
    match backend {
        InputBackendType::Reedline => cfg!(reedline_backend),
        InputBackendType::Basic => cfg!(basic_backend),
        InputBackendType::Minimal => cfg!(minimal_backend),
        InputBackendType::Vt => cfg!(vt_backend),
    }
}

fn get_default_input_backend_type(args: &CommandLineArgs) -> InputBackendType {
    default_input_backend_type(
        std::io::stdin().is_terminal() && args.will_read_commands_from_stdin(),
    )
}

/// Returns the input backend to use if none is requested: the first this build
/// offers, of the richest for commands typed at a terminal, or else the simplest.
///
/// # Arguments
///
/// * `at_terminal` - Whether commands are typed at a terminal.
fn default_input_backend_type(at_terminal: bool) -> InputBackendType {
    use InputBackendType as B;

    // If stdin isn't a terminal, then `reedline` doesn't do the right thing
    // (reference: https://github.com/nushell/reedline/issues/509), so it comes last.
    //
    // On RavenBSD the current-thread runtime and the incomplete TLS teardown make
    // reedline's `block_in_place`/thread-local terminal state panic at startup; the
    // portable vt/basic backend is the interactive default there until the libc
    // thread/TLS work (C57b) is green.
    #[cfg(target_os = "ravenbsd")]
    let preferred = {
        let _ = at_terminal;
        [B::Minimal, B::Vt, B::Basic, B::Reedline]
    };
    #[cfg(not(target_os = "ravenbsd"))]
    let preferred = if at_terminal {
        [B::Reedline, B::Vt, B::Basic, B::Minimal]
    } else {
        [B::Minimal, B::Vt, B::Basic, B::Reedline]
    };

    // Some backend is always offered (see the `compile_error!` above).
    preferred
        .into_iter()
        .find(|backend| is_input_backend_available(*backend))
        .unwrap_or(B::Minimal)
}

pub(crate) fn get_event_config() -> Arc<tokio::sync::Mutex<Option<events::TraceEventConfig>>> {
    TRACE_EVENT_CONFIG.clone()
}

fn try_reset_terminal_to_defaults() -> Result<(), std::io::Error> {
    #[cfg(any(unix, windows))]
    {
        // Reset the console.
        let exec_result = crossterm::execute!(
            std::io::stdout(),
            crossterm::terminal::LeaveAlternateScreen,
            crossterm::terminal::EnableLineWrap,
            crossterm::style::ResetColor,
            crossterm::event::DisableMouseCapture,
            crossterm::event::DisableBracketedPaste,
            crossterm::cursor::Show,
            crossterm::cursor::MoveToNextLine(1),
        );

        let raw_result = crossterm::terminal::disable_raw_mode();

        exec_result?;
        raw_result?;
    }

    Ok(())
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn)]
#[path = "entry_ut.rs"]
mod tests;
