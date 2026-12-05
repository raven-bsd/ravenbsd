#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# openssh K600-133 test: generate a host key and a user key with the built
# ssh-keygen, start the built sshd on loopback with that host key, and log in
# with the built ssh client over the loopback interface. No external host is
# used and password authentication is off.
set -eu

work=/tmp/k600-openssh
rm -rf "$work"
mkdir -p "$work"
mkdir -p /usr/libexec
for helper in sshd-session sshd-auth ssh-keysign ssh-pkcs11-helper ssh-sk-helper sftp-server; do
    if [ -e "usr/libexec/$helper" ]; then
        cat "usr/libexec/$helper" > "/usr/libexec/$helper"
        chmod 0755 "/usr/libexec/$helper"
    fi
done

usr/bin/ssh-keygen -q -t ed25519 -N '' -f "$work/hostkey"
usr/bin/ssh-keygen -q -t ed25519 -N '' -f "$work/userkey"
cat "$work/userkey.pub" > "$work/authorized_keys"
chmod 0600 "$work/authorized_keys"

cat > "$work/sshd_config" <<EOF
Port 2222
ListenAddress 127.0.0.1
HostKey $work/hostkey
PidFile $work/sshd.pid
AuthorizedKeysFile $work/authorized_keys
PermitRootLogin yes
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
EOF

usr/sbin/sshd -D -e -f "$work/sshd_config" > "$work/sshd.out" 2>&1 &
daemon=$!
tries=0
while [ "$tries" -lt 10 ]; do
    sleep 1
    tries=$((tries + 1))
done

status=0
out=$(usr/bin/ssh -F /dev/null -p 2222 -i "$work/userkey" \
    -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
    -o BatchMode=yes -o IdentitiesOnly=yes \
    root@127.0.0.1 'echo openssh-loopback-ok' 2> "$work/ssh.err") || status=$?
kill "$daemon" 2>/dev/null || true
wait "$daemon" 2>/dev/null || true
if [ "$status" -ne 0 ]; then
    cat "$work/sshd.out" >&2
    cat "$work/ssh.err" >&2
    exit "$status"
fi
printf '%s\n' "$out"
case "$out" in
    *openssh-loopback-ok*) ;;
    *)
        echo "unexpected ssh output" >&2
        exit 1
        ;;
esac
