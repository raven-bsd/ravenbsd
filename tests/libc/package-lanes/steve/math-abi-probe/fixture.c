/* SPDX-License-Identifier: BSD-3-Clause */
/* Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors */

/* K600-122: the C ABI probe for the scalar math exports.
 *
 * The x86-64 C caller follows the SysV hard-float ABI: a double argument is
 * passed in xmm0 and a double result is returned in xmm0.  A Raven export
 * declared extern "C" on the soft-float base target reads the argument from an
 * integer register, so the value is garbage.  Each check below is one export
 * family; PROBE only prints MATH_ABI=PASS when every check matches the exact
 * value the C library contract requires.
 */

#include <math.h>
#include <stdio.h>
#include <string.h>

static int ok = 1;

static void check(const char *name, int pass) {
    printf("CHECK %s %s\n", name, pass ? "PASS" : "FAIL");
    if (!pass) ok = 0;
}

static int near(double a, double b, double eps) {
    double d = a - b;
    if (d < 0) d = -d;
    return d <= eps;
}

int main(void) {
    volatile double zero = 0.0;
    volatile double nan_value = zero / zero;
    int exponent = 0;
    double integral = 0.0;

    check("sin", near(sin(0.5), 0.479425538604203, 1e-12));
    check("cos", near(cos(0.5), 0.8775825618903728, 1e-12));
    check("atan2", near(atan2(1.0, 1.0), 0.7853981633974483, 1e-12));
    check("pow", pow(2.0, 10.0) == 1024.0);
    check("fmod", fmod(7.5, 2.0) == 1.5);
    check("scalbn", scalbn(1.5, 3) == 12.0);
    check("ilogb", ilogb(8.0) == 3);
    check("isnan", isnan(nan_value) == 1);
    check("fma", fma(2.0, 3.0, 4.0) == 10.0);
    check("frexp", frexp(8.0, &exponent) == 0.5 && exponent == 4);
    check("modf", modf(3.75, &integral) == 0.75 && integral == 3.0);

    /* The pointer-writing exports are only called once the value ABI is
     * proven; a wrong register pair would write through a garbage pointer. */
    if (ok) {
        int sign = 0;
        int quotient = 0;
        check("lgamma_r", lgamma_r(1.0, &sign) == 0.0 && sign == 1);
        /* IEEE remainder: 7 - round(7/2) * 2 = -1, and the quotient low bits are 4. */
        check("remquo", remquo(7.0, 2.0, &quotient) == -1.0 && (quotient & 7) == 4);
    }

    printf("MATH_ABI=%s\n", ok ? "PASS" : "FAIL");
    printf("PROBE=DONE\n");
    return ok ? 0 : 1;
}
