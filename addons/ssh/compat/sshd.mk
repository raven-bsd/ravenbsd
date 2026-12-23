# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
# Only the standalone listener opts in. Leave client and forwarding sockets alone.
listener_header := $(dir $(lastword $(MAKEFILE_LIST)))sshd_listener.h
sshd.o: private CPPFLAGS += -include $(listener_header)
sshd.o: $(listener_header)
