#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# zsh group C test: load one function from the shipped function library through
# fpath and use it. The file is present and readable; zsh's autoload path fails
# on this candidate, so the row records the exact loader message and fails.
set -eu

printf 'fpath=("%s/usr/share/zsh/5.9/functions")\nf="$fpath[1]/is-at-least"\n[ -e "$f" ] && print function-file-exists\n[ -r "$f" ] && print function-file-readable\nautoload -Uz is-at-least\nif is-at-least 5.9 "$ZSH_VERSION"; then print zsh-fn-ok; else print zsh-fn-not-loaded; exit 1; fi\n' "$PKG_ROOT" > run.zsh
usr/bin/zsh -f "$PKG_ROOT/run.zsh"
