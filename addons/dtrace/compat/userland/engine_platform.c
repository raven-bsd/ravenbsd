/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/*
 * The system-probe CLI can run without ptrace or an rtld debug agent.
 * Fail process operations explicitly until Raven supports stopped tracees.
 */
#include <errno.h>
#include <libproc.h>
#include <stddef.h>
#include <sys/linker.h>
#include <sys/module.h>

int
proc_attach(pid_t pid, int flags, struct proc_handle **process)
{
	return ENOTSUP;
}

int
proc_create(const char *file, char *const *argv, char *const *env,
    proc_child_func *before_exec, void *argument, struct proc_handle **process)
{
	return ENOTSUP;
}

int
proc_addr2sym(struct proc_handle *process, uintptr_t address, char *name,
    size_t size, GElf_Sym *symbol)
{
	return -1;
}

int
proc_name2sym(struct proc_handle *process, const char *object, const char *name,
    GElf_Sym *symbol, prsyminfo_t *info)
{
	return -1;
}

prmap_t *
proc_addr2map(struct proc_handle *process, uintptr_t address)
{
	return NULL;
}

prmap_t *
proc_name2map(struct proc_handle *process, const char *name)
{
	return NULL;
}

struct ctf_file *
proc_name2ctf(struct proc_handle *process, const char *name)
{
	return NULL;
}

char *
proc_objname(struct proc_handle *process, uintptr_t address, char *name, size_t size)
{
	return NULL;
}

int
proc_iter_objs(struct proc_handle *process, proc_map_f *visit, void *argument)
{
	return -1;
}

int
proc_iter_symbyaddr(struct proc_handle *process, const char *object, int table,
    int mask, proc_sym_f *visit, void *argument)
{
	return -1;
}

int
proc_read(struct proc_handle *process, void *buffer, size_t length, size_t address)
{
	return -1;
}

int
proc_regget(struct proc_handle *process, proc_reg_t reg, unsigned long *value)
{
	return -1;
}

int
proc_getmodel(struct proc_handle *process)
{
	return -1;
}

const lwpstatus_t *
proc_getlwpstatus(struct proc_handle *process)
{
	return NULL;
}

int
proc_getwstat(struct proc_handle *process)
{
	return -1;
}

int
proc_wstatus(struct proc_handle *process)
{
	return -1;
}

int
proc_state(struct proc_handle *process)
{
	return PS_UNDEAD;
}

int
proc_continue(struct proc_handle *process)
{
	return -1;
}

int
proc_detach(struct proc_handle *process, int reason)
{
	return -1;
}

void
proc_updatesyms(struct proc_handle *process)
{
}

rd_agent_t *
proc_rdagent(struct proc_handle *process)
{
	return NULL;
}

int
proc_bkptset(struct proc_handle *process, uintptr_t address, unsigned long *previous)
{
	return -1;
}

int
proc_bkptdel(struct proc_handle *process, uintptr_t address, unsigned long previous)
{
	return -1;
}

void
proc_bkptregadj(unsigned long *reg)
{
}

int
proc_bkptexec(struct proc_handle *process, unsigned long previous)
{
	return -1;
}

rd_err_e
rd_init(int version)
{
	return RD_NOCAPAB;
}

const char *
rd_errstr(rd_err_e error)
{
	return "runtime linker inspection unavailable on RavenBSD";
}

rd_err_e
rd_event_addr(rd_agent_t *agent, rd_event_e event, rd_notify_t *notification)
{
	return RD_NOCAPAB;
}

rd_err_e
rd_event_enable(rd_agent_t *agent, int enabled)
{
	return RD_NOCAPAB;
}

rd_err_e
rd_event_getmsg(rd_agent_t *agent, rd_event_msg_t *message)
{
	return RD_NOCAPAB;
}

static int
unavailable(void)
{
	errno = ENOTSUP;
	return -1;
}

int
kldnext(int id)
{
	return unavailable();
}

int
kldload(const char *name)
{
	return unavailable();
}

int
kldstat(int id, struct kld_file_stat *status)
{
	return unavailable();
}

int
kldfirstmod(int id)
{
	return unavailable();
}

int
modfind(const char *name)
{
	return unavailable();
}

int
modnext(int id)
{
	return unavailable();
}

int
modstat(int id, struct module_stat *status)
{
	return unavailable();
}
