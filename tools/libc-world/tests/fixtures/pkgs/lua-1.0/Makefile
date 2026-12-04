# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

CC ?= cc
AR ?= ar

all: liblua.a

liblua.a: lua.o
	$(AR) rcs $@ lua.o

lua.o: lua.c
	$(CC) -c lua.c -o lua.o

# The real lua row installs its headers and archive into the dependency dest;
# the fixture follows the same INSTALL_TOP contract.
install: liblua.a
	mkdir -p $(INSTALL_TOP)/lib
	cp liblua.a $(INSTALL_TOP)/lib/liblua.a

clean:
	rm -f liblua.a lua.o
