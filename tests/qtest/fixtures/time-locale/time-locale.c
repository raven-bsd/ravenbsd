/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */
/*
 * S1013 guest rows: the public time formatters and parser must use the effective or explicit
 * locale, the wide formatter must use the effective locale, and strtod_l must parse with the
 * requested decimal point. One PASS/FAIL line per row.
 */

#include <langinfo.h>
#include <locale.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <wchar.h>

/* time.h in this tree has no strptime_l declaration yet; the symbol is exported. */
extern char *strptime_l(const char *, const char *, struct tm *, locale_t);

static int failures;

static void row(const char *name, int ok)
{
    printf("time-locale: %s %s\n", name, ok ? "PASS" : "FAIL");
    if (!ok) {
        failures++;
    }
}

static struct tm december(void)
{
    struct tm tm;

    memset(&tm, 0, sizeof(tm));
    tm.tm_sec = 4;
    tm.tm_min = 3;
    tm.tm_hour = 14;
    tm.tm_mday = 10;
    tm.tm_mon = 11;
    tm.tm_year = 126;
    tm.tm_wday = 4;
    tm.tm_yday = 343;
    tm.tm_isdst = 0;
    return tm;
}

int main(void)
{
    static const char loaded[] = "December 10, 2026 at 02:03:04 PM UTC";
    static const char c_recipe[] = "Thu Dec 10 14:03:04 2026";
    struct tm tm = december();
    struct tm parsed;
    locale_t en;
    locale_t zz;
    char buffer[128];
    char *rest;
    char *end;

    setenv("TZ", "UTC0", 1);
    tzset();

    en = newlocale(LC_ALL_MASK, "en_US.UTF-8", (locale_t)0);
    if (en == (locale_t)0) {
        row("strftime-c", 0);
        row("strftime-loaded", 0);
        row("strftime-explicit", 0);
        row("strptime-loaded", 0);
        row("strptime-explicit", 0);
        row("wcsftime-loaded", 0);
    } else {
        /* The C locale keeps the C recipe. */
        setlocale(LC_ALL, "C");
        int c_ok = strftime(buffer, sizeof(buffer), "%c", &tm) != 0 &&
                   strcmp(buffer, c_recipe) == 0;
        row("strftime-c", c_ok);

        /* The installed category changes %c. */
        setlocale(LC_ALL, "en_US.UTF-8");
        int loaded_ok = strftime(buffer, sizeof(buffer), "%c", &tm) != 0 &&
                        strcmp(buffer, loaded) == 0;
        row("strftime-loaded", loaded_ok);

        /* strftime_l uses the explicit object while the process stays in C. */
        setlocale(LC_ALL, "C");
        int explicit_ok =
            strftime_l(buffer, sizeof(buffer), "%c", &tm, en) != 0 &&
            strcmp(buffer, loaded) == 0;
        row("strftime-explicit", explicit_ok);

        /* The effective locale supplies the %c recipe that strptime expands. */
        setlocale(LC_ALL, "en_US.UTF-8");
        memset(&parsed, 0, sizeof(parsed));
        rest = strptime(loaded, "%c", &parsed);
        int parse_ok = rest != NULL && *rest == '\0' &&
                       parsed.tm_year == 126 && parsed.tm_mon == 11 &&
                       parsed.tm_mday == 10 && parsed.tm_hour == 14 &&
                       parsed.tm_min == 3 && parsed.tm_sec == 4;
        row("strptime-loaded", parse_ok);

        /* strptime_l uses the explicit object while the process stays in C. */
        setlocale(LC_ALL, "C");
        memset(&parsed, 0, sizeof(parsed));
        rest = strptime_l(loaded, "%c", &parsed, en);
        int parse_explicit_ok = rest != NULL && *rest == '\0' &&
                                parsed.tm_year == 126 && parsed.tm_mon == 11 &&
                                parsed.tm_mday == 10 && parsed.tm_hour == 14;
        row("strptime-explicit", parse_explicit_ok);

        /* The wide formatter uses the same effective table. */
        setlocale(LC_ALL, "en_US.UTF-8");
        wchar_t wide[128];
        const wchar_t format[] = { '%', 'c', 0 };
        wchar_t expected[128];
        int wide_length = (int)strlen(loaded);
        for (int i = 0; i <= wide_length; i++) {
            expected[i] = (wchar_t)(unsigned char)loaded[i];
        }
        int wide_ok = wcsftime(wide, 128, format, &tm) != 0 &&
                      wcscmp(wide, expected) == 0;
        row("wcsftime-loaded", wide_ok);
        freelocale(en);
    }

    zz = newlocale(LC_NUMERIC_MASK, "zz_ZZ", (locale_t)0);
    if (zz == (locale_t)0) {
        row("strtod-explicit", 0);
        row("strtod-current", 0);
    } else {
        /* The requested locale supplies the decimal point. */
        setlocale(LC_NUMERIC, "C");
        double value = strtod_l("1,5x", &end, zz);
        int explicit_ok = value == 1.5 && end != NULL && strcmp(end, "x") == 0;
        row("strtod-explicit", explicit_ok);

        /* A NULL locale selects the current LC_NUMERIC selection. */
        setlocale(LC_NUMERIC, "zz_ZZ");
        value = strtod_l("2,5", &end, (locale_t)0);
        int current_ok = value == 2.5 && end != NULL && *end == '\0';
        row("strtod-current", current_ok);
        freelocale(zz);
    }

    fflush(stdout);
    return failures == 0 ? 0 : 1;
}
