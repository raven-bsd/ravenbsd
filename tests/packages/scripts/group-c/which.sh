#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# which group C test: search a real PATH for a runnable script that exists and
# confirm the not-found exit status for a name that does not exist.
set -eu

mkdir -p toolbin
printf '#!/bin/brush\necho which-ok\n' > toolbin/mytool
chmod 0755 toolbin/mytool
PATH="$PKG_ROOT/toolbin:$PATH"
export PATH
usr/bin/which mytool
if usr/bin/which definitely-not-installed; then
    exit 1
fi
echo which-absent-ok
