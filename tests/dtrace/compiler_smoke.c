/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <dtrace.h>
#include <errno.h>
#include <rtld_db.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioccom.h>
#include <sys/linker.h>

extern int dtrace_cli_main(int, char **);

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

/* These are the only platform operations the device-less compiler needs. */
int
kldnext(int id)
{
	(void)id;
	return 0;
}

rd_err_e
rd_init(int version)
{
	(void)version;
	return RD_NOCAPAB;
}

/* Other platform references in libdtrace are linked here for this test only. */
_Noreturn void
unexpected_platform_call(void)
{
	report("dtrace-compiler: unexpected device or process operation\n");
	_Exit(1);
}

extern int __real_sysctlbyname(const char *, void *, size_t *, const void *, size_t);

int
__wrap_sysctlbyname(const char *name, void *old, size_t *oldlen, const void *value,
    size_t length)
{
	if (strcmp(name, "debug.dtrace.providers") == 0) {
		report("dtrace-compiler: used the FreeBSD provider sysctl\n");
		_Exit(1);
	}
	return __real_sysctlbyname(name, old, oldlen, value, length);
}

static int
provider_ioctl(void *context, unsigned long command, void *argument)
{
	if (command == DTRACEIOC_PROVIDER) {
		dtrace_providerdesc_t *provider = argument;
		if (strcmp(provider->dtvd_name, "ravenfixture") == 0) {
			++*(unsigned *)context;
			return 0;
		}
	}
	errno = ESRCH;
	return -1;
}

static int
check_provider_lookup(void)
{
	unsigned calls = 0;
	dtrace_vector_t vector = { .dtv_ioctl = provider_ioctl };
	int error = 0;
	dtrace_hdl_t *handle = dtrace_vopen(DTRACE_VERSION, DTRACE_O_NODEV, &error,
	    &vector, &calls);
	if (handle == NULL)
		return 0;
	const uint_t flags = DTRACE_C_NOLIBS | DTRACE_C_ZDEFS;
	int ok = dtrace_program_strcompile(handle,
	    "#pragma D depends_on provider ravenfixture\nBEGIN { trace(42); }",
	    DTRACE_PROBESPEC_NAME, flags, 0, NULL) != NULL && calls == 1 &&
	    dtrace_program_strcompile(handle,
	    "#pragma D depends_on provider missingfixture\nBEGIN { trace(42); }",
	    DTRACE_PROBESPEC_NAME, flags, 0, NULL) == NULL;
	dtrace_close(handle);
	return ok;
}

static int
check_dof(const dof_hdr_t *dof)
{
	const uint8_t magic[] = { DOF_MAG_MAG0, DOF_MAG_MAG1, DOF_MAG_MAG2, DOF_MAG_MAG3 };
	if (dof == NULL || memcmp(dof->dofh_ident, magic, sizeof(magic)) != 0 ||
	    dof->dofh_ident[DOF_ID_MODEL] != DOF_MODEL_LP64 ||
	    dof->dofh_secsize != sizeof(dof_sec_t) ||
	    dof->dofh_secoff > dof->dofh_loadsz ||
	    dof->dofh_secnum > (dof->dofh_loadsz - dof->dofh_secoff) / sizeof(dof_sec_t))
		return 0;

	const uint8_t *image = (const uint8_t *)dof;
	const dof_sec_t *sections = (const dof_sec_t *)(image + dof->dofh_secoff);
	int saw_dif = 0;
	int saw_integer = 0;
	for (uint32_t i = 0; i < dof->dofh_secnum; i++) {
		const dof_sec_t *section = &sections[i];
		if (section->dofs_type == DOF_SECT_DIF && section->dofs_size != 0)
			saw_dif = 1;
		if (section->dofs_type != DOF_SECT_INTTAB ||
		    section->dofs_offset > dof->dofh_loadsz ||
		    section->dofs_size > dof->dofh_loadsz - section->dofs_offset)
			continue;
		for (uint64_t j = 0; j < section->dofs_size / sizeof(uint64_t); j++) {
			uint64_t integer;
			memcpy(&integer, image + section->dofs_offset + j * sizeof(integer),
			    sizeof(integer));
			if (integer == 42)
				saw_integer = 1;
		}
	}
	return saw_dif && saw_integer;
}

int
main(void)
{
	int error = 0;
	dtrace_hdl_t *handle = dtrace_open(DTRACE_VERSION, DTRACE_O_NODEV, &error);
	if (handle == NULL) {
		report(dtrace_errmsg(NULL, error));
		report("\n");
		return 1;
	}
	dtrace_prog_t *program = dtrace_program_strcompile(handle,
	    "dtrace:::BEGIN { trace(42); }", DTRACE_PROBESPEC_NAME,
	    DTRACE_C_NOLIBS, 0, NULL);
	if (program == NULL) {
		report(dtrace_errmsg(handle, dtrace_errno(handle)));
		report("\n");
		return 1;
	}

	dof_hdr_t *dof = dtrace_dof_create(handle, program, 0);
	if (!check_dof(dof)) {
		report("dtrace-compiler: incorrect DOF\n");
		return 1;
	}
	dtrace_dof_destroy(handle, dof);
	if (dtrace_program_strcompile(handle, "dtrace:::BEGIN { trace(42); ",
	    DTRACE_PROBESPEC_NAME, DTRACE_C_NOLIBS, 0, NULL) != NULL) {
		report("dtrace-compiler: malformed D accepted\n");
		return 1;
	}
	dtrace_close(handle);
	report("dtrace-compiler: DOF emitted and malformed D rejected\n");
	if (!check_provider_lookup()) {
		report("dtrace-compiler: provider discovery failed\n");
		return 1;
	}

	char name[] = "dtrace";
	char compile[] = "-e";
	char nolibs[] = "-xnolibs";
	char zero_matches[] = "-Z";
	char probe[] = "-n";
	char clause[] = "dtrace:::BEGIN { trace(42); }";
	char *argv[] = { name, compile, nolibs, zero_matches, probe, clause, NULL };
	if (dtrace_cli_main(6, argv) != 0)
		return 1;
	report("dtrace-compiler: original CLI compiled the clause\n");
	return 0;
}
