# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# bobthefish-style prompt for brush. The segment line carries the exit status, the folded
# path and the git branch; the last line stays the stable `raven# ` / `raven$ ` input marker
# so serial transcripts and scripted gates keep working.
#
# Stable modes:
#   RAVEN_PROMPT=plain or RAVEN_PLAIN_PROMPT=1 -> `raven# ` / `raven$ ` (no ANSI)
#   NO_COLOR or TERM=dumb                      -> `user@host:folded-path#/$ `, no ANSI
#   RAVEN_PROMPT_POWERLINE=1                   -> U+E0B0 separator and branch glyph

[[ -n ${RAVEN_BOBTHESHELL_LOADED:-} ]] && return
RAVEN_BOBTHESHELL_LOADED=1

# Set the caller's local folded_path directly. Capturing a function's stdout
# would run the function in a subshell on every prompt.
raven_prompt_path() {
    local path=${PWD:-} prefix='' segment out=''

    if [[ $path == "$HOME"/* ]]; then
        prefix='~/'
        path=${path#"$HOME"/}
    elif [[ $path == /* ]]; then
        prefix='/'
        path=${path#/}
    fi
    while [[ $path == */* ]]; do
        segment=${path%%/*}
        path=${path#*/}
        if [[ -n $segment ]]; then
            # Fold every intermediate component to its first character.
            out+="${segment%"${segment#?}"}/"
        fi
    done
    folded_path="${prefix}${out}${path}"
}

raven_prompt_git() {
    local inside
    inside=$(git rev-parse --is-inside-work-tree 2>&1) || return
    [[ $inside == true ]] || return

    local branch
    branch=$(git symbolic-ref --short HEAD 2>&1) ||
        branch=$(git rev-parse --short HEAD 2>&1)
    [[ -n $branch ]] || return

    local dirty=
    local porcelain
    porcelain=$(git status --porcelain 2>&1)
    [[ -n $porcelain ]] && dirty='*'
    printf '%s%s' "$branch" "$dirty"
}

raven_prompt() {
    raven_prompt_render "$?"
}

# brushrc passes the saved exit status when it loads this renderer.
raven_prompt_render() {
    local status=$1 root='$' folded_path='~' text='' segments='' git='' jobs='\j'
    [[ $EUID == 0 ]] && root='#'

    if [[ ${RAVEN_PROMPT:-} == plain || ${RAVEN_PLAIN_PROMPT:-0} == 1 ]]; then
        PS1="raven${root} "
        RAVEN_PROMPT_TEXT=$PS1
        return
    fi

    if [[ ${PWD:-} != "$HOME" ]]; then
        raven_prompt_path
    fi

    if [[ -n ${NO_COLOR:-} || ${TERM:-} == dumb ]]; then
        local user=${USER:-root}
        local host=${HOSTNAME:-$(hostname 2>&1)}
        PS1="${user}@${host}:${folded_path}${root} "
        RAVEN_PROMPT_TEXT=$PS1
        return
    fi

    if [[ $status -ne 0 ]]; then
        text+="${status} "
        segments+="\[\e[1;31m\]${status}\[\e[0m\] "
    fi

    text+="${folded_path}"
    segments+="\[\e[38;5;183m\]${folded_path}\[\e[0m\]"

    if command -v git >/dev/null; then
        git=$(raven_prompt_git)
    fi
    if [[ -n $git ]]; then
        if [[ ${RAVEN_PROMPT_POWERLINE:-0} == 1 ]]; then
            text+=" ${git}"
            segments+=" \[\e[1;32m\]\ue0a0 ${git}\[\e[0m\]"
        else
            text+=" git:${git}"
            segments+=" \[\e[1;32m\]git:${git}\[\e[0m\]"
        fi
    fi

    if [[ -n ${VIRTUAL_ENV:-} ]]; then
        local venv=${VIRTUAL_ENV##*/}
        text+=" ${venv}"
        segments+=" \[\e[38;5;45m\]${venv}\[\e[0m\]"
    fi

    # Brush expands \j from the current shell's job table.
    jobs=${jobs@P}
    if [[ $jobs -gt 0 ]]; then
        text+=" jobs:${jobs}"
        segments+=" \[\e[38;5;220m\]jobs:${jobs}\[\e[0m\]"
    fi

    RAVEN_PROMPT_TEXT="${text}
raven${root} "
    PS1="${segments}
\[\e[38;5;183m\]raven${root} \[\e[0m\]"
}

PROMPT_COMMAND=raven_prompt
# Interactive Brush runs PROMPT_COMMAND before the very first prompt.
if [[ $- != *i* ]]; then
    raven_prompt
fi
