# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-151 zsh target: load one function from fpath through autoload and call
# it. The file is present; a failure here is the getfpfunc/open/fstat path.
fpath=(/opt/k600/zsh/functions)
autoload -Uz is-at-least
if is-at-least 5.9 5.9; then
    print zsh-fn-ok
else
    print zsh-fn-not-loaded
    exit 1
fi
