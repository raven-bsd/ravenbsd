// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//! K605: compile-only probe of the public declarations that the K600
//! libressl and binutils builds need. The C source is embedded exactly like
//! the rest of the header matrix, so the product tree stays C-free.

use raven_libc_hdrcheck::clang::{self, Arch, Lang, Tu, Vis};

const PROBE: &str = r#"
/* SPDX-License-Identifier: BSD-3-Clause
 * Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
 *
 * K605: the declarations libressl (syslog_data, SYSLOG_DATA_INIT,
 * vsyslog_r, getprogname) and binutils (mktemp, inttypes.h, sys/stat.h)
 * use. The runtime vsyslog_r body is K604; this probe is compile-only.
 */
#include <syslog.h>
#include <stdlib.h>
#include <inttypes.h>
#include <sys/stat.h>
#include <stdarg.h>

static void probe_syslog(const char *message, ...)
{
	struct syslog_data data = SYSLOG_DATA_INIT;
	va_list ap;

	va_start(ap, message);
	vsyslog_r(LOG_CONS | LOG_LOCAL2, &data, message, ap);
	va_end(ap);
	(void)data.log_mask;
}

static void probe_stdlib(void)
{
	const char *name = getprogname();
	char template[] = "/tmp/k605XXXXXX";
	unsigned char bytes[8];

	(void)name;
	(void)mktemp(template);
	arc4random_buf(bytes, sizeof bytes);
}

static void probe_inttypes(void)
{
	const char *decimal = PRId64;
	const char *scan = SCNu64;

	(void)decimal;
	(void)scan;
	(void)imaxabs((intmax_t)0);
}

static void probe_stat(mode_t mode)
{
	(void)(S_ISREG(mode) || S_ISDIR(mode) || S_ISFIFO(mode));
	(void)(S_IRUSR | S_IWUSR | S_IXUSR);
}

int main(void)
{
	probe_syslog("k605");
	probe_stdlib();
	probe_inttypes();
	probe_stat((mode_t)0);
	return 0;
}
"#;

#[test]
fn k605_public_declaration_probe_compiles() {
    let toolchain =
        clang::locate_toolchain().expect("clang must be installed (RAVEN_CLANG or PATH)");
    let mut failures = 0;
    for arch in Arch::ALL {
        for vis in [Vis::Default, Vis::Gnu] {
            let tu = Tu {
                arch,
                lang: Lang::Gnu17,
                vis,
                source: PROBE.to_string(),
            };
            let outcome = clang::compile(&toolchain, &tu);
            if !outcome.ok {
                failures += 1;
                eprintln!(
                    "FAIL K605 probe {arch} {}:\n{}\nargs: {:?}",
                    vis.name(),
                    outcome.stderr,
                    clang::clang_args(&toolchain, &tu)
                );
            }
        }
    }
    assert_eq!(failures, 0, "K605 probe failures: {failures}");
}
