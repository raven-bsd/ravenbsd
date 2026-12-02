# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-151 zsh target: load one function from fpath through autoload and call
# it. The file is present; a failure here is the getfpfunc/open/fstat path.
# The first statement writes this shell's pid and waits so the trace filter is
# armed against this process before the autoload path runs (the loader `map`
# records would otherwise fill the ring before the failure).
print $$ > /tmp/k600-151.pid
/bin/sleep 10
fpath=(/opt/k600/zsh/functions)
autoload -Uz is-at-least
if is-at-least 5.9 5.9; then
    print zsh-fn-ok
else
    print zsh-fn-not-loaded
    exit 1
fi
