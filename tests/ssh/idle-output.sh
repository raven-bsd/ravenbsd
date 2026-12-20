#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# QEMU console only. Keep serial requests short and avoid interactive
# line-editor redraws while observing the last SSH connection.
until test -s /tmp/sshd.log; do sleep 1; done
cat /tmp/sshd.log
while echo io-ready && read -r action first second third fourth; do
    case "$action" in
        ps) /bin/ps --wait ;;
        net) /sbin/netstat -an ;;
        log) cat /tmp/sshd.log ;;
        boot) /sbin/dmesg ;;
        trace)
            /bin/dtrace capture --pid "$first" --seconds 2 > /tmp/idle.dtr
            echo stored:$?
            ;;
        fetch) /bin/cat /tmp/idle.dtr ;;
        sample)
            /bin/ssh-io "$first" "$second" "$third" "$fourth"
            echo sampled:$?
            ;;
        arm)
            /bin/ssh-io "$first" "$second" "$third"
            echo observed:$?
            ;;
        off) /sbin/poweroff ;;
        *) exit 2 ;;
    esac
done
