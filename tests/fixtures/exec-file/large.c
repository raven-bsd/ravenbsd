/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * E06 large dynamic PIE child. The >8 MiB read-only payload forces the image
 * past both the old 1 MiB kernel copy and the old 8 MiB loader cap; the file
 * request must map it through the managed plan instead.
 */

#include <dlfcn.h>
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <link.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

#define PAGE 4096
#define TRANSFER (4 * 1024 * 1024)
#define PATH_RECORD (2 * TRANSFER + 256 * 1024)
#define SIGNAL_RECORD (2 * TRANSFER + 512 * 1024)
#define STATFS_RECORD (2 * TRANSFER + 768 * 1024)
#define BUFFER_PATH "/tmp/e06-syscall-buffer"
#define AT_RAVEN_CWD 0x7005
#define AT_RAVEN_LIBC 0x7007
#define MAX_EXEC_ENV 4096
#define MAX_AUXV_ENTRIES 128
/* The executable and interpreter bias windows from kernel/src/memory/aslr.rs. */
#define PIE_BASE UINT64_C(0x0000100000000000)
#define PIE_WINDOW UINT64_C(0x40000000)
#define INTERP_BASE UINT64_C(0x0000200000000000)
#define INTERP_WINDOW UINT64_C(0x40000000)
/* The first bootstrap libc mapping in libc/ravenlibc/ld/src/raw/libc.rs. */
#define LIBC_BASE UINT64_C(0x0000300000000000)
#define NATIVE_MAP 0x40
#define NATIVE_SELF 0
#define NATIVE_INITFS 1

/* Keep syscall sources apart so the preceding file fault cannot prefill their pages. */
static const unsigned char payload[9 * 1024 * 1024]
    __attribute__((used, aligned(PAGE))) = {
        [0] = 1, [TRANSFER - 1] = 2,
        [2 * TRANSFER] = 3, [2 * TRANSFER + 128 * 1024] = 4,
        [PATH_RECORD] = 1,
        [PATH_RECORD + 8] = 255, [PATH_RECORD + 9] = 255,
        [PATH_RECORD + 10] = 255, [PATH_RECORD + 11] = 255,
        [STATFS_RECORD] = 1, [STATFS_RECORD + 2] = 12,
    };

/* The middle page is a whole writable file page, apart from relocations and the copy tail. */
static volatile unsigned char image_data[3 * PAGE]
    __attribute__((aligned(PAGE))) = {[PAGE] = 0x5a};
static volatile unsigned char image_bss[2 * PAGE + 17] __attribute__((aligned(PAGE)));

static long native_call6(long number, uintptr_t a0, uintptr_t a1, uintptr_t a2,
                         uintptr_t a3, uintptr_t a4, uintptr_t a5)
{
#if defined(__x86_64__)
    long result;
    register uintptr_t r10 __asm__("r10") = a3;
    register uintptr_t r8 __asm__("r8") = a4;
    register uintptr_t r9 __asm__("r9") = a5;
    __asm__ volatile("syscall" : "=a"(result)
                     : "a"(number), "D"(a0), "S"(a1), "d"(a2), "r"(r10), "r"(r8), "r"(r9)
                     : "rcx", "r11", "memory");
    return result;
#else
    register long x8 __asm__("x8") = number;
    register uintptr_t x0 __asm__("x0") = a0;
    register uintptr_t x1 __asm__("x1") = a1;
    register uintptr_t x2 __asm__("x2") = a2;
    register uintptr_t x3 __asm__("x3") = a3;
    register uintptr_t x4 __asm__("x4") = a4;
    register uintptr_t x5 __asm__("x5") = a5;
    __asm__ volatile("svc #0" : "+r"(x0)
                     : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5)
                     : "memory");
    return (long)x0;
#endif
}

static long native_call(long number, uintptr_t a0, uintptr_t a1, uintptr_t a2,
                        uintptr_t a3, uintptr_t a4)
{
    return native_call6(number, a0, a1, a2, a3, a4, 0);
}

static int record_rows(void)
{
    uint32_t *out = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE,
                         MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (out == MAP_FAILED) return -1;
    /* SET_CWD accepts the record but rejects the absent directory handle. */
    long cwd = native_call(0x102, 2, (uintptr_t)(payload + PATH_RECORD), 16, 0, 0);
    long action = native_call(0x87, SIGUSR2, (uintptr_t)(payload + SIGNAL_RECORD), (uintptr_t)out, 0, 0);
    if (cwd != -EINVAL || action || out[0] != 0) {
        printf("exec-file: FAIL path/signal records cwd=%ld sigaction=%ld old=%u\n", cwd, action, out[0]);
        return -1;
    }

    static const char native_path[] = "file:" BUFFER_PATH;
    long file = native_call(0x61, (uintptr_t)native_path, sizeof(native_path) - 1, 1, 0, 0);
    const uintptr_t request = (uintptr_t)(payload + STATFS_RECORD);
    const uintptr_t response = (uintptr_t)out + PAGE;
    long statfs = file < 0 ? file :
        native_call(0x67, file, request, 16, response, 40);
    if (file < 0 ||
        statfs != 40 ||
        out[PAGE / sizeof(*out)] != 0 ||
        mprotect((void *)response, PAGE, PROT_NONE) ||
        native_call(0x67, file, response, 16, (uintptr_t)out, 40) != -EFAULT ||
        native_call(0x67, file, request, 16, response, 40) != -EFAULT ||
        native_call(0x50, file, 0, 0, 0, 0) || munmap(out, 2 * PAGE)) {
        printf("exec-file: FAIL typed IPC file=%ld statfs=%ld\n", file, statfs);
        return -1;
    }
    return 0;
}

static int buffer_rows(void)
{
    int file = open(BUFFER_PATH, O_CREAT | O_EXCL | O_RDWR, 0600);
    unsigned char *dst = mmap(NULL, TRANSFER, PROT_READ | PROT_WRITE,
                              MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (file < 0 || dst == MAP_FAILED ||
        pwrite(file, payload, TRANSFER + 1, 0) != -1 || errno != E2BIG ||
        pwrite(file, payload, TRANSFER, 0) != TRANSFER ||
        pread(file, dst, TRANSFER, 0) != TRANSFER || memcmp(dst, payload, TRANSFER)) {
        return -1;
    }

    dst[0] = 42;
    pid_t child = fork();
    if (child == 0) {
        const size_t unaligned = TRANSFER - PAGE;
        int ok = pread(file, dst + 3, unaligned, 0) == (ssize_t)unaligned &&
                 dst[0] == 42 && !memcmp(dst + 3, payload, unaligned);
        _exit(ok ? 0 : 1);
    }
    int status;
    if (child < 0 || waitpid(child, &status, 0) != child ||
        !WIFEXITED(status) || WEXITSTATUS(status) != 0 || dst[0] != 42 || dst[3] != 0) {
        return -1;
    }

    if (mprotect(dst + PAGE, PAGE, PROT_NONE) ||
        pread(file, dst + PAGE - 1, 2, 0) != -1 || errno != EFAULT ||
        pwrite(file, dst + PAGE - 1, 2, 0) != -1 || errno != EFAULT ||
        mprotect(dst + PAGE, PAGE, PROT_READ) ||
        pread(file, dst + PAGE, 1, 0) != -1 || errno != EFAULT ||
        munmap(dst + PAGE, PAGE) ||
        pread(file, dst + PAGE - 1, 2, 0) != -1 || errno != EFAULT) {
        return -1;
    }

    unsigned char *untouched = mmap(NULL, 2 * PAGE, PROT_READ | PROT_WRITE,
                                    MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int ends[2];
    if (untouched == MAP_FAILED || pipe(ends) ||
        write(ends[1], payload + 2 * TRANSFER, 1) != 1 ||
        read(ends[0], untouched, 1) != 1 || untouched[0] != 3 ||
        close(ends[0]) || close(ends[1]) ||
        socketpair(AF_UNIX, SOCK_STREAM, 0, ends) ||
        write(ends[1], payload + 2 * TRANSFER + 128 * 1024, 1) != 1 ||
        read(ends[0], untouched + PAGE, 1) != 1 || untouched[PAGE] != 4 ||
        close(ends[0]) || close(ends[1]) || munmap(untouched, 2 * PAGE) ||
        munmap(dst, PAGE) || munmap(dst + 2 * PAGE, TRANSFER - 2 * PAGE) ||
        close(file) || record_rows() || unlink(BUFFER_PATH)) {
        return -1;
    }
    return 0;
}

struct startup_auxv {
    uint64_t phdr;
    uint64_t phent;
    uint64_t phnum;
    uint64_t pagesz;
    uint64_t base;
    uint64_t entry;
    uint64_t execfn;
    uint64_t cwd;
    uint64_t libc;
};

static int startup_auxv_rows(char **envp, struct startup_auxv *aux)
{
    const struct {
        uint64_t key;
        uint64_t expected; /* Zero means any nonzero value is accepted here. */
        uint64_t *value;
    } required[] = {
        {AT_PHDR, 0, &aux->phdr},
        {AT_PHENT, sizeof(Elf64_Phdr), &aux->phent},
        {AT_PHNUM, 0, &aux->phnum},
        {AT_PAGESZ, PAGE, &aux->pagesz},
        {AT_BASE, 0, &aux->base},
        {AT_ENTRY, 0, &aux->entry},
        {AT_EXECFN, 0, &aux->execfn},
        {AT_RAVEN_CWD, 0, &aux->cwd},
        {AT_RAVEN_LIBC, 0, &aux->libc},
    };
    const size_t count = sizeof(required) / sizeof(required[0]);
    size_t env_count = 0;
    while (env_count < MAX_EXEC_ENV && envp[env_count] != NULL) {
        ++env_count;
    }
    if (envp[env_count] != NULL) {
        puts("exec-file: FAIL unterminated startup environment");
        return -1;
    }

    /* Raven libc passes the original stack envp; auxv follows its NULL slot. */
    const Elf64_auxv_t *auxv = (const Elf64_auxv_t *)(envp + env_count + 1);
    size_t entry = 0;
    for (; entry < MAX_AUXV_ENTRIES && auxv[entry].a_type != AT_NULL; ++entry) {
        const uint64_t key = auxv[entry].a_type;
        const uint64_t value = auxv[entry].a_un.a_val;
        for (size_t i = 0; i < count; ++i) {
            if (key != required[i].key) {
                continue;
            }
            if (*required[i].value != 0 || value == 0 ||
                (required[i].expected != 0 && value != required[i].expected)) {
                printf("exec-file: FAIL duplicate or invalid auxv key %#llx value %#llx\n",
                       (unsigned long long)key, (unsigned long long)value);
                return -1;
            }
            *required[i].value = value;
            break;
        }
    }
    if (entry == MAX_AUXV_ENTRIES || auxv[entry].a_un.a_val != 0) {
        puts("exec-file: FAIL missing or invalid AT_NULL");
        return -1;
    }
    for (size_t i = 0; i < count; ++i) {
        if (*required[i].value == 0) {
            printf("exec-file: FAIL missing auxv key %#llx\n",
                   (unsigned long long)required[i].key);
            return -1;
        }
    }
    return 0;
}

extern const unsigned char __ehdr_start[] __attribute__((visibility("hidden")));
extern void _start(void) __attribute__((visibility("hidden")));

/* Reference bytes from the same staged loader that the guest image packs into initfs. */
extern const unsigned char exec_file_loader_header[PAGE] __attribute__((visibility("hidden")));
__asm__(
    ".pushsection .rodata.exec_file_loader,\"a\"\n"
    ".balign 8\n"
    ".globl exec_file_loader_header\n"
    ".hidden exec_file_loader_header\n"
    "exec_file_loader_header:\n"
    ".incbin \"" EXEC_FILE_LOADER_IMAGE "\", 0, 4096\n"
    ".popsection\n"
);

static int target_pie_header(const Elf64_Ehdr *header)
{
#if defined(__x86_64__)
    const uint16_t machine = EM_X86_64;
#else
    const uint16_t machine = EM_AARCH64;
#endif
    return memcmp(header->e_ident, ELFMAG, SELFMAG) == 0 &&
           header->e_ident[EI_CLASS] == ELFCLASS64 &&
           header->e_ident[EI_DATA] == ELFDATA2LSB &&
           header->e_ident[EI_VERSION] == EV_CURRENT && header->e_version == EV_CURRENT &&
           header->e_type == ET_DYN && header->e_machine == machine &&
           header->e_ehsize == sizeof(Elf64_Ehdr);
}

static int phdrs_in_first_page(const Elf64_Ehdr *header)
{
    return header->e_phoff >= sizeof(Elf64_Ehdr) && header->e_phoff <= PAGE &&
           header->e_phoff % _Alignof(Elf64_Phdr) == 0 &&
           header->e_phentsize == sizeof(Elf64_Phdr) && header->e_phnum != 0 &&
           header->e_phnum <= (PAGE - header->e_phoff) / sizeof(Elf64_Phdr);
}

static int main_elf_rows(const struct startup_auxv *aux)
{
    static const char interpreter[] = "/usr/libexec/ld-elf.so.1";
    const Elf64_Ehdr *header = (const Elf64_Ehdr *)__ehdr_start;
    if (!target_pie_header(header)) {
        puts("exec-file: FAIL main ELF header");
        return -1;
    }

    /* This fixture links its ELF header and complete PHDR table into the first page. */
    if (!phdrs_in_first_page(header)) {
        puts("exec-file: FAIL main ELF program-header bounds");
        return -1;
    }
    const Elf64_Phdr *headers = (const Elf64_Phdr *)(__ehdr_start + header->e_phoff);
    const uint64_t table_size = header->e_phnum * sizeof(Elf64_Phdr);
    const uintptr_t entry = (uintptr_t)&_start;
    if (header->e_entry > entry) {
        puts("exec-file: FAIL main ELF entry exceeds runtime _start");
        return -1;
    }
    const uint64_t bias = entry - header->e_entry;
    if (bias < PIE_BASE || bias - PIE_BASE >= PIE_WINDOW || bias % PAGE != 0 ||
        (uintptr_t)headers < bias) {
        puts("exec-file: FAIL main ELF load bias");
        return -1;
    }
    if (aux->phdr != (uintptr_t)headers || aux->phent != header->e_phentsize ||
        aux->phnum != header->e_phnum || aux->entry != entry) {
        puts("exec-file: FAIL main ELF auxv values");
        return -1;
    }

    const uint64_t table_vaddr = (uintptr_t)headers - bias;
    int phdr_matches = 0;
    int readable_table = 0;
    int executable_entry = 0;
    int interp_matches = 0;
    for (size_t i = 0; i < header->e_phnum; ++i) {
        const Elf64_Phdr *segment = &headers[i];
        switch (segment->p_type) {
        case PT_PHDR:
            phdr_matches = segment->p_vaddr == table_vaddr &&
                           segment->p_offset == header->e_phoff &&
                           segment->p_filesz == table_size && segment->p_memsz == table_size;
            break;
        case PT_LOAD:
            if ((segment->p_flags & (PF_W | PF_X)) == (PF_W | PF_X)) {
                puts("exec-file: FAIL main ELF writable executable segment");
                return -1;
            }
            if ((segment->p_flags & PF_R) && table_vaddr >= segment->p_vaddr &&
                table_size <= segment->p_filesz &&
                table_vaddr - segment->p_vaddr <= segment->p_filesz - table_size) {
                readable_table = 1;
            }
            if ((segment->p_flags & PF_X) && header->e_entry >= segment->p_vaddr &&
                header->e_entry - segment->p_vaddr < segment->p_memsz) {
                executable_entry = 1;
            }
            break;
        case PT_INTERP:
            interp_matches = segment->p_filesz == sizeof(interpreter) &&
                             segment->p_offset <= PAGE - sizeof(interpreter) &&
                             memcmp(__ehdr_start + segment->p_offset,
                                    interpreter, sizeof(interpreter)) == 0;
            break;
        }
    }
    if (!phdr_matches || !readable_table || !executable_entry || !interp_matches) {
        printf("exec-file: FAIL main ELF layout phdr=%d readable=%d entry=%d interp=%d\n",
               phdr_matches, readable_table, executable_entry, interp_matches);
        return -1;
    }
    return 0;
}

static int interpreter_elf_rows(uint64_t bias)
{
    if (bias < INTERP_BASE || bias - INTERP_BASE >= INTERP_WINDOW || bias % PAGE != 0) {
        puts("exec-file: FAIL interpreter AT_BASE bias");
        return -1;
    }

    const Elf64_Ehdr *header = (const Elf64_Ehdr *)exec_file_loader_header;
    if (!target_pie_header(header) || !phdrs_in_first_page(header)) {
        puts("exec-file: FAIL staged interpreter ELF header");
        return -1;
    }
    const Elf64_Phdr *headers = (const Elf64_Phdr *)(exec_file_loader_header + header->e_phoff);
    const size_t table_size = header->e_phnum * sizeof(Elf64_Phdr);
    const size_t table_end = header->e_phoff + table_size;
    const Elf64_Phdr *header_load = NULL;
    int executable_entry = 0;
    for (size_t i = 0; i < header->e_phnum; ++i) {
        const Elf64_Phdr *segment = &headers[i];
        if (segment->p_type == PT_INTERP) {
            puts("exec-file: FAIL nested PT_INTERP in staged loader");
            return -1;
        }
        if (segment->p_type != PT_LOAD) {
            continue;
        }
        if ((segment->p_flags & PF_R) && segment->p_offset == 0 &&
            segment->p_filesz >= table_end && segment->p_memsz >= table_end) {
            header_load = segment;
        }
        if ((segment->p_flags & PF_X) && header->e_entry >= segment->p_vaddr &&
            header->e_entry - segment->p_vaddr < segment->p_filesz) {
            executable_entry = 1;
        }
    }
    if (header_load == NULL || !executable_entry ||
        header_load->p_vaddr > UINTPTR_MAX - bias - table_end ||
        header->e_entry > UINTPTR_MAX - bias) {
        puts("exec-file: FAIL staged interpreter ELF layout");
        return -1;
    }

    /* Raven's dl_iterate_phdr omits rtld itself; dladdr can identify its registered entry. */
    const uintptr_t entry = bias + header->e_entry;
    Dl_info info;
    if (!dladdr((const void *)entry, &info) || (uintptr_t)info.dli_fbase != bias ||
        info.dli_fname == NULL || strcmp(info.dli_fname, "ld-elf.so.1") != 0) {
        puts("exec-file: FAIL interpreter registration");
        return -1;
    }

    /* AT_BASE is the bias, so file offset zero is at bias plus the first load's vaddr. */
    const unsigned char *mapped = (const unsigned char *)(uintptr_t)(bias + header_load->p_vaddr);
    if (memcmp(mapped, header, sizeof(*header)) != 0 ||
        memcmp(mapped + header->e_phoff, headers, table_size) != 0) {
        puts("exec-file: FAIL mapped interpreter ELF header or PHDR table");
        return -1;
    }
    return 0;
}

/* The C7 boot archive records, as laid out in crates/raven-initfs/src/format.rs. */
struct initfs_header {
    char magic[8];
    uint32_t version;
    uint32_t header_size;
    uint32_t entry_count;
    uint32_t entry_size;
    uint64_t names_offset;
    uint64_t names_len;
    uint64_t total_size;
    uint64_t epoch;
    uint64_t reserved;
};

struct initfs_entry {
    uint32_t name_offset;
    uint32_t name_len;
    uint64_t data_offset;
    uint64_t data_len;
    uint32_t mode;
    uint32_t crc;
    uint64_t mtime;
    uint64_t reserved;
};

_Static_assert(sizeof(struct initfs_header) == 64, "initfs header size");
_Static_assert(sizeof(struct initfs_entry) == 48, "initfs entry size");

static void *map_initfs(uint64_t offset, size_t length)
{
    long address = native_call6(NATIVE_MAP, NATIVE_SELF, NATIVE_INITFS, offset, 0, length, PROT_READ);
    return address < 0 ? MAP_FAILED : (void *)(uintptr_t)address;
}

static uint64_t initfs_libc_offset(void)
{
    static const char path[] = "/usr/lib/libc.so.1";
    void *first_page = map_initfs(0, PAGE);
    if (first_page == MAP_FAILED) {
        return 0;
    }
    struct initfs_header header;
    memcpy(&header, first_page, sizeof(header));
    if (munmap(first_page, PAGE) != 0) {
        return 0;
    }

    const uint64_t table_end = sizeof(header) + (uint64_t)header.entry_count * sizeof(struct initfs_entry);
    if (memcmp(header.magic, "RAVENFS1", sizeof(header.magic)) != 0 ||
        (header.version != 1 && header.version != 2) ||
        header.header_size != sizeof(header) || header.entry_size != sizeof(struct initfs_entry) ||
        header.total_size % PAGE != 0 || header.names_offset < table_end ||
        header.names_offset > header.total_size ||
        header.names_len > header.total_size - header.names_offset) {
        return 0;
    }

    const uint64_t names_end = header.names_offset + header.names_len;
    const size_t metadata_len = (names_end + PAGE - 1) & ~(uint64_t)(PAGE - 1);
    unsigned char *metadata = map_initfs(0, metadata_len);
    if (metadata == MAP_FAILED) {
        return 0;
    }
    const struct initfs_entry *entries = (const struct initfs_entry *)(metadata + sizeof(header));
    const unsigned char *names = metadata + header.names_offset;
    uint64_t offset = 0;
    for (size_t i = 0; i < header.entry_count; ++i) {
        const struct initfs_entry *entry = &entries[i];
        if (entry->name_len != sizeof(path) - 1 || entry->name_offset > header.names_len ||
            entry->name_len > header.names_len - entry->name_offset ||
            memcmp(names + entry->name_offset, path, sizeof(path) - 1) != 0) {
            continue;
        }
        if (entry->data_offset >= metadata_len && entry->data_offset % PAGE == 0 &&
            entry->data_offset <= header.total_size && entry->data_len >= PAGE &&
            entry->data_len <= header.total_size - entry->data_offset) {
            offset = entry->data_offset;
        }
        break;
    }
    return munmap(metadata, metadata_len) == 0 ? offset : 0;
}

static int find_libc_phdr(struct dl_phdr_info *info, size_t size, void *data)
{
    if (size >= sizeof(*info) && info->dlpi_name != NULL && strcmp(info->dlpi_name, "libc.so.1") == 0) {
        *(struct dl_phdr_info *)data = *info;
        return 1;
    }
    return 0;
}

static int bootstrap_libc_matches(const unsigned char *reference)
{
    const Elf64_Ehdr *header = (const Elf64_Ehdr *)reference;
    if (!target_pie_header(header) || !phdrs_in_first_page(header)) {
        return 0;
    }
    const Elf64_Phdr *headers = (const Elf64_Phdr *)(reference + header->e_phoff);
    const size_t table_size = header->e_phnum * sizeof(Elf64_Phdr);
    const size_t table_end = header->e_phoff + table_size;
    const Elf64_Phdr *phdr = NULL;
    const Elf64_Phdr *header_load = NULL;
    uint64_t lowest_load = UINT64_MAX;
    for (size_t i = 0; i < header->e_phnum; ++i) {
        const Elf64_Phdr *segment = &headers[i];
        if (segment->p_type == PT_PHDR) {
            phdr = segment;
        } else if (segment->p_type == PT_LOAD) {
            if (segment->p_vaddr < lowest_load) {
                lowest_load = segment->p_vaddr;
            }
            if (segment->p_offset == 0 && (segment->p_flags & PF_R) &&
                segment->p_filesz >= table_end && segment->p_memsz >= table_end) {
                header_load = segment;
            }
        }
    }
    const uint64_t first_vaddr = lowest_load & ~(uint64_t)(PAGE - 1);
    if (phdr == NULL || header_load == NULL || first_vaddr > LIBC_BASE ||
        phdr->p_vaddr < header_load->p_vaddr ||
        phdr->p_vaddr - header_load->p_vaddr != header->e_phoff) {
        return 0;
    }

    /* The loader fixes the lowest mapped page, which is not necessarily the ELF bias. */
    const uint64_t bias = LIBC_BASE - first_vaddr;
    if (header_load->p_vaddr > UINTPTR_MAX - bias - table_end) {
        return 0;
    }
    struct dl_phdr_info registered = {0};
    if (dl_iterate_phdr(find_libc_phdr, &registered) != 1 ||
        registered.dlpi_addr != bias || registered.dlpi_phnum != header->e_phnum ||
        (uintptr_t)registered.dlpi_phdr != bias + phdr->p_vaddr) {
        return 0;
    }
    const void *mapped = (const void *)(uintptr_t)(bias + header_load->p_vaddr);
    return memcmp(mapped, header, sizeof(*header)) == 0 &&
           memcmp(registered.dlpi_phdr, headers, table_size) == 0;
}

static int bootstrap_libc_rows(uint64_t aux_offset)
{
    uint64_t expected_offset = initfs_libc_offset();
    if (expected_offset == 0 || aux_offset != expected_offset) {
        printf("exec-file: FAIL libc archive offset %#llx, wanted %#llx\n",
               (unsigned long long)aux_offset, (unsigned long long)expected_offset);
        return -1;
    }
    void *reference = map_initfs(expected_offset, PAGE);
    if (reference == MAP_FAILED) {
        puts("exec-file: FAIL mapping libc reference from boot initfs");
        return -1;
    }
    int matches = bootstrap_libc_matches(reference);
    if (munmap(reference, PAGE) != 0 || !matches) {
        puts("exec-file: FAIL bootstrap libc placement or ELF metadata");
        return -1;
    }
    return 0;
}

static int image_memory_rows(const struct startup_auxv *aux)
{
    for (size_t i = 0; i < sizeof(image_bss); ++i) {
        if (image_bss[i] != 0) {
            puts("exec-file: FAIL nonzero ELF BSS");
            return -1;
        }
    }

    const Elf64_Ehdr *header = (const Elf64_Ehdr *)__ehdr_start;
    const Elf64_Phdr *headers = (const Elf64_Phdr *)(uintptr_t)aux->phdr;
    const uintptr_t bias = (uintptr_t)&_start - header->e_entry;
    const uintptr_t vaddr = (uintptr_t)&image_data[PAGE] - bias;
    const Elf64_Phdr *data = NULL;
    for (size_t i = 0; i < header->e_phnum; ++i) {
        const Elf64_Phdr *segment = &headers[i];
        if (segment->p_type == PT_LOAD && (segment->p_flags & PF_W) &&
            vaddr >= segment->p_vaddr && segment->p_filesz >= PAGE &&
            vaddr - segment->p_vaddr <= segment->p_filesz - PAGE) {
            data = segment;
            break;
        }
    }
    if (data == NULL || image_data[PAGE] != 0x5a) {
        puts("exec-file: FAIL expected a whole initialized writable ELF page");
        return -1;
    }
    const off_t offset = data->p_offset + (vaddr - data->p_vaddr);
    if (offset % PAGE != 0) {
        puts("exec-file: FAIL initialized ELF page offset");
        return -1;
    }

    const pid_t child = fork();
    if (child == 0) {
        image_data[PAGE] = 0xc3;
        image_bss[PAGE] = 0x3c;
        _exit(image_data[PAGE] != 0xc3 || image_bss[PAGE] != 0x3c);
    }
    int status;
    if (child < 0 || waitpid(child, &status, 0) != child ||
        !WIFEXITED(status) || WEXITSTATUS(status) != 0 ||
        image_data[PAGE] != 0x5a || image_bss[PAGE] != 0) {
        puts("exec-file: FAIL private ELF page fork isolation");
        return -1;
    }
    int file = open((const char *)(uintptr_t)aux->execfn, O_RDONLY);
    if (file < 0) {
        puts("exec-file: FAIL open ELF COW source");
        return -1;
    }
    unsigned char original;
    const ssize_t count = pread(file, &original, 1, offset);
    if (close(file) != 0 || count != 1 || original != 0x5a) {
        puts("exec-file: FAIL private ELF write reached the file");
        return -1;
    }
    puts("exec-file: ELF BSS and private image COW ok");
    return 0;
}

int main(int argc, char **argv, char **envp)
{
    struct startup_auxv aux = {0};
    if (startup_auxv_rows(envp, &aux) || main_elf_rows(&aux) ||
        interpreter_elf_rows(aux.base) || bootstrap_libc_rows(aux.libc)) {
        return 1;
    }
    if (strcmp((const char *)(uintptr_t)aux.execfn, "/usr/libexec/libc-child") != 0 ||
        strcmp((const char *)(uintptr_t)aux.cwd, "/tmp") != 0) {
        puts("exec-file: FAIL executed path or cwd auxv");
        return 1;
    }
    puts("exec-file: dynamic auxv and bootstrap libc ok");
    if (image_memory_rows(&aux)) {
        return 1;
    }
    const char *token = getenv("EXEC_FILE_TOKEN");
    size_t size = sizeof(payload);
    if (buffer_rows()) {
        printf("exec-file: FAIL syscall buffers errno=%d\n", errno);
        return 1;
    }
    puts("exec-file: demand syscall buffers ok");
    const volatile unsigned char *observed = payload;
    unsigned char first = observed[0];
    unsigned char last = observed[size - 1];
    int ok = argc == 2 && argv[1] != NULL && strcmp(argv[1], "arg") == 0 &&
             token != NULL && strcmp(token, "pie") == 0 && size == 9437184 &&
             first == 1 && last == 0;
    printf("exec-file: large-pie ok=%d size=%zu token=%s\n",
           ok, size, token != NULL ? token : "-");
    fflush(stdout);
    return ok ? 0 : 1;
}
