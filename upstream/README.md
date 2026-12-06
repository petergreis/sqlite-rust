# Upstream bug: `sqlite3_snprintf()` leaves a NUL inside a padded float

Found by the Rust port's golden-data comparison and confirmed on an
unmodified SQLite 3.54.1 build.  This folder has what is needed to report
it to the SQLite developers, who accept bug reports that come with a
reproducible test case:

* `repro.c`: a standalone reproduction using only the public API.
* `printf-padded-float-nul.patch`: a one-line fix against `src/printf.c`
  (applies with `patch -p1` in the source tree).

The text below is written to be pasted into a report.

---

**Summary.**  In SQLite 3.54.1, when `sqlite3_snprintf()` (or
`sqlite3_vsnprintf()`, or `sqlite3_log()`) formats a floating-point value
with a field width, and the output buffer is smaller than printf.c's
working-space estimate for that field, the result contains a NUL byte
inside the padded field.  The returned string is therefore cut short.

**Reproduction** (`repro.c`):

```c
char buf[100];
sqlite3_snprintf(10, buf, "%-8.2fy", 1.5);
/* 3.54.1: "1.50\0   y"  -> strlen 4, reads as "1.50"
** expected: "1.50    y" -> strlen 9 */

sqlite3_snprintf(5, buf, "<%19Gx", 0.0);
/* 3.54.1: "< \0 "  -> reads as "< "    expected: "<   " */

sqlite3_snprintf(20, buf, "x%14.7Gx", 6.562921e-319);
/* 3.54.1: "x 6.562921E-31\0x"   expected: "x 6.562921E-319x" */
```

Output of `repro.c`, built from the 3.54.1 sources as released and then
from the same tree after `patch -p1 < printf-padded-float-nul.patch`
(amalgamation rebuilt both times; the buffer was pre-filled with `X`):

```
--- released
SQLite 3.54.1
snprintf(5, "<%19Gx", 0.0)     "< \0 \0"  strlen=2  WRONG
snprintf(20, "x%14.7Gx", ...)  "x 6.562921E-31\0x\0XXX"  strlen=14  WRONG
snprintf(10, "%-8.2fy", 1.5)   "1.50\0   y\0"  strlen=4  WRONG
--- patched
SQLite 3.54.1
snprintf(5, "<%19Gx", 0.0)     "<   \0"  strlen=4  ok
snprintf(20, "x%14.7Gx", ...)  "x 6.562921E-319x\0XXX"  strlen=16  ok
snprintf(10, "%-8.2fy", 1.5)   "1.50    y\0"  strlen=9  ok
```

The first example's output fits easily in the 10-byte buffer.  The bug
triggers when the buffer is smaller than
`MAX(e2,0) + precision + width + 10` bytes (`szBufNeeded`), not only when
the text would actually be truncated.

**Cause.**  In `sqlite3_str_vappendf()`, case `etFLOAT`/`etEXP`/`etGENERIC`:
when `szBufNeeded + nChar >= nAlloc` and the accumulator cannot grow
(`mxAlloc==0`, as for `sqlite3_snprintf`), the field is rendered into a
temporary buffer `zExtra`.  After the width padding is applied (with
`memmove` for right-justified and zero-padded fields, or by writing spaces
after the text for left-justified ones), the code does

```c
bufpt[0] = 0;
bufpt = zExtra;
break;
```

but `bufpt` still points at the end of the *unpadded* text, so the NUL
lands inside the padded field.  The generic code after the switch then
appends `length` bytes from `zExtra`, NUL included.

**Fix.**  Terminate at the end of the padded field, as the direct-render
branch just above already does (`zOut[length] = 0`):

```diff
--- a/src/printf.c
+++ b/src/printf.c
@@ -777,7 +777,7 @@
           ** couldn't allocate sufficient memory.  We need to memcpy()
           ** the rendering (or some prefix thereof) into the output
           ** buffer. */
-          bufpt[0] = 0;
+          zOut[length] = 0;
           bufpt = zExtra;
           break;
         }
```

`zOut == zExtra` on this path, and `length < szBufNeeded` (the existing
`assert( length <= szBufNeeded )` holds with at least 8 bytes of slack:
the rendered field is at most `MAX(e2,0) + precision + width` plus a sign,
a decimal point and an exponent), so the write stays within the
allocation.  The terminator is not otherwise needed here, since the caller
copies exactly `length` bytes.

**Versions.**  3.54.1 is affected.  The system SQLite 3.45.1 on Ubuntu
24.04 gives the expected output for all three calls, so this appears to
be a regression introduced with the newer floating-point formatting code
between those versions.  Intermediate versions were not checked.

**Verification.**  With the patch applied, `repro.c` prints the expected
strings.  The Rust port's comparison of 36,024 generated
`sqlite3_str_vappendf` calls (mprintf, small snprintf buffers and
size-limited accumulators) matches the patched C exactly, and the 1,181
`test/printf.test` cases pass against the fixed behaviour (in the Rust
port; the TCL `testfixture` itself was not rebuilt with the patch).
