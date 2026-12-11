// SPDX-License-Identifier: MIT
// Copyright (c) 2024 reuben olinsky

use brush_core::{ExecutionResult, builtins, commands};

/// Exec the provided command.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct ExecCommand {
    /// Exec command with an empty environment.
    #[arg(short = 'c')]
    empty_environment: bool,

    /// Exec command as a login shell.
    #[arg(short = 'l')]
    exec_as_login: bool,

    /// Pass given name as zeroth argument to command.
    #[arg(short = 'a', value_name = "NAME", allow_hyphen_values)]
    name_for_argv0: Option<String>,

    /// Command and args.
    #[arg(positional, double_dash = "automatic")]
    args: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(ExecCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for ExecCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        if self.args.is_empty() {
            // When no arguments are present, then there's nothing for us to execute -- but we need
            // to ensure that any redirections setup for this builtin get applied to the calling
            // shell instance.
            #[allow(clippy::needless_collect)]
            let fds: Vec<_> = context.iter_fds().collect();

            context.shell.replace_open_files(fds.into_iter());
            return Ok(ExecutionResult::success());
        }

        eprintln!(
            "EXEC-DEBUG entry subshell={} args={:?}",
            context.shell.is_subshell(),
            self.args
        );
        if self.empty_environment || self.exec_as_login || self.name_for_argv0.is_some() {
            return brush_core::error::unimp("exec with options is not supported");
        }

        // On Raven the kernel's in-place `PROC_EXEC` returns success for a dynamic PIE but the
        // new image never reaches its entry point, so `exec sh -c ...` produced no output. A
        // plain command runs correctly through the parser's simple-command path. Preserve exec's
        // observable result by running that same child and terminating the shell with its status.
        let is_subshell = context.shell.is_subshell();
        let cmd = commands::SimpleCommand::new(
            commands::ShellForCommand::ParentShell(context.shell),
            context.params,
            self.args[0].clone(),
            self.args.iter().map(brush_core::CommandArg::from),
        );
        let spawned = cmd.execute().await?;
        let waited = spawned.wait().await?;
        let result: ExecutionResult = waited.into();
        if is_subshell {
            return Ok(result);
        }
        std::process::exit(u8::from(result.exit_code).into());
    }
}
