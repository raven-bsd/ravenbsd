#!/bin/busybox sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
# This is /init inside the diskless test VM. Never configure a host NIC.
set -eu
[ "$$" = 1 ]
/usr/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs devtmpfs /dev
ip link set lo up
insmod /e1000.ko
for i in 0 1; do
    subnet=$((i + 2))
    ip link set "eth$i" up
    ip addr add "10.0.$subnet.2/24" dev "eth$i"
    touch "/leases$i"
    cat > "/dhcp$i" <<EOF
interface eth$i
start 10.0.$subnet.15
end 10.0.$subnet.15
max_leases 1
lease_file /leases$i
pidfile /pid$i
option router 10.0.$subnet.2
option subnet 255.255.255.0
option dns 10.0.$subnet.3
EOF
    udhcpd -f "/dhcp$i" &
done
if [ "${1:-}" = passive ]; then
    echo 1 > /proc/sys/net/mptcp/pm_type
fi
/echo "$@" || echo "linux-peer: error $?"
poweroff -f
