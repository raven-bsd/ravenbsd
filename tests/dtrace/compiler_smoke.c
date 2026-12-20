/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

#include <dtrace.h>
#include <dt_impl.h>
#include <errno.h>
#include <rtld_db.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioccom.h>
#include <sys/linker.h>
#include <sys/wait.h>
#include <unistd.h>
#include "engine_control.h"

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

#ifdef RAVEN_DTRACE_LIVE_SMOKE
static int
check_session_retirement(void)
{
	int token = raven_dtrace_open(0);
	if (token == -1)
		return 0;
	pid_t child = fork();
	if (child == 0) {
		dtrace_conf_t conf;
		int rejected = raven_dtrace_ioctl(token, DTRACEIOC_CONF, &conf) == -1 &&
		    errno == EBADF;
		/* The kernel must close this description after the child exits. */
		_Exit(rejected && raven_dtrace_open(0) != -1 ? 0 : 1);
	}
	int status;
	int ok = child > 0 && waitpid(child, &status, 0) == child &&
	    WIFEXITED(status) && WEXITSTATUS(status) == 0;
	return raven_dtrace_close(token) == 0 && ok;
}

static int
live_record(const dtrace_probedata_t *probe, const dtrace_recdesc_t *record, void *count)
{
	if (record != NULL && record->dtrd_size == sizeof(uint64_t)) {
		uint64_t actual;
		memcpy(&actual, probe->dtpda_data, sizeof(actual));
		if (actual == 42 && strcmp(probe->dtpda_pdesc->dtpd_name, "BEGIN") == 0)
			++*(unsigned int *)count;
	}
	return DTRACE_CONSUME_NEXT;
}

static long
native_call(unsigned long number, unsigned long first, unsigned long sixth)
{
#if defined(__aarch64__)
	register unsigned long result __asm__("x0") = first;
	register unsigned long arg1 __asm__("x1") = 0;
	register unsigned long arg5 __asm__("x5") = sixth;
	register unsigned long call __asm__("x8") = number;
	__asm__ volatile("svc #0" : "+r"(result) :
	    "r"(call), "r"(arg1), "r"(arg5) : "memory");
#else
	register unsigned long result __asm__("rax") = number;
	register unsigned long arg5 __asm__("r9") = sixth;
	__asm__ volatile("syscall" : "+a"(result) :
	    "D"(first), "S"(0UL), "r"(arg5) : "rcx", "r11", "memory");
#endif
	return (long)result;
}

static int
syscall_record(const dtrace_probedata_t *probe, const dtrace_recdesc_t *record, void *count)
{
	if (record != NULL && record->dtrd_size == sizeof(uint64_t)) {
		uint64_t actual;
		memcpy(&actual, probe->dtpda_data, sizeof(actual));
		if (actual >= 1 && actual <= 5)
			++((unsigned int *)count)[actual - 1];
	}
	return DTRACE_CONSUME_NEXT;
}

static int
check_live_syscalls(void)
{
	/* Native Raven numbers: YIELD=2, CLOCK_GET=4. 0x7fff is unassigned. */
	static const char clauses[] =
	    "syscall:raven:yield:entry "
	    "/arg0 == 73 && arg5 == 91 && args[5] == 91 && arg6 == 2/ "
	    "{ trace((uint64_t)1); }\n"
	    "syscall:raven:yield:return "
	    "/(int64_t)arg0 == 0 && arg1 == 0 && arg2 == 2 && errno == 0/ "
	    "{ trace((uint64_t)2); }\n"
	    "syscall:raven:clock_get:return "
	    "/(int64_t)arg0 == -22 && arg1 == 22 && arg2 == 4 && errno == 22/ "
	    "{ trace((uint64_t)3); }\n"
	    "syscall:raven:raw:return "
	    "/arg2 == 0x7fff && (int64_t)arg0 == -78 && arg1 == 78/ "
	    "{ trace((uint64_t)4); }\n"
	    "syscall:raven:raw:entry /arg6 == 0x210/ { trace((uint64_t)5); }\n";
	int error = 0;
	dtrace_hdl_t *handle = dtrace_open(DTRACE_VERSION, 0, &error);
	if (handle == NULL) {
		report("dtrace-syscall: open failed\n");
		return 0;
	}
	dtrace_prog_t *program = dtrace_program_strcompile(handle, clauses,
	    DTRACE_PROBESPEC_NAME, DTRACE_C_NOLIBS, 0, NULL);
	dtrace_proginfo_t info;
	unsigned int records[5] = { 0 };
	int ok = program != NULL &&
	    dtrace_setopt(handle, "bufsize", "64k") == 0 &&
	    dtrace_program_exec(handle, program, &info) == 0 &&
	    info.dpi_matches == 5 &&
	    dtrace_go(handle) == 0 &&
	    native_call(2, 73, 91) == 0 &&
	    native_call(4, UINT32_MAX, 0) == -EINVAL &&
	    native_call(0x7fff, 0, 0) == -ENOSYS &&
	    dtrace_stop(handle) == 0 &&
	    dtrace_consume(handle, stdout, NULL, syscall_record, records) == 0 &&
	    records[0] == 1 && records[1] == 1 && records[2] == 1 && records[3] == 1 &&
	    records[4] == 0;
	if (!ok) {
		char detail[120];
		snprintf(detail, sizeof(detail), "dtrace-syscall: records=%u,%u,%u,%u; control=%u: ",
		    records[0], records[1], records[2], records[3], records[4]);
		report(detail);
		report(dtrace_errmsg(handle, dtrace_errno(handle)));
		report("\n");
	}
	dtrace_close(handle);
	if (ok)
		report("dtrace-syscall: matched sixth argument, success, EINVAL and ENOSYS; no control records\n");
	return ok;
}

static int
check_live_scheduler(void)
{
	static const char clauses[] =
	    "syscall:raven:nanosleep:entry /pid == $1 && arg0 == 20000000/ "
	    "{ self->sleeping = 1; }\n"
	    "sched:::off-cpu /self->sleeping == 1 && args[0] != tid/ "
	    "{ self->sleeping = 2; }\n"
	    "sched:::on-cpu /self->sleeping == 2/ { self->sleeping = 3; }\n"
	    "syscall:raven:nanosleep:return /self->sleeping == 3 && arg0 == 0/ "
	    "{ trace((uint64_t)1); }\n"
	    "sched:::on-cpu /ppid == $1/ { self->dispatched = 1; }\n"
	    "syscall:raven:yield:entry /ppid == $1 && arg0 == 93 && self->dispatched/ "
	    "{ trace((uint64_t)2); }\n"
	    "syscall:raven:exit:entry /ppid == $1/ { self->exiting = 1; }\n"
	    "sched:::off-cpu /self->exiting/ { trace((uint64_t)3); }\n"
	    "syscall:raven:yield:entry /pid == $1 && arg0 == 94/ { self->yielding = 1; }\n"
	    "sched:::off-cpu /self->yielding/ { self->yielding = 2; }\n"
	    "syscall:raven:yield:return /self->yielding == 1/ { trace((uint64_t)4); }\n"
	    "syscall:raven:yield:return /self->yielding/ { self->yielding = 0; }\n";
	int error = 0;
	dtrace_hdl_t *handle = dtrace_open(DTRACE_VERSION, 0, &error);
	if (handle == NULL) {
		report("dtrace-sched: open failed\n");
		return 0;
	}
	char pid[24];
	snprintf(pid, sizeof(pid), "%ld", (long)getpid());
	char *argv[] = { NULL, pid };
	dtrace_prog_t *program = dtrace_program_strcompile(handle, clauses,
	    DTRACE_PROBESPEC_NAME, DTRACE_C_NOLIBS, 2, argv);
	dtrace_proginfo_t info;
	unsigned int records[5] = { 0 };
	int ok = program != NULL &&
	    dtrace_setopt(handle, "bufsize", "64k") == 0 &&
	    dtrace_program_exec(handle, program, &info) == 0 &&
	    info.dpi_matches == 12 && dtrace_go(handle) == 0;
	if (ok) {
		pid_t child = fork();
		if (child == 0)
			_Exit(native_call(2, 93, 0) != 0);
		int status;
		ok = child > 0 && waitpid(child, &status, 0) == child &&
		    WIFEXITED(status) && WEXITSTATUS(status) == 0 &&
		    native_call(5, 20000000, 0) == 0;
		for (unsigned int i = 0; ok && i < 32; ++i)
			ok = native_call(2, 94, 0) == 0;
	}
	ok = ok && dtrace_stop(handle) == 0 &&
	    dtrace_consume(handle, stdout, NULL, syscall_record, records) == 0 &&
	    records[0] == 1 && records[1] == 1 && records[2] == 1 && records[3] != 0;
	if (!ok) {
		char detail[120];
		snprintf(detail, sizeof(detail), "dtrace-sched: sleep=%u first=%u exit=%u self-yield=%u: ",
		    records[0], records[1], records[2], records[3]);
		report(detail);
		report(dtrace_errmsg(handle, dtrace_errno(handle)));
		report("\n");
	}
	dtrace_close(handle);
	if (ok)
		report("dtrace-sched: matched block/resume, first dispatch, exit and self-selection\n");
	return ok;
}

static int
check_live_engine(void)
{
	int token = raven_dtrace_open(0);
	if (token == -1) {
		report("dtrace-live: control open failed\n");
		return 0;
	}
	dtrace_conf_t conf;
	dof_hdr_t invalid = { 0 };
	dtrace_enable_io_t malformed = { .dof = &invalid };
	int ok = raven_dtrace_ioctl(token, DTRACEIOC_CONF, &conf) == 0 &&
	    conf.dtc_difversion == DIF_VERSION &&
	    raven_dtrace_ioctl(token, _IOR('w', 1, dtrace_conf_t), &conf) == -1 &&
	    errno == ENOTTY &&
	    raven_dtrace_ioctl(token, DTRACEIOC_CONF, (void *)1) == -1 &&
	    errno == EFAULT &&
	    raven_dtrace_ioctl(token, DTRACEIOC_ENABLE, &malformed) == -1 &&
	    errno == EINVAL;
	ok = raven_dtrace_close(token) == 0 && ok;
	if (!ok || raven_dtrace_ioctl(token, DTRACEIOC_CONF, &conf) != -1 || errno != EBADF) {
		report("dtrace-live: control validation failed\n");
		return 0;
	}
	report("dtrace-live: rejected bad group, pointer, DOF, and closed token\n");
	if (!check_session_retirement()) {
		report("dtrace-live: child session failed\n");
		return 0;
	}

	int error = 0;
	dtrace_hdl_t *handle = dtrace_open(DTRACE_VERSION, 0, &error);
	if (handle == NULL) {
		report(dtrace_errmsg(NULL, error));
		report("\n");
		return 0;
	}
	dtrace_prog_t *program = dtrace_program_strcompile(handle,
	    "dtrace:::BEGIN { trace((uint64_t)42); }", DTRACE_PROBESPEC_NAME,
	    DTRACE_C_NOLIBS, 0, NULL);
	dtrace_proginfo_t info;
	unsigned int records = 0;
	const char *step = NULL;
	if (program == NULL)
		step = "compile";
	else if (dtrace_setopt(handle, "bufsize", "64k") != 0)
		step = "set bufsize";
	else if (dtrace_program_exec(handle, program, &info) != 0)
		step = "enable";
	else if (info.dpi_matches != 1)
		step = "match BEGIN";
	else if (dtrace_go(handle) != 0)
		step = "go";
	else if (dtrace_stop(handle) != 0)
		step = "stop";
	else if (dtrace_consume(handle, stdout, NULL, live_record, &records) != 0)
		step = "consume";
	else if (records != 1)
		step = "count BEGIN records";
	ok = step == NULL;
	if (!ok) {
		report("dtrace-live: ");
		report(step);
		report(": ");
		report(dtrace_errmsg(handle, dtrace_errno(handle)));
		report("\n");
	}
	dtrace_close(handle);
	if (ok)
		report("dtrace-live: original C engine recorded BEGIN value=42\n");
	return ok;
}
#endif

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
	report("dtrace-compiler: DOF emitted and malformed D rejected\n");
	/* Exercise libdtrace's long double arithmetic before any device is open. */
	int64_t bins[DTRACE_QUANTIZE_NBUCKETS] = { 0 };
	char histogram[512] = { 0 };
	bins[DTRACE_QUANTIZE_ZEROBUCKET + 2] = 1;
	handle->dt_sprintf_buf = histogram;
	handle->dt_sprintf_buflen = sizeof (histogram);
	int status = dt_print_quantize(handle, NULL, bins, sizeof (bins), 1);
	handle->dt_sprintf_buf = NULL;
	handle->dt_sprintf_buflen = 0;
	dtrace_close(handle);
	if (status != 0 || strstr(histogram,
	    " 2 |@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@ 1 ") == NULL) {
		report("dtrace-compiler: incorrect quantize output\n");
		return 1;
	}
	report("dtrace-compiler: quantize bucket 2 depth 40 count 1\n");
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
#ifdef RAVEN_DTRACE_LIVE_SMOKE
	if (!check_live_engine() || !check_live_syscalls() || !check_live_scheduler())
		return 1;
#endif
	return 0;
}
