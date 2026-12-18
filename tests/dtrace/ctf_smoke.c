/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <gelf.h>
#include <libxo/xo.h>
#include <stddef.h>
#include <string.h>
#include <sys/ctf_api.h>
#include <sys/dtrace.h>
#include <sys/ioccom.h>
#include <zlib.h>

/* The driver and consumer share the pinned FreeBSD LP64 interface. */
_Static_assert(sizeof (dof_hdr_t) == 64, "DOF header layout");
_Static_assert(offsetof(dof_hdr_t, dofh_secoff) == 32, "DOF section table offset");
_Static_assert(sizeof (dtrace_bufdesc_t) == 48, "DTrace buffer descriptor layout");
_Static_assert(sizeof (dtrace_rechdr_t) == 12, "DTrace record header layout");
_Static_assert(DTRACEIOC_ENABLE == 0xc0107806UL, "DTrace ENABLE ioctl");
_Static_assert(DTRACEIOC_CONF == 0x4030780aUL, "DTrace CONF ioctl");
_Static_assert(DTRACEIOC_STATUS == 0x4058780bUL, "DTrace STATUS ioctl");

extern int gmatch(const char *, const char *);

/* The boot fixture runs before the standard descriptors are configured. */
static void
report(const char *text)
{
#if defined(__aarch64__)
	register uintptr_t result __asm__("x0") = (uintptr_t)text;
	register size_t length __asm__("x1") = strlen(text);
	register long call __asm__("x8") = 3; /* DEBUG_WRITE */
	__asm__ volatile("svc #0" : "+r"(result) : "r"(length), "r"(call) : "memory");
#else
	register long call __asm__("rax") = 3; /* DEBUG_WRITE */
	__asm__ volatile("syscall" : "+a"(call) : "D"(text), "S"(strlen(text)) :
	    "rcx", "r11", "memory");
#endif
}

static int
check_elf(void)
{
#if defined(__aarch64__)
	const unsigned machine = EM_AARCH64;
#else
	const unsigned machine = EM_X86_64;
#endif
	Elf64_Ehdr object = {
		.e_ident = {
			ELFMAG0, ELFMAG1, ELFMAG2, ELFMAG3,
			ELFCLASS64, ELFDATA2LSB, EV_CURRENT,
		},
		.e_type = ET_REL,
		.e_machine = machine,
		.e_version = EV_CURRENT,
		.e_ehsize = sizeof (Elf64_Ehdr),
	};
	GElf_Ehdr header;
	if (elf_version(EV_CURRENT) != EV_CURRENT)
		return 0;
	Elf *elf = elf_memory((char *)&object, sizeof (object));
	if (elf == NULL)
		return 0;
	int ok = elf_kind(elf) == ELF_K_ELF &&
	    gelf_getehdr(elf, &header) != NULL && header.e_machine == machine;
	elf_end(elf);
	return ok;
}

static int
check_compressed_ctf(void)
{
	struct payload {
		struct ctf_stype_v3 integer;
		uint32_t encoding;
		char strings[5];
	} data = {
		.integer = {
			.ctt_name = 1,
			.ctt_info = CTF_V3_TYPE_INFO(CTF_K_INTEGER, 1, 0),
			.ctt_size = 4,
		},
		.encoding = CTF_INT_DATA(CTF_INT_SIGNED, 0, 32),
		.strings = "\0int",
	};
	struct {
		ctf_header_t header;
		unsigned char compressed[128];
	} fixture = {
		.header = {
			.cth_magic = CTF_MAGIC,
			.cth_version = CTF_VERSION_3,
			.cth_flags = CTF_F_COMPRESS,
			.cth_stroff = offsetof(struct payload, strings),
			.cth_strlen = sizeof (data.strings),
		},
	};
	uLongf length = sizeof (fixture.compressed);
	if (compress(fixture.compressed, &length, (const Bytef *)&data,
	    fixture.header.cth_stroff + fixture.header.cth_strlen) != Z_OK)
		return 0;

	ctf_sect_t section = {
		.cts_name = ".SUNW_ctf",
		.cts_data = &fixture,
		.cts_size = sizeof (fixture.header) + length,
	};
	int error = 0;
	ctf_file_t *ctf = ctf_bufopen(&section, NULL, NULL, &error);
	if (ctf == NULL) {
		report(ctf_errmsg(error));
		report("\n");
		return 0;
	}
	ctf_id_t integer = ctf_lookup_by_name(ctf, "int");
	ctf_encoding_t encoding;
	int ok = integer != CTF_ERR && ctf_type_size(ctf, integer) == 4 &&
	    ctf_type_encoding(ctf, integer, &encoding) == 0 &&
	    encoding.cte_bits == 32 && encoding.cte_format == CTF_INT_SIGNED;
	ctf_close(ctf);
	if (!ok)
		return 0;

	/* Damage the zlib checksum after validating an otherwise identical container. */
	fixture.compressed[length - 1] ^= 1;
	ctf = ctf_bufopen(&section, NULL, NULL, &error);
	if (ctf != NULL) {
		ctf_close(ctf);
		return 0;
	}
	return strcmp(ctf_errmsg(error), "Failed to decompress CTF data") == 0;
}

static xo_ssize_t
capture_output(void *context, const char *part)
{
	char *buffer = context;
	size_t used = strlen(buffer);
	size_t length = strlen(part);
	if (length >= 128 - used)
		return -1;
	memcpy(buffer + used, part, length + 1);
	return (xo_ssize_t)length;
}

static int
check_output(void)
{
	char json[128] = { 0 };
	xo_handle_t *output = xo_create(XO_STYLE_JSON, 0);
	if (output == NULL)
		return 0;
	xo_set_writer(output, json, capture_output, NULL, NULL);
	int ok = xo_open_container_h(output, "probe") >= 0 &&
	    xo_emit_h(output, "{:id/%d}", 42) >= 0 &&
	    xo_close_container_h(output, "probe") >= 0 &&
	    xo_finish_h(output) >= 0;
	xo_destroy(output);
	return ok && strstr(json, "\"probe\":") != NULL &&
	    strstr(json, "\"id\":42") != NULL;
}

int
main(void)
{
	if (!check_elf()) {
		report("ctf-smoke: ELF failed\n");
		return 1;
	}
	if (!check_compressed_ctf()) {
		report("ctf-smoke: CTF failed\n");
		return 1;
	}
	report("ctf-smoke: ELF and compressed CTF ok\n");
	if (!check_output()) {
		report("ctf-smoke: JSON output failed\n");
		return 1;
	}
	report("ctf-smoke: JSON output ok\n");
	if (!gmatch("read", "r[ae]ad") || gmatch("write", "r[ae]ad") ||
	    !gmatch("entry", "ent*") || gmatch("entry", "entry[")) {
		report("ctf-smoke: DTrace glob matching failed\n");
		return 1;
	}
	report("ctf-smoke: DTrace glob matching ok\n");
	return 0;
}
