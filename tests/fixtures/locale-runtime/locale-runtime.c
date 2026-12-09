/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/*
 * S937 guest rows for per-thread locale, environment selection, installed data and collation.
 * One PASS/FAIL line per row; the process exits non-zero when any row fails.
 */

#include <errno.h>
#include <langinfo.h>
#include <locale.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static volatile int worker_ready;
static volatile int main_ready;
static volatile int worker_read;
static volatile int main_read;
static int worker_value;
static int main_value;
static int failures;

static void row(const char *name, int ok)
{
    printf("locale-runtime: %s %s\n", name, ok ? "PASS" : "FAIL");
    if (!ok) {
        failures++;
    }
}

static void spin_until(volatile int *flag)
{
    for (int i = 0; i < 5000000 && *flag == 0; i++) {
        usleep(1000);
    }
}

static void *worker(void *argument)
{
    (void)argument;
    locale_t locale = newlocale(LC_ALL_MASK, "en_US.UTF-8", (locale_t)0);
    if (locale == (locale_t)0) {
        worker_value = 0;
        worker_ready = 1;
        return NULL;
    }
    uselocale(locale);
    worker_ready = 1;
    spin_until(&main_ready);
    worker_value = strcmp(nl_langinfo(THOUSEP), ",") == 0;
    worker_read = 1;
    spin_until(&main_read);
    uselocale(LC_GLOBAL_LOCALE);
    freelocale(locale);
    return NULL;
}

int main(void)
{
    locale_t object;
    locale_t unrelated;
    char key_a[64];
    char key_b[64];
    pthread_t thread;

    /* Two threads select different locales and read at the same time. */
    pthread_create(&thread, NULL, worker, NULL);
    spin_until(&worker_ready);
    main_value = strcmp(nl_langinfo(THOUSEP), "") == 0;
    main_ready = 1;
    spin_until(&worker_read);
    main_read = 1;
    pthread_join(thread, NULL);
    row("thread-en_US", worker_value);
    row("thread-C", main_value);

    /* uselocale(NULL) is a query, not a store. */
    object = newlocale(LC_ALL_MASK, "en_US.UTF-8", (locale_t)0);
    if (object == (locale_t)0) {
        row("null-query", 0);
    } else {
        uselocale(object);
        locale_t queried = uselocale((locale_t)0);
        int ok = queried == object && strcmp(nl_langinfo(THOUSEP), ",") == 0;
        row("null-query", ok);
        uselocale(LC_GLOBAL_LOCALE);
        freelocale(object);
    }

    /* Freeing an unrelated object must not repair another thread's selection. */
    object = newlocale(LC_ALL_MASK, "en_US.UTF-8", (locale_t)0);
    unrelated = newlocale(LC_ALL_MASK, "en_US.UTF-8", (locale_t)0);
    if (object == (locale_t)0 || unrelated == (locale_t)0) {
        row("freelocale-isolated", 0);
    } else {
        uselocale(object);
        freelocale(unrelated);
        int ok = strcmp(nl_langinfo(THOUSEP), ",") == 0 &&
                 uselocale((locale_t)0) == object;
        row("freelocale-isolated", ok);
        uselocale(LC_GLOBAL_LOCALE);
        freelocale(object);
    }

    /* setlocale(category, "") reads LC_ALL, LC_* and LANG and loads installed data. */
    setenv("LC_ALL", "en_US.UTF-8", 1);
    char *selected = setlocale(LC_ALL, "");
    int environment = selected != NULL && strcmp(selected, "en_US.UTF-8") == 0 &&
                      strcmp(nl_langinfo(CODESET), "UTF-8") == 0 &&
                      strcmp(nl_langinfo(RADIXCHAR), ".") == 0 &&
                      strcmp(nl_langinfo(THOUSEP), ",") == 0;
    row("environment", environment);

    /* An uninstalled name is rejected and leaves the previous selection intact. */
    setlocale(LC_ALL, "en_US.UTF-8");
    errno = 0;
    char *unknown = setlocale(LC_CTYPE, "xx_YY");
    char *current = setlocale(LC_CTYPE, NULL);
    row("unknown-name", unknown == NULL && errno == EINVAL && current != NULL &&
                            strcmp(current, "en_US.UTF-8") == 0);

    /* Collation: en_US orders a before B; C stays byte order. */
    setlocale(LC_ALL, "en_US.UTF-8");
    int en = strcoll("a", "B") < 0 && strcoll("apple", "Banana") < 0 &&
             strcoll("abc", "abc") == 0;
    row("collation-en_US", en);
    setlocale(LC_ALL, "C");
    int c = strcoll("a", "B") > 0;
    row("collation-C", c);

    /* strxfrm keys carry the same sign as strcoll. */
    setlocale(LC_ALL, "en_US.UTF-8");
    strxfrm(key_a, "a", sizeof(key_a));
    strxfrm(key_b, "B", sizeof(key_b));
    row("strxfrm", (strcmp(key_a, key_b) < 0) == (strcoll("a", "B") < 0));

    /* strcoll_l uses the explicit object. */
    object = newlocale(LC_ALL_MASK, "en_US.UTF-8", (locale_t)0);
    row("collation-l",
        object != (locale_t)0 && strcoll_l("a", "B", object) < 0 &&
            strxfrm_l(key_a, "a", sizeof(key_a), object) > 0 &&
            strxfrm_l(key_b, "B", sizeof(key_b), object) > 0 &&
            (strcmp(key_a, key_b) < 0) == (strcoll_l("a", "B", object) < 0));
    if (object != (locale_t)0) {
        freelocale(object);
    }

    /* localeconv is wired to the loaded numeric and monetary data. */
    setlocale(LC_ALL, "en_US.UTF-8");
    struct lconv *conventions = localeconv();
    row("localeconv", conventions != NULL &&
                          strcmp(conventions->decimal_point, ".") == 0 &&
                          strcmp(conventions->thousands_sep, ",") == 0 &&
                          strcmp(conventions->currency_symbol, "$") == 0);

    fflush(stdout);
    return failures == 0 ? 0 : 1;
}
